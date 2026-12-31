//! Pure snippet rules shared by the library, controlled editor and terminal adapter.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use zeroize::Zeroize;

use crate::SnippetRecord;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Use 1–32 ASCII characters: start with a letter or _, then letters, digits, _, . or -.")]
pub struct SnippetTriggerError;

pub fn normalize_snippet_trigger(value: &str) -> Result<Option<String>, SnippetTriggerError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let mut bytes = value.bytes();
    if value.len() > 32
        || !bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(SnippetTriggerError);
    }
    Ok(Some(value.to_owned()))
}

fn token_character(ch: char) -> bool {
    !ch.is_whitespace()
        && !matches!(
            ch,
            '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '|' | '&' | ';' | '`'
        )
}

/// Returns a UTF-8 byte range only for a complete token ending exactly at the cursor.
/// Unicode letters belong to the surrounding token, so `中文sout` cannot match `sout`.
pub fn snippet_token_before_cursor(text: &str, cursor: usize) -> Option<Range<usize>> {
    if !text.is_char_boundary(cursor)
        || cursor == 0
        || text[cursor..].chars().next().is_some_and(token_character)
    {
        return None;
    }
    let start = text[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, ch)| token_character(*ch))
        .last()
        .map(|(offset, _)| offset)?;
    Some(start..cursor)
}

/// A read-only, case-sensitive snapshot. Collisions retain records in the Vault and
/// disable only the ambiguous trigger instead of choosing an arbitrary winner.
#[derive(Debug, Default)]
pub struct SnippetTriggerIndex {
    version: u64,
    unique: HashMap<String, SnippetRecord>,
    ambiguous: HashSet<String>,
    source_fingerprint: u64,
    read_epoch: Option<(Arc<AtomicU64>, u64)>,
}

impl SnippetTriggerIndex {
    pub fn build<'a>(version: u64, records: impl IntoIterator<Item = &'a SnippetRecord>) -> Self {
        let mut index = Self::default();
        index.version = version;
        let mut records: Vec<_> = records
            .into_iter()
            .filter(|r| !r.meta.is_deleted())
            .collect();
        records.sort_by_key(|r| r.meta.id);
        let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
        for record in &records {
            let json = zeroize::Zeroizing::new(serde_json::to_vec(record).unwrap_or_default());
            json.hash(&mut fingerprint);
        }
        index.source_fingerprint = fingerprint.finish();
        for record in records {
            let Some(trigger) = record
                .trigger
                .as_deref()
                .and_then(|value| normalize_snippet_trigger(value).ok().flatten())
            else {
                continue;
            };
            if index.ambiguous.contains(&trigger) {
                continue;
            }
            if let Some(mut previous) = index.unique.remove(&trigger) {
                previous.zeroize();
                index.ambiguous.insert(trigger);
            } else {
                index.unique.insert(trigger, record.clone());
            }
        }
        index
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn with_read_epoch(self, epoch: Arc<AtomicU64>) -> Self {
        let observed = epoch.load(Ordering::Acquire);
        self.with_read_epoch_at(epoch, observed)
    }

    /// Use the epoch observed before loading the Vault snapshot, so a mutation
    /// during index construction cannot make older records look current.
    pub fn with_read_epoch_at(mut self, epoch: Arc<AtomicU64>, observed: u64) -> Self {
        self.read_epoch = Some((epoch, observed));
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.read_epoch.as_ref().is_none_or(|(epoch, observed)| {
            observed & 1 == 1 && epoch.load(Ordering::Acquire) == *observed
        })
    }

    /// Only unambiguous triggers in the currently unlocked Vault need prompt tracking.
    pub fn has_active_triggers(&self) -> bool {
        self.is_enabled() && !self.unique.is_empty()
    }

    pub fn same_contents(&self, other: &Self) -> bool {
        self.read_epoch.as_ref().map(|(_, e)| e) == other.read_epoch.as_ref().map(|(_, e)| e)
            && self.source_fingerprint == other.source_fingerprint
            && self.unique == other.unique
            && self.ambiguous == other.ambiguous
    }

    pub fn get(&self, trigger: &str) -> Option<&SnippetRecord> {
        self.is_enabled()
            .then(|| self.unique.get(trigger))
            .flatten()
    }

    pub fn get_by_id(&self, id: uuid::Uuid) -> Option<&SnippetRecord> {
        self.is_enabled()
            .then(|| self.unique.values().find(|record| record.meta.id == id))
            .flatten()
    }

    pub fn prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a SnippetRecord)> + 'a {
        self.unique
            .iter()
            .filter(move |(trigger, _)| self.is_enabled() && trigger.starts_with(prefix))
            .map(|(trigger, record)| (trigger.as_str(), record))
    }

    pub fn match_before_cursor(
        &self,
        text: &str,
        cursor: usize,
    ) -> Option<(Range<usize>, &SnippetRecord)> {
        let range = snippet_token_before_cursor(text, cursor)?;
        Some((range.clone(), self.get(&text[range])?))
    }

    pub fn ambiguous_triggers(&self) -> Vec<&str> {
        if !self.is_enabled() {
            return Vec::new();
        }
        let mut values: Vec<_> = self.ambiguous.iter().map(String::as_str).collect();
        values.sort_unstable();
        values
    }

    pub fn clear(&mut self, version: u64) {
        for (mut trigger, mut record) in self.unique.drain() {
            trigger.zeroize();
            record.zeroize();
        }
        for mut trigger in self.ambiguous.drain() {
            trigger.zeroize();
        }
        self.version = version;
        self.source_fingerprint = std::collections::hash_map::DefaultHasher::new().finish();
    }
}

impl Drop for SnippetTriggerIndex {
    fn drop(&mut self) {
        self.clear(self.version);
    }
}

pub fn is_multiline(text: &str) -> bool {
    text.contains(['\n', '\r'])
}

/// Terminal abbreviation expansion plan decided strictly by placeholder occurrences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalExpansionPlan {
    /// Expand directly inside the terminal without opening any popover or modal.
    /// `cursor_left` is the number of Unicode scalar characters to move left after paste.
    Inline { text: String, cursor_left: usize },
    /// Zero placeholders, multiline, and `send_line_by_line` enabled: open confirmation modal.
    ConfirmLines,
    /// Open the in-terminal parameter popover.
    Popover,
}

fn has_unsafe_terminal_control(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
}

/// Compute how a matched snippet should expand in a terminal session.
///
/// Rules are evaluated on raw placeholder *occurrences* (not deduplicated names):
/// - Any placeholder outside the last line, or `>= 2` occurrences on the last line,
///   always opens `Popover`.
/// - Unsafe control characters always open `Popover`.
/// - Multiline with `send_line_by_line`: `ConfirmLines` when there are 0 occurrences,
///   otherwise `Popover`.
/// - Single occurrence on the last line expands inline (empty if no default, or default
///   value with cursor left at the end of that default) when safe for the shell paste mode.
pub fn terminal_expansion_plan(
    record: &SnippetRecord,
    supports_bracketed_paste: bool,
) -> TerminalExpansionPlan {
    let normalized = record.body.replace("\r\n", "\n").replace('\r', "\n");
    if has_unsafe_terminal_control(&normalized) {
        return TerminalExpansionPlan::Popover;
    }

    let multiline = normalized.contains('\n');
    let last_line_start = normalized
        .rsplit_once('\n')
        .map_or(0, |(prefix, _)| prefix.len() + 1);
    let mut non_last_occurrences = 0usize;
    let mut last_occurrences = Vec::new();
    crate::wave3_types::for_each_snippet_placeholder(&normalized, |range, _name, default| {
        if range.start < last_line_start {
            non_last_occurrences += 1;
        } else {
            last_occurrences.push((range, default));
        }
    });

    if non_last_occurrences > 0 || last_occurrences.len() >= 2 {
        return TerminalExpansionPlan::Popover;
    }

    if last_occurrences.is_empty() {
        if multiline && record.send_line_by_line {
            return TerminalExpansionPlan::ConfirmLines;
        }
        if normalized.contains(['\n', '\t']) && !supports_bracketed_paste {
            return TerminalExpansionPlan::Popover;
        }
        return TerminalExpansionPlan::Inline {
            text: normalized,
            cursor_left: 0,
        };
    }

    if multiline && record.send_line_by_line {
        return TerminalExpansionPlan::Popover;
    }

    let (range, default) = &last_occurrences[0];
    let suffix = &normalized[range.end..];
    let text = format!(
        "{}{}{}",
        &normalized[..range.start],
        default.unwrap_or(""),
        suffix
    );
    if has_unsafe_terminal_control(&text)
        || (text.contains(['\n', '\t']) && !supports_bracketed_paste)
    {
        return TerminalExpansionPlan::Popover;
    }
    TerminalExpansionPlan::Inline {
        text,
        cursor_left: suffix.chars().count(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    Enter,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
            Self::Enter => "\r",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetSendAction {
    Insert,
    SendWhole,
    SendLines,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetSendPlan {
    pub items: Vec<String>,
    pub action: SnippetSendAction,
    pub ending: LineEnding,
}

impl SnippetSendPlan {
    pub fn new(text: &str, action: SnippetSendAction, ending: LineEnding) -> Self {
        let items = if text.is_empty() {
            Vec::new()
        } else if action == SnippetSendAction::Insert {
            vec![text.to_owned()]
        } else {
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            // Remove exactly the trailing sentinel, retaining real internal blank lines.
            let content = normalized.strip_suffix('\n').unwrap_or(&normalized);
            if action == SnippetSendAction::SendLines {
                content
                    .split('\n')
                    .map(|line| format!("{line}{}", ending.as_str()))
                    .collect()
            } else {
                vec![format!(
                    "{}{}",
                    content.replace('\n', ending.as_str()),
                    ending.as_str()
                )]
            }
        };
        Self {
            items,
            action,
            ending,
        }
    }

    /// Editable remainder after transport submission; never includes already submitted items.
    pub fn remaining_text(&self, submitted: usize) -> String {
        self.items
            .iter()
            .skip(submitted)
            .map(|item| {
                if self.action == SnippetSendAction::Insert {
                    item.as_str()
                } else {
                    item.strip_suffix(self.ending.as_str()).unwrap_or(item)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for SnippetSendPlan {
    fn drop(&mut self) {
        self.items.zeroize();
    }
}

pub fn utf16_offset_to_byte(text: &str, offset: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == offset {
            return Some(byte);
        }
        units += ch.len_utf16();
        if units > offset {
            return None;
        }
    }
    (units == offset).then_some(text.len())
}

pub fn byte_offset_to_utf16(text: &str, offset: usize) -> Option<usize> {
    text.is_char_boundary(offset)
        .then(|| text[..offset].encode_utf16().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn snippet(trigger: &str, body: &str) -> SnippetRecord {
        let mut record = SnippetRecord::new("fixture", body);
        record.trigger = Some(trigger.into());
        record
    }

    #[test]
    fn triggers_are_optional_ascii_and_case_sensitive() {
        assert_eq!(normalize_snippet_trigger("  ").unwrap(), None);
        assert_eq!(
            normalize_snippet_trigger(" sout ").unwrap().as_deref(),
            Some("sout")
        );
        for value in ["bad trigger", "1bad", "中文", "a/b", "a!", "é"] {
            assert!(normalize_snippet_trigger(value).is_err(), "{value}");
        }
        assert!(normalize_snippet_trigger(&"a".repeat(32)).is_ok());
        assert!(normalize_snippet_trigger(&"a".repeat(33)).is_err());
        let lower = snippet("sout", "System.out.println()");
        let upper = snippet("Sout", "UPPER");
        let index = SnippetTriggerIndex::build(1, [&lower, &upper]);
        assert_eq!(index.get("sout").unwrap().body, lower.body);
        assert_eq!(index.get("Sout").unwrap().body, upper.body);
    }

    #[test]
    fn exact_token_matching_preserves_surroundings_and_unicode() {
        let record = snippet("sout", "System.out.println()");
        let index = SnippetTriggerIndex::build(1, [&record]);
        for (text, cursor, expected) in [
            ("sout", 4, "System.out.println()"),
            (
                "prefix sout suffix",
                11,
                "prefix System.out.println() suffix",
            ),
            (
                "中文 🐦 sout 后缀",
                "中文 🐦 sout".len(),
                "中文 🐦 System.out.println() 后缀",
            ),
        ] {
            let (range, record) = index.match_before_cursor(text, cursor).unwrap();
            let mut expanded = text.to_owned();
            expanded.replace_range(range, &record.body);
            assert_eq!(expanded, expected);
        }
        for (text, cursor) in [
            ("sou", 3),
            ("xsout", 5),
            ("soutx", 4),
            ("中文sout", 10),
            ("sout.", 5),
            ("sout ", 5),
            ("é", 1),
            ("sout", 99),
            ("/path/sout", 10),
            ("sout/path", 4),
            ("sout\u{fe0f}", 4),
        ] {
            assert!(index.match_before_cursor(text, cursor).is_none(), "{text}");
        }
    }

    #[test]
    fn synchronized_collisions_disable_only_that_trigger_and_lock_clears_index() {
        let first = snippet("sout", "first");
        let second = snippet("sout", "second");
        let mut deleted = snippet("ok", "deleted");
        deleted.meta.mark_deleted(Uuid::nil());
        let good = snippet("ok", "available");
        let mut index = SnippetTriggerIndex::build(7, [&first, &second, &deleted, &good]);
        assert_eq!(index.ambiguous_triggers(), ["sout"]);
        assert!(index.get("sout").is_none());
        assert_eq!(index.get("ok").unwrap().body, "available");
        index.clear(8);
        assert_eq!(index.version(), 8);
        assert!(index.get("ok").is_none());
        assert!(index.ambiguous_triggers().is_empty());
    }

    #[test]
    fn an_intervening_vault_change_cannot_reenable_an_older_snapshot() {
        let epoch = Arc::new(AtomicU64::new(1));
        let old = snippet("sout", "old content");
        let observed = epoch.load(Ordering::Acquire);
        epoch.fetch_add(2, Ordering::AcqRel);
        let stale =
            SnippetTriggerIndex::build(1, [&old]).with_read_epoch_at(epoch.clone(), observed);
        assert!(stale.get("sout").is_none());
        let current = snippet("sout", "current content");
        let rebuilt = SnippetTriggerIndex::build(2, [&current]).with_read_epoch(epoch.clone());
        assert_eq!(rebuilt.get("sout").unwrap().body, "current content");
        epoch.fetch_add(1, Ordering::AcqRel);
        assert!(rebuilt.get("sout").is_none());
        epoch.fetch_add(1, Ordering::AcqRel);
        assert!(rebuilt.get("sout").is_none());
    }

    #[test]
    fn utf16_ranges_do_not_split_surrogates_or_utf8_characters() {
        let text = "中文🐦 sout";
        assert_eq!(utf16_offset_to_byte(text, 3), None);
        let byte = text.len();
        let units = byte_offset_to_utf16(text, byte).unwrap();
        assert_eq!(utf16_offset_to_byte(text, units), Some(byte));
        assert_eq!(byte_offset_to_utf16(text, 1), None);
        assert_eq!(utf16_offset_to_byte(text, 100), None);
    }

    #[test]
    fn delivery_plans_normalize_endings_and_keep_real_blank_lines() {
        for separator in ["\n", "\r\n", "\r"] {
            let text = ["echo one", "", "  echo two", ""].join(separator);
            for ending in [LineEnding::Lf, LineEnding::Crlf, LineEnding::Enter] {
                let plan = SnippetSendPlan::new(&text, SnippetSendAction::SendLines, ending);
                assert_eq!(
                    plan.items,
                    [
                        format!("echo one{}", ending.as_str()),
                        ending.as_str().into(),
                        format!("  echo two{}", ending.as_str())
                    ]
                );
                assert_eq!(plan.remaining_text(1), "\n  echo two");
                assert_eq!(plan.remaining_text(3), "");
                let whole = SnippetSendPlan::new(&text, SnippetSendAction::SendWhole, ending);
                assert_eq!(
                    whole.items,
                    [format!("echo one{e}{e}  echo two{e}", e = ending.as_str())]
                );
            }
            let insert = SnippetSendPlan::new(&text, SnippetSendAction::Insert, LineEnding::Enter);
            assert_eq!(insert.items, [text]);
        }
        assert!(
            SnippetSendPlan::new("", SnippetSendAction::SendLines, LineEnding::Lf)
                .items
                .is_empty()
        );
        assert_eq!(
            SnippetSendPlan::new("a\n\n", SnippetSendAction::SendLines, LineEnding::Enter).items,
            ["a\r", "\r"]
        );
        assert!(!is_multiline("one"));
        assert!(is_multiline("one\r"));
    }

    #[test]
    fn old_records_have_safe_defaults_without_losing_metadata() {
        let record = SnippetRecord::new("legacy", "  echo {{value:ok}}\n");
        let mut json = serde_json::to_value(&record).unwrap();
        for field in [
            "trigger",
            "send_line_by_line",
            "description",
            "usage_notes",
            "language",
        ] {
            json.as_object_mut().unwrap().remove(field);
        }
        let restored: SnippetRecord = serde_json::from_value(json).unwrap();
        assert_eq!(restored, record);
        assert_eq!(restored.parameters(), [("value".into(), Some("ok".into()))]);
        assert_eq!(restored.meta, record.meta);
    }

    #[test]
    fn terminal_expansion_plan_covers_occurrences_defaults_multiline_and_safety() {
        let plan = |body: &str, line_by_line: bool, bp: bool| {
            let mut record = SnippetRecord::new("test", body);
            record.send_line_by_line = line_by_line;
            terminal_expansion_plan(&record, bp)
        };

        // Single line, 0 placeholders
        assert_eq!(
            plan("docker ps", false, false),
            TerminalExpansionPlan::Inline {
                text: "docker ps".into(),
                cursor_left: 0
            }
        );

        // Single line, 1 placeholder at end (no default / with default)
        assert_eq!(
            plan("docker logs {{name}}", false, false),
            TerminalExpansionPlan::Inline {
                text: "docker logs ".into(),
                cursor_left: 0
            }
        );
        assert_eq!(
            plan("docker logs {{name:web}}", false, false),
            TerminalExpansionPlan::Inline {
                text: "docker logs web".into(),
                cursor_left: 0
            }
        );

        // Single line, 1 placeholder in the middle (no default / with default, Unicode suffix)
        assert_eq!(
            plan("grep {{pat}} app.log", false, false),
            TerminalExpansionPlan::Inline {
                text: "grep  app.log".into(),
                cursor_left: 8
            }
        );
        assert_eq!(
            plan("grep {{pat:error}} app.log", false, false),
            TerminalExpansionPlan::Inline {
                text: "grep error app.log".into(),
                cursor_left: 8
            }
        );
        assert_eq!(
            plan("echo {{msg}} 中文", false, false),
            TerminalExpansionPlan::Inline {
                text: "echo  中文".into(),
                cursor_left: 3
            }
        );
        assert_eq!(
            plan("echo {{msg:嗨}} 🐦!", false, false),
            TerminalExpansionPlan::Inline {
                text: "echo 嗨 🐦!".into(),
                cursor_left: 3
            }
        );

        // Repeated same placeholder name -> 2 occurrences -> Popover
        assert_eq!(
            plan("cp {{file}} {{file}}.bak", false, true),
            TerminalExpansionPlan::Popover
        );

        // Two distinct placeholders -> Popover
        assert_eq!(
            plan("scp {{src}} {{dst}}", false, true),
            TerminalExpansionPlan::Popover
        );

        // Multiline with placeholder on non-last line -> Popover
        assert_eq!(
            plan("cd {{dir}}\nls -la", false, true),
            TerminalExpansionPlan::Popover
        );
        assert_eq!(
            plan("echo {{x}}\n", false, true),
            TerminalExpansionPlan::Popover
        );

        // Multiline with 2 placeholders on last line -> Popover
        assert_eq!(
            plan("set -e\ncp {{a}} {{b}}", false, true),
            TerminalExpansionPlan::Popover
        );

        // Multiline with 0 or 1 placeholder on last line (bracketed paste on vs off)
        assert_eq!(
            plan("set -e\r\nls -la", false, true),
            TerminalExpansionPlan::Inline {
                text: "set -e\nls -la".into(),
                cursor_left: 0
            }
        );
        assert_eq!(
            plan("set -e\nls -la", false, false),
            TerminalExpansionPlan::Popover
        );
        assert_eq!(
            plan("set -e\ngrep {{pat:ok}} app.log", false, true),
            TerminalExpansionPlan::Inline {
                text: "set -e\ngrep ok app.log".into(),
                cursor_left: 8
            }
        );
        assert_eq!(
            plan("set -e\ngrep {{pat:ok}} app.log", false, false),
            TerminalExpansionPlan::Popover
        );

        // Multiline with send_line_by_line
        assert_eq!(
            plan("echo 1\necho 2", true, false),
            TerminalExpansionPlan::ConfirmLines
        );
        assert_eq!(
            plan("echo 1\necho 2", true, true),
            TerminalExpansionPlan::ConfirmLines
        );
        assert_eq!(
            plan("echo 1\necho {{msg}}", true, true),
            TerminalExpansionPlan::Popover
        );

        // Unsafe control characters & tab without bracketed paste
        assert_eq!(
            plan("echo hi\x03", false, true),
            TerminalExpansionPlan::Popover
        );
        assert_eq!(
            plan("echo {{x:a\x03b}}", false, true),
            TerminalExpansionPlan::Popover
        );
        assert_eq!(
            plan("echo\t{{x}}", false, false),
            TerminalExpansionPlan::Popover
        );
        assert_eq!(
            plan("echo\t{{x}}", false, true),
            TerminalExpansionPlan::Inline {
                text: "echo\t".into(),
                cursor_left: 0
            }
        );
    }
}
