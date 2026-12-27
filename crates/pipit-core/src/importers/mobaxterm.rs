//! MobaXterm `.mxtsessions` / `MobaXterm.ini` importer with `SubRep` multi-level groups,
//! UTF-8 / GB18030 encoding handling, multi-protocol support (SSH/Telnet/RDP/VNC/Serial),
//! and master-password decryption of `[Passwords]`, `[Credentials]`, and optional
//! `MobaXterm Stored Passwords.txt`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{SecretText, SerialFlowControl, SerialParity};

use super::common::{
    ImportOptions, ImportReport, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_rdp_protocol,
    build_serial_protocol, build_ssh_protocol, build_telnet_protocol, build_vnc_protocol,
    check_import_size, clean_import_label, decode_text_with_encoding, parse_import_port_str,
    read_file_bounded,
};
use super::crypto::{MobaSecretContext, decrypt_mobaxterm_secret};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MobaProtocol {
    Ssh,
    Telnet,
    Rdp,
    Vnc,
    Serial,
}

#[derive(Default)]
struct MobaSection {
    name: String,
    entries: Vec<(String, String)>,
}

struct MobaStoredCredential {
    protocol: Option<MobaProtocol>,
    port: Option<u16>,
    username: String,
    host: Option<String>,
    named_key: Option<String>,
    password: SecretText,
}

pub fn parse_mobaxterm_path(path: &Path, options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("MobaXterm (.mxtsessions / .ini)");
    let raw = match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(b) => b,
        Err(err) => {
            report.push_warning(path.display().to_string(), err);
            return report;
        }
    };

    let secondary_bytes = options
        .secondary_path
        .map(PathBuf::from)
        .or_else(|| find_sibling_stored_passwords(path))
        .and_then(|p| read_file_bounded(&p, MAX_IMPORT_BYTES).ok());

    parse_mobaxterm_inner(&raw, secondary_bytes.as_deref(), options, &mut report);
    report
}

pub fn parse_mobaxterm_bytes(raw: &[u8], options: &ImportOptions<'_>) -> ImportReport {
    let mut report = ImportReport::new("MobaXterm (.mxtsessions)");
    if !check_import_size(raw, &mut report) {
        return report;
    }
    let secondary_bytes = options
        .secondary_path
        .and_then(|p| read_file_bounded(p, MAX_IMPORT_BYTES).ok());
    parse_mobaxterm_inner(raw, secondary_bytes.as_deref(), options, &mut report);
    report
}

fn find_sibling_stored_passwords(session_path: &Path) -> Option<PathBuf> {
    let dir = session_path.parent()?;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("mobaxterm stored passwords") && entry.path().is_file() {
            return Some(entry.path());
        }
    }
    None
}

fn parse_mobaxterm_inner(
    raw: &[u8],
    secondary_passwords_raw: Option<&[u8]>,
    options: &ImportOptions<'_>,
    report: &mut ImportReport,
) {
    let (text, ambiguous) = decode_text_with_encoding(raw, options.encoding);
    report.ambiguous_encoding = ambiguous;
    if ambiguous {
        report.push_note(
            "MobaXterm file has non-ASCII text valid in both UTF-8 and GB18030; switch encoding if folder names look garbled.",
        );
    }

    let mut sections = parse_ini_sections(&text);
    if let Some(pwd_bytes) = secondary_passwords_raw {
        let (pwd_text, _) = decode_text_with_encoding(pwd_bytes, options.encoding);
        sections.extend(parse_ini_sections(&pwd_text));
    }

    let stored_creds = extract_mobaxterm_credentials(&sections, options, report);

    for section in &sections {
        let sec_lower = section.name.to_ascii_lowercase();
        if !sec_lower.starts_with("bookmarks") {
            continue;
        }
        let sub_rep = section
            .entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("SubRep"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let group_segments: Vec<String> = sub_rep
            .split(['\\', '/'])
            .map(clean_import_label)
            .filter(|s| !s.is_empty())
            .collect();
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        for (name, rhs) in &section.entries {
            if report.hosts.len() >= MAX_IMPORT_HOSTS {
                break;
            }
            if name.eq_ignore_ascii_case("SubRep") || name.eq_ignore_ascii_case("ImgNum") {
                continue;
            }
            // MobaXterm line format: `#<icon>#<type>%<field1>%<field2>...#<extra>`
            let Some(after_hash) = rhs.split('#').nth(2) else {
                continue;
            };
            let fields: Vec<&str> = after_hash.split('%').collect();
            let session_type = fields.first().copied().unwrap_or("");
            match session_type {
                "0" => {
                    // SSH: 0%host%port%user%...
                    let host = fields.get(1).copied().unwrap_or("").trim();
                    let port = fields
                        .get(2)
                        .map(|p| parse_import_port_str(p, 22))
                        .unwrap_or(22);
                    let raw_user = fields.get(3).copied().unwrap_or("").trim();
                    let (user, cred_name) = parse_moba_user_ref(raw_user);
                    let key_path = fields
                        .get(14)
                        .copied()
                        .map(str::trim)
                        .filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case("0"));
                    let password = match_mobaxterm_password(
                        &stored_creds,
                        MobaProtocol::Ssh,
                        host,
                        port,
                        &user,
                        cred_name.as_deref(),
                    );
                    if let Some(proto) = build_ssh_protocol(
                        host,
                        port,
                        &user,
                        password,
                        key_path.map(str::to_owned),
                    ) {
                        if key_path.is_some() {
                            report.key_reference_count += 1;
                        }
                        report.push_host(
                            name,
                            group_opt,
                            proto,
                            vec!["mobaxterm".to_string()],
                            Some("Imported from MobaXterm".to_string()),
                        );
                    } else {
                        report.skipped_count += 1;
                    }
                }
                "1" => {
                    // Telnet: 1%host%port%...
                    let host = fields.get(1).copied().unwrap_or("").trim();
                    let port = fields
                        .get(2)
                        .map(|p| parse_import_port_str(p, 23))
                        .unwrap_or(23);
                    if let Some(proto) = build_telnet_protocol(host, port) {
                        report.push_host(
                            name,
                            group_opt,
                            proto,
                            vec!["mobaxterm".to_string()],
                            Some("Imported from MobaXterm".to_string()),
                        );
                    } else {
                        report.skipped_count += 1;
                    }
                }
                "4" => {
                    // RDP: 4%host%port%user%...
                    let host = fields.get(1).copied().unwrap_or("").trim();
                    let port = fields
                        .get(2)
                        .map(|p| parse_import_port_str(p, 3389))
                        .unwrap_or(3389);
                    let raw_user = fields.get(3).copied().unwrap_or("").trim();
                    let (user, cred_name) = parse_moba_user_ref(raw_user);
                    let password = match_mobaxterm_password(
                        &stored_creds,
                        MobaProtocol::Rdp,
                        host,
                        port,
                        &user,
                        cred_name.as_deref(),
                    );
                    if let Some(proto) = build_rdp_protocol(host, port, &user, None, password) {
                        report.push_host(
                            name,
                            group_opt,
                            proto,
                            vec!["mobaxterm".to_string()],
                            Some("Imported from MobaXterm".to_string()),
                        );
                    } else {
                        report.skipped_count += 1;
                    }
                }
                "5" => {
                    // VNC: 5%host%port%...
                    let host = fields.get(1).copied().unwrap_or("").trim();
                    let port = fields
                        .get(2)
                        .map(|p| parse_import_port_str(p, 5900))
                        .unwrap_or(5900);
                    let password = match_mobaxterm_password(
                        &stored_creds,
                        MobaProtocol::Vnc,
                        host,
                        port,
                        "",
                        None,
                    );
                    if let Some(proto) = build_vnc_protocol(host, port, password) {
                        report.push_host(
                            name,
                            group_opt,
                            proto,
                            vec!["mobaxterm".to_string()],
                            Some("Imported from MobaXterm".to_string()),
                        );
                    } else {
                        report.skipped_count += 1;
                    }
                }
                "8" => {
                    // Serial: 8%COM1%115200%...
                    let device = fields.get(1).copied().unwrap_or("").trim();
                    let baud = fields
                        .get(2)
                        .and_then(|v| v.trim().parse::<u32>().ok())
                        .unwrap_or(115_200);
                    if let Some(proto) = build_serial_protocol(
                        device,
                        baud,
                        8,
                        SerialParity::None,
                        1,
                        SerialFlowControl::None,
                    ) {
                        report.push_host(
                            name,
                            group_opt,
                            proto,
                            vec!["mobaxterm".to_string()],
                            Some("Imported from MobaXterm".to_string()),
                        );
                    } else {
                        report.skipped_count += 1;
                    }
                }
                _ => {
                    report.skipped_count += 1;
                    report.push_warning(name, "Non-supported MobaXterm session skipped");
                }
            }
        }
    }
}

fn parse_ini_sections(text: &str) -> Vec<MobaSection> {
    let mut sections: Vec<MobaSection> = Vec::new();
    let mut current = MobaSection::default();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if !current.name.is_empty() || !current.entries.is_empty() {
                sections.push(std::mem::take(&mut current));
            }
            current.name = name.trim().to_owned();
        } else if let Some((k, v)) = trimmed.split_once('=') {
            current
                .entries
                .push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    if !current.name.is_empty() || !current.entries.is_empty() {
        sections.push(current);
    }
    sections
}

fn parse_moba_user_ref(raw: &str) -> (String, Option<String>) {
    // MobaXterm named credential references look like `[MyCred]` or `user [MyCred]`.
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return (String::new(), Some(inner.trim().to_owned()));
    }
    if let Some((prefix, rest)) = raw.split_once('[')
        && let Some(cred) = rest.strip_suffix(']')
    {
        return (prefix.trim().to_owned(), Some(cred.trim().to_owned()));
    }
    (raw.to_owned(), None)
}

fn extract_mobaxterm_credentials(
    sections: &[MobaSection],
    options: &ImportOptions<'_>,
    report: &mut ImportReport,
) -> Vec<MobaStoredCredential> {
    let mut misc: HashMap<String, String> = HashMap::new();
    let mut has_master_section = false;
    let mut raw_passwords: Vec<(String, String)> = Vec::new();
    let mut raw_credentials: Vec<(String, String)> = Vec::new();

    for sec in sections {
        let lower = sec.name.to_ascii_lowercase();
        if lower == "misc" {
            for (k, v) in &sec.entries {
                misc.insert(k.to_ascii_lowercase(), v.clone());
            }
        } else if lower == "sesspass" {
            has_master_section = true;
        } else if lower == "passwords" {
            raw_passwords.extend(sec.entries.iter().cloned());
        } else if lower == "credentials" {
            raw_credentials.extend(sec.entries.iter().cloned());
        }
    }

    let has_any_cipher = raw_passwords.iter().any(|(_, v)| !v.is_empty())
        || raw_credentials.iter().any(|(_, v)| !v.is_empty());

    if !has_any_cipher {
        if misc.get("passwordsinregistry").map(String::as_str) == Some("1") {
            report.push_note(
                "MobaXterm passwords are stored in the Windows Registry; export MobaXterm Stored Passwords.txt to import them.",
            );
        }
        return Vec::new();
    }

    let master = options
        .master_password
        .map(SecretText::expose)
        .filter(|s| !s.is_empty());
    let session_p = misc.get("sessionp").map(String::as_str);

    if has_master_section && master.is_none() {
        report.requires_master_password = true;
        report.push_note("Enter MobaXterm master password to decrypt stored credentials.");
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut failed = 0usize;

    for (key, ciphertext) in &raw_passwords {
        if ciphertext.is_empty() {
            continue;
        }
        let Some((protocol, port, username, host)) = parse_password_endpoint_key(key) else {
            continue;
        };
        let ctx = MobaSecretContext {
            master_password: master,
            session_p,
            username: Some(&username),
            hostname: Some(&host),
            ..Default::default()
        };
        if let Some(password) = decrypt_mobaxterm_secret(ciphertext, &ctx) {
            out.push(MobaStoredCredential {
                protocol: Some(protocol),
                port,
                username,
                host: Some(host),
                named_key: None,
                password,
            });
        } else {
            failed += 1;
        }
    }

    for (cred_name, value) in &raw_credentials {
        let Some((username, ciphertext)) = value.split_once(':') else {
            continue;
        };
        if ciphertext.is_empty() {
            continue;
        }
        let ctx = MobaSecretContext {
            master_password: master,
            session_p,
            username: Some(username),
            ..Default::default()
        };
        if let Some(password) = decrypt_mobaxterm_secret(ciphertext, &ctx) {
            out.push(MobaStoredCredential {
                protocol: None,
                port: None,
                username: username.trim().to_owned(),
                host: None,
                named_key: Some(cred_name.clone()),
                password,
            });
        } else {
            failed += 1;
        }
    }

    if failed > 0 && out.is_empty() {
        report.requires_master_password = true;
        if master.is_some() {
            report.master_password_error =
                Some("MobaXterm master password could not decrypt stored credentials.".to_string());
        } else {
            report.push_note(
                "MobaXterm stored credentials require a master password to decrypt.",
            );
        }
    } else if failed > 0 {
        report.push_warning(
            "MobaXterm Credentials",
            format!("{failed} encrypted credential(s) could not be decrypted."),
        );
    }

    out
}

fn parse_password_endpoint_key(key: &str) -> Option<(MobaProtocol, Option<u16>, String, String)> {
    let (identity, host) = key.rsplit_once('@')?;
    if host.is_empty() || identity.is_empty() {
        return None;
    }
    let (protocol, port, username) = if let Some((prefix, user)) = identity.split_once(':') {
        let digit = prefix
            .find(|ch: char| ch.is_ascii_digit())
            .unwrap_or(prefix.len());
        let proto = match prefix[..digit].to_ascii_lowercase().as_str() {
            "ssh" => MobaProtocol::Ssh,
            "telnet" => MobaProtocol::Telnet,
            "rdp" => MobaProtocol::Rdp,
            "vnc" => MobaProtocol::Vnc,
            "serial" => MobaProtocol::Serial,
            _ => return None,
        };
        let port = if digit == prefix.len() {
            None
        } else {
            prefix[digit..].parse::<u16>().ok().filter(|&p| p != 0)
        };
        (proto, port, user.to_owned())
    } else {
        (MobaProtocol::Ssh, None, identity.to_owned())
    };
    Some((protocol, port, username, host.to_owned()))
}

fn match_mobaxterm_password(
    creds: &[MobaStoredCredential],
    protocol: MobaProtocol,
    host: &str,
    port: u16,
    user: &str,
    cred_name: Option<&str>,
) -> Option<SecretText> {
    if let Some(name) = cred_name {
        if let Some(found) = creds
            .iter()
            .find(|c| c.named_key.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        {
            return Some(found.password.clone());
        }
    }
    let norm_host = host.trim().trim_matches(['[', ']']);
    creds
        .iter()
        .find(|c| {
            c.protocol == Some(protocol)
                && c.host
                    .as_deref()
                    .map(|h| h.trim().trim_matches(['[', ']']))
                    .is_some_and(|h| h.eq_ignore_ascii_case(norm_host))
                && (user.is_empty() || c.username == user)
                && c.port.is_none_or(|p| p == port)
        })
        .map(|c| c.password.clone())
}
