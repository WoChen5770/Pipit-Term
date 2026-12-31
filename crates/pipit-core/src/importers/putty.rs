//! PuTTY importer supporting Unix session files/folders and Windows `.reg` exports.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::{SerialFlowControl, SerialParity};

use super::common::{
    ImportReport, MAX_ARCHIVE_BYTES, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_serial_protocol,
    build_ssh_protocol, build_telnet_protocol, check_import_size, decode_text_with_bom,
    parse_import_port_str, percent_decode_bytes, read_file_bounded,
};

pub fn parse_putty_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("PuTTY");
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
        let Ok(entries) = fs::read_dir(path) else {
            report.push_warning(
                path.display().to_string(),
                "Cannot read PuTTY sessions folder.",
            );
            return report;
        };
        let mut children: Vec<_> = entries.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        let mut total_bytes = 0usize;
        for entry in children {
            if report.hosts.len() >= MAX_IMPORT_HOSTS || total_bytes >= MAX_ARCHIVE_BYTES {
                break;
            }
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            if let Ok(bytes) = read_file_bounded(&p, MAX_IMPORT_BYTES) {
                total_bytes = total_bytes.saturating_add(bytes.len());
                let name = entry.file_name().to_string_lossy().to_string();
                parse_putty_file_bytes(&name, &bytes, &mut report);
            }
        }
    } else if let Ok(bytes) = read_file_bounded(path, MAX_IMPORT_BYTES) {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("PuTTY Session");
        parse_putty_file_bytes(name, &bytes, &mut report);
    } else {
        report.push_warning(path.display().to_string(), "Cannot read PuTTY file.");
    }
    report
}

pub fn parse_putty_bytes(file_name: &str, raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("PuTTY");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_putty_file_bytes(file_name, raw_bytes, &mut report);
    report
}

fn parse_putty_file_bytes(file_name: &str, raw_bytes: &[u8], report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    if text.trim_start().starts_with("Windows Registry Editor")
        || text.trim_start().starts_with("REGEDIT4")
    {
        parse_putty_registry(&text, report);
        return;
    }

    let name = percent_decode_bytes(file_name);
    if name.eq_ignore_ascii_case("Default Settings") {
        return;
    }
    let mut values = HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.trim_end_matches('\r').split_once('=') {
            values.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    if values.get("HostName").is_none_or(|h| h.is_empty())
        && values.get("SerialLine").is_none_or(|s| s.is_empty())
    {
        report.push_warning(file_name, "Not a PuTTY session: missing HostName.");
        return;
    }
    emit_putty_session(&name, &values, report);
}

fn parse_putty_registry(text: &str, report: &mut ImportReport) {
    let marker = "\\software\\simontatham\\putty\\sessions\\";
    let mut current_name: Option<String> = None;
    let mut values: HashMap<String, String> = HashMap::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some(name) = current_name.take() {
                emit_putty_session(&name, &values, report);
            }
            values.clear();
            let lower = section.to_ascii_lowercase();
            if let Some(idx) = lower.find(marker) {
                let raw_name = &section[idx + marker.len()..];
                if !raw_name.is_empty() && !raw_name.contains('\\') {
                    let decoded = percent_decode_bytes(raw_name);
                    if !decoded.eq_ignore_ascii_case("Default Settings") {
                        current_name = Some(decoded);
                    }
                }
            }
        } else if current_name.is_some()
            && let Some((raw_k, raw_v)) = trimmed.split_once('=')
        {
            let key = raw_k.trim().trim_matches('"').to_owned();
            let val = parse_reg_value(raw_v.trim());
            values.insert(key, val);
        }
    }
    if let Some(name) = current_name {
        emit_putty_session(&name, &values, report);
    }
}

fn parse_reg_value(raw: &str) -> String {
    if let Some(hex_str) = raw.strip_prefix("dword:") {
        return u32::from_str_radix(hex_str.trim(), 16)
            .map(|n| n.to_string())
            .unwrap_or_default();
    }
    if let Some(quoted) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return quoted.replace("\\\\", "\\").replace("\\\"", "\"");
    }
    raw.to_owned()
}

fn emit_putty_session(name: &str, values: &HashMap<String, String>, report: &mut ImportReport) {
    if report.hosts.len() >= MAX_IMPORT_HOSTS {
        return;
    }
    let raw_host = values.get("HostName").map(String::as_str).unwrap_or("");
    let raw_user = values.get("UserName").map(String::as_str).unwrap_or("");
    let (host, user) = match raw_host.rsplit_once('@') {
        Some((u, h)) => (h, u),
        None => (raw_host, raw_user),
    };
    let protocol = values
        .get("Protocol")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    match protocol.as_str() {
        "" | "ssh" => {
            let port = values
                .get("PortNumber")
                .map(|p| parse_import_port_str(p, 22))
                .unwrap_or(22);
            let key = values
                .get("PublicKeyFile")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty());
            let key_path = if let Some(k) = key {
                report.key_reference_count += 1;
                if k.to_ascii_lowercase().ends_with(".ppk") {
                    report.push_warning(
                        name,
                        "PuTTY .ppk key path noted; convert to OpenSSH format before using.",
                    );
                    None
                } else {
                    Some(k.to_owned())
                }
            } else {
                None
            };
            if let Some(proto) = build_ssh_protocol(host, port, user, None, key_path) {
                report.push_host(
                    name,
                    None,
                    proto,
                    vec!["putty".to_string()],
                    Some("Imported from PuTTY".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
        "telnet" => {
            let port = values
                .get("PortNumber")
                .map(|p| parse_import_port_str(p, 23))
                .unwrap_or(23);
            if let Some(proto) = build_telnet_protocol(host, port) {
                report.push_host(
                    name,
                    None,
                    proto,
                    vec!["putty".to_string()],
                    Some("Imported from PuTTY".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
        "serial" => {
            let device = values
                .get("SerialLine")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("COM1");
            let baud = values
                .get("SerialSpeed")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(9_600);
            let data_bits = values
                .get("SerialDataBits")
                .and_then(|v| v.parse::<u8>().ok())
                .unwrap_or(8);
            let parity = match values.get("SerialParity").map(String::as_str) {
                Some("1") => SerialParity::Odd,
                Some("2") => SerialParity::Even,
                _ => SerialParity::None,
            };
            let stop_bits = if values.get("SerialStopHalfbits").map(String::as_str) == Some("4") {
                2
            } else {
                1
            };
            let flow = match values.get("SerialFlowControl").map(String::as_str) {
                Some("1") => SerialFlowControl::Software,
                Some("2") => SerialFlowControl::Hardware,
                _ => SerialFlowControl::None,
            };
            if let Some(proto) =
                build_serial_protocol(device, baud, data_bits, parity, stop_bits, flow)
            {
                report.push_host(
                    name,
                    None,
                    proto,
                    vec!["putty".to_string()],
                    Some("Imported from PuTTY".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
        other => {
            report.skipped_count += 1;
            report.push_warning(name, format!("Unsupported PuTTY protocol: {other}"));
        }
    }
}
