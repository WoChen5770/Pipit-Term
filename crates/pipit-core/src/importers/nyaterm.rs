use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read};
use std::path::Path;

use redb::{ReadableDatabase, StorageBackend, TableDefinition};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{AuthMethod, ProtocolConfig, SerialFlowControl, SerialParity};

use super::common::{
    ImportOptions, ImportReport, MAX_ARCHIVE_BYTES, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES,
    MAX_IMPORT_HOSTS, build_rdp_protocol, build_serial_protocol, build_ssh_protocol,
    build_telnet_protocol, build_vnc_protocol, check_import_size, clean_import_label,
    decode_text_with_bom, json_lenient_u16, json_lenient_u32, read_file_bounded,
};
use super::export_crypto::{decrypt_export, derive_export_key};
use super::motty::string;

pub fn parse_nyaterm_path(path: &Path, options: &ImportOptions<'_>) -> ImportReport {
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_nyaterm_bytes(&bytes, options),
        Err(error) => {
            let mut report = ImportReport::new("NyaTerm (.nya / sessions JSON)");
            report.push_warning(path.display().to_string(), error);
            report
        }
    }
}

pub fn parse_nyaterm_bytes(bytes: &[u8], options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("NyaTerm (.nya / sessions JSON)");
    if !check_import_size(bytes, &mut report) {
        return report;
    }
    let text = decode_text_with_bom(bytes);
    let json_text = bytes.starts_with(&[0xff, 0xfe])
        || bytes.starts_with(&[0xfe, 0xff])
        || std::str::from_utf8(bytes).is_ok();
    let document = if json_text && text.trim_start().starts_with('{') {
        serde_json::from_str(&text).map_err(|_| "Invalid NyaTerm sessions JSON.")
    } else {
        let plaintext;
        let payload = if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"redb") {
            bytes
        } else {
            let Some(password) = options
                .master_password
                .filter(|value| !value.expose().trim().is_empty())
            else {
                report.requires_master_password = true;
                report.push_note("Enter the NyaTerm backup password to unlock this .nya file.");
                return report;
            };
            match open_snapshot(bytes, password.expose().trim()) {
                Ok(value) => plaintext = value,
                Err(error) => {
                    report.requires_master_password = true;
                    report.master_password_error = Some(error.to_owned());
                    return report;
                }
            }
            plaintext.as_slice()
        };
        read_snapshot(payload)
    };
    match document {
        Ok(document) => parse_sessions(&document, &mut report),
        Err(error) => report.push_warning("NyaTerm", error),
    }
    report
}

fn open_snapshot(bytes: &[u8], password: &str) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    if bytes.starts_with(b"NYASNAP\0") {
        if bytes.len() < 66 || bytes[8] != 2 || bytes[9] != 1 {
            return Err("Unsupported or damaged NyaTerm encrypted backup.");
        }
        let parameter = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        if parameter(10) != 19 * 1024 || parameter(14) != 2 || parameter(18) != 1 {
            return Err("Unsupported NyaTerm backup key derivation parameters.");
        }
        let key = derive_export_key(password, &bytes[22..38], 19 * 1024, 2, 1)?;
        return decrypt_export(key.as_ref(), &bytes[38..50], &bytes[50..], &bytes[..50]);
    }
    if bytes.len() < 28 {
        return Err("Invalid NyaTerm backup envelope.");
    }
    for prefix in [
        b"nyaterm-cloud-snapshot-v1:".as_slice(),
        b"dragonfly-cloud-snapshot-v1:".as_slice(),
    ] {
        let mut hasher = Sha256::new();
        hasher.update(prefix);
        hasher.update(password.as_bytes());
        let key = Zeroizing::new(<[u8; 32]>::from(hasher.finalize()));
        if let Ok(plaintext) = decrypt_export(key.as_ref(), &bytes[..12], &bytes[12..], &[]) {
            return Ok(plaintext);
        }
    }
    Err("Incorrect NyaTerm backup password or damaged backup file.")
}

fn read_snapshot(bytes: &[u8]) -> Result<Value, &'static str> {
    let mut database_bytes = Zeroizing::new(Vec::new());
    if bytes.starts_with(b"PK\x03\x04") {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|_| "Invalid NyaTerm snapshot archive.")?;
        let mut manifest = String::new();
        archive
            .by_name("manifest.json")
            .map_err(|_| "Missing NyaTerm snapshot manifest.")?
            .take(4097)
            .read_to_string(&mut manifest)
            .map_err(|_| "Invalid NyaTerm snapshot manifest.")?;
        let manifest: Value =
            serde_json::from_str(&manifest).map_err(|_| "Invalid NyaTerm snapshot manifest.")?;
        if manifest["format"] != "nyaterm-portable-snapshot-zip"
            || manifest["version"] != 1
            || manifest["payload"] != "snapshot.redb"
        {
            return Err("Unsupported NyaTerm snapshot archive.");
        }
        let entry = archive
            .by_name("snapshot.redb")
            .map_err(|_| "Missing NyaTerm snapshot database.")?;
        if entry.size() > MAX_ARCHIVE_BYTES as u64 {
            return Err("NyaTerm snapshot database exceeds the size limit.");
        }
        entry
            .take(MAX_ARCHIVE_BYTES as u64 + 1)
            .read_to_end(&mut database_bytes)
            .map_err(|_| "Could not read NyaTerm snapshot database.")?;
    } else {
        database_bytes.extend_from_slice(bytes);
    }
    if database_bytes.len() > MAX_ARCHIVE_BYTES {
        return Err("NyaTerm snapshot database exceeds the size limit.");
    }
    std::panic::catch_unwind(|| read_database(database_bytes))
        .unwrap_or(Err("Corrupt NyaTerm snapshot database."))
}

fn read_database(bytes: Zeroizing<Vec<u8>>) -> Result<Value, &'static str> {
    let backend = SnapshotBackend(bytes);
    let database = redb::Database::builder()
        .set_cache_size(8 * 1024 * 1024)
        .open_read_only_with_backend(backend)
        .map_err(|_| "Could not open NyaTerm snapshot database.")?;
    let transaction = database
        .begin_read()
        .map_err(|_| "Could not read NyaTerm snapshot database.")?;
    let meta = transaction
        .open_table(TableDefinition::<&str, &str>::new("snapshot_meta"))
        .map_err(|_| "Missing NyaTerm snapshot metadata.")?;
    let meta = meta
        .get("meta")
        .map_err(|_| "Invalid NyaTerm snapshot metadata.")?
        .ok_or("Missing NyaTerm snapshot metadata.")?;
    let meta: Value =
        serde_json::from_str(meta.value()).map_err(|_| "Invalid NyaTerm snapshot metadata.")?;
    let schema = meta["schema_version"]
        .as_u64()
        .ok_or("Missing NyaTerm snapshot schema version.")?;
    let table_name = match schema {
        2 => "json_docs",
        3 | 4 => "entity_docs",
        _ => return Err("Unsupported NyaTerm snapshot schema version."),
    };
    let entities = transaction
        .open_table(TableDefinition::<&str, &str>::new(table_name))
        .map_err(|_| "Missing NyaTerm snapshot entities.")?;
    let sessions = entities
        .get("sessions")
        .map_err(|_| "Invalid NyaTerm sessions entity.")?
        .ok_or("Missing NyaTerm sessions entity.")?;
    let mut sessions: Value =
        serde_json::from_str(sessions.value()).map_err(|_| "Invalid NyaTerm sessions entity.")?;
    if let Some(object) = sessions.as_object_mut() {
        if let Ok(Some(passwords)) = entities.get("passwords") {
            if let Ok(accounts) = serde_json::from_str::<Value>(passwords.value()) {
                object.insert("import_accounts".to_owned(), accounts);
            }
        }
    }
    Ok(sessions)
}

fn parse_sessions(document: &Value, report: &mut ImportReport) {
    let Some(connections) = document
        .get("connections")
        .or_else(|| document.get("sessions"))
        .and_then(Value::as_array)
    else {
        report.push_warning(
            "NyaTerm",
            "NyaTerm sessions JSON is missing its connections array.",
        );
        return;
    };
    let groups: HashMap<&str, &Value> = document["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|group| !string(group, "id").is_empty())
        .map(|group| (string(group, "id"), group))
        .collect();
    for group_id in groups.keys().take(MAX_IMPORT_HOSTS) {
        report.intern_group_path(&group_path(&groups, group_id));
    }
    let accounts = document.get("import_accounts");
    let accounts = accounts.and_then(|value| {
        value
            .as_array()
            .or_else(|| value.get("passwords")?.as_array())
    });
    for connection in connections.iter().take(MAX_IMPORT_HOSTS) {
        let name = string(connection, "name");
        let host = string(connection, "host");
        let auth = &connection["auth"];
        let mut user = string(connection, "username");
        let account_id = auth
            .get("account_id")
            .filter(|value| value.is_string())
            .or_else(|| auth.get("password_id"))
            .and_then(Value::as_str);
        if string(auth, "username_source") != "connection" {
            if let Some(account) = accounts
                .into_iter()
                .flatten()
                .find(|account| Some(string(account, "id")) == account_id)
            {
                let account_user = string(account, "username");
                if !account_user.is_empty() {
                    user = account_user;
                }
            }
        }
        let port = json_lenient_u16(connection.get("port"));
        let config = match string(connection, "type") {
            "ssh" | "sftp" => {
                let mut config = build_ssh_protocol(host, port.unwrap_or(22), user, None, None);
                if !string(auth, "key_id").is_empty() {
                    report.key_reference_count += 1;
                }
                if string(auth, "mode") == "agent" {
                    if let Some(ProtocolConfig::Ssh(ssh)) = config.as_mut() {
                        ssh.auth = AuthMethod::Agent;
                    }
                }
                config
            }
            "telnet" => build_telnet_protocol(host, port.unwrap_or(23)),
            "rdp" => {
                let domain = string(connection, "domain");
                build_rdp_protocol(
                    host,
                    port.unwrap_or(3389),
                    user,
                    (!domain.is_empty()).then(|| domain.to_owned()),
                    None,
                )
            }
            "vnc" => build_vnc_protocol(host, port.unwrap_or(5900), None),
            "serial" => {
                let baud = json_lenient_u32(connection.get("baud_rate")).unwrap_or(115_200);
                let bits = json_lenient_u16(connection.get("data_bits"))
                    .and_then(|value| u8::try_from(value).ok())
                    .unwrap_or(8);
                let stop = json_lenient_u16(connection.get("stop_bits"))
                    .and_then(|value| u8::try_from(value).ok())
                    .unwrap_or(1);
                let parity = match string(connection, "parity") {
                    "odd" => SerialParity::Odd,
                    "even" => SerialParity::Even,
                    _ => SerialParity::None,
                };
                let flow = match string(connection, "flow_control") {
                    "hardware" => SerialFlowControl::Hardware,
                    "software" => SerialFlowControl::Software,
                    _ => SerialFlowControl::None,
                };
                build_serial_protocol(
                    string(connection, "port_name"),
                    baud,
                    bits,
                    parity,
                    stop,
                    flow,
                )
            }
            other => {
                report.skipped_count += 1;
                report.push_warning(name, format!("Unsupported NyaTerm protocol: {other}"));
                continue;
            }
        };
        if let Some(config) = config {
            let path = group_path(&groups, string(connection, "group_id"));
            let mut tags: Vec<String> = connection["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            tags.push("nyaterm".to_owned());
            report.push_host(
                name,
                Some(&path),
                config,
                tags,
                Some(string(connection, "description").to_owned()),
            );
        } else {
            report.skipped_count += 1;
            report.push_warning(name, "Invalid NyaTerm connection endpoint.");
        }
    }
    if connections.len() > MAX_IMPORT_HOSTS {
        report.push_warning(
            "NyaTerm",
            "Host limit reached; remaining connections were skipped.",
        );
    }
    report.push_note("NyaTerm vault passwords and private keys are not migrated; configure credentials after import. Proxy routes and login commands are not imported.");
}

fn group_path(groups: &HashMap<&str, &Value>, group_id: &str) -> Vec<String> {
    let mut current = group_id;
    let mut visited = HashSet::new();
    let mut path = Vec::new();
    while path.len() < MAX_GROUP_DEPTH && visited.insert(current) {
        let Some(group) = groups.get(current) else {
            break;
        };
        path.push(clean_import_label(string(group, "name")));
        current = string(group, "parent_id");
    }
    path.reverse();
    path
}

struct SnapshotBackend(Zeroizing<Vec<u8>>);

impl std::fmt::Debug for SnapshotBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NyaTermSnapshot")
            .finish_non_exhaustive()
    }
}

impl StorageBackend for SnapshotBackend {
    fn len(&self) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }

    fn read(&self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        let offset = usize::try_from(offset).map_err(|_| io::ErrorKind::InvalidInput)?;
        let end = offset
            .checked_add(output.len())
            .ok_or(io::ErrorKind::InvalidInput)?;
        output.copy_from_slice(
            self.0
                .get(offset..end)
                .ok_or(io::ErrorKind::UnexpectedEof)?,
        );
        Ok(())
    }

    fn set_len(&self, _len: u64) -> io::Result<()> {
        Err(io::ErrorKind::PermissionDenied.into())
    }

    fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }

    fn write(&self, _offset: u64, _data: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}
