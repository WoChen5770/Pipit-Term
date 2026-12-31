//! SecureCRT importer supporting both XML exports (`.xml`) and `Config/Sessions` `.ini`
//! directory trees (with sibling `Config/Credentials/<title>.ini` username lookup).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{SerialFlowControl, SerialParity};

use super::common::{
    ImportReport, MAX_ARCHIVE_BYTES, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS,
    build_serial_protocol, build_ssh_protocol, build_telnet_protocol, check_import_size,
    clean_import_label, decode_text_with_bom, parse_import_port_str, read_file_bounded,
};

pub fn parse_securecrt_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("SecureCRT (.xml / Sessions)");
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            report.push_warning(
                path.display().to_string(),
                format!("Cannot access path: {e}"),
            );
            return report;
        }
    };
    if meta.is_dir() {
        let creds = load_sibling_credentials(path);
        let mut total_bytes = 0usize;
        walk_securecrt_dir(path, &[], 0, &creds, &mut total_bytes, &mut report);
    } else {
        match read_file_bounded(path, MAX_IMPORT_BYTES) {
            Ok(bytes) => {
                let text = decode_text_with_bom(&bytes);
                if text.trim_start().starts_with('<') {
                    parse_securecrt_xml_str(&text, &mut report);
                } else {
                    let creds = path
                        .parent()
                        .map(load_sibling_credentials)
                        .unwrap_or_default();
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("SecureCRT Session");
                    parse_securecrt_ini_str(&text, name, None, &creds, &mut report);
                }
            }
            Err(err) => report.push_warning(path.display().to_string(), err),
        }
    }
    if !report.hosts.is_empty() {
        report.push_note(
            "SecureCRT encrypted passwords are not imported; configure credentials on connect.",
        );
    }
    report
}

pub fn parse_securecrt_bytes(file_name: &str, raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("SecureCRT (.xml / .ini)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    let text = decode_text_with_bom(raw_bytes);
    if text.trim_start().starts_with('<') {
        parse_securecrt_xml_str(&text, &mut report);
    } else {
        let name = Path::new(file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("SecureCRT Session");
        parse_securecrt_ini_str(&text, name, None, &HashMap::new(), &mut report);
    }
    if !report.hosts.is_empty() {
        report.push_note(
            "SecureCRT encrypted passwords are not imported; configure credentials on connect.",
        );
    }
    report
}

fn parse_securecrt_xml_str(text: &str, report: &mut ImportReport) {
    let options = roxmltree::ParsingOptions {
        nodes_limit: 250_000,
        ..Default::default()
    };
    let doc = match roxmltree::Document::parse_with_options(text, options) {
        Ok(d) => d,
        Err(_) => {
            report.push_warning("SecureCRT XML", "Invalid or unsupported XML document.");
            return;
        }
    };
    let Some(sessions_node) = doc.descendants().find(|n| {
        n.has_tag_name("key")
            && n.attribute("name")
                .is_some_and(|a| a.eq_ignore_ascii_case("Sessions"))
    }) else {
        report.push_warning("SecureCRT XML", "No <key name=\"Sessions\"> section found.");
        return;
    };

    for child in sessions_node.children().filter(|n| n.has_tag_name("key")) {
        walk_xml_key(child, &[], 0, report);
    }
}

fn walk_xml_key(
    node: roxmltree::Node<'_, '_>,
    group_prefix: &[String],
    depth: usize,
    report: &mut ImportReport,
) {
    if depth > MAX_GROUP_DEPTH || report.hosts.len() >= MAX_IMPORT_HOSTS {
        return;
    }
    let key_name = clean_import_label(node.attribute("name").unwrap_or(""));
    if key_name.eq_ignore_ascii_case("Default") || key_name.eq_ignore_ascii_case("__FolderData__") {
        return;
    }

    let mut fields: HashMap<String, String> = HashMap::new();
    let mut subkeys = Vec::new();
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "key" => subkeys.push(child),
            "string" | "dword" => {
                if let Some(name) = child.attribute("name") {
                    let value = child.text().unwrap_or("").trim().to_owned();
                    let lower_name = name.to_ascii_lowercase();
                    if child.tag_name().name() == "dword" {
                        // SecureCRT XML stores dwords either in decimal or hex; preserve raw and parse cleanly.
                        fields.insert(lower_name, format!("dword:{value}"));
                    } else {
                        fields.insert(lower_name, value);
                    }
                }
            }
            _ => {}
        }
    }

    if fields.contains_key("protocol name") || fields.contains_key("hostname") {
        let group_opt = (!group_prefix.is_empty()).then_some(group_prefix);
        emit_securecrt_session(&key_name, group_opt, &fields, &HashMap::new(), report);
    }

    if !subkeys.is_empty() && !key_name.is_empty() {
        let mut next = group_prefix.to_vec();
        next.push(key_name);
        for sub in subkeys {
            walk_xml_key(sub, &next, depth + 1, report);
        }
    }
}

fn find_config_dir(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start);
    for _ in 0..8 {
        let dir = current?;
        if dir.join("Credentials").is_dir() {
            return Some(dir.to_path_buf());
        }
        if dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("Sessions"))
        {
            if let Some(parent) = dir.parent()
                && parent.join("Credentials").is_dir()
            {
                return Some(parent.to_path_buf());
            }
        }
        current = dir.parent();
    }
    None
}

fn load_sibling_credentials(start: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(config_dir) = find_config_dir(start) else {
        return map;
    };
    let cred_dir = config_dir.join("Credentials");
    let Ok(entries) = fs::read_dir(&cred_dir) else {
        return map;
    };
    for entry in entries.flatten().take(2_000) {
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ini"))
        {
            continue;
        }
        let Ok(bytes) = read_file_bounded(&path, 256 * 1024) else {
            continue;
        };
        let text = decode_text_with_bom(&bytes);
        let vals = parse_securecrt_ini_kv(&text);
        if let Some(user) = vals.get("username").filter(|u| !u.is_empty()) {
            let title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !title.is_empty() {
                map.insert(title, user.clone());
            }
        }
    }
    map
}

fn walk_securecrt_dir(
    dir: &Path,
    group_prefix: &[String],
    depth: usize,
    creds: &HashMap<String, String>,
    total_bytes: &mut usize,
    report: &mut ImportReport,
) {
    if depth > MAX_GROUP_DEPTH || report.hosts.len() >= MAX_IMPORT_HOSTS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries.flatten().collect();
    children.sort_by_key(|e| e.file_name());

    for entry in children {
        if report.hosts.len() >= MAX_IMPORT_HOSTS || *total_bytes >= MAX_ARCHIVE_BYTES {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if file_type.is_dir() {
            let clean = clean_import_label(&name);
            if clean.is_empty() || clean.starts_with('.') {
                continue;
            }
            let next_group = if depth == 0 && clean.eq_ignore_ascii_case("Sessions") {
                group_prefix.to_vec()
            } else {
                let mut g = group_prefix.to_vec();
                g.push(clean);
                g
            };
            walk_securecrt_dir(&path, &next_group, depth + 1, creds, total_bytes, report);
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ini"))
        {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem.eq_ignore_ascii_case("Default") || stem.eq_ignore_ascii_case("__FolderData__") {
                continue;
            }
            if let Ok(bytes) = read_file_bounded(&path, 512 * 1024) {
                *total_bytes = total_bytes.saturating_add(bytes.len());
                let text = decode_text_with_bom(&bytes);
                let group_opt = (!group_prefix.is_empty()).then_some(group_prefix);
                parse_securecrt_ini_str(&text, stem, group_opt, creds, report);
            }
        }
    }
}

fn parse_securecrt_ini_kv(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        // SecureCRT INI lines: `S:"Hostname"=10.0.0.1` or `D:"[SSH2] Port"=00000016`
        let Some((type_prefix, quoted_key)) = lhs.split_once(':') else {
            continue;
        };
        let key = quoted_key.trim().trim_matches('"').to_ascii_lowercase();
        let value = rhs.trim();
        if type_prefix.trim().eq_ignore_ascii_case("D") {
            map.insert(key, format!("hex:{value}"));
        } else if type_prefix.trim().eq_ignore_ascii_case("S") {
            map.insert(key, value.to_owned());
        }
    }
    map
}

fn parse_securecrt_ini_str(
    text: &str,
    default_name: &str,
    group_path: Option<&[String]>,
    creds: &HashMap<String, String>,
    report: &mut ImportReport,
) {
    let fields = parse_securecrt_ini_kv(text);
    if fields.is_empty() {
        return;
    }
    emit_securecrt_session(default_name, group_path, &fields, creds, report);
}

fn parse_securecrt_number(raw: Option<&String>) -> Option<u32> {
    let val = raw?.trim();
    if let Some(hex_str) = val.strip_prefix("hex:") {
        return u32::from_str_radix(hex_str.trim(), 16).ok();
    }
    if let Some(dw) = val.strip_prefix("dword:") {
        let dw = dw.trim();
        if let Ok(n) = dw.parse::<u32>() {
            return Some(n);
        }
        return u32::from_str_radix(dw.trim_start_matches("0x"), 16).ok();
    }
    val.parse::<u32>()
        .ok()
        .or_else(|| u32::from_str_radix(val, 16).ok())
}

fn emit_securecrt_session(
    default_name: &str,
    group_path: Option<&[String]>,
    fields: &HashMap<String, String>,
    creds: &HashMap<String, String>,
    report: &mut ImportReport,
) {
    let protocol = fields
        .get("protocol name")
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    let name = fields
        .get("session name")
        .filter(|s| !s.trim().is_empty())
        .map(String::as_str)
        .unwrap_or(default_name);

    match protocol.as_str() {
        "SSH2" | "SSH1" | "SSH" => {
            let host = fields.get("hostname").map(String::as_str).unwrap_or("");
            let port = parse_securecrt_number(
                fields
                    .get("[ssh2] port")
                    .or_else(|| fields.get("[ssh1] port"))
                    .or_else(|| fields.get("port")),
            )
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0)
            .unwrap_or(22);

            let mut user = fields
                .get("username")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            if user.is_empty()
                && let Some(cred_title) = fields.get("credential title").filter(|s| !s.is_empty())
                && let Some(resolved_user) = creds.get(&cred_title.to_ascii_lowercase())
            {
                user = resolved_user.clone();
            }
            if fields
                .get("identity filename v2")
                .or_else(|| fields.get("identity filename"))
                .is_some_and(|k| !k.trim().is_empty() && !k.eq_ignore_ascii_case("none"))
            {
                report.key_reference_count += 1;
            }
            if let Some(proto) = build_ssh_protocol(host, port, &user, None, None) {
                report.push_host(
                    name,
                    group_path,
                    proto,
                    vec!["securecrt".to_string()],
                    Some("Imported from SecureCRT".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
        "TELNET" => {
            let host = fields.get("hostname").map(String::as_str).unwrap_or("");
            let port = parse_securecrt_number(fields.get("port"))
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or_else(|| {
                    fields
                        .get("port")
                        .map(|p| parse_import_port_str(p, 23))
                        .unwrap_or(23)
                });
            if let Some(proto) = build_telnet_protocol(host, port) {
                report.push_host(
                    name,
                    group_path,
                    proto,
                    vec!["securecrt".to_string()],
                    Some("Imported from SecureCRT".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
        "SERIAL" => {
            let device = fields
                .get("com port")
                .or_else(|| fields.get("port name"))
                .map(String::as_str)
                .unwrap_or("");
            let baud = parse_securecrt_number(fields.get("baud rate")).unwrap_or(115_200);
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
                    group_path,
                    proto,
                    vec!["securecrt".to_string()],
                    Some("Imported from SecureCRT".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
        "" => {}
        other => {
            report.skipped_count += 1;
            report.push_warning(name, format!("Unsupported SecureCRT protocol: {other}"));
        }
    }
}
