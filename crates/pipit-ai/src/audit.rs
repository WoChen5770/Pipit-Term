use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pipit_core::ai_settings::CommandRisk;
use pipit_core::{SessionId, now_ms};
use serde::{Deserialize, Serialize};

use crate::redact;

const MAX_EVENTS: usize = 1000;
const MAX_AUDIT_FILE_BYTES: u64 = 2 * 1024 * 1024;
static AUDIT_FILE: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandSource {
    Assistant,
    Mcp,
    HeadlessMcp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    version: u32,
    pub timestamp_ms: i64,
    pub source: CommandSource,
    pub session_id: SessionId,
    pub command: String,
    pub risk: CommandRisk,
    pub decision: String,
    pub elapsed_ms: Option<u64>,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_count: Option<usize>,
}

impl AuditEvent {
    pub fn new(
        source: CommandSource,
        session_id: SessionId,
        command: &str,
        risk: CommandRisk,
        decision: &str,
    ) -> Self {
        let sanitized = redact(command).text;
        let command = if risk == CommandRisk::Low {
            sanitized.chars().take(256).collect()
        } else {
            sanitized
                .split_whitespace()
                .next()
                .filter(|token| {
                    token.len() <= 64
                        && token
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                })
                .map_or_else(
                    || "[REDACTED_COMMAND]".into(),
                    |token| format!("{token} […]"),
                )
        };
        Self {
            version: 1,
            timestamp_ms: now_ms(),
            source,
            session_id,
            command,
            risk,
            decision: decision.into(),
            elapsed_ms: None,
            exit_code: None,
            client: None,
            target: None,
            tool: None,
            redacted_count: None,
        }
    }

    pub fn new_mcp_action(
        source: CommandSource,
        session_id: SessionId,
        client: Option<String>,
        target: impl Into<String>,
        tool: impl Into<String>,
        summary: &str,
        risk: CommandRisk,
        decision: &str,
    ) -> Self {
        let redaction = redact(summary);
        let safe_summary: String = redaction.text.chars().take(128).collect();
        let target_raw = target.into();
        let target_redaction = redact(&target_raw);
        let total_redactions = redaction.replacements + target_redaction.replacements;
        Self {
            version: 1,
            timestamp_ms: now_ms(),
            source,
            session_id,
            command: safe_summary,
            risk,
            decision: decision.into(),
            elapsed_ms: None,
            exit_code: None,
            client,
            target: Some(target_redaction.text),
            tool: Some(tool.into()),
            redacted_count: if total_redactions > 0 {
                Some(total_redactions)
            } else {
                None
            },
        }
    }
}

pub struct AuditLog(PathBuf);

impl AuditLog {
    pub fn beside(settings: &Path) -> Self {
        Self(settings.with_file_name("ai-command-audit.jsonl"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Verify that the audit log directory and file can be created and written atomically.
    pub fn verify_writable(&self) -> io::Result<()> {
        let _guard = AUDIT_FILE
            .lock()
            .map_err(|_| io::Error::other("Audit log is busy"))?;
        let directory = self
            .0
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(directory)?;
        let temp = tempfile::NamedTempFile::new_in(directory)?;
        drop(temp);
        Ok(())
    }

    pub fn append(&self, event: AuditEvent, retention_days: u32) -> io::Result<()> {
        let _guard = AUDIT_FILE
            .lock()
            .map_err(|_| io::Error::other("Audit log is busy"))?;
        let mut events = self.read(retention_days)?;
        events.push(event);
        let directory = self
            .0
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        let first = events.len().saturating_sub(MAX_EVENTS);
        for event in &events[first..] {
            serde_json::to_writer(&mut file, event)?;
            file.write_all(b"\n")?;
        }
        file.as_file().sync_all()?;
        file.persist(&self.0).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn list(&self, retention_days: u32) -> io::Result<Vec<AuditEvent>> {
        let _guard = AUDIT_FILE
            .lock()
            .map_err(|_| io::Error::other("Audit log is busy"))?;
        self.read(retention_days)
    }

    fn read(&self, retention_days: u32) -> io::Result<Vec<AuditEvent>> {
        let file = match File::open(&self.0) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let cutoff = now_ms().saturating_sub(i64::from(retention_days.clamp(1, 365)) * 86_400_000);
        let mut events = Vec::new();
        for line in BufReader::new(file.take(MAX_AUDIT_FILE_BYTES))
            .lines()
            .take(MAX_EVENTS + 1)
        {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let Ok(event) = serde_json::from_str::<AuditEvent>(&line) else {
                continue;
            };
            if event.version != 1 {
                continue;
            }
            if event.timestamp_ms >= cutoff {
                events.push(event);
            }
        }
        Ok(events)
    }

    pub fn clear(&self) -> io::Result<()> {
        let _guard = AUDIT_FILE
            .lock()
            .map_err(|_| io::Error::other("Audit log is busy"))?;
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}
