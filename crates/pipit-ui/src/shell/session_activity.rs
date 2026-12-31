use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::session_history::{
    ConnectionAttempt, RecordingAvailability, TimelineEntry, TimelineState,
};
use pipit_core::{ResolvedLanguage, SessionEvent, SessionId, SessionKind, SessionState};
use pipit_terminal::TerminalSession;
use pipit_transport::{SshStage, TransferState};
use pipit_ui_controls::Button;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::drawers::RightRailTool;
use super::{ActiveModal, AppShell};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::{session_state_label, tr};
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, modal_header_title, modal_shell,
    protocol_badge, segmented_option, segmented_shell, small_switch, status_chip, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

pub(super) fn localize_activity_error(lang: ResolvedLanguage, error: &str) -> String {
    match error {
        "Connection history cleanup index is full" => tr(
            lang,
            "Connection history cleanup index is full",
            "连接历史清理索引已满",
        )
        .into(),
        "unsupported connection history version" => tr(
            lang,
            "Unsupported connection history version",
            "不支持的连接历史版本",
        )
        .into(),
        other => other.to_owned(),
    }
}

const LOG_VERSION: u32 = 1;
const LOG_LIMIT: usize = 256;
const REPORT_LIMIT: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    Ended,
    Failed,
    Disconnected,
    Cancelled,
}

impl Outcome {
    fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Ended => tr(lang, "Ended", "已结束"),
            Self::Failed => tr(lang, "Failed", "失败"),
            Self::Disconnected => tr(lang, "Disconnected", "已断线"),
            Self::Cancelled => tr(lang, "Cancelled", "已取消"),
        }
    }
}

/// Map a connection outcome onto an Obsidian Aurora `status_chip` state.
fn outcome_chip(outcome: Outcome) -> StatusChip {
    match outcome {
        Outcome::Ended => StatusChip::Ok,
        Outcome::Failed => StatusChip::Error,
        Outcome::Disconnected => StatusChip::Warn,
        Outcome::Cancelled => StatusChip::Neutral,
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Phase {
    Configuration,
    Dial,
    Forward,
    HostIdentity,
    Authentication,
    Shell,
    FileSubsystem,
}

impl Phase {
    fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Configuration => tr(lang, "Configuration", "配置"),
            Self::Dial => tr(lang, "Network connection", "网络连接"),
            Self::Forward => tr(lang, "Jump-host forwarding", "跳板转发"),
            Self::HostIdentity => tr(lang, "Host identity", "主机身份验证"),
            Self::Authentication => tr(lang, "Authentication", "认证"),
            Self::Shell => tr(lang, "Interactive shell", "终端通道"),
            Self::FileSubsystem => tr(lang, "File subsystem", "文件子系统"),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct ConnectionLog {
    event_id: Uuid,
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    destination_fingerprint: Option<String>,
    session: SessionId,
    title: String,
    protocol: String,
    profile: Option<Uuid>,
    start_ms: u64,
    end_ms: u64,
    elapsed_ms: u64,
    outcome: Outcome,
    failure_stage: Option<Phase>,
}

struct SessionIdentity {
    title: String,
    protocol: String,
    profile: Option<Uuid>,
    destination_fingerprint: Option<String>,
}

struct OpenAttempt {
    identity: ConnectionAttempt,
    started: Instant,
    start_ms: u64,
    opened: bool,
    stage: Option<Phase>,
}

impl OpenAttempt {
    fn new(opened: bool, generation: u64) -> Self {
        Self {
            identity: ConnectionAttempt {
                id: Uuid::new_v4(),
                generation,
            },
            started: Instant::now(),
            start_ms: timestamp_ms(),
            opened,
            stage: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct History {
    version: u32,
    entries: VecDeque<ConnectionLog>,
    #[serde(default)]
    deleted: HashSet<Uuid>,
}

pub(super) struct SessionActivity {
    path: PathBuf,
    history: History,
    write_error: Option<String>,
    writable: bool,
    identities: HashMap<SessionId, SessionIdentity>,
    attempts: HashMap<SessionId, OpenAttempt>,
    generations: HashMap<SessionId, u64>,
    view_logs: bool,
    protocol: Option<String>,
    failures_only: bool,
    selected: HashSet<Uuid>,
    ephemeral: HashSet<SessionId>,
}

impl SessionActivity {
    pub(super) fn show_logs(&mut self) {
        self.view_logs = true;
    }

    pub(super) fn last_connection_ms(&self, id: Uuid) -> Option<u64> {
        self.history
            .entries
            .iter()
            .filter(|entry| {
                entry.profile == Some(id)
                    && matches!(entry.outcome, Outcome::Ended | Outcome::Disconnected)
            })
            .map(|entry| entry.start_ms)
            .max()
    }

    pub(super) fn open(path: PathBuf) -> Self {
        let loaded = read_history(&path);
        let error = loaded.as_ref().err().map(ToString::to_string);
        Self {
            path,
            history: loaded.unwrap_or_else(|_| History {
                version: LOG_VERSION,
                entries: VecDeque::new(),
                deleted: HashSet::new(),
            }),
            writable: error.is_none(),
            write_error: error,
            identities: HashMap::new(),
            attempts: HashMap::new(),
            generations: HashMap::new(),
            view_logs: false,
            protocol: None,
            failures_only: false,
            selected: HashSet::new(),
            ephemeral: HashSet::new(),
        }
    }

    pub(super) fn handle(&mut self, event: &SessionEvent) {
        if let SessionEvent::Registered(metadata) = event
            && metadata.ephemeral
        {
            self.ephemeral.insert(metadata.id);
            return;
        }
        let id = match event {
            SessionEvent::Registered(metadata) | SessionEvent::MetadataUpdated(metadata) => {
                metadata.id
            }
            SessionEvent::StateChanged { id, .. } | SessionEvent::Closed { id } => *id,
        };
        if self.ephemeral.contains(&id) {
            if matches!(event, SessionEvent::Closed { .. }) {
                self.ephemeral.remove(&id);
            }
            return;
        }
        match event {
            SessionEvent::Registered(metadata) => {
                self.identities.insert(
                    metadata.id,
                    SessionIdentity {
                        title: metadata
                            .title
                            .chars()
                            .filter(|ch| !ch.is_control())
                            .take(120)
                            .collect(),
                        protocol: metadata.protocol_label.clone(),
                        profile: metadata
                            .destination
                            .as_ref()
                            .and_then(|destination| destination.host_profile_id),
                        destination_fingerprint: metadata.destination.as_ref().map(|destination| {
                            pipit_core::session_history::destination_fingerprint(
                                &metadata.protocol_label,
                                metadata
                                    .destination_identity
                                    .as_deref()
                                    .unwrap_or(&destination.address),
                            )
                        }),
                    },
                );
                if metadata.state.is_active() {
                    self.begin(metadata.id, metadata.state == SessionState::Running);
                }
            }
            SessionEvent::StateChanged {
                id,
                state: SessionState::Connecting,
            } => {
                if self.attempts.get(id).is_some_and(|attempt| attempt.opened) {
                    self.finish(*id, Outcome::Ended);
                }
                self.begin(*id, false);
            }
            SessionEvent::StateChanged {
                id,
                state: SessionState::Running,
            } => {
                self.begin(*id, true);
                if let Some(attempt) = self.attempts.get_mut(id) {
                    attempt.opened = true;
                }
            }
            SessionEvent::StateChanged {
                id,
                state: SessionState::Disconnected { reason },
            } => {
                let outcome = match reason.as_deref() {
                    Some(
                        "Connection canceled" | "Workspace locked" | "连接已取消" | "工作台已锁定",
                    ) => Outcome::Cancelled,
                    _ if self.attempts.get(id).is_some_and(|attempt| attempt.opened) => {
                        Outcome::Disconnected
                    }
                    _ => Outcome::Failed,
                };
                self.finish(*id, outcome);
            }
            SessionEvent::StateChanged {
                id,
                state: SessionState::Exited { .. },
            } => {
                let outcome = if self.attempts.get(id).is_some_and(|attempt| attempt.opened) {
                    Outcome::Ended
                } else {
                    Outcome::Cancelled
                };
                self.finish(*id, outcome);
            }
            SessionEvent::Closed { id } => {
                self.finish(*id, Outcome::Ended);
                self.identities.remove(id);
            }
            SessionEvent::MetadataUpdated(metadata) => {
                if metadata.protocol_label == "ADB"
                    && let Some(identity) = self.identities.get_mut(&metadata.id)
                    && let Some(target) = metadata.destination_identity.as_deref()
                {
                    identity.destination_fingerprint = Some(
                        pipit_core::session_history::destination_fingerprint("ADB", target),
                    );
                }
            }
        }
    }

    fn begin(&mut self, session: SessionId, opened: bool) {
        if self.attempts.contains_key(&session) {
            return;
        }
        let generation = self.generations.entry(session).or_default();
        *generation = generation.saturating_add(1);
        self.attempts
            .insert(session, OpenAttempt::new(opened, *generation));
    }

    pub(super) fn current_attempt(&self, session: SessionId) -> Option<ConnectionAttempt> {
        self.attempts.get(&session).map(|attempt| attempt.identity)
    }

    pub(super) fn destination_fingerprint(&self, attempt: Uuid) -> Option<String> {
        self.attempts
            .iter()
            .find(|(_, open)| open.identity.id == attempt)
            .and_then(|(session, _)| self.identities.get(session))
            .and_then(|identity| identity.destination_fingerprint.clone())
            .or_else(|| {
                self.history
                    .entries
                    .iter()
                    .find(|log| log.event_id == attempt)
                    .and_then(|log| log.destination_fingerprint.clone())
            })
    }

    pub(super) fn timeline_entries(&self) -> Vec<TimelineEntry> {
        let mut entries: Vec<_> = self
            .history
            .entries
            .iter()
            .map(|log| TimelineEntry {
                attempt: ConnectionAttempt {
                    id: log.event_id,
                    generation: log.generation,
                },
                session: log.session,
                host_id: log.profile,
                title: log.title.clone(),
                protocol: log.protocol.clone(),
                address: String::new(),
                start_ms: log.start_ms,
                end_ms: Some(log.end_ms),
                elapsed_ms: Some(log.elapsed_ms),
                state: match log.outcome {
                    Outcome::Ended => TimelineState::Ended,
                    Outcome::Failed => TimelineState::Failed,
                    Outcome::Disconnected => TimelineState::Disconnected,
                    Outcome::Cancelled => TimelineState::Cancelled,
                },
                recording: RecordingAvailability::None,
                commands: Vec::new(),
            })
            .collect();
        entries.extend(self.attempts.iter().filter_map(|(session, attempt)| {
            let identity = self.identities.get(session)?;
            Some(TimelineEntry {
                attempt: attempt.identity,
                session: *session,
                host_id: identity.profile,
                title: identity.title.clone(),
                protocol: identity.protocol.clone(),
                address: String::new(),
                start_ms: attempt.start_ms,
                end_ms: None,
                elapsed_ms: Some(
                    attempt
                        .started
                        .elapsed()
                        .as_millis()
                        .try_into()
                        .unwrap_or(u64::MAX),
                ),
                state: if attempt.opened {
                    TimelineState::Running
                } else {
                    TimelineState::Connecting
                },
                recording: RecordingAvailability::None,
                commands: Vec::new(),
            })
        }));
        entries.retain(|entry| !self.history.deleted.contains(&entry.attempt.id));
        entries
    }

    pub(super) fn remove_attempt(&mut self, id: Uuid) -> io::Result<()> {
        if self.history.deleted.len() >= 8192 {
            return Err(io::Error::other("Connection history cleanup index is full"));
        }
        let previous = self.history.entries.clone();
        let was_deleted = self.history.deleted.contains(&id);
        self.history.deleted.insert(id);
        self.history.entries.retain(|entry| entry.event_id != id);
        if let Err(error) = write_json_atomic(&self.path, &self.history) {
            self.history.entries = previous;
            if !was_deleted {
                self.history.deleted.remove(&id);
            }
            return Err(error);
        }
        self.selected.remove(&id);
        Ok(())
    }

    pub(super) fn stage(&mut self, session: SessionId, stage: SshStage) {
        if let Some(attempt) = self.attempts.get_mut(&session) {
            attempt.stage = Some(match stage {
                SshStage::Dial => Phase::Dial,
                SshStage::Forward => Phase::Forward,
                SshStage::VerifyHost => Phase::HostIdentity,
                SshStage::Authenticate => Phase::Authentication,
                SshStage::OpenChannel => Phase::Shell,
                SshStage::ProbeSftp => Phase::FileSubsystem,
            });
        }
    }

    pub(super) fn adb_failure(&mut self, session: SessionId, error: &str) {
        if let Some(attempt) = self.attempts.get_mut(&session) {
            attempt.stage = Some(if error.contains("tool") || error.contains("target") {
                Phase::Configuration
            } else if error.contains("unauthorized") || error.contains("pairing") {
                Phase::Authentication
            } else if error.contains("PTY") || error.contains("shell") {
                Phase::Shell
            } else {
                Phase::Dial
            });
        }
    }

    fn finish(&mut self, session: SessionId, outcome: Outcome) {
        let Some(attempt) = self.attempts.remove(&session) else {
            return;
        };
        let Some(identity) = self.identities.get(&session) else {
            return;
        };
        if self.history.deleted.contains(&attempt.identity.id) {
            return;
        }
        self.history.entries.push_back(ConnectionLog {
            event_id: attempt.identity.id,
            generation: attempt.identity.generation,
            destination_fingerprint: identity.destination_fingerprint.clone(),
            session,
            title: identity.title.clone(),
            protocol: identity.protocol.clone(),
            profile: identity.profile,
            start_ms: attempt.start_ms,
            end_ms: timestamp_ms().max(attempt.start_ms),
            elapsed_ms: u64::try_from(attempt.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            outcome,
            failure_stage: (outcome == Outcome::Failed)
                .then_some(attempt.stage.unwrap_or(Phase::Configuration)),
        });
        while self.history.entries.len() > LOG_LIMIT {
            if let Some(entry) = self.history.entries.pop_front() {
                self.selected.remove(&entry.event_id);
            }
        }
        if self.writable {
            self.write_error = write_json_atomic(&self.path, &self.history)
                .err()
                .map(|error| error.to_string());
        }
    }
}

fn read_history(path: &Path) -> io::Result<History> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(History {
                version: LOG_VERSION,
                entries: VecDeque::new(),
                deleted: HashSet::new(),
            });
        }
        Err(error) => return Err(error),
    };
    let mut history: History = serde_json::from_reader(io::BufReader::new(file))?;
    if history.version != LOG_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported connection history version",
        ));
    }
    let excess = history.entries.len().saturating_sub(LOG_LIMIT);
    history.entries.drain(..excess);
    Ok(history)
}

pub(super) fn timestamp_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

pub(super) fn write_json_atomic(path: &Path, data: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut part = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut part, data)?;
    part.write_all(b"\n")?;
    part.as_file().sync_all()?;
    part.persist(path)?;
    Ok(())
}

fn diagnostic_connection(record: &ConnectionLog) -> serde_json::Value {
    let protocol = match record.protocol.as_str() {
        stable @ ("SSH" | "RDP" | "VNC" | "Mosh" | "Serial" | "Telnet" | "Local PTY" | "ADB") => {
            stable
        }
        _ => "Unknown",
    };
    serde_json::json!({
        "protocol": protocol, "duration_ms": record.elapsed_ms,
        "outcome": record.outcome, "stage": record.failure_stage,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn adb_identity_and_failure_stage_survive_history_without_device_details_in_diagnostics() {
        use super::*;
        let directory = tempfile::tempdir().unwrap();
        let mut activity = SessionActivity::open(directory.path().join("connections.json"));
        let id = SessionId::new();
        let mut metadata = pipit_core::SessionMetadata::new_terminal(id, "Phone", "ADB");
        metadata.state = SessionState::Connecting;
        metadata.destination_identity = Some("USB:device-private-serial".into());
        metadata.destination = Some(pipit_core::SessionDestination {
            host_profile_id: Some(Uuid::new_v4()),
            address: "device-private-serial".into(),
            temporary_ssh: false,
        });
        activity.handle(&SessionEvent::Registered(metadata.clone()));
        metadata.destination_identity = Some("Wi-Fi:192.0.2.1:37123".into());
        activity.handle(&SessionEvent::MetadataUpdated(metadata));
        activity.adb_failure(id, "ADB device is unauthorized");
        activity.handle(&SessionEvent::StateChanged {
            id,
            state: SessionState::Disconnected {
                reason: Some("ADB device is unauthorized".into()),
            },
        });
        let log = activity.history.entries.back().unwrap();
        assert!(matches!(log.failure_stage, Some(Phase::Authentication)));
        assert_eq!(
            log.destination_fingerprint.as_deref(),
            Some(
                pipit_core::session_history::destination_fingerprint(
                    "ADB",
                    "Wi-Fi:192.0.2.1:37123",
                )
                .as_str()
            )
        );
        let diagnostic = diagnostic_connection(log).to_string();
        assert!(diagnostic.contains("ADB"));
        assert!(!diagnostic.contains("device-private-serial"));
    }
    use super::{Outcome, Phase, SessionActivity, diagnostic_connection};
    use pipit_core::{SessionDestination, SessionEvent, SessionId, SessionMetadata, SessionState};
    use pipit_transport::SshStage;
    use uuid::Uuid;

    #[test]
    fn attempts_survive_completion_and_reconnect_reuses_only_the_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let mut activity = SessionActivity::open(dir.path().join("attempts.json"));
        let a = SessionId::new();
        let b = SessionId::new();
        for session in [a, b] {
            let mut metadata = SessionMetadata::new_terminal(session, "same", "SSH");
            metadata.state = SessionState::Connecting;
            activity.handle(&SessionEvent::Registered(metadata));
        }
        let first = activity.current_attempt(a).unwrap();
        assert_ne!(first, activity.current_attempt(b).unwrap());
        activity.handle(&SessionEvent::StateChanged {
            id: a,
            state: SessionState::Running,
        });
        assert_eq!(activity.current_attempt(a), Some(first));
        activity.handle(&SessionEvent::StateChanged {
            id: a,
            state: SessionState::Exited { code: None },
        });
        assert_eq!(
            activity
                .timeline_entries()
                .iter()
                .filter(|row| row.attempt.id == first.id)
                .count(),
            1
        );
        assert_eq!(activity.history.entries[0].event_id, first.id);
        activity.handle(&SessionEvent::StateChanged {
            id: a,
            state: SessionState::Connecting,
        });
        let second = activity.current_attempt(a).unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(second.generation, first.generation + 1);
        activity.handle(&SessionEvent::Closed { id: a });
        assert_eq!(activity.timeline_entries().len(), 3);
    }

    #[test]
    fn activity_persists_attempts_and_diagnostics_exclude_raw_event_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.json");
        let mut activity = SessionActivity::open(path.clone());
        let session = SessionId::new();
        let profile = Uuid::new_v4();
        let mut metadata = SessionMetadata::new_terminal(session, "Original display title", "SSH");
        metadata.state = SessionState::Connecting;
        metadata.destination = Some(SessionDestination {
            host_profile_id: Some(profile),
            address: "mock-user@mock-private-host:22".into(),
            temporary_ssh: false,
        });
        activity.handle(&SessionEvent::Registered(metadata.clone()));
        metadata.title = "raw output containing mock-terminal-secret".into();
        activity.handle(&SessionEvent::MetadataUpdated(metadata));
        activity.stage(session, SshStage::Authenticate);
        activity.handle(&SessionEvent::StateChanged {
            id: session,
            state: SessionState::Disconnected {
                reason: Some("mock-password mock-private-key-path".into()),
            },
        });
        activity.handle(&SessionEvent::StateChanged {
            id: session,
            state: SessionState::Connecting,
        });
        activity.handle(&SessionEvent::StateChanged {
            id: session,
            state: SessionState::Running,
        });
        activity.handle(&SessionEvent::StateChanged {
            id: session,
            state: SessionState::Exited { code: Some(0) },
        });
        let bytes = std::fs::read_to_string(&path).unwrap();
        for secret in [
            "mock-password",
            "mock-terminal-secret",
            "mock-user",
            "mock-private-host",
            "mock-private-key-path",
        ] {
            assert!(!bytes.contains(secret));
        }
        let readback = SessionActivity::open(path);
        let logs = readback.history.entries;
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].profile, Some(profile));
        assert_eq!(logs[0].outcome, Outcome::Failed);
        assert!(matches!(logs[0].failure_stage, Some(Phase::Authentication)));
        assert_eq!(logs[1].outcome, Outcome::Ended);
        let summary = diagnostic_connection(&logs[0]).to_string();
        assert!(summary.contains("authentication"));
        assert!(!summary.contains("Original display title"));
        assert!(!summary.contains(&profile.to_string()));
    }

    #[test]
    fn last_connection_ms_reports_the_newest_finished_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let profile = Uuid::new_v4();
        let entry = |start_ms: u64| {
            serde_json::json!({
                "event_id": Uuid::new_v4(),
                "session": Uuid::new_v4(),
                "title": "Alpha",
                "protocol": "SSH",
                "profile": profile,
                "start_ms": start_ms,
                "end_ms": start_ms + 500,
                "elapsed_ms": 500,
                "outcome": "ended",
                "failure_stage": null,
            })
        };
        let history = serde_json::json!({
            "version": 1,
            "entries": [entry(1_000), entry(2_000)],
        });
        std::fs::write(&path, serde_json::to_string(&history).unwrap()).unwrap();
        let activity = SessionActivity::open(path);
        assert_eq!(activity.last_connection_ms(profile), Some(2_000));
        assert_eq!(activity.last_connection_ms(Uuid::new_v4()), None);
    }
}

impl AppShell {
    pub(crate) fn open_connection_logs_from_preferences(cx: &mut App) {
        super::WorkspaceServices::open_connection_logs(cx);
    }

    pub(super) fn render_session_activity(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let toolbar = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_1))
            .flex_wrap()
            .items_center()
            .justify_between()
            .child(
                segmented_shell(&palette)
                    .child(
                        segmented_option(
                            "activity-sessions",
                            tr(lang, "Sessions", "活动会话"),
                            !self.activity.view_logs,
                            &palette,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.activity.view_logs = false;
                            cx.notify();
                        })),
                    )
                    .child(
                        segmented_option(
                            "activity-logs",
                            tr(lang, "Connection Logs", "连接日志"),
                            self.activity.view_logs,
                            &palette,
                        )
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.activity.view_logs = true;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                Button::new("activity-diag")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(LucideIcon::FileText).xsmall())
                    .label(tr(lang, "Preview Diagnostics", "预览诊断"))
                    .on_click(cx.listener(|shell, _, _, cx| shell.preview_diagnostics(cx))),
            );
        let body = v_flex()
            .gap(px(SPACE_2))
            .text_size(palette.font_item())
            .child(toolbar);
        if !self.activity.view_logs {
            let sessions = self.registry.list();
            if sessions.is_empty() {
                return body.child(
                    v_flex()
                        .w_full()
                        .items_center()
                        .justify_center()
                        .gap(px(SPACE_1))
                        .py(px(SPACE_3))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(
                            Icon::new(LucideIcon::Activity)
                                .small()
                                .text_color(palette.text_faint),
                        )
                        .child(tr(lang, "No open sessions.", "没有打开的会话。")),
                );
            }
            let mut list_card = inset_group_card(&palette);
            for (idx, metadata) in sessions.into_iter().enumerate() {
                if idx > 0 {
                    list_card = list_card.child(inset_group_divider(&palette));
                }
                let session = metadata.id;
                let title = metadata.display_title().to_owned();
                let address = metadata
                    .destination
                    .map(|destination| destination.address)
                    .unwrap_or_default();
                let recording = self
                    .registry
                    .get(session)
                    .and_then(|handle| handle.runtime_as::<TerminalSession>())
                    .is_some_and(|terminal| terminal.is_recording());
                let mut actions = h_flex().gap(px(SPACE_1)).flex_wrap().items_center();
                for (key, label, tool) in [
                    (
                        "monitor",
                        tr(lang, "Monitor", "监控"),
                        RightRailTool::Monitor,
                    ),
                    (
                        "containers",
                        tr(lang, "Containers", "容器"),
                        RightRailTool::Containers,
                    ),
                    (
                        "processes",
                        tr(lang, "Processes", "进程"),
                        RightRailTool::Processes,
                    ),
                    (
                        "tunnels",
                        tr(lang, "Tunnels", "隧道"),
                        RightRailTool::Tunnels,
                    ),
                    (
                        "recordings",
                        tr(lang, "Recordings", "录像"),
                        RightRailTool::Recordings,
                    ),
                ] {
                    if (tool == RightRailTool::Recordings && metadata.kind == SessionKind::Terminal)
                        || (tool != RightRailTool::Recordings
                            && self.session_supports_sftp(session))
                    {
                        actions = actions.child(
                            Button::new(SharedString::from(format!("activity-{key}-{session}")))
                                .ghost()
                                .xsmall()
                                .label(label)
                                .on_click(cx.listener(move |shell, _, window, cx| {
                                    shell.select_session_tab(session, window, cx);
                                    shell.toggle_right_tool(Some(tool), cx);
                                })),
                        );
                    }
                }
                if self.is_live_ssh(session) && !metadata.state.is_active() {
                    actions = actions.child(
                        Button::new(SharedString::from(format!("activity-reconnect-{session}")))
                            .primary()
                            .xsmall()
                            .label(tr(lang, "Reconnect", "重新连接"))
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                shell.select_session_tab(session, window, cx);
                                shell.reconnect_ssh_session(session, window, cx);
                            })),
                    );
                }
                actions = actions.child(
                    Button::new(SharedString::from(format!("activity-close-{session}")))
                        .ghost()
                        .xsmall()
                        .label(tr(lang, "Close", "关闭"))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.close_session_tab(session, window, cx)
                        })),
                );
                let state_tone = match &metadata.state {
                    SessionState::Running => StatusChip::Ok,
                    SessionState::Connecting => StatusChip::Accent,
                    SessionState::Disconnected { .. } => StatusChip::Warn,
                    SessionState::Exited { .. } => StatusChip::Neutral,
                };
                list_card =
                    list_card.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .p(px(SPACE_2))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .child(protocol_badge(&metadata.protocol_label, &palette))
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Button::new(SharedString::from(format!(
                                                "activity-focus-{session}"
                                            )))
                                            .w_full()
                                            .ghost()
                                            .xsmall()
                                            .label(title)
                                            .on_click(cx.listener(move |shell, _, window, cx| {
                                                shell.select_session_tab(session, window, cx)
                                            })),
                                        ),
                                    )
                                    .child(status_chip(
                                        session_state_label(lang, &metadata.state),
                                        state_tone,
                                        &palette,
                                    )),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .child(
                                        truncate_text(address)
                                            .font_family(ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(palette.text_muted),
                                    )
                                    .when(recording, |row| {
                                        row.child(status_chip(
                                            tr(lang, "Recording", "录制中"),
                                            StatusChip::Error,
                                            &palette,
                                        ))
                                    }),
                            )
                            .child(actions),
                    );
            }
            return body.child(list_card);
        }
        body.child(self.render_connection_logs(cx))
    }

    fn render_connection_logs(&self, cx: &mut Context<Self>) -> Div {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let current = self.activity.protocol.as_deref();
        let mut protocols: Vec<_> = self
            .activity
            .history
            .entries
            .iter()
            .map(|record| record.protocol.as_str())
            .collect();
        protocols.sort_unstable();
        protocols.dedup();
        let next =
            match current.and_then(|current| protocols.iter().position(|item| *item == current)) {
                Some(index) => protocols.get(index + 1).copied(),
                None => protocols.first().copied(),
            }
            .map(str::to_owned);
        let selected_count = self.activity.selected.len();
        let selected_label = if lang == ResolvedLanguage::ZhCn {
            format!("已选 {selected_count}")
        } else {
            format!("{selected_count} selected")
        };
        let protocol_filtered = current.is_some();
        let state_filtered = self.activity.failures_only;
        let mut view = v_flex().gap(px(SPACE_1)).child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap(px(SPACE_1))
                .pb(px(SPACE_1))
                .border_b_1()
                .border_color(palette.border_hairline)
                .child(
                    Button::new("activity-protocol")
                        .map(|b| {
                            if protocol_filtered {
                                b.primary()
                            } else {
                                b.outline()
                            }
                        })
                        .xsmall()
                        .label(
                            current
                                .unwrap_or(tr(lang, "All Protocols", "全部协议"))
                                .to_owned(),
                        )
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.activity.protocol = next.clone();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("activity-log-state")
                        .map(|b| {
                            if state_filtered {
                                b.danger()
                            } else {
                                b.outline()
                            }
                        })
                        .xsmall()
                        .label(if self.activity.failures_only {
                            tr(lang, "Failed", "失败")
                        } else {
                            tr(lang, "All States", "全部状态")
                        })
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.activity.failures_only = !shell.activity.failures_only;
                            cx.notify();
                        })),
                )
                .child(div().flex_1().min_w_0())
                .child(status_chip(
                    selected_label,
                    if selected_count > 0 {
                        StatusChip::Accent
                    } else {
                        StatusChip::Neutral
                    },
                    &palette,
                )),
        );
        if let Some(error) = &self.activity.write_error {
            view = view.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .px(px(SPACE_2))
                    .py(px(SPACE_1))
                    .rounded(palette.radius_control())
                    .bg(palette.danger_bg)
                    .border_1()
                    .border_color(palette.danger_fg.opacity(0.24))
                    .text_size(palette.font_micro())
                    .text_color(palette.danger_fg)
                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(localize_activity_error(lang, error)),
                    ),
            );
        }
        let mut found = false;
        let mut rows = v_flex().w_full().min_w_0().gap(px(0.0));
        for record in self.activity.history.entries.iter().rev().filter(|record| {
            current.is_none_or(|proto| proto == record.protocol)
                && (!self.activity.failures_only || record.outcome == Outcome::Failed)
        }) {
            if found {
                rows = rows.child(inset_group_divider(&palette));
            }
            found = true;
            let event = record.event_id;
            let session = record.session;
            let profile = record.profile;
            let mut row = v_flex()
                .gap(px(3.0))
                .py(px(6.0))
                .px(px(SPACE_2))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_1))
                        .child(
                            status_chip(
                                record.outcome.label(lang),
                                outcome_chip(record.outcome),
                                &palette,
                            )
                            .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .whitespace_nowrap()
                                .text_size(palette.font_item())
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(record.title.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_1))
                        .font_family(ui_mono_font())
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(protocol_badge(&record.protocol, &palette))
                        .child(format!("{:.1}s", record.elapsed_ms as f64 / 1000.0)),
                );
            if let Some(stage) = record.failure_stage {
                row = row.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_1))
                        .text_size(palette.font_micro())
                        .text_color(palette.danger_fg)
                        .child(tr(lang, "Stage:", "阶段："))
                        .child(stage.label(lang)),
                );
            }
            if let Some(date) = chrono::DateTime::from_timestamp_millis(
                record.start_ms.try_into().unwrap_or(i64::MAX),
            ) {
                row = row.child(
                    div()
                        .truncate()
                        .whitespace_nowrap()
                        .font_family(ui_mono_font())
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(
                            date.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string(),
                        ),
                );
            }
            let mut actions = h_flex()
                .flex_wrap()
                .items_center()
                .gap(px(SPACE_1))
                .child(
                    small_switch(SharedString::from(format!("activity-log-export-{event}")))
                        .checked(self.activity.selected.contains(&event))
                        .on_click(cx.listener(move |shell, checked: &bool, _, cx| {
                            if *checked {
                                shell.activity.selected.insert(event);
                            } else {
                                shell.activity.selected.remove(&event);
                            }
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(tr(lang, "Include in Diagnostics", "加入诊断")),
                );
            if profile.is_some() || self.is_live_ssh(session) {
                actions = actions.child(
                    Button::new(SharedString::from(format!("activity-log-retry-{event}")))
                        .ghost()
                        .xsmall()
                        .label(tr(lang, "Reconnect", "重新连接"))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            if shell.is_live_ssh(session) {
                                shell.select_session_tab(session, window, cx);
                                shell.reconnect_ssh_session(session, window, cx);
                            } else if let Some(profile) = profile {
                                match shell.vault.get_host(profile) {
                                    Ok(host) => shell.launch_saved_host(&host, window, cx),
                                    Err(_) => shell.open_vault_modal(window, cx),
                                }
                            }
                        })),
                );
            }
            rows = rows.child(row.child(actions));
        }
        if found {
            view = view.child(inset_group_card(&palette).child(rows));
        }
        if !found {
            view = view.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .gap(px(SPACE_1))
                    .px(px(SPACE_2))
                    .py(px(SPACE_3))
                    .text_size(palette.font_micro())
                    .text_color(palette.text_muted)
                    .child(Icon::new(IconName::Info).xsmall())
                    .child(tr(
                        lang,
                        "No matching connection logs.",
                        "没有符合条件的连接日志。",
                    )),
            );
        }
        view
    }

    fn preview_diagnostics(&mut self, cx: &mut Context<Self>) {
        let logs: Vec<_> = self
            .activity
            .history
            .entries
            .iter()
            .rev()
            .filter(|log| {
                self.activity.selected.is_empty() || self.activity.selected.contains(&log.event_id)
            })
            .take(REPORT_LIMIT)
            .map(diagnostic_connection)
            .collect();
        let transfers: Vec<_> = self.transfer_manager.list().into_iter().take(REPORT_LIMIT).map(|record| {
            let state = match record.state {
                TransferState::Queued => "queued", TransferState::Running => "running",
                TransferState::Conflict => "destination-exists", TransferState::Completed { .. } => "completed",
                TransferState::Skipped => "skipped", TransferState::Paused => "paused",
                TransferState::Cancelled => "cancelled", TransferState::Interrupted => "interrupted",
                TransferState::Failed(ref error) if error.to_ascii_lowercase().contains("permission denied") => "permission-denied",
                TransferState::Failed(ref error) if error.to_ascii_lowercase().contains("timed out") => "timed-out",
                TransferState::Failed(_) => "failed",
            };
                serde_json::json!({ "protocol": if record.operation.is_stream() { "Zmodem" } else { "SFTP" }, "direction": if record.operation.is_upload() { "upload" } else { "download" }, "outcome": state })
        }).collect();
        let report = serde_json::json!({ "version": 1, "app_version": env!("CARGO_PKG_VERSION"),
            "platform": std::env::consts::OS, "connections": logs, "transfers": transfers });
        self.active_modal = Some(ActiveModal::Diagnostics(
            serde_json::to_string_pretty(&report).expect("JSON diagnostic report"),
        ));
        cx.notify();
    }

    pub(super) fn render_diagnostics(
        &self,
        report: &str,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let header = modal_header_title(tr(lang, "Diagnostic Preview", "诊断预览"), &palette);
        let code_bg = if palette.is_dark {
            palette.term_bg
        } else {
            palette.bg_2
        };
        let body = div()
            .id("diagnostics-report-scroll")
            .w_full()
            .p(px(SPACE_3))
            .rounded(palette.radius_control())
            .bg(code_bg)
            .border_1()
            .border_color(palette.border_subtle)
            .overflow_x_scroll()
            .text_size(palette.font_caption())
            .line_height(palette.style.line_height(18.0))
            .font_family(ui_mono_font())
            .text_color(palette.text_primary)
            .child(report.to_owned());
        let contents = report.to_owned();
        let copy_contents = report.to_owned();
        let footer = h_flex()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("diagnostics-close")
                    .ghost()
                    .small()
                    .label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("diagnostics-copy")
                    .outline()
                    .small()
                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                    .label(tr(lang, "Copy Report", "复制报告"))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_contents.clone()));
                        shell.toast_message =
                            Some(tr(lang, "Diagnostic report copied", "已复制诊断报告").into());
                        cx.notify();
                    })),
            )
            .child(
                Button::new("diagnostics-save")
                    .primary()
                    .small()
                    .label(tr(lang, "Save Report", "保存报告"))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.save_diagnostics(contents.clone(), cx)
                    })),
            );
        modal_shell(
            "activity-diagnostics",
            px(620.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    fn save_diagnostics(&self, report: String, cx: &mut Context<Self>) {
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let output = cx.prompt_for_new_path(&directory, Some("pipit-diagnostics.json"));
        let runtime = self.tokio_handle.clone();
        let lang = self.lang();
        cx.spawn(async move |shell, cx| {
            let Some(path) = output.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            let result = runtime
                .spawn_blocking(move || {
                    let value: serde_json::Value = serde_json::from_str(&report)?;
                    write_json_atomic(&path, &value)
                })
                .await;
            let status = match result {
                Ok(Ok(())) => tr(lang, "Diagnostic report saved", "诊断报告已保存").into(),
                Ok(Err(error)) => error.to_string(),
                Err(error) => error.to_string(),
            };
            let _ = shell.update(cx, |shell, cx| {
                shell.toast_message = Some(status);
                cx.notify();
            });
        })
        .detach();
    }
}
