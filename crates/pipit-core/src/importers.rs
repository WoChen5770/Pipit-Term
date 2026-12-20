use std::collections::{BTreeMap, HashSet};

use serde_json::Value;
use uuid::Uuid;

use crate::vault_types::{AuthMethod, HostProfile, ProtocolConfig, SshHostConfig, VaultRecordMeta};

mod extended;
pub use extended::{RdmImporter, TabbyImporter, WinScpImporter};

/// How duplicate host entries are handled during third-party config migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DuplicatePolicy {
    #[default]
    Skip,
    Rename,
    Overwrite,
}

/// Non-fatal warning recorded during config import (e.g., unsupported protocol or malformed row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportWarning {
    pub source_item: String,
    pub reason: String,
}

/// Dry-run preview and result of parsing a third-party terminal config export.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub source_name: String,
    pub groups: Vec<String>,
    pub group_paths: BTreeMap<Uuid, Vec<String>>,
    pub hosts: Vec<HostProfile>,
    pub warnings: Vec<ImportWarning>,
}

/// Common trait implemented by all third-party terminal config importers.
const MAX_IMPORT_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMPORT_HOSTS: usize = 10_000;

fn check_import_size(raw_bytes: &[u8], report: &mut ImportReport) -> bool {
    if raw_bytes.len() > MAX_IMPORT_BYTES {
        report.warnings.push(ImportWarning {
            source_item: "File".to_string(),
            reason: "The export is larger than 16 MiB.".to_string(),
        });
        return false;
    }
    true
}

fn parse_import_port_u64(raw: Option<u64>) -> u16 {
    raw.and_then(|v| u16::try_from(v).ok())
        .filter(|&p| p != 0)
        .unwrap_or(22)
}

fn parse_import_port_str(raw: &str) -> u16 {
    raw.trim()
        .parse::<u16>()
        .ok()
        .filter(|&p| p != 0)
        .unwrap_or(22)
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn valid_import_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 254
        && !host.starts_with('-')
        && !has_control(host)
        && !host.chars().any(char::is_whitespace)
}

fn valid_import_user(user: &str) -> bool {
    user.len() <= 256 && !user.starts_with('-') && !has_control(user)
}

fn clean_import_label(label: &str) -> String {
    label
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(256)
        .collect()
}

pub trait ConfigImporter {
    fn source_name(&self) -> &'static str;
    fn parse(&self, raw_bytes: &[u8]) -> ImportReport;
}

/// Decode UTF-8, UTF-8 with BOM, or UTF-16LE/BE with BOM into a Rust `String`.
pub fn decode_text_with_bom(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Xshell `.xsh` INI importer (supports UTF-16LE BOM and UTF-8).
pub struct XshellImporter {
    pub session_name: String,
}

impl ConfigImporter for XshellImporter {
    fn source_name(&self) -> &'static str {
        "Xshell (.xsh)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport {
            source_name: self.source_name().to_string(),
            ..Default::default()
        };
        if !check_import_size(raw_bytes, &mut report) {
            return report;
        }
        let text = decode_text_with_bom(raw_bytes);

        let mut host = String::new();
        let mut port: u16 = 22;
        let mut user = String::new();
        let mut protocol = "SSH".to_string();

        for line in text.lines() {
            let trimmed = line.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                match k.trim() {
                    "Host" => host = v.trim().to_string(),
                    "Port" => port = parse_import_port_str(v),
                    "UserName" => user = v.trim().to_string(),
                    "Protocol" => protocol = v.trim().to_uppercase(),
                    _ => {}
                }
            }
        }

        if protocol != "SSH" {
            report.warnings.push(ImportWarning {
                source_item: self.session_name.clone(),
                reason: format!("Unsupported Xshell protocol: {protocol}"),
            });
            return report;
        }
        if !valid_import_host(&host) || !valid_import_user(&user) {
            report.warnings.push(ImportWarning {
                source_item: clean_import_label(&self.session_name),
                reason: "Missing or invalid Host/UserName field".to_string(),
            });
            return report;
        }

        let mut ssh = SshHostConfig::new(
            host,
            port,
            if user.is_empty() { "root".into() } else { user },
        );
        ssh.auth = AuthMethod::Agent;
        report.hosts.push(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: clean_import_label(&self.session_name),
            group_id: None,
            tags: vec!["xshell".to_string()],
            protocol: ProtocolConfig::Ssh(ssh),
            appearance: Default::default(),
            notes: Some("Imported from Xshell .xsh".to_string()),
        });
        report
    }
}

/// WindTerm `.sessions` JSON importer.
pub struct WindTermImporter;

impl ConfigImporter for WindTermImporter {
    fn source_name(&self) -> &'static str {
        "WindTerm (.sessions)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport {
            source_name: self.source_name().to_string(),
            ..Default::default()
        };
        if !check_import_size(raw_bytes, &mut report) {
            return report;
        }
        let text = decode_text_with_bom(raw_bytes);

        let Ok(json) = serde_json::from_str::<Value>(&text) else {
            report.warnings.push(ImportWarning {
                source_item: "root".to_string(),
                reason: "Invalid WindTerm JSON".to_string(),
            });
            return report;
        };

        let items = json.as_array().cloned().unwrap_or_default();
        let mut seen_groups = HashSet::new();
        for item in items.into_iter().take(MAX_IMPORT_HOSTS) {
            let proto = item
                .get("session.protocol")
                .and_then(|v| v.as_str())
                .unwrap_or("SSH");
            let label = item
                .get("session.label")
                .and_then(|v| v.as_str())
                .unwrap_or("Unnamed")
                .to_string();
            if !proto.eq_ignore_ascii_case("SSH") {
                report.warnings.push(ImportWarning {
                    source_item: label,
                    reason: format!("Unsupported WindTerm protocol: {proto}"),
                });
                continue;
            }
            let target = item
                .get("session.target")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let user = item
                .get("session.user")
                .and_then(|v| v.as_str())
                .unwrap_or("root")
                .to_string();
            if !valid_import_host(target) || !valid_import_user(&user) {
                continue;
            }
            let port = parse_import_port_u64(item.get("session.port").and_then(|v| v.as_u64()));
            if let Some(grp) = item.get("session.group").and_then(|v| v.as_str())
                && !grp.is_empty()
                && seen_groups.insert(grp.to_string())
            {
                report.groups.push(clean_import_label(grp));
            }

            let ssh = SshHostConfig::new(target, port, user);
            report.hosts.push(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: clean_import_label(&label),
                group_id: None,
                tags: vec!["windterm".to_string()],
                protocol: ProtocolConfig::Ssh(ssh),
                appearance: Default::default(),
                notes: Some("Imported from WindTerm".to_string()),
            });
        }
        report
    }
}

/// Termius CSV/JSON importer (`Label,Address,Port,Username,Groups`).
pub struct TermiusImporter;

impl ConfigImporter for TermiusImporter {
    fn source_name(&self) -> &'static str {
        "Termius (CSV/JSON)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport {
            source_name: self.source_name().to_string(),
            ..Default::default()
        };
        if !check_import_size(raw_bytes, &mut report) {
            return report;
        }
        let text = decode_text_with_bom(raw_bytes);

        let trimmed = text.trim();
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                let arr = val
                    .get("hosts")
                    .and_then(|v| v.as_array())
                    .or_else(|| val.as_array())
                    .cloned()
                    .unwrap_or_default();
                for item in arr.into_iter().take(MAX_IMPORT_HOSTS) {
                    let label = item
                        .get("label")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Termius Host")
                        .to_string();
                    let addr = item.get("address").and_then(|v| v.as_str()).unwrap_or("");
                    let user = item
                        .get("username")
                        .and_then(|v| v.as_str())
                        .unwrap_or("root")
                        .to_string();
                    if !valid_import_host(addr) || !valid_import_user(&user) {
                        continue;
                    }
                    let port = parse_import_port_u64(item.get("port").and_then(|v| v.as_u64()));
                    report.hosts.push(HostProfile {
                        meta: VaultRecordMeta::new(Uuid::nil()),
                        name: clean_import_label(&label),
                        group_id: None,
                        tags: vec!["termius".to_string()],
                        protocol: ProtocolConfig::Ssh(SshHostConfig::new(addr, port, user)),
                        appearance: Default::default(),
                        notes: Some("Imported from Termius JSON".to_string()),
                    });
                }
            }
            return report;
        }

        // CSV format: Label,Address,Port,Username,Group
        let mut seen_groups = HashSet::new();
        for (idx, line) in trimmed.lines().enumerate() {
            if report.hosts.len() >= MAX_IMPORT_HOSTS {
                break;
            }
            if idx == 0 && line.to_lowercase().contains("address") {
                continue;
            }
            let cols = parse_csv_row(line);
            if cols.len() < 2 || cols[1].is_empty() {
                continue;
            }
            let label = if cols[0].is_empty() {
                cols[1].clone()
            } else {
                cols[0].clone()
            };
            let addr = cols[1].as_str();
            let port = cols.get(2).map(|p| parse_import_port_str(p)).unwrap_or(22);
            let user = cols
                .get(3)
                .map(String::as_str)
                .filter(|u| !u.is_empty())
                .unwrap_or("root")
                .to_string();
            if !valid_import_host(addr) || !valid_import_user(&user) {
                continue;
            }
            if let Some(g) = cols.get(4).map(String::as_str).filter(|g| !g.is_empty())
                && seen_groups.insert(g.to_string())
            {
                report.groups.push(clean_import_label(g));
            }

            report.hosts.push(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: clean_import_label(&label),
                group_id: None,
                tags: vec!["termius".to_string()],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new(addr, port, user)),
                appearance: Default::default(),
                notes: Some("Imported from Termius CSV".to_string()),
            });
        }
        report
    }
}

/// MobaXterm `.mxtsessions` INI importer.
pub struct MobaXtermImporter;

impl ConfigImporter for MobaXtermImporter {
    fn source_name(&self) -> &'static str {
        "MobaXterm (.mxtsessions)"
    }

    fn parse(&self, raw_bytes: &[u8]) -> ImportReport {
        let mut report = ImportReport {
            source_name: self.source_name().to_string(),
            ..Default::default()
        };
        if !check_import_size(raw_bytes, &mut report) {
            return report;
        }
        let text = decode_text_with_bom(raw_bytes);

        for line in text.lines() {
            if report.hosts.len() >= MAX_IMPORT_HOSTS {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('[')
                || trimmed.starts_with("SubRep=")
                || trimmed.starts_with("ImgNum=")
            {
                continue;
            }
            let Some((name, rhs)) = trimmed.split_once('=') else {
                continue;
            };
            // MobaXterm SSH format: `#109#0%<host>%<port>%<user>%...` (0 = SSH)
            let Some(after_hash) = rhs.split('#').nth(2) else {
                continue;
            };
            let fields: Vec<&str> = after_hash.split('%').collect();
            if fields.first().copied() != Some("0") {
                report.warnings.push(ImportWarning {
                    source_item: name.trim().to_string(),
                    reason: "Non-SSH MobaXterm session skipped".to_string(),
                });
                continue;
            }
            let host = fields.get(1).copied().unwrap_or("").trim();
            let user = fields
                .get(3)
                .filter(|u| !u.is_empty())
                .copied()
                .unwrap_or("root")
                .to_string();
            if !valid_import_host(host) || !valid_import_user(&user) {
                continue;
            }
            let port = fields
                .get(2)
                .map(|p| parse_import_port_str(p))
                .unwrap_or(22);

            report.hosts.push(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: clean_import_label(name),
                group_id: None,
                tags: vec!["mobaxterm".to_string()],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new(host, port, user)),
                appearance: Default::default(),
                notes: Some("Imported from MobaXterm".to_string()),
            });
        }
        report
    }
}

/// Parse a single RFC 4180 CSV row, supporting quoted fields, embedded commas,
/// and doubled-quote (`""`) escapes.
fn parse_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '"' if current.trim().is_empty() => {
                    current.clear();
                    in_quotes = true;
                }
                ',' => {
                    fields.push(current.trim().to_string());
                    current.clear();
                }
                _ => current.push(ch),
            }
        }
    }
    fields.push(current.trim().to_string());
    fields
}

fn next_unique_import_name(
    base_name: &str,
    existing: &[HostProfile],
    accepted: &[HostProfile],
) -> String {
    let name_taken = |candidate: &str| {
        existing.iter().any(|h| h.name == candidate) || accepted.iter().any(|h| h.name == candidate)
    };
    let first = format!("{base_name} (Imported)");
    if !name_taken(&first) {
        return first;
    }
    let mut suffix = 2_usize;
    loop {
        let candidate = format!("{base_name} (Imported {suffix})");
        if !name_taken(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

/// Resolve duplicates between incoming imported hosts and existing Vault hosts
/// (as well as duplicates within the incoming batch itself).
pub fn resolve_import_duplicates(
    incoming: Vec<HostProfile>,
    existing: &[HostProfile],
    policy: DuplicatePolicy,
) -> Vec<HostProfile> {
    let mut out: Vec<HostProfile> = Vec::new();
    for mut host in incoming {
        let out_dup_idx = out
            .iter()
            .position(|accepted| import_hosts_match(accepted, &host));
        let existing_dup = existing
            .iter()
            .find(|stored| import_hosts_match(stored, &host));

        match (out_dup_idx, existing_dup, policy) {
            (Some(_), _, DuplicatePolicy::Skip) | (None, Some(_), DuplicatePolicy::Skip) => {
                continue;
            }
            (Some(_), _, DuplicatePolicy::Rename) | (None, Some(_), DuplicatePolicy::Rename) => {
                host.name = next_unique_import_name(&host.name, existing, &out);
                out.push(host);
            }
            (Some(idx), _, DuplicatePolicy::Overwrite) => {
                host.meta.id = out[idx].meta.id;
                out[idx] = host;
            }
            (None, Some(orig), DuplicatePolicy::Overwrite) => {
                host.meta.id = orig.meta.id;
                out.push(host);
            }
            (None, None, _) => out.push(host),
        }
    }
    out
}

pub fn import_hosts_match(left: &HostProfile, right: &HostProfile) -> bool {
    if matches!(left.protocol, ProtocolConfig::Adb(_))
        || matches!(right.protocol, ProtocolConfig::Adb(_))
    {
        return match (&left.protocol, &right.protocol) {
            (ProtocolConfig::Adb(left), ProtocolConfig::Adb(right)) => {
                left.target.identity() == right.target.identity()
            }
            _ => false,
        };
    }
    left.name == right.name
        || match (left.try_ssh_config(), right.try_ssh_config()) {
            (Some(left), Some(right)) => {
                left.hostname.eq_ignore_ascii_case(&right.hostname)
                    && left.port == right.port
                    && left.username == right.username
            }
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xshell_utf16le_bom_and_unsupported_protocol() {
        let ini = "[CONNECTION]\r\nProtocol=SSH\r\nHost=10.0.1.5\r\nPort=2222\r\nUserName=ops\r\n";
        let mut utf16 = vec![0xFF_u8, 0xFE];
        for unit in ini.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let imp = XshellImporter {
            session_name: "prod-xsh".to_string(),
        };
        let report = imp.parse(&utf16);
        assert_eq!(report.hosts.len(), 1);
        assert_eq!(report.hosts[0].ssh_config().port, 2222);

        let rdp = imp.parse(b"[CONNECTION]\nProtocol=RDP\nHost=10.0.1.9\n");
        assert!(rdp.hosts.is_empty());
        assert_eq!(rdp.warnings.len(), 1);
    }

    #[test]
    fn windterm_termius_mobaxterm_and_duplicate_policies() {
        let wt = br#"[{"session.label":"wt-01","session.protocol":"SSH","session.target":"10.1.1.1","session.port":22,"session.user":"ubuntu","session.group":"Prod"}]"#;
        let r_wt = WindTermImporter.parse(wt);
        assert_eq!(r_wt.hosts.len(), 1);
        assert_eq!(r_wt.groups, vec!["Prod"]);

        let tm_csv = b"Label,Address,Port,Username,Group\napi-01,10.2.2.2,2200,deploy,API\n";
        let r_tm = TermiusImporter.parse(tm_csv);
        assert_eq!(r_tm.hosts.len(), 1);
        assert_eq!(r_tm.hosts[0].ssh_config().port, 2200);

        let moba = b"[Bookmarks]\nSubRep=\nweb-01=#109#0%10.3.3.3%22%admin%%\nftp-01=#109#4%10.3.3.4%21%ftp%%\n";
        let r_moba = MobaXtermImporter.parse(moba);
        assert_eq!(r_moba.hosts.len(), 1);
        assert_eq!(r_moba.warnings.len(), 1);

        // Duplicate resolution
        let existing = r_wt.hosts.clone();
        assert!(
            resolve_import_duplicates(r_wt.hosts.clone(), &existing, DuplicatePolicy::Skip)
                .is_empty()
        );
        let renamed =
            resolve_import_duplicates(r_wt.hosts.clone(), &existing, DuplicatePolicy::Rename);
        assert_eq!(renamed[0].name, "wt-01 (Imported)");
    }
}
