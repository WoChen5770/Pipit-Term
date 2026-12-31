//! XPipe vault directory (`storage` / data folder / Git sync clone) importer.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::common::{
    ImportReport, MAX_ARCHIVE_BYTES, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS,
    build_rdp_protocol, build_ssh_protocol, build_vnc_protocol, clean_import_label,
    decode_text_with_bom, json_lenient_u16, read_file_bounded,
};

struct XPipeCategory {
    name: String,
    parent_uuid: String,
}

#[derive(Default, Clone)]
struct XPipeIdentity {
    username: String,
    has_file_key: bool,
}

struct XPipeStoreRecord {
    uuid: String,
    name: String,
    category_uuid: String,
    store_type: String,
    host: String,
    port: Option<u16>,
    username: String,
    has_file_key: bool,
    identity_mode: String,
    identity_ref: String,
    in_place_identity: XPipeIdentity,
}

pub fn parse_xpipe_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("XPipe (Vault)");
    let root = match resolve_xpipe_root(path) {
        Some(r) => r,
        None => {
            report.push_warning(
                path.display().to_string(),
                "Not an XPipe vault directory: expected stores/ and categories/ subfolders.",
            );
            return report;
        }
    };

    let categories = read_xpipe_categories(&root, &mut report);
    let records = read_xpipe_records(&root, &mut report);

    let mut identities: HashMap<String, XPipeIdentity> = HashMap::new();
    for rec in &records {
        if matches!(rec.store_type.as_str(), "localIdentity" | "syncedIdentity")
            && !rec.uuid.is_empty()
        {
            identities.insert(
                rec.uuid.clone(),
                XPipeIdentity {
                    username: rec.username.clone(),
                    has_file_key: rec.has_file_key,
                },
            );
        }
    }

    for rec in records.iter().take(MAX_IMPORT_HOSTS) {
        let kind = match rec.store_type.as_str() {
            "ssh" => "ssh",
            "rdpSimple" | "rdp" => "rdp",
            "vnc" | "vncSimple" => "vnc",
            "localIdentity" | "syncedIdentity" => continue,
            _ => continue,
        };
        if rec.host.is_empty() {
            continue;
        }
        let identity = match rec.identity_mode.as_str() {
            "inPlace" => rec.in_place_identity.clone(),
            "ref" => identities
                .get(&rec.identity_ref)
                .cloned()
                .unwrap_or_default(),
            _ => XPipeIdentity {
                username: rec.username.clone(),
                has_file_key: rec.has_file_key,
            },
        };
        if kind == "ssh" && identity.has_file_key {
            report.key_reference_count += 1;
        }
        let group_segments = resolve_xpipe_group(&categories, &rec.category_uuid);
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        let name = if rec.name.is_empty() {
            rec.host.as_str()
        } else {
            rec.name.as_str()
        };
        let proto = match kind {
            "ssh" => build_ssh_protocol(
                &rec.host,
                rec.port.unwrap_or(22),
                &identity.username,
                None,
                None,
            ),
            "rdp" => build_rdp_protocol(
                &rec.host,
                rec.port.unwrap_or(3389),
                &identity.username,
                None,
                None,
            ),
            "vnc" => build_vnc_protocol(&rec.host, rec.port.unwrap_or(5900), None),
            _ => None,
        };
        if let Some(proto_cfg) = proto {
            report.push_host(
                name,
                group_opt,
                proto_cfg,
                vec!["xpipe".to_string()],
                Some("Imported from XPipe".to_string()),
            );
        } else {
            report.skipped_count += 1;
        }
    }

    if !report.hosts.is_empty() {
        report.push_note(
            "XPipe encrypted passwords and keys are not imported; configure credentials on connect.",
        );
    }
    report
}

fn resolve_xpipe_root(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    for candidate in [path.to_path_buf(), path.join("storage")] {
        if candidate.join("stores").is_dir() && candidate.join("categories").is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn read_xpipe_categories(root: &Path, report: &mut ImportReport) -> HashMap<String, XPipeCategory> {
    let mut map = HashMap::new();
    let Ok(entries) = fs::read_dir(root.join("categories")) else {
        return map;
    };
    let mut total_bytes = 0usize;
    for entry in entries.flatten().take(MAX_IMPORT_HOSTS) {
        if total_bytes >= MAX_ARCHIVE_BYTES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let cat_file = entry.path().join("category.json");
        let Ok(bytes) = read_file_bounded(&cat_file, MAX_IMPORT_BYTES) else {
            continue;
        };
        total_bytes = total_bytes.saturating_add(bytes.len());
        let text = decode_text_with_bom(&bytes);
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            report.push_warning(
                entry.file_name().to_string_lossy().to_string(),
                "Invalid XPipe category.json; skipped.",
            );
            continue;
        };
        let uuid = val.get("uuid").and_then(Value::as_str).unwrap_or("").trim();
        let name = val.get("name").and_then(Value::as_str).unwrap_or("").trim();
        let parent_uuid = val
            .get("parentUuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !uuid.is_empty() {
            map.insert(
                uuid.to_owned(),
                XPipeCategory {
                    name: clean_import_label(name),
                    parent_uuid: parent_uuid.to_owned(),
                },
            );
        }
    }
    map
}

fn read_xpipe_records(root: &Path, report: &mut ImportReport) -> Vec<XPipeStoreRecord> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root.join("stores")) else {
        return out;
    };
    let mut dirs: Vec<_> = entries.flatten().collect();
    dirs.sort_by_key(|e| e.file_name());
    let mut total_bytes = 0usize;

    for entry in dirs.into_iter().take(MAX_IMPORT_HOSTS * 2) {
        if total_bytes >= MAX_ARCHIVE_BYTES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let entry_path = entry.path().join("entry.json");
        let store_path = entry.path().join("store.json");
        let (Ok(entry_bytes), Ok(store_bytes)) = (
            read_file_bounded(&entry_path, MAX_IMPORT_BYTES),
            read_file_bounded(&store_path, MAX_IMPORT_BYTES),
        ) else {
            continue;
        };
        total_bytes = total_bytes
            .saturating_add(entry_bytes.len())
            .saturating_add(store_bytes.len());

        let Ok(entry_val) = serde_json::from_str::<Value>(&decode_text_with_bom(&entry_bytes))
        else {
            report.push_warning(
                entry.file_name().to_string_lossy().to_string(),
                "Invalid XPipe entry.json; skipped.",
            );
            continue;
        };
        let Ok(store_val) = serde_json::from_str::<Value>(&decode_text_with_bom(&store_bytes))
        else {
            report.push_warning(
                entry.file_name().to_string_lossy().to_string(),
                "Invalid XPipe store.json; skipped.",
            );
            continue;
        };

        let uuid = entry_val
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let name = entry_val
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let category_uuid = entry_val
            .get("categoryUuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let store_type = store_val
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let host = store_val
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let port = json_lenient_u16(store_val.get("port"));
        let username = store_val
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let has_file_key = store_val
            .get("sshIdentity")
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            == Some("file");

        let id_obj = store_val.get("identity");
        let identity_mode = id_obj
            .and_then(|o| o.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let identity_ref = id_obj
            .and_then(|o| o.get("ref"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let in_place = id_obj.and_then(|o| o.get("identityStore"));
        let in_place_identity = XPipeIdentity {
            username: in_place
                .and_then(|s| s.get("username"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            has_file_key: in_place
                .and_then(|s| s.get("sshIdentity"))
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                == Some("file"),
        };

        out.push(XPipeStoreRecord {
            uuid,
            name,
            category_uuid,
            store_type,
            host,
            port,
            username,
            has_file_key,
            identity_mode,
            identity_ref,
            in_place_identity,
        });
    }
    out
}

fn is_xpipe_builtin_category(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "all connections" | "default" | "all identities" | "local identities" | "synced identities"
    )
}

fn resolve_xpipe_group(categories: &HashMap<String, XPipeCategory>, cat_uuid: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = cat_uuid;
    while !cur.is_empty() && chain.len() < MAX_GROUP_DEPTH && visited.insert(cur.to_owned()) {
        let Some(cat) = categories.get(cur) else {
            break;
        };
        if !cat.name.is_empty() && !is_xpipe_builtin_category(&cat.name) {
            chain.push(cat.name.clone());
        }
        cur = cat.parent_uuid.as_str();
    }
    chain.reverse();
    chain
}
