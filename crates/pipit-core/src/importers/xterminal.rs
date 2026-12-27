//! Xterminal local SQLite (`local-store.db`) read-only importer.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::common::{
    ImportReport, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_ssh_protocol,
    clean_import_label, json_lenient_u16,
};

const XTERM_SERVER_STORE_SUFFIX: &str = "GeneralDatabaseLocalImp-ServerDatabaseLocalImp";
const XTERM_GROUP_STORE_SUFFIX: &str = "GeneralDatabaseLocalImp-SERVER";

struct XtermGroup {
    name: String,
    parent_id: String,
}

pub fn parse_xterminal_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("Xterminal (local-store.db)");
    let db_path = match resolve_xterminal_db(path) {
        Some(p) => p,
        None => {
            report.push_warning(
                path.display().to_string(),
                "No Xterminal local-store.db found (select local-store.db or Xterminal data directory).",
            );
            return report;
        }
    };

    let conn = match Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => {
            report.push_warning(
                db_path.display().to_string(),
                format!("Cannot open Xterminal SQLite database: {e}"),
            );
            return report;
        }
    };
    let _ = conn.busy_timeout(std::time::Duration::from_secs(3));

    let has_table: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'local_store'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !has_table {
        report.push_warning(
            db_path.display().to_string(),
            "Not an Xterminal local store: missing local_store table.",
        );
        return report;
    }

    let keys = read_distinct_store_keys(&conn);
    let groups_by_prefix = read_xterm_groups(&conn, &keys);
    read_xterm_servers(&conn, &keys, &groups_by_prefix, &mut report);

    if !report.hosts.is_empty() {
        report.push_note(
            "Xterminal encrypted passwords and keys are not imported; configure credentials on connect.",
        );
    }
    report
}

fn resolve_xterminal_db(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if !path.is_dir() {
        return None;
    }
    for rel in [
        "local-store.db",
        "sqlite/local-store.db",
        "userData/sqlite/local-store.db",
    ] {
        let candidate = path.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn read_distinct_store_keys(conn: &Connection) -> Vec<String> {
    let mut keys = Vec::new();
    let Ok(mut stmt) = conn.prepare("SELECT DISTINCT store_key FROM local_store LIMIT ?1") else {
        return keys;
    };
    let Ok(rows) = stmt.query_map([MAX_IMPORT_HOSTS as i64], |row| row.get::<_, String>(0)) else {
        return keys;
    };
    for key in rows.flatten() {
        keys.push(key);
    }
    keys
}

fn read_xterm_groups(
    conn: &Connection,
    keys: &[String],
) -> HashMap<String, HashMap<String, XtermGroup>> {
    let mut out: HashMap<String, HashMap<String, XtermGroup>> = HashMap::new();
    let suffix = format!("-{XTERM_GROUP_STORE_SUFFIX}");

    for key in keys {
        let Some(prefix) = key.strip_suffix(&suffix) else {
            continue;
        };
        if prefix.is_empty() {
            continue;
        }
        let Ok(mut stmt) = conn.prepare(
            "SELECT payload FROM local_store WHERE store_key = ?1 AND length(payload) <= ?2 ORDER BY rowid ASC",
        ) else {
            continue;
        };
        let Ok(rows) = stmt.query_map(rusqlite::params![key, MAX_IMPORT_BYTES as i64], |row| {
            row.get::<_, String>(0)
        }) else {
            continue;
        };
        let entry = out.entry(prefix.to_owned()).or_default();
        for payload in rows.flatten() {
            let Ok(val) = serde_json::from_str::<Value>(&payload) else {
                continue;
            };
            let id = val
                .get("_id")
                .or_else(|| val.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let parent_id = val
                .get("parentId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !id.is_empty() {
                entry.insert(
                    id.to_owned(),
                    XtermGroup {
                        name: clean_import_label(name),
                        parent_id: parent_id.to_owned(),
                    },
                );
            }
        }
    }
    out
}

fn read_xterm_servers(
    conn: &Connection,
    keys: &[String],
    groups_by_prefix: &HashMap<String, HashMap<String, XtermGroup>>,
    report: &mut ImportReport,
) {
    let suffix = format!("-{XTERM_SERVER_STORE_SUFFIX}");
    for key in keys {
        let Some(prefix) = key.strip_suffix(&suffix) else {
            continue;
        };
        if prefix.is_empty() {
            continue;
        }
        let user_groups = groups_by_prefix.get(prefix);
        let Ok(mut stmt) = conn.prepare(
            "SELECT payload FROM local_store WHERE store_key = ?1 AND length(payload) <= ?2 ORDER BY rowid ASC",
        ) else {
            continue;
        };
        let Ok(rows) = stmt.query_map(rusqlite::params![key, MAX_IMPORT_BYTES as i64], |row| {
            row.get::<_, String>(0)
        }) else {
            continue;
        };
        for payload in rows.flatten() {
            if report.hosts.len() >= MAX_IMPORT_HOSTS {
                break;
            }
            let Ok(val) = serde_json::from_str::<Value>(&payload) else {
                continue;
            };
            let host = val.get("host").and_then(Value::as_str).unwrap_or("").trim();
            if host.is_empty() {
                continue;
            }
            let title = val
                .get("title")
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(host)
                .trim();
            let port = json_lenient_u16(val.get("port")).unwrap_or(22);
            let user = val
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let group_id = val
                .get("groupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if val
                .get("privateKey")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                report.key_reference_count += 1;
            }
            let group_segments = user_groups
                .map(|g| resolve_xterm_group(g, group_id))
                .unwrap_or_default();
            let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

            if let Some(proto) = build_ssh_protocol(host, port, user, None, None) {
                report.push_host(
                    title,
                    group_opt,
                    proto,
                    vec!["xterminal".to_string()],
                    Some("Imported from Xterminal".to_string()),
                );
            } else {
                report.skipped_count += 1;
            }
        }
    }
}

fn resolve_xterm_group(groups: &HashMap<String, XtermGroup>, group_id: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = group_id;
    while !cur.is_empty() && chain.len() < MAX_GROUP_DEPTH && visited.insert(cur.to_owned()) {
        let Some(folder) = groups.get(cur) else {
            break;
        };
        if !folder.name.is_empty() {
            chain.push(folder.name.clone());
        }
        cur = folder.parent_id.as_str();
    }
    chain.reverse();
    chain
}
