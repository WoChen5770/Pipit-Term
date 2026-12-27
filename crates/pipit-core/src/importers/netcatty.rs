//! Netcatty Vault CSV export importer (`Groups,Label,Hostname/IP,Protocol,Port,Username,Password,...`).

use std::path::Path;

use crate::{SecretText, SerialFlowControl, SerialParity};

use super::common::{
    ImportReport, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_serial_protocol, build_ssh_protocol,
    build_telnet_protocol, check_import_size, clean_import_label, decode_text_with_bom,
    parse_csv_row, parse_import_port_str, read_file_bounded,
};

pub fn parse_netcatty_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("Netcatty (CSV)");
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_netcatty_into(&bytes, &mut report),
        Err(err) => report.push_warning(path.display().to_string(), err),
    }
    report
}

pub fn parse_netcatty_bytes(raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("Netcatty (CSV)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_netcatty_into(raw_bytes, &mut report);
    report
}

fn parse_netcatty_into(raw_bytes: &[u8], report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Some(header_line) = lines.next() else {
        return;
    };
    let headers: Vec<String> = parse_csv_row(header_line)
        .into_iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();

    let find = |candidates: &[&str]| {
        headers
            .iter()
            .position(|h| candidates.iter().any(|c| h == c))
    };

    let idx_groups = find(&["groups", "group", "folder"]);
    let idx_label = find(&["label", "name", "title"]);
    let idx_host = find(&["hostname/ip", "hostname", "host", "address", "ip"]);
    let idx_proto = find(&["protocol", "type"]);
    let idx_port = find(&["port"]);
    let idx_user = find(&["username", "user", "login"]);
    let idx_password = find(&["password"]);
    let idx_key = find(&["privatekey", "private key", "identityfile", "key"]);

    if idx_host.is_none() {
        report.push_warning(
            "Netcatty CSV",
            "Missing Hostname/IP column in Netcatty CSV header.",
        );
        return;
    }

    for line in lines {
        if report.hosts.len() >= MAX_IMPORT_HOSTS {
            break;
        }
        let cols = parse_csv_row(line);
        let get = |idx: Option<usize>| {
            idx.and_then(|i| cols.get(i))
                .map(String::as_str)
                .unwrap_or("")
                .trim()
        };

        let host = get(idx_host);
        if host.is_empty() {
            continue;
        }
        let label = {
            let l = get(idx_label);
            if l.is_empty() { host } else { l }
        };
        let protocol = get(idx_proto).to_ascii_lowercase();
        let user = get(idx_user);
        let has_key = !get(idx_key).is_empty();
        if has_key {
            report.key_reference_count += 1;
        }
        let password = if !has_key && !get(idx_password).is_empty() {
            Some(SecretText::new(get(idx_password)))
        } else {
            None
        };
        let group_segments: Vec<String> = get(idx_groups)
            .split(['/', '\\'])
            .map(clean_import_label)
            .filter(|s| !s.is_empty())
            .collect();
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        let proto = match protocol.as_str() {
            "" | "ssh" | "sftp" => {
                let port = parse_import_port_str(get(idx_port), 22);
                build_ssh_protocol(host, port, user, password, None)
            }
            "telnet" => {
                let port = parse_import_port_str(get(idx_port), 23);
                build_telnet_protocol(host, port)
            }
            "serial" => {
                let baud = get(idx_port).parse::<u32>().unwrap_or(115_200);
                build_serial_protocol(
                    host,
                    baud,
                    8,
                    SerialParity::None,
                    1,
                    SerialFlowControl::None,
                )
            }
            other => {
                report.skipped_count += 1;
                report.push_warning(label, format!("Unsupported Netcatty protocol: {other}"));
                continue;
            }
        };

        if let Some(proto_cfg) = proto {
            report.push_host(
                label,
                group_opt,
                proto_cfg,
                vec!["netcatty".to_string()],
                Some("Imported from Netcatty CSV".to_string()),
            );
        } else {
            report.skipped_count += 1;
        }
    }
}
