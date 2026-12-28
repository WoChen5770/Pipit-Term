use std::collections::HashMap;
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{AuthMethod, ProtocolConfig, SecretText, SerialFlowControl, SerialParity};

use super::common::{
    ImportOptions, ImportReport, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_rdp_protocol,
    build_serial_protocol, build_ssh_protocol, build_telnet_protocol, build_vnc_protocol,
    check_import_size, decode_text_with_bom, json_lenient_u16, read_file_bounded,
};
use super::export_crypto::{decrypt_export, derive_export_key};

pub fn parse_motty_path(path: &Path, options: &ImportOptions<'_>) -> ImportReport {
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_motty_bytes(&bytes, options),
        Err(error) => {
            let mut report = ImportReport::new("MoTTY (host catalog JSON)");
            report.push_warning(path.display().to_string(), error);
            report
        }
    }
}

pub fn parse_motty_bytes(bytes: &[u8], options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("MoTTY (host catalog JSON)");
    if !check_import_size(bytes, &mut report) {
        return report;
    }
    let text = decode_text_with_bom(bytes);
    let Ok(mut document) = serde_json::from_str::<Value>(&text) else {
        report.push_warning("MoTTY", "Invalid MoTTY host catalog JSON.");
        return report;
    };
    let encrypted = document["format"] == "motty-host-catalog-encrypted";
    if encrypted {
        if document["version"].as_u64() != Some(1) {
            report.push_warning("MoTTY", "Unsupported encrypted MoTTY catalog version.");
            return report;
        }
        let Some(password) = options.master_password.filter(|value| !value.is_empty()) else {
            report.requires_master_password = true;
            report.push_note("Enter the MoTTY export password to unlock this host catalog.");
            return report;
        };
        match open_catalog(&document, password.expose()) {
            Ok(plain) => match serde_json::from_slice(&plain) {
                Ok(value) => document = value,
                Err(_) => {
                    report.push_warning("MoTTY", "Invalid decrypted MoTTY host catalog.");
                    return report;
                }
            },
            Err(error) => {
                report.requires_master_password = true;
                report.master_password_error = Some(error.to_string());
                return report;
            }
        }
    }
    if document["format"] != "motty-host-catalog"
        || !document["version"]
            .as_u64()
            .is_some_and(|version| (1..=5).contains(&version))
    {
        report.push_warning("MoTTY", "Unsupported MoTTY host catalog format or version.");
        return report;
    }
    let Some(hosts) = document["hosts"].as_array() else {
        report.push_warning("MoTTY", "MoTTY host catalog is missing its hosts array.");
        return report;
    };
    if let Some(groups) = document["groups"].as_array() {
        for group in groups.iter().take(MAX_IMPORT_HOSTS) {
            report.intern_group_str(string(group, "name"));
        }
    }
    let secrets: HashMap<&str, &str> = document["secrets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|_| encrypted)
        .filter_map(|secret| {
            Some((
                secret.get("name")?.as_str()?,
                secret.get("value")?.as_str()?,
            ))
        })
        .collect();
    let credentials: HashMap<&str, &Value> = document["credentials"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|_| encrypted)
        .filter(|credential| !string(credential, "id").is_empty())
        .map(|credential| (string(credential, "id"), credential))
        .collect();
    for host in hosts.iter().take(MAX_IMPORT_HOSTS) {
        let name = string(host, "label");
        let address = string(host, "address");
        let credential = credentials.get(string(host, "credential")).copied();
        let user = match string(host, "user") {
            "" => credential.map(|value| string(value, "user")).unwrap_or(""),
            user => user,
        };
        let password = catalog_password(host, user, credential, &secrets);
        let port = json_lenient_u16(host.get("port")).filter(|value| *value != 0);
        let protocol = string(host, "protocol").to_ascii_lowercase();
        let config = match protocol.as_str() {
            "" | "ssh" | "sftp" => {
                if !string(host, "identity").is_empty() || string(host, "authentication") == "key" {
                    report.key_reference_count += 1;
                }
                let has_password = password.is_some();
                let mut config =
                    build_ssh_protocol(address, port.unwrap_or(22), user, password, None);
                if string(host, "authentication") == "agent" && !has_password {
                    if let Some(ProtocolConfig::Ssh(ssh)) = config.as_mut() {
                        ssh.auth = AuthMethod::Agent;
                    }
                }
                if !string(host, "terminal").is_empty() {
                    report.push_warning(name, "MoTTY terminal transport imported as SSH.");
                }
                config
            }
            "telnet" => {
                if password.is_some() {
                    report.push_warning(name, "Saved Telnet passwords are not supported; enter the password when connecting.");
                }
                build_telnet_protocol(address, port.unwrap_or(23))
            }
            "rdp" => build_rdp_protocol(address, port.unwrap_or(3389), user, None, password),
            "vnc" => build_vnc_protocol(address, port.unwrap_or(5900), password),
            "serial" => {
                let mut parts = string(host, "line").split_whitespace();
                let baud = parts
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(115_200);
                let framing = parts.next().unwrap_or("8N1").as_bytes();
                let bits = framing
                    .first()
                    .filter(|value| value.is_ascii_digit())
                    .map(|value| value - b'0')
                    .unwrap_or(8);
                let parity = match framing.get(1).map(u8::to_ascii_uppercase) {
                    Some(b'O') => SerialParity::Odd,
                    Some(b'E') => SerialParity::Even,
                    _ => SerialParity::None,
                };
                let stop = if framing.get(2) == Some(&b'2') { 2 } else { 1 };
                let flow = match string(host, "flow") {
                    "rtscts" => SerialFlowControl::Hardware,
                    "xonxoff" => SerialFlowControl::Software,
                    _ => SerialFlowControl::None,
                };
                build_serial_protocol(address, baud, bits, parity, stop, flow)
            }
            other => {
                report.skipped_count += 1;
                report.push_warning(name, format!("Unsupported MoTTY protocol: {other}"));
                continue;
            }
        };
        if let Some(config) = config {
            let group = report.intern_group_str(string(host, "group"));
            let segments = group.and_then(|id| report.group_paths.get(&id).cloned());
            let mut tags: Vec<String> = host["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            tags.push("motty".to_string());
            report.push_host(
                name,
                segments.as_deref(),
                config,
                tags,
                Some(string(host, "notes").to_owned()),
            );
        } else {
            report.skipped_count += 1;
            report.push_warning(name, "Invalid MoTTY host endpoint.");
        }
    }
    if hosts.len() > MAX_IMPORT_HOSTS {
        report.push_warning("MoTTY", "Host limit reached; remaining hosts were skipped.");
    }
    if report.password_candidates > 0 {
        report.push_note("Saved login passwords were recovered from the encrypted MoTTY catalog. Use the password-saving switch to choose whether to save them in the Vault.");
    }
    report.push_note("Private keys, proxy routes, login-command passwords and VNC system-account credentials are not migrated; configure them after import.");
    report
}

fn catalog_password(
    host: &Value,
    user: &str,
    credential: Option<&Value>,
    secrets: &HashMap<&str, &str>,
) -> Option<SecretText> {
    let shared = credential
        .filter(|value| string(value, "auth") != "key" || string(value, "key").is_empty());
    let value = if let Some(credential) = shared {
        secrets.get(format!("credential:{}", string(credential, "id")).as_str())
    } else {
        let host_id = string(host, "id");
        if host_id.is_empty() {
            return None;
        }
        let name = format!("host:{host_id}:password");
        let scoped = (!user.is_empty())
            .then(|| secrets.get(format!("{name}:{user}").as_str()))
            .flatten();
        scoped.or_else(|| secrets.get(name.as_str()))
    };
    value
        .filter(|value| !value.is_empty())
        .map(|value| SecretText::new(*value))
}

fn open_catalog(
    document: &Value,
    password: &str,
) -> Result<zeroize::Zeroizing<Vec<u8>>, &'static str> {
    let kdf = &document["kdf"];
    if kdf["name"] != "argon2id" {
        return Err("Unsupported MoTTY export key derivation.");
    }
    let parameter = |name| {
        kdf[name]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or("Invalid MoTTY KDF parameters.")
    };
    let memory = parameter("memory_kib")?;
    let iterations = parameter("time")?;
    let lanes = parameter("threads")?;
    let decode = |value: &Value| {
        STANDARD
            .decode(value.as_str().unwrap_or(""))
            .map_err(|_| "Invalid MoTTY encrypted data.")
    };
    let salt = decode(&kdf["salt"])?;
    let nonce = decode(&document["nonce"])?;
    let data = decode(&document["data"])?;
    if nonce.len() != 12 || data.len() < 16 {
        return Err("Invalid MoTTY encrypted envelope.");
    }
    let key = derive_export_key(password, &salt, memory, iterations, lanes)?;
    let mut aad = format!("motty-host-catalog-encrypted/1/argon2id/{iterations}/{memory}/{lanes}/")
        .into_bytes();
    aad.extend_from_slice(&salt);
    decrypt_export(key.as_ref(), &nonce, &data, &aad)
}

pub(super) fn string<'a>(value: &'a Value, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
}
