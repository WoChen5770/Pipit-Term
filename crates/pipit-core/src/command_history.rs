//! Confirmed local command events and deterministic suggestions; no platform or I/O types.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{SecretText, SnippetTriggerIndex, snippet_token_before_cursor};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryScope {
    pub vault_id: Uuid,
    pub host_id: Uuid,
    pub protocol: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
}

impl HistoryScope {
    /// A temporary connection or an unknown actual account has no persistent identity.
    pub fn ssh(
        vault_id: Uuid,
        host_id: Option<Uuid>,
        hostname: &str,
        port: u16,
        username: &str,
    ) -> Option<Self> {
        let hostname = hostname.trim().trim_end_matches('.').to_lowercase();
        let hostname = hostname
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .map(|address| address.to_string())
            .unwrap_or(hostname);
        if hostname.is_empty() || username.is_empty() || port == 0 {
            return None;
        }
        Some(Self {
            vault_id,
            host_id: host_id.filter(|id| !id.is_nil())?,
            protocol: "SSH".into(),
            hostname,
            port,
            username: username.into(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubmissionId {
    pub attempt_id: Uuid,
    pub prompt_generation: u64,
    pub sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingAnchor {
    pub segment_id: Uuid,
    pub offset_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEvent {
    pub id: SubmissionId,
    pub scope: HistoryScope,
    pub command: SecretText,
    pub submitted_ms: u64,
    pub exit_code: Option<i32>,
    pub recording: Option<RecordingAnchor>,
    #[serde(default)]
    pub session_summary: Option<crate::session_history::HistorySessionSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetUsage {
    pub vault_id: Uuid,
    pub snippet_id: Uuid,
    pub count: u64,
    pub last_used_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommandHistoryData {
    pub events: Vec<CommandEvent>,
    pub snippet_usage: Vec<SnippetUsage>,
    #[serde(default)]
    pub tombstones: Vec<HistoryTombstone>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HistoryTombstone {
    Command {
        scope: HistoryScope,
        digest: String,
        until_ms: u64,
    },
    Attempt(Uuid),
    Session(Uuid),
    Host {
        host_id: Uuid,
        until_ms: u64,
    },
    All {
        until_ms: u64,
    },
}

pub fn command_digest(command: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(command.as_bytes()))
}

impl HistoryTombstone {
    pub fn rejects(&self, event: &CommandEvent) -> bool {
        match self {
            Self::Command {
                scope,
                digest,
                until_ms,
            } => {
                &event.scope == scope
                    && event.submitted_ms <= *until_ms
                    && command_digest(event.command.expose()) == *digest
            }
            Self::Attempt(id) => event.id.attempt_id == *id,
            Self::Session(id) => event.id.attempt_id == *id,
            Self::Host { host_id, until_ms } => {
                event.scope.host_id == *host_id && event.submitted_ms <= *until_ms
            }
            Self::All { until_ms } => event.submitted_ms <= *until_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRetention {
    pub max_events_per_scope: usize,
    /// Zero means no age expiration. Count and encrypted file size remain bounded.
    pub max_age_days: u32,
}

impl Default for HistoryRetention {
    fn default() -> Self {
        Self {
            max_events_per_scope: 5_000,
            max_age_days: 180,
        }
    }
}

impl CommandHistoryData {
    pub fn append(&mut self, event: CommandEvent) -> bool {
        if !safe_command(event.command.expose())
            || self.events.iter().any(|previous| previous.id == event.id)
            || self
                .tombstones
                .iter()
                .any(|tombstone| tombstone.rejects(&event))
        {
            return false;
        }
        self.events.push(event);
        true
    }

    pub fn use_snippet(&mut self, vault_id: Uuid, snippet_id: Uuid, time_ms: u64) {
        if let Some(usage) = self
            .snippet_usage
            .iter_mut()
            .find(|u| u.vault_id == vault_id && u.snippet_id == snippet_id)
        {
            usage.count = usage.count.saturating_add(1);
            usage.last_used_ms = usage.last_used_ms.max(time_ms);
        } else {
            self.snippet_usage.push(SnippetUsage {
                vault_id,
                snippet_id,
                count: 1,
                last_used_ms: time_ms,
            });
        }
    }

    pub fn retain(&mut self, now_ms: u64, policy: HistoryRetention) -> bool {
        let before = self.events.len();
        let cutoff = now_ms.saturating_sub(u64::from(policy.max_age_days) * 86_400_000);
        self.events.sort_by(|a, b| {
            b.submitted_ms.cmp(&a.submitted_ms).then_with(|| {
                (a.id.attempt_id, a.id.prompt_generation, a.id.sequence).cmp(&(
                    b.id.attempt_id,
                    b.id.prompt_generation,
                    b.id.sequence,
                ))
            })
        });
        let mut counts = HashMap::new();
        self.events.retain(|event| {
            let count = counts.entry(event.scope.clone()).or_insert(0usize);
            *count += 1;
            (policy.max_age_days == 0 || event.submitted_ms >= cutoff)
                && *count <= policy.max_events_per_scope.clamp(1, 50_000)
        });
        before != self.events.len()
    }
}

/// Conservative filter before storage or counting. It is deliberately not a secret detector guarantee.
pub fn safe_command(command: &str) -> bool {
    if command.trim().is_empty() || command.len() > 8192 || command.chars().any(char::is_control) {
        return false;
    }
    let lower = command.to_ascii_lowercase();
    if lower.contains("-----begin ")
        || (lower.contains("://") && lower.contains('@'))
        || lower.contains("bearer ")
    {
        return false;
    }
    let sensitive = [
        "password",
        "passwd",
        "passphrase",
        "token",
        "secret",
        "api_key",
        "api-key",
        "apikey",
        "authorization",
        "credential",
        "otp",
        "private_key",
        "private-key",
    ];
    let token_prefixes = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "sk-ant-",
        "sk-proj-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
        "aiza",
        "akia",
        "asia",
    ];
    let mut words = lower.split_whitespace();
    let first = words.next().unwrap_or("");
    let base_prog = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let inline_p_secret = matches!(
        base_prog,
        "mysql" | "mariadb" | "mysqldump" | "mysqladmin" | "7z" | "7za" | "zip" | "unzip"
    );
    let is_redis_cli = base_prog == "redis-cli";
    for word in std::iter::once(first).chain(words) {
        let stripped = word.trim_matches(|c| matches!(c, '\'' | '"' | ',' | ';' | '=' | ':'));
        if sensitive.iter().any(|name| word.contains(name))
            || matches!(word, "-p" | "-pw" | "--user" | "-u" | "--header" | "-h")
            || token_prefixes
                .iter()
                .any(|prefix| stripped.starts_with(prefix))
            || (stripped.starts_with("eyj")
                && stripped.len() >= 30
                && stripped.matches('.').count() == 2)
            || (inline_p_secret
                && word.starts_with("-p")
                && word.len() > 2
                && !word.starts_with("--"))
            || (is_redis_cli
                && (word == "-a"
                    || (word.starts_with("-a") && word.len() > 2 && !word.starts_with("--"))
                    || word.starts_with("--pass")))
        {
            return false;
        }
    }
    true
}

/// Epoch-checked immutable data; an old handle cannot read after lock, cleanup or a mutation.
#[derive(Debug, Clone)]
pub struct HistorySnapshot {
    data: Arc<CommandHistoryData>,
    epoch: Arc<AtomicU64>,
    observed: u64,
    vault_epoch: Arc<AtomicU64>,
    vault_observed: u64,
}

impl HistorySnapshot {
    pub fn new(
        data: CommandHistoryData,
        epoch: Arc<AtomicU64>,
        vault_epoch: Arc<AtomicU64>,
    ) -> Self {
        let observed = epoch.load(Ordering::Acquire);
        let vault_observed = vault_epoch.load(Ordering::Acquire);
        Self {
            data: Arc::new(data),
            epoch,
            observed,
            vault_epoch,
            vault_observed,
        }
    }

    pub fn is_current(&self) -> bool {
        self.observed & 1 == 1
            && self.vault_observed & 1 == 1
            && self.epoch.load(Ordering::Acquire) == self.observed
            && self.vault_epoch.load(Ordering::Acquire) == self.vault_observed
    }

    pub fn version(&self) -> u64 {
        self.observed
    }

    pub fn events(&self) -> &[CommandEvent] {
        if self.is_current() {
            &self.data.events
        } else {
            &[]
        }
    }

    pub fn snippet_usage(&self) -> &[SnippetUsage] {
        if self.is_current() {
            &self.data.snippet_usage
        } else {
            &[]
        }
    }

    pub fn session_removed(&self, id: Uuid) -> bool {
        self.is_current()
            && self.data.tombstones.iter().any(
                |tombstone| matches!(tombstone,HistoryTombstone::Session(attempt)if *attempt==id),
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestionSource {
    Snippet {
        id: Uuid,
        revision: u64,
        trigger: String,
        staged: bool,
    },
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSuggestion {
    pub source: SuggestionSource,
    pub text: SecretText,
    pub range: Range<usize>,
    pub count: u64,
    pub last_used_ms: u64,
    pub exact: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SuggestionSnapshot {
    pub candidates: Vec<CommandSuggestion>,
    pub snippet_version: u64,
    pub history_version: u64,
}

impl SuggestionSnapshot {
    pub fn ghost_suffix<'a>(&'a self, line: &str) -> Option<&'a str> {
        if self.candidates.len() != 1 || self.candidates[0].source != SuggestionSource::History {
            return None;
        }
        self.candidates[0]
            .text
            .expose()
            .strip_prefix(line)
            .filter(|suffix| !suffix.is_empty())
    }
}

pub struct SuggestionQuery<'a> {
    pub vault_id: Uuid,
    pub scope: Option<&'a HistoryScope>,
    pub text: &'a str,
    pub cursor: usize,
    pub limit: usize,
}

/// A compound/middle-edited line must never be replaced by an entire history command.
pub fn safe_history_prefix(text: &str, cursor: usize) -> bool {
    cursor == text.len()
        && !text.is_empty()
        && !text
            .chars()
            .any(|ch| ch.is_control() || ";&|`()<>{}".contains(ch))
}

pub fn query_suggestions(
    query: SuggestionQuery<'_>,
    snippets: &SnippetTriggerIndex,
    history: Option<&HistorySnapshot>,
) -> SuggestionSnapshot {
    let mut result = SuggestionSnapshot {
        snippet_version: snippets.version(),
        history_version: history.map_or(0, HistorySnapshot::version),
        ..Default::default()
    };
    if !snippets.is_enabled() || !query.text.is_char_boundary(query.cursor) {
        return result;
    }
    let usage = history.map_or(&[][..], HistorySnapshot::snippet_usage);
    let token = snippet_token_before_cursor(query.text, query.cursor);
    let exact = token
        .as_ref()
        .and_then(|range| snippets.get(&query.text[range.clone()]));
    let mut snippet_candidates = Vec::new();
    if let Some(range) = &token {
        let prefix = &query.text[range.clone()];
        if prefix.chars().count() >= 2 || exact.is_some() {
            for (trigger, snippet) in snippets.prefix(prefix) {
                let text = snippet.render(&[]);
                let stats = usage
                    .iter()
                    .find(|u| u.vault_id == query.vault_id && u.snippet_id == snippet.meta.id);
                let staged = crate::is_multiline(&text)
                    || text.chars().any(char::is_control)
                    || snippet
                        .parameters()
                        .iter()
                        .any(|(_, default)| default.is_none());
                snippet_candidates.push(CommandSuggestion {
                    source: SuggestionSource::Snippet {
                        id: snippet.meta.id,
                        revision: snippet.meta.revision,
                        trigger: trigger.into(),
                        staged,
                    },
                    text: SecretText::new(text),
                    range: range.clone(),
                    count: stats.map_or(0, |u| u.count),
                    last_used_ms: stats.map_or(0, |u| u.last_used_ms),
                    exact: trigger == prefix,
                });
            }
        }
    }
    snippet_candidates.sort_by(|a, b| {
        b.exact
            .cmp(&a.exact)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| b.last_used_ms.cmp(&a.last_used_ms))
            .then_with(|| {
                let trigger = |candidate: &CommandSuggestion| match &candidate.source {
                    SuggestionSource::Snippet { trigger, .. } => trigger.clone(),
                    _ => String::new(),
                };
                trigger(a).cmp(&trigger(b))
            })
    });
    let whole_exact = token
        .as_ref()
        .is_some_and(|range| range.start == 0 && range.end == query.text.len());
    let family = exact
        .filter(|record| {
            whole_exact && record.parameters().is_empty() && !crate::is_multiline(&record.body)
        })
        .map(|record| record.render(&[]));
    let mut commands: HashMap<String, (u64, u64)> = HashMap::new();
    if safe_history_prefix(query.text, query.cursor)
        && (query.text.chars().count() >= 2 || family.is_some())
    {
        if let Some(scope) = query.scope {
            for event in history
                .map_or(&[][..], HistorySnapshot::events)
                .iter()
                .filter(|event| &event.scope == scope)
            {
                let text = event.command.expose();
                let matches = if let Some(body) = &family {
                    text.strip_prefix(body).is_some_and(|rest| {
                        rest.is_empty()
                            || body.ends_with(char::is_whitespace)
                            || rest.starts_with(char::is_whitespace)
                    })
                } else {
                    text.starts_with(query.text)
                };
                if matches
                    && text != query.text
                    && !snippet_candidates
                        .iter()
                        .any(|candidate| candidate.text.expose() == text)
                {
                    let value = commands.entry(text.to_owned()).or_default();
                    value.0 += 1;
                    value.1 = value.1.max(event.submitted_ms);
                }
            }
        }
    }
    let mut history_candidates: Vec<_> = commands
        .into_iter()
        .map(|(text, (count, last_used_ms))| CommandSuggestion {
            source: SuggestionSource::History,
            text: SecretText::new(text),
            range: 0..query.cursor,
            count,
            last_used_ms,
            exact: false,
        })
        .collect();
    history_candidates.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.last_used_ms.cmp(&a.last_used_ms))
            .then_with(|| a.text.expose().cmp(b.text.expose()))
    });
    let limit = query.limit.clamp(1, 32);
    // Preserve at least two history positions when both groups have matches.
    let snippet_limit = if history_candidates.is_empty() {
        limit
    } else {
        limit.saturating_sub(history_candidates.len().min(2)).max(1)
    };
    snippet_candidates.truncate(snippet_limit);
    history_candidates.truncate(limit.saturating_sub(snippet_candidates.len()));
    result.candidates.extend(snippet_candidates);
    result.candidates.extend(history_candidates);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SnippetRecord;

    fn scope(host: Uuid) -> HistoryScope {
        HistoryScope::ssh(Uuid::nil(), Some(host), "Example.COM.", 22, "root").unwrap()
    }
    fn event(scope: &HistoryScope, command: &str, sequence: u64, time: u64) -> CommandEvent {
        CommandEvent {
            id: SubmissionId {
                attempt_id: Uuid::nil(),
                prompt_generation: 1,
                sequence,
            },
            scope: scope.clone(),
            command: SecretText::new(command),
            submitted_ms: time,
            exit_code: None,
            recording: None,
            session_summary: None,
        }
    }
    fn fixture() -> (HistoryScope, SnippetTriggerIndex, HistorySnapshot) {
        let scope = scope(Uuid::new_v4());
        let mut data = CommandHistoryData::default();
        let mut records = Vec::new();
        for (i, (trigger, body, count)) in [
            ("doc", "docker compose logs --f", 32),
            ("docp", "docker compose ps", 47),
            ("docr", "docker compose restart", 12),
        ]
        .into_iter()
        .enumerate()
        {
            let mut record = SnippetRecord::new(trigger, body);
            record.trigger = Some(trigger.into());
            data.snippet_usage.push(SnippetUsage {
                vault_id: scope.vault_id,
                snippet_id: record.meta.id,
                count,
                last_used_ms: i as u64,
            });
            records.push(record);
        }
        for n in 0..26 {
            data.append(event(&scope, "docker compose logs --f nginx", n, n));
        }
        for n in 26..44 {
            data.append(event(&scope, "docker compose logs --f xray", n, n));
        }
        data.append(event(&scope, "docker compose logs --foo excluded", 44, 45));
        data.append(event(&scope, "docker compose ps", 45, 45));
        let mut other = scope.clone();
        other.host_id = Uuid::new_v4();
        data.append(event(&other, "docker compose logs --f jellyfin", 46, 100));
        let index = SnippetTriggerIndex::build(1, &records);
        let snapshot = HistorySnapshot::new(
            data,
            Arc::new(AtomicU64::new(1)),
            Arc::new(AtomicU64::new(1)),
        );
        (scope, index, snapshot)
    }
    #[test]
    fn exact_family_partial_prefix_and_ghost_are_distinct() {
        let (scope, index, history) = fixture();
        let query = |text: &str| {
            query_suggestions(
                SuggestionQuery {
                    vault_id: scope.vault_id,
                    scope: Some(&scope),
                    text,
                    cursor: text.len(),
                    limit: 8,
                },
                &index,
                Some(&history),
            )
        };
        let partial = query("do");
        let trigger = |c: &CommandSuggestion| match &c.source {
            SuggestionSource::Snippet { trigger, .. } => trigger.clone(),
            _ => "history".into(),
        };
        assert_eq!(
            partial
                .candidates
                .iter()
                .take(3)
                .map(trigger)
                .collect::<Vec<_>>(),
            ["docp", "doc", "docr"]
        );
        let exact = query("doc");
        assert_eq!(
            exact
                .candidates
                .iter()
                .take(3)
                .map(trigger)
                .collect::<Vec<_>>(),
            ["doc", "docp", "docr"]
        );
        assert_eq!(exact.candidates.len(), 5);
        assert_eq!(exact.candidates[3].count, 26);
        assert!(exact.candidates[3].text.expose().ends_with("nginx"));
        let prefix = "docker compose logs --f x";
        assert_eq!(query(prefix).ghost_suffix(prefix), Some("ray"));
        assert!(query("docker compose logs --f nginx").candidates.is_empty());
        assert!(
            query("echo a; doc")
                .candidates
                .iter()
                .all(|c| c.source != SuggestionSource::History)
        );
    }
    #[test]
    fn identities_submissions_retention_and_revocation_are_independent() {
        let a = scope(Uuid::new_v4());
        let mut account = a.clone();
        account.username = "other".into();
        let mut target = a.clone();
        target.hostname = "changed".into();
        let mut vault = a.clone();
        vault.vault_id = Uuid::new_v4();
        assert_ne!(a, account);
        assert_ne!(a, target);
        assert_ne!(a, vault);
        assert!(HistoryScope::ssh(a.vault_id, None, "example.com", 22, "root").is_none());
        let mut data = CommandHistoryData::default();
        assert!(data.append(event(&a, "echo one", 1, 1)));
        assert!(!data.append(event(&a, "echo modified duplicate", 1, 2)));
        assert!(data.append(event(&a, "echo two", 2, 2)));
        assert!(data.append(event(&account, "echo three", 3, 3)));
        data.retain(
            3,
            HistoryRetention {
                max_events_per_scope: 1,
                max_age_days: 0,
            },
        );
        assert_eq!(data.events.len(), 2);
        let epoch = Arc::new(AtomicU64::new(1));
        let snapshot = HistorySnapshot::new(data, epoch.clone(), Arc::new(AtomicU64::new(1)));
        assert_eq!(snapshot.events().len(), 2);
        epoch.store(3, Ordering::Release);
        assert!(snapshot.events().is_empty());
    }
    #[test]
    fn sensitive_data_is_rejected_before_counting() {
        for command in [
            "",
            "sudo --password=123",
            "TOKEN=x curl site",
            "curl -H 'Authorization: Bearer x'",
            "mysql -psecret",
            "sshpass -p x",
            "echo hello\nnext",
            "curl https://user:pass@host",
        ] {
            assert!(!safe_command(command), "{command}");
        }
        assert!(safe_command("docker compose logs --f nginx"));
        assert!(safe_command("printf '中文'"));
    }
}
