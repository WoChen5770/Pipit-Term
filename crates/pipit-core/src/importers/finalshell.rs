//! FinalShell `conn` / data directory importer (`folder.json` + `*_connect_config.json`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

use super::common::{
    ImportReport, MAX_ARCHIVE_BYTES, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS,
    build_ssh_protocol, clean_import_label, decode_text_with_bom, json_lenient_i64,
    json_lenient_u16, read_file_bounded,
};

const FINALSHELL_SSH_CONN_TYPE: i64 = 100;

struct FinalShellFolder {
    name: String,
    parent_id: String,
}

struct FinalShellHost {
    name: String,
    host: String,
    port: u16,
    user: String,
    conn_type: i64,
    parent_id: String,
    has_secret_key: bool,
    description: Option<String>,
}

pub fn parse_finalshell_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("FinalShell (conn)");
    if !path.is_dir() {
        report.push_warning(
            path.display().to_string(),
            "Select the FinalShell data directory or its conn subfolder.",
        );
        return report;
    }

    let mut folders: HashMap<String, FinalShellFolder> = HashMap::new();
    let mut seen_hosts: HashSet<String> = HashSet::new();
    let mut hosts: Vec<FinalShellHost> = Vec::new();
    let mut total_bytes = 0usize;
    let mut records = 0usize;

    walk_finalshell_dir(
        path,
        0,
        &mut total_bytes,
        &mut records,
        &mut folders,
        &mut seen_hosts,
        &mut hosts,
        &mut report,
    );

    if hosts.is_empty() {
        report.push_warning(
            path.display().to_string(),
            "No FinalShell *_connect_config.json files found in this folder.",
        );
        return report;
    }

    for host in hosts.into_iter().take(MAX_IMPORT_HOSTS) {
        if host.conn_type != 0 && host.conn_type != FINALSHELL_SSH_CONN_TYPE {
            report.skipped_count += 1;
            report.push_warning(
                &host.name,
                format!("Unsupported FinalShell connection type: {}", host.conn_type),
            );
            continue;
        }
        if host.has_secret_key {
            report.key_reference_count += 1;
        }
        let group_segments = resolve_finalshell_group(&folders, &host.parent_id);
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        if let Some(proto) = build_ssh_protocol(&host.host, host.port, &host.user, None, None) {
            report.push_host(
                &host.name,
                group_opt,
                proto,
                vec!["finalshell".to_string()],
                host.description
                    .or_else(|| Some("Imported from FinalShell".to_string())),
            );
        } else {
            report.skipped_count += 1;
        }
    }

    if !report.hosts.is_empty() {
        report.push_note(
            "FinalShell encrypted passwords are not imported; configure credentials on connect.",
        );
    }
    report
}

fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "backup" | "deleted" | "temp" | "blur_image_cache"
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_finalshell_dir(
    dir: &Path,
    depth: usize,
    total_bytes: &mut usize,
    records: &mut usize,
    folders: &mut HashMap<String, FinalShellFolder>,
    seen_hosts: &mut HashSet<String>,
    hosts: &mut Vec<FinalShellHost>,
    report: &mut ImportReport,
) {
    if depth > MAX_GROUP_DEPTH || *records >= MAX_IMPORT_HOSTS * 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries.flatten().collect();
    children.sort_by_key(|e| e.file_name());

    for entry in children {
        if *records >= MAX_IMPORT_HOSTS * 2 || *total_bytes >= MAX_ARCHIVE_BYTES {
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
            if is_ignored_dir(&name) || name.starts_with('.') {
                continue;
            }
            walk_finalshell_dir(
                &path,
                depth + 1,
                total_bytes,
                records,
                folders,
                seen_hosts,
                hosts,
                report,
            );
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let is_folder = lower == "folder.json";
        let is_host = lower.ends_with("_connect_config.json");
        if !is_folder && !is_host {
            continue;
        }
        let bytes = match read_file_bounded(&path, MAX_IMPORT_BYTES) {
            Ok(b) => b,
            Err(err) => {
                report.push_warning(&name, err);
                continue;
            }
        };
        *total_bytes = total_bytes.saturating_add(bytes.len());
        *records += 1;
        let text = decode_text_with_bom(&bytes);
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            report.push_warning(&name, "Invalid JSON in FinalShell record; skipped.");
            continue;
        };
        if is_folder {
            let delete_time = json_lenient_i64(val.get("delete_time")).unwrap_or(0);
            if delete_time > 0 {
                continue;
            }
            let id = val.get("id").and_then(Value::as_str).unwrap_or("").trim();
            let fname = val.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let parent_id = val
                .get("parent_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !id.is_empty() && !folders.contains_key(id) {
                folders.insert(
                    id.to_owned(),
                    FinalShellFolder {
                        name: clean_import_label(fname),
                        parent_id: parent_id.to_owned(),
                    },
                );
            }
        } else {
            let id = val.get("id").and_then(Value::as_str).unwrap_or("").trim();
            if id.is_empty() || !seen_hosts.insert(id.to_owned()) {
                continue;
            }
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let host = val
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let port = json_lenient_u16(val.get("port")).unwrap_or(22);
            let user = val
                .get("user_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            // FinalShell spells `connection_type` as `conection_type` on disk.
            let conn_type = json_lenient_i64(
                val.get("conection_type")
                    .or_else(|| val.get("connection_type")),
            )
            .unwrap_or(FINALSHELL_SSH_CONN_TYPE);
            let parent_id = val
                .get("parent_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let has_secret_key = val
                .get("secret_key_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let description = val
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            hosts.push(FinalShellHost {
                name,
                host,
                port,
                user,
                conn_type,
                parent_id,
                has_secret_key,
                description,
            });
        }
    }
}

fn resolve_finalshell_group(
    folders: &HashMap<String, FinalShellFolder>,
    parent_id: &str,
) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut current = parent_id;
    while !current.is_empty()
        && !current.eq_ignore_ascii_case("root")
        && chain.len() < MAX_GROUP_DEPTH
        && visited.insert(current.to_owned())
    {
        let Some(folder) = folders.get(current) else {
            break;
        };
        if !folder.name.is_empty() {
            chain.push(folder.name.clone());
        }
        current = folder.parent_id.as_str();
    }
    chain.reverse();
    chain
}
