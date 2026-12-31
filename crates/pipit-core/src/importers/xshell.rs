//! Xshell importer supporting `.xsh` single files, `.xts` ZIP archives (with GBK/UTF-8
//! filename decoding), and `Sessions` directory trees.

use std::fs;
use std::io::Read;
use std::path::Path;

use super::common::{
    ImportReport, MAX_ARCHIVE_BYTES, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS,
    build_rdp_protocol, build_ssh_protocol, build_telnet_protocol, check_import_size,
    clean_import_label, decode_archive_path_bytes, decode_text_with_bom, parse_import_port_str,
    read_file_bounded,
};

const MAX_XSHELL_ENTRY_BYTES: usize = 1024 * 1024;

pub fn parse_xshell_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("Xshell");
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
        let mut total_bytes = 0usize;
        walk_xshell_dir(path, &[], 0, &mut total_bytes, &mut report);
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xts") || e.eq_ignore_ascii_case("zip"))
    {
        match read_file_bounded(path, MAX_ARCHIVE_BYTES) {
            Ok(bytes) => parse_xshell_archive_bytes(&bytes, &mut report),
            Err(err) => report.push_warning(path.display().to_string(), err),
        }
    } else {
        let session_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Xshell Session")
            .to_string();
        match read_file_bounded(path, MAX_IMPORT_BYTES) {
            Ok(bytes) => {
                if bytes.starts_with(b"PK\x03\x04") {
                    parse_xshell_archive_bytes(&bytes, &mut report);
                } else {
                    parse_xsh_bytes(&bytes, &session_name, None, &mut report);
                }
            }
            Err(err) => report.push_warning(&session_name, err),
        }
    }
    if !report.hosts.is_empty() {
        report.push_note(
            "Xshell encrypted passwords are not imported; configure credentials on connect.",
        );
    }
    report
}

pub fn parse_xshell_bytes(file_name: &str, raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("Xshell (.xsh / .xts)");
    if raw_bytes.starts_with(b"PK\x03\x04") || file_name.to_ascii_lowercase().ends_with(".xts") {
        if raw_bytes.len() > MAX_ARCHIVE_BYTES {
            report.push_warning(file_name, "Xshell archive exceeds 64 MiB limit.");
            return report;
        }
        parse_xshell_archive_bytes(raw_bytes, &mut report);
    } else {
        if !check_import_size(raw_bytes, &mut report) {
            return report;
        }
        let stem = Path::new(file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(file_name);
        parse_xsh_bytes(raw_bytes, stem, None, &mut report);
    }
    if !report.hosts.is_empty() {
        report.push_note(
            "Xshell encrypted passwords are not imported; configure credentials on connect.",
        );
    }
    report
}

fn parse_xshell_archive_bytes(raw_bytes: &[u8], report: &mut ImportReport) {
    let cursor = std::io::Cursor::new(raw_bytes);
    let mut archive = match zip::ZipArchive::new(cursor) {
        Ok(a) => a,
        Err(e) => {
            report.push_warning("Archive", format!("Invalid Xshell .xts archive: {e}"));
            return;
        }
    };
    let mut total_uncompressed = 0usize;
    let entry_count = archive.len().min(MAX_IMPORT_HOSTS * 2);
    for idx in 0..entry_count {
        if report.hosts.len() >= MAX_IMPORT_HOSTS {
            break;
        }
        let Ok(mut entry) = archive.by_index(idx) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let raw_name = decode_archive_path_bytes(entry.name_raw());
        let normalized = raw_name.replace('\\', "/");
        if !normalized.to_ascii_lowercase().ends_with(".xsh") {
            continue;
        }
        let mut buf = Vec::new();
        let take_limit = (MAX_XSHELL_ENTRY_BYTES + 1) as u64;
        if entry
            .by_ref()
            .take(take_limit)
            .read_to_end(&mut buf)
            .is_err()
        {
            report.push_warning(&normalized, "Failed to read Xshell archive entry.");
            continue;
        }
        if buf.len() > MAX_XSHELL_ENTRY_BYTES {
            report.push_warning(&normalized, "Xshell entry exceeds 1 MiB limit; skipped.");
            continue;
        }
        total_uncompressed = total_uncompressed.saturating_add(buf.len());
        if total_uncompressed > MAX_ARCHIVE_BYTES {
            report.push_warning(
                "Archive",
                "Uncompressed Xshell archive exceeds 64 MiB limit.",
            );
            break;
        }
        let parts: Vec<String> = normalized
            .split('/')
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .map(clean_import_label)
            .collect();
        let Some(file_part) = parts.last() else {
            continue;
        };
        let session_name = file_part
            .strip_suffix(".xsh")
            .or_else(|| file_part.strip_suffix(".XSH"))
            .unwrap_or(file_part);
        let group_slice = normalize_xshell_group_prefix(&parts[..parts.len().saturating_sub(1)]);
        parse_xsh_bytes(
            &buf,
            session_name,
            (!group_slice.is_empty()).then_some(group_slice),
            report,
        );
    }
}

fn normalize_xshell_group_prefix(segments: &[String]) -> &[String] {
    if let Some(first) = segments.first()
        && first.eq_ignore_ascii_case("Sessions")
    {
        return &segments[1..];
    }
    segments
}

fn walk_xshell_dir(
    dir: &Path,
    group_prefix: &[String],
    depth: usize,
    total_bytes: &mut usize,
    report: &mut ImportReport,
) {
    if depth > MAX_GROUP_DEPTH || report.hosts.len() >= MAX_IMPORT_HOSTS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        report.push_warning(dir.display().to_string(), "Cannot read directory.");
        return;
    };
    let mut children: Vec<_> = entries.flatten().collect();
    children.sort_by_key(|e| e.file_name());

    for entry in children {
        if report.hosts.len() >= MAX_IMPORT_HOSTS {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            let folder = clean_import_label(&entry.file_name().to_string_lossy());
            if folder.is_empty() || folder.starts_with('.') {
                continue;
            }
            let mut next_group = group_prefix.to_vec();
            next_group.push(folder);
            walk_xshell_dir(&path, &next_group, depth + 1, total_bytes, report);
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("xsh"))
        {
            match read_file_bounded(&path, MAX_XSHELL_ENTRY_BYTES) {
                Ok(bytes) => {
                    *total_bytes = total_bytes.saturating_add(bytes.len());
                    if *total_bytes > MAX_ARCHIVE_BYTES {
                        report.push_warning(
                            dir.display().to_string(),
                            "Xshell Sessions directory exceeds 64 MiB limit.",
                        );
                        break;
                    }
                    let session_name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Xshell Session");
                    let group = (!group_prefix.is_empty()).then_some(group_prefix);
                    parse_xsh_bytes(&bytes, session_name, group, report);
                }
                Err(err) => report.push_warning(path.display().to_string(), err),
            }
        }
    }
}

pub(crate) fn parse_xsh_bytes(
    raw_bytes: &[u8],
    session_name: &str,
    group_path: Option<&[String]>,
    report: &mut ImportReport,
) {
    let text = decode_text_with_bom(raw_bytes);
    let mut section = String::new();
    let mut host = String::new();
    let mut port_raw = String::new();
    let mut user = String::new();
    let mut protocol = "SSH".to_string();
    let mut description = String::new();
    let mut has_user_key = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = sec.trim().to_ascii_uppercase();
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            match k {
                "Host" if section.is_empty() || section == "CONNECTION" => host = v.to_string(),
                "Port" if section.is_empty() || section == "CONNECTION" => port_raw = v.to_string(),
                "Protocol" if section.is_empty() || section == "CONNECTION" => {
                    protocol = v.to_ascii_uppercase();
                }
                "UserName" => user = v.to_string(),
                "Description" if section == "CONNECTION" => description = v.to_string(),
                "UserKey" if !v.is_empty() => has_user_key = true,
                _ => {}
            }
        }
    }

    let proto = match protocol.as_str() {
        "SSH" => {
            let port = parse_import_port_str(&port_raw, 22);
            if has_user_key {
                report.key_reference_count += 1;
            }
            build_ssh_protocol(&host, port, &user, None, None)
        }
        "TELNET" => {
            let port = parse_import_port_str(&port_raw, 23);
            build_telnet_protocol(&host, port)
        }
        "RDP" => {
            let port = parse_import_port_str(&port_raw, 3389);
            build_rdp_protocol(&host, port, &user, None, None)
        }
        other => {
            report.skipped_count += 1;
            report.push_warning(
                session_name,
                format!("Unsupported Xshell protocol: {other}"),
            );
            return;
        }
    };

    let Some(protocol_cfg) = proto else {
        report.skipped_count += 1;
        report.push_warning(session_name, "Missing or invalid Host/UserName field");
        return;
    };

    let notes = if description.is_empty() {
        Some("Imported from Xshell".to_string())
    } else {
        Some(description)
    };
    report.push_host(
        session_name,
        group_path,
        protocol_cfg,
        vec!["xshell".to_string()],
        notes,
    );
}
