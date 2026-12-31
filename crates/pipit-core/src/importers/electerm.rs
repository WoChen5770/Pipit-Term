//! Electerm bookmarks `.json` importer with nested `bookmarkGroups` and optional plaintext SSH passwords.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Deserialize;

use crate::{SecretText, SerialFlowControl, SerialParity};

use super::common::{
    ImportReport, MAX_GROUP_DEPTH, MAX_IMPORT_BYTES, MAX_IMPORT_HOSTS, build_rdp_protocol,
    build_serial_protocol, build_ssh_protocol, build_telnet_protocol, build_vnc_protocol,
    check_import_size, clean_import_label, decode_text_with_bom, read_file_bounded,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElectermFile {
    #[serde(default)]
    bookmark_groups: Vec<ElectermGroup>,
    #[serde(default)]
    bookmarks: Vec<ElectermBookmark>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElectermGroup {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    bookmark_ids: Vec<String>,
    #[serde(default)]
    bookmark_group_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElectermBookmark {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: Option<serde_json::Value>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    auth_type: String,
    #[serde(default)]
    private_key: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    baud_rate: Option<serde_json::Value>,
}

pub fn parse_electerm_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("Electerm (.json)");
    match read_file_bounded(path, MAX_IMPORT_BYTES) {
        Ok(bytes) => parse_electerm_into(&bytes, &mut report),
        Err(err) => report.push_warning(path.display().to_string(), err),
    }
    report
}

pub fn parse_electerm_bytes(raw_bytes: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("Electerm (.json)");
    if !check_import_size(raw_bytes, &mut report) {
        return report;
    }
    parse_electerm_into(raw_bytes, &mut report);
    report
}

fn parse_electerm_into(raw_bytes: &[u8], report: &mut ImportReport) {
    let text = decode_text_with_bom(raw_bytes);
    let file: ElectermFile = match serde_json::from_str(&text) {
        Ok(f) => f,
        Err(e) => {
            report.push_warning("Electerm JSON", format!("Invalid Electerm export: {e}"));
            return;
        }
    };

    let groups_by_id: HashMap<&str, &ElectermGroup> = file
        .bookmark_groups
        .iter()
        .filter(|g| !g.id.is_empty())
        .map(|g| (g.id.as_str(), g))
        .collect();

    let mut parent_by_group: HashMap<&str, &str> = HashMap::new();
    let mut group_by_bookmark: HashMap<&str, &str> = HashMap::new();
    for g in &file.bookmark_groups {
        for child_gid in &g.bookmark_group_ids {
            parent_by_group
                .entry(child_gid.as_str())
                .or_insert(g.id.as_str());
        }
        for bid in &g.bookmark_ids {
            group_by_bookmark
                .entry(bid.as_str())
                .or_insert(g.id.as_str());
        }
    }

    for bm in file.bookmarks.iter().take(MAX_IMPORT_HOSTS) {
        let group_segments = group_by_bookmark
            .get(bm.id.as_str())
            .map(|&gid| resolve_group_chain(gid, &groups_by_id, &parent_by_group))
            .unwrap_or_default();
        let group_opt = (!group_segments.is_empty()).then_some(group_segments.as_slice());

        let kind = bm.kind.trim().to_ascii_lowercase();
        let port = super::common::json_lenient_u16(bm.port.as_ref());
        let name = if bm.title.trim().is_empty() {
            bm.host.as_str()
        } else {
            bm.title.as_str()
        };
        let notes = if bm.description.trim().is_empty() {
            Some("Imported from Electerm".to_string())
        } else {
            Some(bm.description.clone())
        };

        let proto = match kind.as_str() {
            "" | "ssh" => {
                let uses_key = !bm.private_key.trim().is_empty()
                    || bm.auth_type.eq_ignore_ascii_case("privateKey");
                if uses_key {
                    report.key_reference_count += 1;
                }
                let password = if !uses_key && !bm.password.is_empty() {
                    Some(SecretText::new(&bm.password))
                } else {
                    None
                };
                build_ssh_protocol(&bm.host, port.unwrap_or(22), &bm.username, password, None)
            }
            "telnet" => build_telnet_protocol(&bm.host, port.unwrap_or(23)),
            "rdp" => {
                let password = (!bm.password.is_empty()).then(|| SecretText::new(&bm.password));
                build_rdp_protocol(&bm.host, port.unwrap_or(3389), &bm.username, None, password)
            }
            "vnc" => {
                let password = (!bm.password.is_empty()).then(|| SecretText::new(&bm.password));
                build_vnc_protocol(&bm.host, port.unwrap_or(5900), password)
            }
            "serial" => {
                let device = if !bm.path.trim().is_empty() {
                    bm.path.as_str()
                } else {
                    bm.host.as_str()
                };
                let baud =
                    super::common::json_lenient_u32(bm.baud_rate.as_ref()).unwrap_or(115_200);
                build_serial_protocol(
                    device,
                    baud,
                    8,
                    SerialParity::None,
                    1,
                    SerialFlowControl::None,
                )
            }
            other => {
                report.skipped_count += 1;
                report.push_warning(name, format!("Unsupported Electerm session type: {other}"));
                continue;
            }
        };

        if let Some(proto_cfg) = proto {
            report.push_host(
                name,
                group_opt,
                proto_cfg,
                vec!["electerm".to_string()],
                notes,
            );
        } else {
            report.skipped_count += 1;
        }
    }
}

fn resolve_group_chain(
    start_id: &str,
    groups: &HashMap<&str, &ElectermGroup>,
    parents: &HashMap<&str, &str>,
) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut cur = start_id;
    while !cur.is_empty() && chain.len() < MAX_GROUP_DEPTH && visited.insert(cur) {
        if cur == "default" {
            break;
        }
        let Some(group) = groups.get(cur) else {
            break;
        };
        let title = clean_import_label(&group.title);
        if !title.is_empty() {
            chain.push(title);
        }
        match parents.get(cur) {
            Some(&parent) => cur = parent,
            None => break,
        }
    }
    chain.reverse();
    chain
}
