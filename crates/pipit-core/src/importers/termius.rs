//! Termius CSV / JSON export importer with nested group binding and optional plaintext passwords.

use std::path::Path;

use serde_json::Value;

use crate::SecretText;

use super::common::{
    ImportReport, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_ssh_protocol, check_import_size,
    clean_import_label, decode_text_with_bom, json_lenient_u16, parse_csv_row,
    parse_import_port_str, read_file_bounded,
};

pub fn parse_termius_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("Termius (CSV/JSON)");
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_termius_into(&bytes, &mut report),
        Err(err) => report.push_warning(path.display().to_string(), err),
    }
    report
}

pub fn parse_termius_bytes(raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("Termius (CSV/JSON)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_termius_into(raw_bytes, &mut report);
    report
}

fn parse_termius_into(raw_bytes: &[u8], report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    let trimmed = text.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let arr = val
                .get("hosts")
                .and_then(Value::as_array)
                .or_else(|| val.as_array())
                .cloned()
                .unwrap_or_default();
            for item in arr.into_iter().take(MAX_IMPORT_HOSTS) {
                let label = item
                    .get("label")
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("Termius Host");
                let addr = item
                    .get("address")
                    .or_else(|| item.get("host"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let user = item
                    .get("username")
                    .or_else(|| item.get("user"))
                    .and_then(Value::as_str)
                    .unwrap_or("root");
                let port = json_lenient_u16(item.get("port")).unwrap_or(22);
                let password = item
                    .get("password")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(SecretText::new);
                let group_str = item
                    .get("group")
                    .or_else(|| item.get("groups"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let group_segments: Vec<String> = group_str
                    .split(['/', '\\'])
                    .map(clean_import_label)
                    .filter(|s| !s.is_empty())
                    .collect();
                let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

                if let Some(proto) = build_ssh_protocol(addr, port, user, password, None) {
                    report.push_host(
                        label,
                        group_opt,
                        proto,
                        vec!["termius".to_string()],
                        Some("Imported from Termius JSON".to_string()),
                    );
                } else {
                    report.skipped_count += 1;
                }
            }
        } else {
            report.push_warning("Termius JSON", "Invalid JSON document.");
        }
        return;
    }

    // CSV format: supports header-mapped columns or legacy `Label,Address,Port,Username,Group`.
    let mut lines = trimmed.lines();
    let Some(first_line) = lines.next() else {
        return;
    };
    let first_cols = parse_csv_row(first_line);
    let lower_header: Vec<String> = first_cols.iter().map(|c| c.to_ascii_lowercase()).collect();
    let has_header = lower_header
        .iter()
        .any(|c| c.contains("address") || c.contains("hostname") || c == "host" || c == "label");

    let (idx_label, idx_addr, idx_port, idx_user, idx_group, idx_password, first_is_data) =
        if has_header {
            let find = |names: &[&str]| {
                lower_header
                    .iter()
                    .position(|h| names.iter().any(|n| h == n))
            };
            (
                find(&["label", "name", "title"]),
                find(&["address", "hostname", "host", "hostname/ip", "ip"]),
                find(&["port"]),
                find(&["username", "user", "login"]),
                find(&["groups", "group", "folder"]),
                find(&["password"]),
                false,
            )
        } else {
            (Some(0), Some(1), Some(2), Some(3), Some(4), None, true)
        };

    let mut process_row = |cols: &[String]| {
        if report.hosts.len() >= MAX_IMPORT_HOSTS {
            return;
        }
        let get = |idx: Option<usize>| {
            idx.and_then(|i| cols.get(i))
                .map(String::as_str)
                .unwrap_or("")
        };
        let addr = get(idx_addr).trim();
        if addr.is_empty() {
            return;
        }
        let label = {
            let l = get(idx_label).trim();
            if l.is_empty() { addr } else { l }
        };
        let port = parse_import_port_str(get(idx_port), 22);
        let user = get(idx_user).trim();
        let password = {
            let p = get(idx_password);
            (!p.is_empty()).then(|| SecretText::new(p))
        };
        let group_segments: Vec<String> = get(idx_group)
            .split(['/', '\\'])
            .map(clean_import_label)
            .filter(|s| !s.is_empty())
            .collect();
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        if let Some(proto) = build_ssh_protocol(addr, port, user, password, None) {
            report.push_host(
                label,
                group_opt,
                proto,
                vec!["termius".to_string()],
                Some("Imported from Termius CSV".to_string()),
            );
        } else {
            report.skipped_count += 1;
        }
    };

    if first_is_data {
        process_row(&first_cols);
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let cols = parse_csv_row(line);
        process_row(&cols);
    }
}
