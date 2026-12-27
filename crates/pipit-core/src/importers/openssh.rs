//! OpenSSH `~/.ssh/config` importer with bounded `Include` resolution, `ProxyJump`,
//! `IdentityFile`, `ForwardAgent`, and keepalive support.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::vault_types::{AuthMethod, ProtocolConfig, SshHostConfig};
use crate::wave3_types::ProxyJumpSpec;

use super::common::{
    ImportReport, MAX_IMPORT_HOSTS, clean_import_label, decode_text_with_bom,
    parse_import_port_str, read_file_bounded, valid_import_host, valid_import_user,
};

const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_INCLUDE_FILES: usize = 64;
const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default, Clone)]
struct OpenSshBlock {
    patterns: Vec<String>,
    hostname: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    identity_file: Option<String>,
    proxy_jump: Option<Vec<String>>,
    forward_agent: Option<bool>,
    keepalive_secs: Option<u64>,
}

pub fn parse_openssh_path(path: &Path) -> ImportReport {
    let mut report = ImportReport::new("OpenSSH (~/.ssh/config)");
    let mut visited = HashSet::new();
    let mut blocks = Vec::new();
    let mut total_bytes = 0usize;
    let mut file_count = 0usize;
    collect_openssh_file(
        path,
        0,
        &mut visited,
        &mut file_count,
        &mut total_bytes,
        &mut blocks,
        &mut report,
    );
    materialize_blocks(&blocks, &mut report);
    report
}

pub fn parse_openssh_bytes(raw: &[u8]) -> ImportReport {
    let mut report = ImportReport::new("OpenSSH (~/.ssh/config)");
    if raw.len() > MAX_TOTAL_BYTES {
        report.push_warning("config", "OpenSSH config exceeds 4 MiB limit.");
        return report;
    }
    let text = decode_text_with_bom(raw);
    let mut blocks = Vec::new();
    parse_lines(
        &text,
        None,
        0,
        &mut HashSet::new(),
        &mut 1,
        &mut 0,
        &mut blocks,
        &mut report,
    );
    materialize_blocks(&blocks, &mut report);
    report
}

fn collect_openssh_file(
    path: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    file_count: &mut usize,
    total_bytes: &mut usize,
    blocks: &mut Vec<OpenSshBlock>,
    report: &mut ImportReport,
) {
    if depth > MAX_INCLUDE_DEPTH {
        report.push_warning(
            path.display().to_string(),
            "Exceeded maximum OpenSSH Include depth (8).",
        );
        return;
    }
    if *file_count >= MAX_INCLUDE_FILES {
        report.push_warning(
            path.display().to_string(),
            "Exceeded maximum OpenSSH Include file limit (64).",
        );
        return;
    }
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let raw = match read_file_bounded(path, MAX_TOTAL_BYTES) {
        Ok(bytes) => bytes,
        Err(err) => {
            report.push_warning(path.display().to_string(), err);
            return;
        }
    };
    *total_bytes = total_bytes.saturating_add(raw.len());
    if *total_bytes > MAX_TOTAL_BYTES {
        report.push_warning(
            path.display().to_string(),
            "Total OpenSSH config bytes exceeded 4 MiB limit.",
        );
        return;
    }
    *file_count += 1;
    let text = decode_text_with_bom(&raw);
    let base_dir = path.parent();
    parse_lines(
        &text,
        base_dir,
        depth,
        visited,
        file_count,
        total_bytes,
        blocks,
        report,
    );
}

#[allow(clippy::too_many_arguments)]
fn parse_lines(
    text: &str,
    base_dir: Option<&Path>,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    file_count: &mut usize,
    total_bytes: &mut usize,
    blocks: &mut Vec<OpenSshBlock>,
    report: &mut ImportReport,
) {
    let mut current: Option<OpenSshBlock> = None;
    let mut in_match = false;

    for raw_line in text.lines() {
        let line = strip_ssh_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = split_ssh_kv(line) else {
            continue;
        };
        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "host" => {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
                in_match = false;
                let patterns = split_ssh_tokens(value);
                if !patterns.is_empty() {
                    current = Some(OpenSshBlock {
                        patterns,
                        ..Default::default()
                    });
                }
            }
            "match" => {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
                in_match = true;
                report.push_warning("Match", "OpenSSH Match block skipped during import.");
            }
            "include" => {
                if let Some(dir) = base_dir {
                    for pattern in split_ssh_tokens(value) {
                        for matched in expand_include_paths(&pattern, dir) {
                            collect_openssh_file(
                                &matched,
                                depth + 1,
                                visited,
                                file_count,
                                total_bytes,
                                blocks,
                                report,
                            );
                        }
                    }
                }
            }
            _ => {
                if in_match {
                    continue;
                }
                let block = current.get_or_insert_with(|| OpenSshBlock {
                    patterns: vec!["*".to_string()],
                    ..Default::default()
                });
                let unquoted = unquote_ssh_value(value);
                match key_lower.as_str() {
                    "hostname" if block.hostname.is_none() => {
                        block.hostname = Some(unquoted);
                    }
                    "port" if block.port.is_none() => {
                        block.port = Some(parse_import_port_str(&unquoted, 22));
                    }
                    "user" if block.user.is_none() => {
                        block.user = Some(unquoted);
                    }
                    "identityfile" if block.identity_file.is_none() => {
                        block.identity_file = Some(expand_tilde(&unquoted));
                    }
                    "proxyjump" if block.proxy_jump.is_none() => {
                        // An explicit empty route prevents a later Host * from supplying a jump.
                        block.proxy_jump = Some(if unquoted.eq_ignore_ascii_case("none") {
                            Vec::new()
                        } else {
                            unquoted
                                .split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .collect()
                        });
                    }
                    "forwardagent" if block.forward_agent.is_none() => {
                        block.forward_agent = Some(unquoted.eq_ignore_ascii_case("yes"));
                    }
                    "serveraliveinterval" if block.keepalive_secs.is_none() => {
                        if let Ok(secs) = unquoted.parse::<u64>() {
                            block.keepalive_secs = Some(secs);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(block) = current {
        blocks.push(block);
    }
}

fn materialize_blocks(blocks: &[OpenSshBlock], report: &mut ImportReport) {
    // Collect concrete host aliases in order of first appearance.
    let mut concrete_order: Vec<String> = Vec::new();
    let mut seen_aliases: HashSet<String> = HashSet::new();

    for block in blocks {
        for pat in &block.patterns {
            if is_concrete_alias(pat) && seen_aliases.insert(pat.clone()) {
                concrete_order.push(pat.clone());
            }
        }
    }

    let default_user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "root".to_string());

    // First pass: resolve each concrete alias's effective properties (first value wins per OpenSSH).
    let mut resolved: HashMap<String, OpenSshBlock> = HashMap::new();
    for alias in &concrete_order {
        let mut eff = OpenSshBlock::default();
        for block in blocks {
            if !host_patterns_match(&block.patterns, alias) {
                continue;
            }
            if eff.hostname.is_none() {
                eff.hostname = block.hostname.clone();
            }
            if eff.port.is_none() {
                eff.port = block.port;
            }
            if eff.user.is_none() {
                eff.user = block.user.clone();
            }
            if eff.identity_file.is_none() {
                eff.identity_file = block.identity_file.clone();
            }
            if eff.proxy_jump.is_none() {
                eff.proxy_jump = block.proxy_jump.clone();
            }
            if eff.forward_agent.is_none() {
                eff.forward_agent = block.forward_agent;
            }
            if eff.keepalive_secs.is_none() {
                eff.keepalive_secs = block.keepalive_secs;
            }
        }
        resolved.insert(alias.clone(), eff);
    }

    for alias in concrete_order.into_iter().take(MAX_IMPORT_HOSTS) {
        let Some(eff) = resolved.get(&alias) else {
            continue;
        };
        let raw_host = eff
            .hostname
            .as_deref()
            .unwrap_or(&alias)
            .replace("%h", &alias);
        let host = raw_host.trim().trim_matches(['[', ']']);
        let user = eff.user.as_deref().unwrap_or(&default_user).trim();
        let port = eff.port.unwrap_or(22);
        if !valid_import_host(host) || !valid_import_user(user) {
            report.push_warning(&alias, "Invalid OpenSSH HostName or User; skipped.");
            report.skipped_count += 1;
            continue;
        }
        let mut ssh = SshHostConfig::new(host, port, user);
        if let Some(key_path) = eff.identity_file.as_ref().filter(|p| !p.is_empty()) {
            ssh.auth = AuthMethod::PrivateKeyFile {
                path: key_path.clone(),
                passphrase: None,
            };
            report.key_reference_count += 1;
        } else {
            ssh.auth = AuthMethod::Agent;
        }
        if let Some(fwd) = eff.forward_agent {
            ssh.forward_agent = fwd;
        }
        if let Some(keepalive) = eff.keepalive_secs {
            ssh.keepalive_secs = keepalive;
        }
        for hop in eff.proxy_jump.iter().flatten() {
            ssh.proxy_jump
                .push(parse_proxy_jump_hop(hop, &resolved, &default_user));
        }
        report.push_host(
            &clean_import_label(&alias),
            None,
            ProtocolConfig::Ssh(ssh),
            vec!["openssh".to_string()],
            Some("Imported from OpenSSH config".to_string()),
        );
    }
}

fn parse_proxy_jump_hop(
    hop: &str,
    resolved: &HashMap<String, OpenSshBlock>,
    default_user: &str,
) -> ProxyJumpSpec {
    let (explicit_user, rest) = hop
        .split_once('@')
        .map_or((None, hop), |(u, r)| (Some(u.trim()), r.trim()));
    let (host_part, explicit_port) = super::common::split_host_port(rest);
    if let Some(target) = resolved.get(&host_part) {
        let hostname = target.hostname.clone().unwrap_or_else(|| host_part.clone());
        let port = explicit_port.or(target.port).unwrap_or(22);
        let username = explicit_user
            .map(str::to_owned)
            .or_else(|| target.user.clone())
            .unwrap_or_else(|| default_user.to_owned());
        return ProxyJumpSpec::Inline {
            hostname,
            port,
            username,
        };
    }
    ProxyJumpSpec::Inline {
        hostname: host_part,
        port: explicit_port.unwrap_or(22),
        username: explicit_user.unwrap_or(default_user).to_owned(),
    }
}

fn is_concrete_alias(pat: &str) -> bool {
    !pat.is_empty() && !pat.starts_with('!') && !pat.contains('*') && !pat.contains('?')
}

fn host_patterns_match(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pat in patterns {
        if let Some(neg) = pat.strip_prefix('!') {
            if wildcard_match(neg, alias) {
                return false;
            }
        } else if wildcard_match(pat, alias) {
            matched = true;
        }
    }
    matched
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_idx, mut match_idx) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn strip_ssh_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn split_ssh_kv(line: &str) -> Option<(&str, &str)> {
    let mut split_at = None;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() || ch == '=' {
            split_at = Some(idx);
            break;
        }
    }
    let idx = split_at?;
    let key = line[..idx].trim();
    let rest = line[idx..].trim_start();
    let value = rest.strip_prefix('=').unwrap_or(rest).trim();
    if key.is_empty() || value.is_empty() {
        None
    } else {
        Some((key, value))
    }
}

fn split_ssh_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in value.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn unquote_ssh_value(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    path.to_owned()
}

fn expand_include_paths(pattern: &str, base_dir: &Path) -> Vec<PathBuf> {
    let expanded = expand_tilde(pattern);
    let path = PathBuf::from(&expanded);
    let full = if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    };
    let Some(file_name) = full.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    if !file_name.contains('*') && !file_name.contains('?') {
        return if full.is_file() {
            vec![full]
        } else {
            Vec::new()
        };
    }
    let Some(parent) = full.parent() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| wildcard_match(file_name, n))
        })
        .collect();
    matches.sort();
    matches
}
