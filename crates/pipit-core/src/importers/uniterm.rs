//! UniTerm `.utm` JSON export importer with PBKDF2-HMAC-SHA256 + AES-256-GCM export-password decryption.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;

use crate::{SecretText, SerialFlowControl, SerialParity};

use super::common::{
    ImportOptions, ImportReport, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS,
    build_rdp_protocol, build_serial_protocol, build_ssh_protocol, build_telnet_protocol,
    build_vnc_protocol, check_import_size, clean_import_label, decode_text_with_bom,
    json_lenient_u16, json_lenient_u32, read_file_bounded,
};
use super::crypto::{UNITERM_SECRET_PREFIX, decrypt_uniterm_field, derive_uniterm_key};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnitermFile {
    #[serde(default)]
    format: String,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    kdf: Option<UnitermKdf>,
    #[serde(default)]
    groups: Vec<UnitermGroup>,
    #[serde(default)]
    connections: Vec<UnitermConnection>,
}

#[derive(Deserialize)]
struct UnitermKdf {
    #[serde(default)]
    algo: String,
    #[serde(default)]
    iterations: u32,
    #[serde(default)]
    salt: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnitermGroup {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    parent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnitermConnection {
    #[serde(default)]
    name: String,
    #[serde(default)]
    remark: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: Option<Value>,
    #[serde(default)]
    user: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    key_path: String,
    #[serde(default)]
    key_content: String,
    #[serde(default)]
    totp_secret: String,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    rdp_domain: String,
    #[serde(default)]
    serial_port: String,
    #[serde(default)]
    serial_baud_rate: Option<Value>,
    #[serde(default)]
    serial_data_bits: Option<Value>,
    #[serde(default)]
    serial_stop_bits: Option<Value>,
    #[serde(default)]
    serial_parity: String,
}

pub fn parse_uniterm_path(path: &Path, options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("UniTerm (.utm)");
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_uniterm_into(&bytes, options, &mut report),
        Err(err) => report.push_warning(path.display().to_string(), err),
    }
    report
}

pub fn parse_uniterm_bytes(raw_bytes: &[u8], options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("UniTerm (.utm)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_uniterm_into(raw_bytes, options, &mut report);
    report
}

fn parse_uniterm_into(raw_bytes: &[u8], options: &ImportOptions<'_>, report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    let file: UnitermFile = match serde_json::from_str(&text) {
        Ok(f) => f,
        Err(e) => {
            report.push_warning("UniTerm", format!("Invalid UniTerm .utm JSON: {e}"));
            return;
        }
    };
    if !file.format.is_empty() && !file.format.to_ascii_lowercase().contains("uniterm") {
        report.push_warning(
            "UniTerm",
            "File does not identify as a UniTerm .utm export.",
        );
        return;
    }

    let mut decrypted_passwords: Vec<Option<SecretText>> = vec![None; file.connections.len()];
    if file.encrypted {
        let supplied = options
            .master_password
            .map(|p| p.expose().as_bytes())
            .filter(|b| !b.is_empty());
        if let Some(export_pwd) = supplied {
            let kdf_ok = file.kdf.as_ref().and_then(|kdf| {
                let algo = kdf.algo.to_ascii_lowercase();
                if !algo.contains("pbkdf2") || !algo.contains("sha256") {
                    return None;
                }
                let salt = STANDARD.decode(kdf.salt.trim()).ok()?;
                derive_uniterm_key(export_pwd, &salt, kdf.iterations)
            });
            if let Some(key) = kdf_ok {
                let mut verified = true;
                for (idx, conn) in file.connections.iter().enumerate() {
                    match decrypt_uniterm_field(&conn.password, &key) {
                        Ok(pwd) => {
                            if !pwd.is_empty() {
                                decrypted_passwords[idx] = Some(pwd);
                            }
                        }
                        Err(()) => {
                            verified = false;
                            break;
                        }
                    }
                    // Verify password against keyContent / totpSecret too (not stored).
                    for extra in [&conn.key_content, &conn.totp_secret] {
                        if extra.starts_with(UNITERM_SECRET_PREFIX)
                            && decrypt_uniterm_field(extra, &key).is_err()
                        {
                            verified = false;
                            break;
                        }
                    }
                    if !verified {
                        break;
                    }
                }
                if !verified {
                    decrypted_passwords.fill(None);
                    report.requires_master_password = true;
                    report.master_password_error =
                        Some("Incorrect UniTerm export password.".to_string());
                }
            } else {
                report.requires_master_password = true;
                report.master_password_error =
                    Some("Unsupported or invalid UniTerm KDF parameters.".to_string());
            }
        } else {
            report.requires_master_password = true;
            report.push_note("Enter UniTerm export password to decrypt saved login passwords.");
        }
    } else {
        for (idx, conn) in file.connections.iter().enumerate() {
            if !conn.password.is_empty() && !conn.password.starts_with(UNITERM_SECRET_PREFIX) {
                decrypted_passwords[idx] = Some(SecretText::new(&conn.password));
            }
        }
    }

    let groups_by_id: HashMap<&str, &UnitermGroup> = file
        .groups
        .iter()
        .filter(|g| !g.id.is_empty())
        .map(|g| (g.id.as_str(), g))
        .collect();

    for (idx, conn) in file.connections.iter().take(MAX_IMPORT_HOSTS).enumerate() {
        let group_segments = conn
            .group_id
            .as_deref()
            .map(|gid| resolve_uniterm_group(&groups_by_id, gid))
            .unwrap_or_default();
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        let password = decrypted_passwords.get_mut(idx).and_then(Option::take);
        let kind = conn.kind.trim().to_ascii_lowercase();
        let port = json_lenient_u16(conn.port.as_ref());
        let name = if conn.name.trim().is_empty() {
            conn.host.as_str()
        } else {
            conn.name.as_str()
        };
        let notes = if conn.remark.trim().is_empty() {
            Some("Imported from UniTerm".to_string())
        } else {
            Some(conn.remark.clone())
        };

        let proto = match kind.as_str() {
            "" | "ssh" | "sftp" => {
                let key_path =
                    (!conn.key_path.trim().is_empty()).then(|| conn.key_path.trim().to_owned());
                if key_path.is_some() || !conn.key_content.trim().is_empty() {
                    report.key_reference_count += 1;
                }
                build_ssh_protocol(
                    &conn.host,
                    port.unwrap_or(22),
                    &conn.user,
                    password,
                    key_path,
                )
            }
            "telnet" => build_telnet_protocol(&conn.host, port.unwrap_or(23)),
            "rdp" => {
                let domain =
                    (!conn.rdp_domain.trim().is_empty()).then(|| conn.rdp_domain.trim().to_owned());
                build_rdp_protocol(
                    &conn.host,
                    port.unwrap_or(3389),
                    &conn.user,
                    domain,
                    password,
                )
            }
            "vnc" => build_vnc_protocol(&conn.host, port.unwrap_or(5900), password),
            "serial" => {
                let device = if !conn.serial_port.trim().is_empty() {
                    conn.serial_port.as_str()
                } else {
                    conn.host.as_str()
                };
                let baud = json_lenient_u32(conn.serial_baud_rate.as_ref()).unwrap_or(115_200);
                let bits = json_lenient_u16(conn.serial_data_bits.as_ref()).unwrap_or(8) as u8;
                let stop = conn
                    .serial_stop_bits
                    .as_ref()
                    .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
                    .map(|f| if f >= 2.0 { 2 } else { 1 })
                    .unwrap_or(1);
                let parity = match conn.serial_parity.trim().to_ascii_lowercase().as_str() {
                    "odd" | "o" => SerialParity::Odd,
                    "even" | "e" => SerialParity::Even,
                    _ => SerialParity::None,
                };
                build_serial_protocol(device, baud, bits, parity, stop, SerialFlowControl::None)
            }
            other => {
                report.skipped_count += 1;
                report.push_warning(name, format!("Unsupported UniTerm protocol: {other}"));
                continue;
            }
        };

        if let Some(proto_cfg) = proto {
            report.push_host(
                name,
                group_opt,
                proto_cfg,
                vec!["uniterm".to_string()],
                notes,
            );
        } else {
            report.skipped_count += 1;
        }
    }
}

fn resolve_uniterm_group(groups: &HashMap<&str, &UnitermGroup>, group_id: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = group_id;
    while !cur.is_empty() && chain.len() < MAX_GROUP_DEPTH && visited.insert(cur) {
        let Some(group) = groups.get(cur) else {
            break;
        };
        let name = clean_import_label(&group.name);
        if !name.is_empty() {
            chain.push(name);
        }
        match group.parent_id.as_deref() {
            Some(parent) if !parent.is_empty() => cur = parent,
            _ => break,
        }
    }
    chain.reverse();
    chain
}
