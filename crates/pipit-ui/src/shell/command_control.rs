use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_ai::{
    AiReviewVerdict, Approval, Assessment, AuditEvent, AuditLog, CommandSource, McpActionKind,
    McpDecision, assess_mcp_action, classify, redact, review_mcp_action,
};
use pipit_core::ai_settings::{
    CommandRisk, McpAccessLevel, McpAuthorizationScope, McpClientExport, McpExportTransport,
    McpSettings, McpTokenMode,
};
use pipit_core::{
    DesktopInputEvent, HostProfile, NoteRecord, SecretText, SessionId, SessionKind,
    SessionMetadata, SessionState, VaultRecordMeta, VaultStatus, now_ms,
};
use pipit_mcp::{
    HostPool, HttpServer, HttpStartError, IdempotencyCache, Incoming, IpcServer, McpCall,
    McpCallOutput, McpContentBlock, OutputStore, PooledHostInfo, encode_bgra_png, generate_token,
    normalize_legacy_tool_call, resource_templates_json, static_resources_json,
    validate_local_transfer_path, visible_tools_json,
};
use pipit_remote_ops::{ContainerAction, Engine, RemoteOps, Signal};
use pipit_terminal::{CommandMark, TerminalEvent, TerminalSession};
use pipit_transport::{
    CommandError, CommandOutput, CommandTarget, ConflictPolicy, LINUX_MONITOR_EXEC_CMD,
    MonitorRingBuffer, RemoteEditPolicy, SftpService, SshConnectionHandle, TransferCopy,
    TransferError,
};
use pipit_ui_controls::Button;
use pipit_vault::VaultService;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::drawers::RightRailTool;
use super::{AppShell, McpRuntimeSnapshot, McpRuntimeStatus, WorkspaceServices};
use crate::i18n::tr;
use crate::settings_window::SettingsSection;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{
    ProgressTone, StatusChip, inset_group_card, progress_bar, protocol_badge, segmented_shell,
    small_switch, status_chip,
};
use crate::ui_theme::UiSemanticPalette;

const MAX_PENDING_QUEUE: usize = 8;
const MAX_RUNNING: usize = 6;
const MAX_HISTORY: usize = 40;
const MAX_MCP_HISTORY: usize = 100;
const MAX_INLINE_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_CAPTURE_BYTES: usize = 256 * 1024;
const HUMAN_TAKEOVER_WINDOW_MS: u64 = 5_000;

type McpReply = oneshot::Sender<Result<McpCallOutput, String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum McpPanelTab {
    Approvals,
    Activity,
    History,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum McpHistoryFilter {
    #[default]
    All,
    Completed,
    Blocked,
}

pub(super) struct CommandControl {
    sender: mpsc::Sender<Incoming>,
    ipc_server: Option<IpcServer>,
    http_server: Option<HttpServer>,
    http_port: Option<u16>,
    token: String,
    token_mode: McpTokenMode,
    last_access_level: McpAccessLevel,
    runtime_status: McpRuntimeStatus,
    host_pool: HostPool,
    outputs: Arc<OutputStore>,
    idempotency: Arc<IdempotencyCache>,
    pending_queue: VecDeque<PendingApproval>,
    approved_sessions: HashSet<SessionId>,
    jobs: VecDeque<Job>,
    mcp_history: VecDeque<McpHistoryEntry>,
    selected_tab: Option<McpPanelTab>,
    history_filter: McpHistoryFilter,
    expanded_history: HashSet<Uuid>,
    collapsed_job_outputs: HashSet<Uuid>,
    transfers: Arc<parking_lot::Mutex<HashMap<Uuid, McpTransferRecord>>>,
    active_host_ops: Arc<parking_lot::Mutex<HashMap<Uuid, ActiveHostOp>>>,
    active_exec_cancels:
        Arc<parking_lot::Mutex<HashMap<Uuid, (Vec<SessionId>, CancellationToken)>>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum HostGroupKey {
    Saved(Uuid),
    Session(SessionId),
    Label(String),
}

impl HostGroupKey {
    fn for_target(host: &McpHostInfo, session_id: SessionId, fallback_label: &str) -> Self {
        if let Some(host_id) = host.host_id {
            Self::Saved(host_id)
        } else if !session_id.0.is_nil() {
            Self::Session(session_id)
        } else {
            Self::Label(fallback_label.to_owned())
        }
    }

    fn element_slug(&self) -> String {
        match self {
            Self::Saved(host_id) => format!("host-{host_id}"),
            Self::Session(session_id) => format!("session-{}", session_id.0),
            Self::Label(label) => {
                let mut hash = 0xcbf2_9ce4_8422_2325_u64;
                for byte in label.as_bytes() {
                    hash ^= u64::from(*byte);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
                format!("target-{hash:016x}")
            }
        }
    }
}

#[derive(Clone, Debug)]
struct McpHostInfo {
    host_id: Option<Uuid>,
    name: String,
    address: String,
    protocol: String,
}

impl McpHostInfo {
    fn from_profile(host: &HostProfile) -> Self {
        Self {
            host_id: Some(host.meta.id),
            name: host.name.clone(),
            address: host.connection_address(),
            protocol: host.protocol.protocol_label().to_owned(),
        }
    }

    fn from_pool(host: &PooledHostInfo) -> Self {
        Self {
            host_id: Some(host.host_id),
            name: host.name.clone(),
            address: host.address.clone(),
            protocol: if host.has_sftp { "SSH · SFTP" } else { "SSH" }.to_owned(),
        }
    }
}

#[derive(Clone)]
struct ActiveHostOp {
    summary: String,
    host: McpHostInfo,
}

#[derive(Clone)]
enum ResolvedTarget {
    Session {
        session_id: SessionId,
        label: String,
        protocol: String,
        ssh: Option<SshConnectionHandle>,
        host: McpHostInfo,
    },
    Files {
        session_id: SessionId,
        label: String,
        sftp: Arc<SftpService>,
        host: McpHostInfo,
    },
    Host {
        host: HostProfile,
    },
}

impl ResolvedTarget {
    fn label(&self) -> String {
        match self {
            Self::Session { label, .. } | Self::Files { label, .. } => label.clone(),
            Self::Host { host } => format!("{} ({})", host.name, host.connection_address()),
        }
    }

    fn host_info(&self) -> McpHostInfo {
        match self {
            Self::Session { host, .. } | Self::Files { host, .. } => host.clone(),
            Self::Host { host } => McpHostInfo::from_profile(host),
        }
    }

    fn audit_target(&self) -> String {
        match self {
            Self::Session { session_id, .. } | Self::Files { session_id, .. } => {
                format!("session:{}", session_id.0)
            }
            Self::Host { host } => format!("host:{}", host.meta.id),
        }
    }

    fn session_id(&self) -> SessionId {
        match self {
            Self::Session { session_id, .. } | Self::Files { session_id, .. } => *session_id,
            Self::Host { .. } => SessionId(Uuid::nil()),
        }
    }
}

enum PendingAction {
    /// Assistant or MCP `terminal_start` background command
    BackgroundCommand {
        target: ResolvedTarget,
        command: String,
        timeout_secs: u64,
    },
    /// MCP `terminal_exec` synchronous command returning output + exit_code
    SyncExec {
        target: ResolvedTarget,
        command: String,
        timeout_secs: u64,
    },
    /// MCP `terminal_exec_many` batch command across 1..=8 targets
    BatchExec {
        targets: Vec<ResolvedTarget>,
        command: String,
        timeout_secs: u64,
    },
    /// MCP `terminal_send` raw input into visible PTY
    TerminalSend {
        session_id: SessionId,
        bytes: Vec<u8>,
    },
    /// MCP `sftp_write`
    SftpWrite {
        target: ResolvedTarget,
        path: String,
        content: String,
        overwrite: bool,
    },
    /// MCP `sftp_manage`
    SftpManage {
        target: ResolvedTarget,
        action: String,
        path: String,
        new_path: Option<String>,
        mode: Option<u32>,
    },
    /// MCP `file_transfer_start`
    FileTransferStart {
        target: ResolvedTarget,
        direction: String,
        local_path: std::path::PathBuf,
        remote_path: String,
        overwrite: bool,
    },
    /// MCP `remote_system` signal
    ProcessSignal {
        target: ResolvedTarget,
        pid: u32,
        signal_name: String,
        signal: Signal,
    },
    /// MCP `remote_containers` lifecycle action
    ContainerAction {
        target: ResolvedTarget,
        container_id: String,
        action_name: String,
        action: ContainerAction,
    },
    /// MCP `note_edit`
    NoteEdit { args: Value },
    /// MCP `desktop_act`
    DesktopAct {
        session_id: SessionId,
        actions: Vec<Value>,
        settle_ms: u64,
        return_screenshot: bool,
        detail: String,
    },
}

fn extract_host_endpoint(address: &str) -> Option<String> {
    let trimmed = address.trim();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "local" | "local pty" | "local terminal"
    ) {
        return None;
    }
    let host_port = trimmed
        .rsplit_once('@')
        .map_or(trimmed, |(_, rest)| rest)
        .trim();
    if host_port.is_empty() {
        return None;
    }
    if let Some(rest) = host_port.strip_prefix('[')
        && let Some((ipv6, after)) = rest.split_once(']')
    {
        return if after.is_empty() || after == ":22" {
            Some(ipv6.to_owned())
        } else {
            Some(format!("[{ipv6}]{after}"))
        };
    }
    if let Some(stripped) = host_port.strip_suffix(":22")
        && !stripped.contains(':')
    {
        return (!stripped.is_empty()).then(|| stripped.to_owned());
    }
    Some(host_port.to_owned())
}

fn target_ips_for_target(target: &ResolvedTarget) -> Vec<String> {
    extract_host_endpoint(&target.host_info().address)
        .into_iter()
        .collect()
}

fn target_ips_for_targets(targets: &[ResolvedTarget]) -> Vec<String> {
    let mut ips = Vec::new();
    for target in targets {
        if let Some(ip) = extract_host_endpoint(&target.host_info().address)
            && !ips.contains(&ip)
        {
            ips.push(ip);
        }
    }
    ips
}

struct PendingApproval {
    id: Uuid,
    source: CommandSource,
    client_name: Option<String>,
    tool_name: String,
    target_labels: Vec<String>,
    target_ips: Vec<String>,
    audit_target: String,
    session_id: SessionId,
    summary: String,
    assessment: Assessment,
    ai_note: Option<String>,
    deadline: Instant,
    timeout_secs: u64,
    action: PendingAction,
    reply: Option<McpReply>,
}

#[derive(Clone)]
struct McpHistoryEntry {
    id: Uuid,
    timestamp_ms: i64,
    client_name: Option<String>,
    tool_name: String,
    target_labels: Vec<String>,
    target_ips: Vec<String>,
    summary: String,
    risk: CommandRisk,
    state: &'static str,
    decision: Option<&'static str>,
    exit_code: Option<i32>,
}

impl McpHistoryEntry {
    fn from_pending(pending: &PendingApproval, state: &'static str) -> Self {
        let summary: String = redact(&pending.summary).text.chars().take(240).collect();
        Self {
            id: pending.id,
            timestamp_ms: now_ms(),
            client_name: pending.client_name.clone(),
            tool_name: pending.tool_name.clone(),
            target_labels: pending.target_labels.clone(),
            target_ips: pending.target_ips.clone(),
            summary,
            risk: pending.assessment.level,
            state,
            decision: None,
            exit_code: None,
        }
    }
}

#[derive(Clone, Serialize)]
struct JobInfo {
    job_id: Uuid,
    session_id: SessionId,
    state: &'static str,
    output: String,
    exit_code: Option<i32>,
    truncated: bool,
}

struct Job {
    info: JobInfo,
    label: String,
    host_key: HostGroupKey,
    host: McpHostInfo,
    source: CommandSource,
    cancel: CancellationToken,
}

struct McpTransferRecord {
    id: Uuid,
    direction: String,
    target_label: String,
    host_key: HostGroupKey,
    host: McpHostInfo,
    remote_path: String,
    local_path: String,
    bytes_done: Arc<AtomicU64>,
    bytes_total: u64,
    state: String,
    error: Option<String>,
    cancel: CancellationToken,
}

#[derive(Clone)]
struct JobCardView {
    info: JobInfo,
    label: String,
}

#[derive(Clone)]
struct TransferCardView {
    id: Uuid,
    direction: String,
    remote_path: String,
    bytes_done: u64,
    bytes_total: u64,
    state: String,
    error: Option<String>,
}

struct ActivityJobEntry {
    key: HostGroupKey,
    host: McpHostInfo,
    session_id: SessionId,
    card: JobCardView,
}

struct ActivityTransferEntry {
    key: HostGroupKey,
    host: McpHostInfo,
    card: TransferCardView,
}

struct HostActivityGroup {
    key: HostGroupKey,
    host_id: Option<Uuid>,
    name: String,
    address: String,
    protocol: String,
    has_pool: bool,
    pool_idle_secs: Option<u64>,
    active_op: Option<String>,
    live_session: Option<SessionId>,
    jobs: Vec<JobCardView>,
    transfers: Vec<TransferCardView>,
}

#[derive(Clone, Copy)]
struct CopyCodeStyle {
    max_height: Option<Pixels>,
    text_color: Hsla,
    code_bg: Hsla,
}

impl CommandControl {
    pub(super) fn new(
        sender: mpsc::Sender<Incoming>,
        vault: Arc<VaultService>,
        token_mode: McpTokenMode,
    ) -> Self {
        // In FixedVault mode the token lives in the Vault, so a locked Vault yields no token
        // until it is unlocked. Never fall back to a random token there.
        let token = if token_mode == McpTokenMode::FixedVault {
            vault
                .load_mcp_fixed_token()
                .ok()
                .flatten()
                .map(|saved| saved.to_string())
                .unwrap_or_default()
        } else {
            generate_token()
        };
        Self {
            sender,
            ipc_server: None,
            http_server: None,
            http_port: None,
            token,
            token_mode,
            last_access_level: McpAccessLevel::AskEveryTime,
            runtime_status: McpRuntimeStatus::Stopped,
            host_pool: HostPool::new(vault),
            outputs: Arc::new(OutputStore::new()),
            idempotency: Arc::new(IdempotencyCache::new()),
            pending_queue: VecDeque::new(),
            approved_sessions: HashSet::new(),
            jobs: VecDeque::new(),
            mcp_history: VecDeque::new(),
            selected_tab: None,
            history_filter: McpHistoryFilter::All,
            expanded_history: HashSet::new(),
            collapsed_job_outputs: HashSet::new(),
            transfers: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            active_host_ops: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            active_exec_cancels: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        }
    }

    pub(super) fn runtime_status(&self) -> &McpRuntimeStatus {
        &self.runtime_status
    }

    pub(super) fn running_task_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.info.state == "running")
            .count()
            + self
                .transfers
                .lock()
                .values()
                .filter(|t| t.state == "transferring")
                .count()
    }

    pub(super) fn has_running_jobs(&self) -> bool {
        self.jobs.iter().any(|job| job.info.state == "running")
            || !self.active_exec_cancels.lock().is_empty()
            || self
                .transfers
                .lock()
                .values()
                .any(|t| t.state == "transferring")
    }

    pub(super) fn has_active_mcp_operations(&self) -> bool {
        self.has_running_jobs() || !self.active_host_ops.lock().is_empty()
    }

    pub(super) fn has_pending_approvals(&self) -> bool {
        !self.pending_queue.is_empty()
    }

    pub(super) fn has_background_hosts(&self) -> bool {
        self.host_pool.has_active_connections() || !self.active_host_ops.lock().is_empty()
    }

    pub(super) fn has_pulsing_indicator(&self) -> bool {
        self.has_pending_approvals()
            || self.has_active_mcp_operations()
            || self.has_background_hosts()
    }

    pub(super) fn pending_count(&self) -> usize {
        self.pending_queue.len()
    }

    pub(super) fn select_tab(&mut self, tab: Option<McpPanelTab>) {
        self.selected_tab = tab;
    }

    fn active_tab(&self, has_host_groups: bool, has_history: bool) -> McpPanelTab {
        if let Some(tab) = self.selected_tab {
            return tab;
        }
        if !self.pending_queue.is_empty() {
            McpPanelTab::Approvals
        } else if has_host_groups {
            McpPanelTab::Activity
        } else if has_history {
            McpPanelTab::History
        } else {
            McpPanelTab::Activity
        }
    }
}

impl Drop for CommandControl {
    fn drop(&mut self) {
        for job in &self.jobs {
            job.cancel.cancel();
        }
        for (_, cancel) in self.active_exec_cancels.lock().values() {
            cancel.cancel();
        }
        for transfer in self.transfers.lock().values() {
            transfer.cancel.cancel();
        }
        while let Some(pending) = self.pending_queue.pop_front() {
            send_reply(pending.reply, Err("PipitTerm closed".into()));
        }
    }
}

fn prune_mcp_history(history: &mut VecDeque<McpHistoryEntry>) {
    while history.len() > MAX_MCP_HISTORY {
        if let Some(pos) = history
            .iter()
            .rposition(|entry| !matches!(entry.state, "pending" | "reviewing" | "running"))
        {
            history.remove(pos);
        } else {
            break;
        }
    }
}

fn mcp_history_state_for_decision(decision: &str) -> &'static str {
    match decision {
        "allowed-once" | "allowed-for-session" | "allowed-automatically" => "running",
        "denied" | "read-only-denied" | "ai-denied" => "denied",
        "approval-expired" => "expired",
        "vault-locked" | "emergency-stopped" | "session-closed" | "scope-changed" => "cancelled",
        _ => "failed",
    }
}

fn mcp_history_decision_label(decision: &str) -> &'static str {
    match decision {
        "allowed-once" => "allowed-once",
        "allowed-for-session" => "allowed-for-session",
        "allowed-automatically" => "allowed-automatically",
        "denied" => "denied",
        "read-only-denied" => "read-only-denied",
        "ai-denied" => "ai-denied",
        "approval-expired" => "approval-expired",
        "approval-queue-full" => "approval-queue-full",
        "target-unavailable" => "target-unavailable",
        "vault-locked" => "vault-locked",
        "emergency-stopped" => "emergency-stopped",
        "session-closed" => "session-closed",
        "scope-changed" => "scope-changed",
        "host-unavailable" => "host-unavailable",
        _ => "other",
    }
}

fn ensure_host_activity_group(
    groups: &mut Vec<HostActivityGroup>,
    index_by_key: &mut HashMap<HostGroupKey, usize>,
    key: HostGroupKey,
    host: &McpHostInfo,
    pooled_by_host: &HashMap<Uuid, PooledHostInfo>,
    session_by_host: &HashMap<Uuid, SessionId>,
) -> usize {
    if let Some(index) = index_by_key.get(&key) {
        return *index;
    }
    let pooled = host.host_id.and_then(|id| pooled_by_host.get(&id));
    let live_session = host
        .host_id
        .and_then(|id| session_by_host.get(&id).copied());
    let protocol = if pooled.is_some_and(|entry| entry.has_sftp) {
        "SSH · SFTP".to_owned()
    } else if host.protocol.is_empty() {
        "SSH".to_owned()
    } else {
        host.protocol.clone()
    };
    let index = groups.len();
    groups.push(HostActivityGroup {
        key: key.clone(),
        host_id: host.host_id,
        name: pooled.map_or_else(|| host.name.clone(), |entry| entry.name.clone()),
        address: pooled.map_or_else(|| host.address.clone(), |entry| entry.address.clone()),
        protocol,
        has_pool: pooled.is_some(),
        pool_idle_secs: pooled.map(|entry| entry.idle_secs),
        active_op: None,
        live_session,
        jobs: Vec::new(),
        transfers: Vec::new(),
    });
    index_by_key.insert(key, index);
    index
}

/// Merge pooled background hosts, in-flight host operations, jobs, and transfers into one
/// host-first list. Background-only connections already shadowed by an open terminal stay hidden,
/// while a host with task history remains visible under its own group.
fn build_host_activity_groups(
    pooled_hosts: Vec<PooledHostInfo>,
    active_ops: HashMap<Uuid, ActiveHostOp>,
    jobs: Vec<ActivityJobEntry>,
    mut transfers: Vec<ActivityTransferEntry>,
    session_by_host: HashMap<Uuid, SessionId>,
    live_session_ids: &HashSet<SessionId>,
) -> Vec<HostActivityGroup> {
    let pooled_by_host: HashMap<Uuid, PooledHostInfo> = pooled_hosts
        .iter()
        .map(|host| (host.host_id, host.clone()))
        .collect();
    let mut groups = Vec::new();
    let mut index_by_key = HashMap::new();

    for pooled in &pooled_hosts {
        if !session_by_host.contains_key(&pooled.host_id)
            || active_ops.contains_key(&pooled.host_id)
        {
            ensure_host_activity_group(
                &mut groups,
                &mut index_by_key,
                HostGroupKey::Saved(pooled.host_id),
                &McpHostInfo::from_pool(pooled),
                &pooled_by_host,
                &session_by_host,
            );
        }
    }

    let mut active_ops: Vec<_> = active_ops.into_iter().collect();
    active_ops.sort_by(|a, b| a.1.host.name.cmp(&b.1.host.name));
    for (host_id, operation) in active_ops {
        let index = ensure_host_activity_group(
            &mut groups,
            &mut index_by_key,
            HostGroupKey::Saved(operation.host.host_id.unwrap_or(host_id)),
            &operation.host,
            &pooled_by_host,
            &session_by_host,
        );
        groups[index].active_op = Some(operation.summary);
    }

    for entry in jobs {
        let index = ensure_host_activity_group(
            &mut groups,
            &mut index_by_key,
            entry.key,
            &entry.host,
            &pooled_by_host,
            &session_by_host,
        );
        let group = &mut groups[index];
        if group.live_session.is_none() && live_session_ids.contains(&entry.session_id) {
            group.live_session = Some(entry.session_id);
        }
        group.jobs.push(entry.card);
    }

    transfers.sort_by(|a, b| {
        let a_active = a.card.state == "transferring";
        let b_active = b.card.state == "transferring";
        b_active
            .cmp(&a_active)
            .then_with(|| a.card.id.cmp(&b.card.id))
    });
    for entry in transfers {
        let session_key = match &entry.key {
            HostGroupKey::Session(session_id) => Some(*session_id),
            _ => None,
        };
        let index = ensure_host_activity_group(
            &mut groups,
            &mut index_by_key,
            entry.key,
            &entry.host,
            &pooled_by_host,
            &session_by_host,
        );
        let group = &mut groups[index];
        if group.live_session.is_none()
            && let Some(session_id) = session_key
            && live_session_ids.contains(&session_id)
        {
            group.live_session = Some(session_id);
        }
        group.transfers.push(entry.card);
    }

    groups.sort_by_key(|group| {
        if group.active_op.is_some() {
            0
        } else if group.has_pool {
            1
        } else if group.jobs.iter().any(|job| job.info.state == "running")
            || group
                .transfers
                .iter()
                .any(|transfer| transfer.state == "transferring")
        {
            2
        } else {
            3
        }
    });
    groups
}

#[cfg(test)]
mod host_activity_tests {
    use std::collections::{HashMap, HashSet};

    use pipit_mcp::PooledHostInfo;
    use uuid::Uuid;

    use super::{
        ActiveHostOp, ActivityJobEntry, ActivityTransferEntry, HostGroupKey, JobCardView, JobInfo,
        McpHostInfo, SessionId, TransferCardView, build_host_activity_groups,
    };

    fn host(host_id: Uuid) -> McpHostInfo {
        McpHostInfo {
            host_id: Some(host_id),
            name: "prod-web".into(),
            address: "root@10.0.0.5:22".into(),
            protocol: "SSH".into(),
        }
    }

    fn pooled(host_id: Uuid) -> PooledHostInfo {
        PooledHostInfo {
            host_id,
            name: "prod-web".into(),
            address: "root@10.0.0.5:22".into(),
            has_sftp: true,
            connected_secs: 12,
            idle_secs: 0,
        }
    }

    fn job_entry(host_id: Uuid, session_id: SessionId) -> ActivityJobEntry {
        ActivityJobEntry {
            key: HostGroupKey::Saved(host_id),
            host: host(host_id),
            session_id,
            card: JobCardView {
                info: JobInfo {
                    job_id: Uuid::new_v4(),
                    session_id,
                    state: "running",
                    output: "up 3 days".into(),
                    exit_code: None,
                    truncated: false,
                },
                label: "prod-web".into(),
            },
        }
    }

    fn transfer_entry(host_id: Uuid) -> ActivityTransferEntry {
        ActivityTransferEntry {
            key: HostGroupKey::Saved(host_id),
            host: host(host_id),
            card: TransferCardView {
                id: Uuid::new_v4(),
                direction: "upload".into(),
                remote_path: "/root/upload.bin".into(),
                bytes_done: 42,
                bytes_total: 100,
                state: "transferring".into(),
                error: None,
            },
        }
    }

    #[test]
    fn merges_pool_operation_jobs_and_transfers_under_one_host() {
        let host_id = Uuid::new_v4();
        let session_id = SessionId::new();
        let active_ops = HashMap::from([(
            host_id,
            ActiveHostOp {
                summary: "terminal_exec · uptime".into(),
                host: host(host_id),
            },
        )]);
        let job = job_entry(host_id, session_id);
        let job_id = job.card.info.job_id;
        let transfer = transfer_entry(host_id);
        let transfer_id = transfer.card.id;

        let groups = build_host_activity_groups(
            vec![pooled(host_id)],
            active_ops,
            vec![job],
            vec![transfer],
            HashMap::new(),
            &HashSet::new(),
        );

        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group.key, HostGroupKey::Saved(host_id));
        assert_eq!(group.name, "prod-web");
        assert_eq!(group.protocol, "SSH · SFTP");
        assert!(group.has_pool);
        assert_eq!(group.active_op.as_deref(), Some("terminal_exec · uptime"));
        assert_eq!(group.jobs.len(), 1);
        assert_eq!(group.jobs[0].info.job_id, job_id);
        assert_eq!(group.transfers.len(), 1);
        assert_eq!(group.transfers[0].id, transfer_id);
        assert_eq!(group.transfers[0].bytes_done, 42);
    }

    #[test]
    fn hides_idle_pool_host_with_open_terminal_but_keeps_task_history_visible() {
        let host_id = Uuid::new_v4();
        let live_session = SessionId::new();
        let sessions = HashMap::from([(host_id, live_session)]);
        let live_ids = HashSet::from([live_session]);

        let hidden = build_host_activity_groups(
            vec![pooled(host_id)],
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            sessions.clone(),
            &live_ids,
        );
        assert!(hidden.is_empty());

        let task_session = SessionId::new();
        let visible = build_host_activity_groups(
            vec![pooled(host_id)],
            HashMap::new(),
            vec![job_entry(host_id, task_session)],
            vec![transfer_entry(host_id)],
            sessions,
            &HashSet::from([task_session]),
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].live_session, Some(live_session));
        assert_eq!(visible[0].jobs.len(), 1);
        assert_eq!(visible[0].transfers.len(), 1);
    }
}

#[cfg(test)]
mod mcp_history_tests {
    use std::collections::VecDeque;

    use pipit_core::ai_settings::CommandRisk;
    use uuid::Uuid;

    use super::{
        MAX_MCP_HISTORY, McpHistoryEntry, mcp_history_decision_label,
        mcp_history_state_for_decision, prune_mcp_history,
    };

    fn entry(state: &'static str) -> McpHistoryEntry {
        McpHistoryEntry {
            id: Uuid::new_v4(),
            timestamp_ms: 0,
            client_name: None,
            tool_name: "terminal_exec".into(),
            target_labels: Vec::new(),
            target_ips: Vec::new(),
            summary: String::new(),
            risk: CommandRisk::Low,
            state,
            decision: None,
            exit_code: None,
        }
    }

    #[test]
    fn history_decisions_map_to_terminal_states() {
        for decision in [
            "allowed-once",
            "allowed-for-session",
            "allowed-automatically",
        ] {
            assert_eq!(mcp_history_state_for_decision(decision), "running");
        }
        for decision in ["denied", "read-only-denied", "ai-denied"] {
            assert_eq!(mcp_history_state_for_decision(decision), "denied");
        }
        assert_eq!(
            mcp_history_state_for_decision("approval-expired"),
            "expired"
        );
        for decision in [
            "vault-locked",
            "emergency-stopped",
            "session-closed",
            "scope-changed",
        ] {
            assert_eq!(mcp_history_state_for_decision(decision), "cancelled");
        }
        for decision in ["target-unavailable", "approval-queue-full"] {
            assert_eq!(mcp_history_state_for_decision(decision), "failed");
        }
        assert_eq!(mcp_history_decision_label("allowed-once"), "allowed-once");
        assert_eq!(mcp_history_decision_label("something-else"), "other");
    }

    #[test]
    fn pruning_history_drops_oldest_finished_and_keeps_active_entries() {
        let mut history = VecDeque::new();
        for _ in 0..(MAX_MCP_HISTORY + 3) {
            history.push_back(entry("completed"));
        }
        prune_mcp_history(&mut history);
        assert_eq!(history.len(), MAX_MCP_HISTORY);

        let mut history = VecDeque::new();
        for _ in 0..(MAX_MCP_HISTORY - 1) {
            history.push_back(entry("completed"));
        }
        let active_id = Uuid::new_v4();
        history.push_back(McpHistoryEntry {
            id: active_id,
            ..entry("running")
        });
        history.push_back(entry("denied"));
        prune_mcp_history(&mut history);
        assert_eq!(history.len(), MAX_MCP_HISTORY);
        assert_eq!(history.back().map(|entry| entry.id), Some(active_id));
    }
}

fn in_session_scope(
    config: &McpSettings,
    session: SessionId,
    registry: &pipit_core::SessionRegistry,
) -> bool {
    if !config.enabled {
        return false;
    }
    match config.authorization_scope() {
        McpAuthorizationScope::AllHosts | McpAuthorizationScope::AllConnectedHosts => true,
        McpAuthorizationScope::SelectedHosts => {
            if config.allowed_sessions.contains(&session.0) {
                return true;
            }
            registry
                .get(session)
                .and_then(|handle| {
                    handle
                        .metadata()
                        .destination
                        .and_then(|d| d.host_profile_id)
                })
                .is_some_and(|host_id| config.allowed_hosts.contains(&host_id))
        }
    }
}

fn in_host_scope(
    config: &McpSettings,
    host: &HostProfile,
    connected_host_ids: &HashSet<Uuid>,
) -> bool {
    if !config.enabled || host.meta.is_deleted() {
        return false;
    }
    match config.authorization_scope() {
        McpAuthorizationScope::AllHosts => true,
        McpAuthorizationScope::AllConnectedHosts => connected_host_ids.contains(&host.meta.id),
        McpAuthorizationScope::SelectedHosts => config.allowed_hosts.contains(&host.meta.id),
    }
}

fn send_reply(tx: Option<McpReply>, result: Result<McpCallOutput, String>) {
    if let Some(tx) = tx {
        let _ = tx.send(result);
    }
}

fn reply_json(tx: Option<McpReply>, value: Result<Value, String>) {
    send_reply(tx, value.map(|v| McpCallOutput::json(&v)));
}

impl AppShell {
    pub(super) fn has_active_mcp_operations(&self) -> bool {
        self.command_control.has_active_mcp_operations()
    }

    fn sync_mcp_runtime_snapshot(&self, cx: &App) {
        WorkspaceServices::set_mcp_runtime_snapshot(
            McpRuntimeSnapshot {
                status: self.command_control.runtime_status.clone(),
                token: self.command_control.token.clone(),
                pending_approvals: self.command_control.pending_queue.len(),
            },
            cx,
        );
    }

    pub(super) fn regenerate_mcp_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_store.snapshot().mcp.token_mode == McpTokenMode::FixedVault
            && self.vault.status() != VaultStatus::Unlocked
        {
            // A new fixed token cannot be persisted while the Vault is locked; generating one
            // anyway would silently lose it on the next launch.
            return;
        }
        let new_token = generate_token();
        if self.command_control.token_mode == McpTokenMode::FixedVault {
            let _ = self.vault.store_mcp_fixed_token(&new_token);
        }
        self.command_control.token = new_token;
        // Force HTTP server restart with the new token
        self.command_control.http_server = None;
        self.command_control.http_port = None;
        self.refresh_command_control(window, cx);
        cx.notify();
    }

    pub(super) fn refresh_command_control(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.settings_store.snapshot();
        let config = &settings.mcp;

        // 1. Resolve token according to token_mode
        if config.token_mode != self.command_control.token_mode {
            self.command_control.token_mode = config.token_mode;
            if config.token_mode == McpTokenMode::RotateOnStart {
                self.command_control.token = generate_token();
            }
        }

        if config.token_mode == McpTokenMode::FixedVault {
            let resolved = if self.vault.status() == VaultStatus::Unlocked {
                match self.vault.load_mcp_fixed_token() {
                    Ok(Some(saved)) if !saved.is_empty() => Some(saved.to_string()),
                    _ => {
                        let fresh = generate_token();
                        let _ = self.vault.store_mcp_fixed_token(&fresh);
                        Some(fresh)
                    }
                }
            } else {
                None
            };
            // Locking the Vault must not rotate the fixed token; keep the last known value and
            // simply stop serving HTTP until the Vault is unlocked again.
            let next = resolved.unwrap_or_else(|| self.command_control.token.clone());
            if next != self.command_control.token {
                self.command_control.token = next;
                self.command_control.http_server = None;
                self.command_control.http_port = None;
            }
        }

        // 2. Manage IPC & HTTP transports
        if !config.enabled {
            self.command_control.ipc_server = None;
            self.command_control.http_server = None;
            self.command_control.http_port = None;
            self.command_control.runtime_status = McpRuntimeStatus::Stopped;
        } else {
            // IPC server (for Stdio bridge)
            if config.transport_mode.stdio_enabled() {
                if self.command_control.ipc_server.is_none() {
                    match IpcServer::start(
                        pipit_mcp::descriptor_path(self.settings_store.path()),
                        &self.tokio_handle,
                        self.command_control.sender.clone(),
                    ) {
                        Ok(server) => self.command_control.ipc_server = Some(server),
                        Err(err) => {
                            tracing::warn!("Could not start MCP IPC bridge: {err}");
                        }
                    }
                }
            } else {
                self.command_control.ipc_server = None;
            }

            // Streamable HTTP server (127.0.0.1:<port>/mcp)
            let desired_port = config.port.max(1024);
            let mut http_error: Option<McpRuntimeStatus> = None;
            // A fixed token only exists while the Vault is unlocked, so pause HTTP instead of
            // serving with a token the user never configured.
            let http_paused = config.token_mode == McpTokenMode::FixedVault
                && (self.command_control.token.is_empty()
                    || self.vault.status() != VaultStatus::Unlocked);
            if config.transport_mode.http_enabled() && !http_paused {
                if self.command_control.http_port != Some(desired_port) {
                    self.command_control.http_server = None;
                    self.command_control.http_port = None;
                }
                if self.command_control.http_server.is_none() {
                    match HttpServer::start(
                        desired_port,
                        &self.command_control.token,
                        config.allowed_origins.clone(),
                        &self.tokio_handle,
                        self.command_control.sender.clone(),
                    ) {
                        Ok(server) => {
                            self.command_control.http_server = Some(server);
                            self.command_control.http_port = Some(desired_port);
                        }
                        Err(HttpStartError::PortInUse(p)) => {
                            http_error = Some(McpRuntimeStatus::PortInUse(p));
                        }
                        Err(HttpStartError::BindFailed(msg)) => {
                            http_error = Some(McpRuntimeStatus::Error(msg));
                        }
                    }
                } else if let Some(ref http) = self.command_control.http_server {
                    http.update_allowed_origins(config.allowed_origins.clone());
                }
            } else {
                self.command_control.http_server = None;
                self.command_control.http_port = None;
            }

            // Notify connected Streamable HTTP clients when access level changes
            if self.command_control.last_access_level != config.access_level {
                self.command_control.last_access_level = config.access_level;
                if let Some(ref http) = self.command_control.http_server {
                    http.notify_tools_list_changed();
                }
            }

            self.command_control.runtime_status = if let Some(err) = http_error {
                err
            } else if http_paused && config.transport_mode.http_enabled() {
                McpRuntimeStatus::WaitingForVault
            } else if self.command_control.http_server.is_some()
                || self.command_control.ipc_server.is_some()
            {
                McpRuntimeStatus::Listening {
                    http_port: self.command_control.http_port,
                    ipc_active: self.command_control.ipc_server.is_some(),
                }
            } else {
                McpRuntimeStatus::Error("Failed to start MCP transport".into())
            };
        }

        // 3. Prune out-of-scope sessions, jobs, and pending approvals
        let registry = &self.registry;
        let control = &mut self.command_control;
        control
            .approved_sessions
            .retain(|session| in_session_scope(config, *session, registry));
        for job in &control.jobs {
            if matches!(job.source, CommandSource::Mcp)
                && !job.info.session_id.0.is_nil()
                && !in_session_scope(config, job.info.session_id, registry)
            {
                job.cancel.cancel();
            }
        }
        let mut kept = VecDeque::new();
        let mut dropped = Vec::new();
        while let Some(pending) = control.pending_queue.pop_front() {
            let keep = if matches!(pending.source, CommandSource::Mcp) {
                config.enabled
                    && (pending.session_id.0.is_nil()
                        || in_session_scope(config, pending.session_id, registry))
            } else {
                true
            };
            if keep {
                kept.push_back(pending);
            } else {
                dropped.push(pending.id);
                send_reply(pending.reply, Err("MCP scope changed or disabled".into()));
            }
        }
        control.pending_queue = kept;
        for id in dropped {
            self.update_mcp_history(id, "cancelled", Some("scope-changed"), None);
        }
        self.sync_mcp_runtime_snapshot(cx);
    }

    pub(super) fn cancel_session_jobs(
        &mut self,
        id: SessionId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_control.approved_sessions.remove(&id);
        for job in &self.command_control.jobs {
            if job.info.session_id == id {
                job.cancel.cancel();
            }
        }
        for (sessions, cancel) in self.command_control.active_exec_cancels.lock().values() {
            if sessions.contains(&id) {
                cancel.cancel();
            }
        }
        let mut kept = VecDeque::new();
        let mut dropped = Vec::new();
        while let Some(pending) = self.command_control.pending_queue.pop_front() {
            if pending.session_id == id {
                dropped.push(pending.id);
                send_reply(pending.reply, Err("Target session closed".into()));
            } else {
                kept.push_back(pending);
            }
        }
        self.command_control.pending_queue = kept;
        for pending_id in dropped {
            self.update_mcp_history(pending_id, "cancelled", Some("session-closed"), None);
        }
        self.sync_mcp_runtime_snapshot(cx);
    }

    pub(super) fn command_control_lock(&mut self) {
        self.command_control.approved_sessions.clear();
        for job in &self.command_control.jobs {
            job.cancel.cancel();
        }
        for (_, cancel) in self.command_control.active_exec_cancels.lock().values() {
            cancel.cancel();
        }
        for transfer in self.command_control.transfers.lock().values() {
            transfer.cancel.cancel();
        }
        while let Some(pending) = self.command_control.pending_queue.pop_front() {
            self.audit_pending(&pending, "vault-locked");
            send_reply(pending.reply, Err("Workspace locked".into()));
        }
        let pool = self.command_control.host_pool.clone();
        self.tokio_handle.spawn(async move {
            pool.disconnect_all().await;
        });
    }

    pub(super) fn emergency_stop_all_mcp(&mut self, cx: &mut Context<Self>) {
        self.command_control.approved_sessions.clear();
        for job in &self.command_control.jobs {
            job.cancel.cancel();
        }
        for (_, cancel) in self.command_control.active_exec_cancels.lock().values() {
            cancel.cancel();
        }
        for transfer in self.command_control.transfers.lock().values() {
            transfer.cancel.cancel();
        }
        while let Some(pending) = self.command_control.pending_queue.pop_front() {
            self.audit_pending(&pending, "emergency-stopped");
            send_reply(
                pending.reply,
                Err("Cancelled by user emergency stop".into()),
            );
        }
        let pool = self.command_control.host_pool.clone();
        self.tokio_handle.spawn(async move {
            pool.disconnect_all().await;
        });
        self.sync_mcp_runtime_snapshot(cx);
        cx.notify();
    }

    fn live_terminal(&self, session: SessionId) -> Option<SessionMetadata> {
        let handle = self.registry.get(session)?;
        let meta = handle.metadata();
        (meta.state == SessionState::Running && handle.runtime_as::<TerminalSession>().is_some())
            .then_some(meta)
    }

    fn live_desktop(&self, session: SessionId) -> Option<SessionMetadata> {
        let handle = self.registry.get(session)?;
        let meta = handle.metadata();
        (meta.kind == SessionKind::Desktop && meta.state == SessionState::Running).then_some(meta)
    }

    fn live_files(&self, session: SessionId) -> Option<Arc<SftpService>> {
        let meta = self.registry.get(session)?.metadata();
        if meta.kind != SessionKind::Files || meta.state != SessionState::Running {
            return None;
        }
        self.session_drawers.get(&session)?.sftp.clone()
    }

    pub(super) fn read_terminal_context(
        &self,
        id: SessionId,
        prefer_selection: bool,
    ) -> Option<String> {
        let terminal = self.registry.get(id)?.runtime_as::<TerminalSession>()?;
        let engine = terminal.engine();
        if prefer_selection
            && let Some(selection) = engine.selected_text()
            && !selection.trim().is_empty()
            && selection.len() <= 256 * 1024
        {
            return Some(selection);
        }
        Some(engine.recent_text(600))
    }

    fn connected_host_ids(&self) -> HashSet<Uuid> {
        self.registry
            .list()
            .into_iter()
            .filter(|meta| meta.state == SessionState::Running)
            .filter_map(|meta| meta.destination.and_then(|d| d.host_profile_id))
            .collect()
    }

    fn authorized_mcp_session(&self, config: &McpSettings, session: SessionId) -> bool {
        in_session_scope(config, session, &self.registry)
            && (self.live_terminal(session).is_some()
                || self.live_desktop(session).is_some()
                || self.live_files(session).is_some())
    }

    fn resolve_mcp_target(
        &self,
        config: &McpSettings,
        args: &Value,
    ) -> Result<ResolvedTarget, String> {
        if let Some(target_obj) = args.get("target")
            && let Some(kind) = target_obj.get("type").and_then(|v| v.as_str())
        {
            return match kind {
                "session" => {
                    let sid_str = target_obj
                        .get("session_id")
                        .or_else(|| target_obj.get("id"))
                        .and_then(|v| v.as_str())
                        .ok_or("Missing target.session_id")?;
                    self.resolve_session_target(config, sid_str)
                }
                "host" => {
                    let host_str = target_obj
                        .get("host_id")
                        .or_else(|| target_obj.get("id"))
                        .and_then(|v| v.as_str())
                        .ok_or("Missing target.host_id")?;
                    self.resolve_host_target(config, host_str)
                }
                other => Err(format!("Unknown target type '{other}'")),
            };
        }
        if let Some(sid_str) = args.get("session_id").and_then(|v| v.as_str()) {
            return self.resolve_session_target(config, sid_str);
        }
        if let Some(host_str) = args.get("host_id").and_then(|v| v.as_str()) {
            return self.resolve_host_target(config, host_str);
        }
        // Fallback to active session if authorized
        if let Some(active) = self.active_session
            && self.authorized_mcp_session(config, active)
        {
            return self.resolve_session_target(config, &active.0.to_string());
        }
        Err("Specify target (session_id or host_id) or open an authorized session".into())
    }

    fn resolve_session_target(
        &self,
        config: &McpSettings,
        sid_str: &str,
    ) -> Result<ResolvedTarget, String> {
        let uuid = Uuid::parse_str(sid_str).map_err(|_| "Invalid session_id UUID")?;
        let sid = SessionId(uuid);
        if !self.authorized_mcp_session(config, sid) {
            return Err("Session is unavailable or outside the authorized MCP scope".into());
        }
        let meta = self
            .registry
            .get(sid)
            .map(|h| h.metadata())
            .ok_or("Session not found")?;
        if meta.kind == SessionKind::Files {
            return Ok(ResolvedTarget::Files {
                session_id: sid,
                label: meta.display_title().to_owned(),
                sftp: self.live_files(sid).ok_or("SFTP session unavailable")?,
                host: self.host_info_for_session_meta(&meta),
            });
        }
        let ssh = self
            .session_drawers
            .get(&sid)
            .and_then(|d| d.ssh_conn.clone());
        let host = self.host_info_for_session_meta(&meta);
        Ok(ResolvedTarget::Session {
            session_id: sid,
            label: meta.display_title().to_owned(),
            protocol: meta.protocol_label.clone(),
            ssh,
            host,
        })
    }

    fn host_info_for_session_meta(&self, meta: &SessionMetadata) -> McpHostInfo {
        let host_id = meta
            .destination
            .as_ref()
            .and_then(|destination| destination.host_profile_id);
        if let Some(host_id) = host_id
            && let Ok(hosts) = self.vault.list_hosts()
            && let Some(host) = hosts.into_iter().find(|host| host.meta.id == host_id)
        {
            return McpHostInfo::from_profile(&host);
        }
        McpHostInfo {
            host_id,
            name: meta.display_title().to_owned(),
            address: meta
                .destination
                .as_ref()
                .map(|destination| destination.address.clone())
                .unwrap_or_default(),
            protocol: meta.protocol_label.clone(),
        }
    }

    fn live_terminal_runtime(&self, session: SessionId) -> Option<Arc<TerminalSession>> {
        let handle = self.registry.get(session)?;
        let meta = handle.metadata();
        if meta.state == SessionState::Running {
            handle.runtime_as::<TerminalSession>()
        } else {
            None
        }
    }

    fn find_live_session_for_host(&self, host_id: Uuid) -> Option<SessionId> {
        self.registry
            .list()
            .into_iter()
            .find(|meta| {
                meta.kind == SessionKind::Terminal
                    && meta.state == SessionState::Running
                    && meta.destination.as_ref().and_then(|d| d.host_profile_id) == Some(host_id)
            })
            .map(|meta| meta.id)
    }

    fn track_host_pool_task(
        &self,
        is_bg_host: bool,
        task: tokio::task::JoinHandle<()>,
        cx: &mut Context<Self>,
    ) {
        if is_bg_host {
            cx.notify();
            cx.spawn(async move |this, cx| {
                let _ = task.await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
    }

    fn disconnect_mcp_host(&mut self, host_id: Uuid, cx: &mut Context<Self>) {
        self.command_control.active_host_ops.lock().remove(&host_id);
        let pool = self.command_control.host_pool.clone();
        let handle = self.tokio_handle.clone();
        cx.spawn(async move |this, cx| {
            let _ = handle
                .spawn(async move {
                    pool.disconnect_host(host_id).await;
                })
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    fn open_mcp_host_terminal(
        &mut self,
        host_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            self.focus_vault_unlock_entry(window, cx);
            return;
        }
        if let Some(sid) = self.find_live_session_for_host(host_id) {
            self.select_session_tab(sid, window, cx);
            return;
        }
        if let Ok(hosts) = self.vault.list_hosts()
            && let Some(host) = hosts
                .into_iter()
                .find(|h| h.meta.id == host_id && !h.meta.is_deleted())
        {
            self.launch_saved_host(&host, window, cx);
            cx.notify();
        }
    }

    fn resolve_host_profile(
        &self,
        config: &McpSettings,
        host_str: &str,
    ) -> Result<HostProfile, String> {
        let hosts = self
            .vault
            .list_hosts()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        let host = if let Ok(uuid) = Uuid::parse_str(host_str) {
            hosts.into_iter().find(|h| h.meta.id == uuid)
        } else {
            hosts
                .into_iter()
                .find(|h| h.name.eq_ignore_ascii_case(host_str))
        }
        .ok_or_else(|| format!("Saved host '{host_str}' not found"))?;
        let connected_hosts = self.connected_host_ids();
        if !in_host_scope(config, &host, &connected_hosts) {
            return Err(format!(
                "Saved host '{}' is outside the authorized MCP scope",
                host.name
            ));
        }
        Ok(host)
    }

    fn resolve_host_target(
        &self,
        config: &McpSettings,
        host_str: &str,
    ) -> Result<ResolvedTarget, String> {
        let host = self.resolve_host_profile(config, host_str)?;
        // If this host already has an open live terminal tab, route directly to that terminal!
        if let Some(sid) = self.find_live_session_for_host(host.meta.id)
            && let Some(handle) = self.registry.get(sid)
        {
            let meta = handle.metadata();
            let ssh = self
                .session_drawers
                .get(&sid)
                .and_then(|d| d.ssh_conn.clone());
            return Ok(ResolvedTarget::Session {
                session_id: sid,
                label: meta.display_title().to_owned(),
                protocol: meta.protocol_label.clone(),
                ssh,
                host: McpHostInfo::from_profile(&host),
            });
        }
        Ok(ResolvedTarget::Host { host })
    }

    pub(super) fn on_mcp_request(
        &mut self,
        incoming: Incoming,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Incoming { call, reply: tx } = incoming;
        let settings = self.settings_store.snapshot();
        let config = &settings.mcp;

        if !config.enabled || self.vault.status() == VaultStatus::Locked {
            send_reply(
                Some(tx),
                Err("MCP is disabled or the workspace is locked".into()),
            );
            return;
        }
        self.vault.touch_activity();

        match call {
            McpCall::ListTools => {
                let tools = visible_tools_json(config.access_level, false);
                reply_json(Some(tx), Ok(json!({ "tools": tools })));
            }
            McpCall::ListResources => {
                reply_json(
                    Some(tx),
                    Ok(json!({ "resources": static_resources_json(false) })),
                );
            }
            McpCall::ListResourceTemplates => {
                reply_json(
                    Some(tx),
                    Ok(json!({ "resourceTemplates": resource_templates_json(false) })),
                );
            }
            McpCall::ReadResource { uri, .. } => {
                let res = self.handle_mcp_read_resource(config, &uri);
                reply_json(Some(tx), res);
            }
            McpCall::CallTool {
                name,
                arguments,
                client_name,
                mcp_session_id,
            } => {
                let (tool_name, args) = normalize_legacy_tool_call(&name, arguments);
                let scope_key = mcp_session_id.as_deref().unwrap_or("default");
                let mut record_ctx: Option<(String, String, String, Value)> = None;
                if let Some(key) = args.get("idempotency_key").and_then(|v| v.as_str()) {
                    match self
                        .command_control
                        .idempotency
                        .lookup(scope_key, &tool_name, key, &args)
                    {
                        Ok(Some(cached)) => {
                            reply_json(Some(tx), Ok(cached));
                            return;
                        }
                        Ok(None) => {
                            record_ctx = Some((
                                scope_key.to_owned(),
                                tool_name.clone(),
                                key.to_owned(),
                                args.clone(),
                            ));
                        }
                        Err(err) => {
                            send_reply(Some(tx), Err(err));
                            return;
                        }
                    }
                }
                let dispatch_tx = if let Some((scope, tool, key, args_snapshot)) = record_ctx {
                    let (inner_tx, inner_rx) = oneshot::channel::<Result<McpCallOutput, String>>();
                    let cache = Arc::clone(&self.command_control.idempotency);
                    self.tokio_handle.spawn(async move {
                        if let Ok(result) = inner_rx.await {
                            if let Ok(ref output) = result
                                && !output.is_error
                                && let Some(McpContentBlock::Text { text }) = output.content.first()
                                && let Ok(val) = serde_json::from_str::<Value>(text)
                            {
                                cache.record(&scope, &tool, &key, &args_snapshot, val);
                            }
                            let _ = tx.send(result);
                        }
                    });
                    inner_tx
                } else {
                    tx
                };
                self.dispatch_mcp_tool(
                    config,
                    &tool_name,
                    args,
                    client_name,
                    dispatch_tx,
                    window,
                    cx,
                );
            }
        }
    }

    fn handle_mcp_read_resource(&self, config: &McpSettings, uri: &str) -> Result<Value, String> {
        if uri == "pipit://sessions" {
            let list = self.collect_authorized_sessions(config);
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": Value::Array(list).to_string(),
                }]
            }));
        }
        if uri == "pipit://hosts" {
            let list = self.collect_authorized_hosts(config, None, None)?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": json!({ "hosts": list }).to_string(),
                }]
            }));
        }
        if let Some(rest) = uri.strip_prefix("pipit://sessions/") {
            if let Some(id_str) = rest.strip_suffix("/screen") {
                let target = self.resolve_session_target(config, id_str)?;
                let sid = target.session_id();
                let term = self
                    .registry
                    .get(sid)
                    .and_then(|h| h.runtime_as::<TerminalSession>())
                    .ok_or("Terminal session unavailable")?;
                let screen = redact(&term.engine().visible_screen_text()).text;
                return Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "text/plain",
                        "text": screen,
                    }]
                }));
            }
            if let Some(id_str) = rest.strip_suffix("/blocks/latest") {
                let target = self.resolve_session_target(config, id_str)?;
                let sid = target.session_id();
                let term = self
                    .registry
                    .get(sid)
                    .and_then(|h| h.runtime_as::<TerminalSession>())
                    .ok_or("Terminal session unavailable")?;
                let blocks: Vec<Value> = term
                    .engine()
                    .recent_command_blocks(10)
                    .into_iter()
                    .map(|b| {
                        json!({
                            "id": b.id,
                            "command": redact(&b.command).text,
                            "output": redact(&b.output).text,
                            "exit_code": b.exit_code,
                        })
                    })
                    .collect();
                return Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": json!({ "blocks": blocks }).to_string(),
                    }]
                }));
            }
        }
        if let Some(note_id) = uri.strip_prefix("pipit://notes/") {
            let note = self.exec_note_query(&json!({ "action": "read", "note_id": note_id }))?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": note["body"].as_str().unwrap_or(""),
                }]
            }));
        }
        Err(format!("Resource '{uri}' not found"))
    }

    fn collect_authorized_sessions(&self, config: &McpSettings) -> Vec<Value> {
        self.registry
            .list()
            .into_iter()
            .filter(|meta| self.authorized_mcp_session(config, meta.id))
            .take(100)
            .map(|meta| {
                let active = self.active_session == Some(meta.id);
                let mut info = json!({
                    "session_id": meta.id,
                    "title": redact(meta.display_title()).text,
                    "protocol": meta.protocol_label,
                    "kind": match meta.kind {
                        SessionKind::Terminal => "terminal",
                        SessionKind::Desktop => "desktop",
                        SessionKind::Files => "files",
                    },
                    "state": meta.state.label(),
                    "active": active,
                    "host_id": meta.destination.as_ref().and_then(|d| d.host_profile_id),
                });
                if meta.kind == SessionKind::Files {
                    info["capabilities"] = json!([
                        "sftp_list",
                        "sftp_read",
                        "sftp_write",
                        "sftp_manage",
                        "file_transfer_start",
                        "file_transfer_control"
                    ]);
                }
                info
            })
            .collect()
    }

    fn collect_authorized_hosts(
        &self,
        config: &McpSettings,
        query: Option<&str>,
        group_filter: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let groups: HashMap<Uuid, String> = self
            .vault
            .list_groups()
            .unwrap_or_default()
            .into_iter()
            .map(|g| (g.meta.id, g.name))
            .collect();
        let hosts = self
            .vault
            .list_hosts()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        let q = query.map(|s| s.to_ascii_lowercase());
        let gf = group_filter.map(|s| s.to_ascii_lowercase());
        let connected_hosts = self.connected_host_ids();
        let mut out = Vec::new();
        for host in hosts {
            if !in_host_scope(config, &host, &connected_hosts) {
                continue;
            }
            let group_name = host.group_id.and_then(|gid| groups.get(&gid).cloned());
            if let Some(ref g) = gf
                && group_name
                    .as_deref()
                    .map(|x| x.to_ascii_lowercase())
                    .as_deref()
                    != Some(g.as_str())
            {
                continue;
            }
            let addr = host.connection_address();
            if let Some(ref q_str) = q
                && !host.name.to_ascii_lowercase().contains(q_str)
                && !addr.to_ascii_lowercase().contains(q_str)
                && !host
                    .tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(q_str))
            {
                continue;
            }
            out.push(json!({
                "host_id": host.meta.id,
                "name": redact(&host.name).text,
                "protocol": host.protocol.protocol_label(),
                "address": redact(&addr).text,
                "group": group_name,
                "tags": host.tags,
            }));
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_mcp_tool(
        &mut self,
        config: &McpSettings,
        tool: &str,
        args: Value,
        client_name: Option<String>,
        tx: McpReply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tool {
            "list_sessions" => {
                let mut sessions = self.collect_authorized_sessions(config);
                if let Some(kind) = args.get("kind").and_then(Value::as_str) {
                    sessions.retain(|session| session["kind"].as_str() == Some(kind));
                }
                if let Some(session_id) = args.get("session_id").and_then(Value::as_str) {
                    sessions.retain(|session| session["session_id"].as_str() == Some(session_id));
                }
                reply_json(Some(tx), Ok(Value::Array(sessions)));
            }
            "list_hosts" => {
                let query = args.get("query").and_then(|v| v.as_str());
                let group = args.get("group").and_then(|v| v.as_str());
                match self.collect_authorized_hosts(config, query, group) {
                    Ok(hosts) => reply_json(
                        Some(tx),
                        Ok(json!({ "hosts": hosts, "count": hosts.len() })),
                    ),
                    Err(err) => send_reply(Some(tx), Err(err)),
                }
            }
            "session_open" => {
                let risk = assess_mcp_action(McpActionKind::SessionOpen).level;
                let host_str = match args.get("host_id").and_then(|v| v.as_str()) {
                    Some(s) => s,
                    None => {
                        self.record_mcp_history_event(
                            client_name.clone(),
                            "session_open",
                            Vec::new(),
                            Vec::new(),
                            "Missing host_id",
                            risk,
                            "failed",
                            Some("host-unavailable"),
                        );
                        send_reply(Some(tx), Err("Missing host_id".into()));
                        return;
                    }
                };
                let target = match self.resolve_host_profile(config, host_str) {
                    Ok(host) => host,
                    Err(e) => {
                        self.record_mcp_history_event(
                            client_name.clone(),
                            "session_open",
                            Vec::new(),
                            Vec::new(),
                            &e,
                            risk,
                            "failed",
                            Some("host-unavailable"),
                        );
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let target_address = target.connection_address();
                let target_ips: Vec<String> =
                    extract_host_endpoint(&target_address).into_iter().collect();
                let target_label = format!("{} ({target_address})", target.name);
                // Reuse existing live session for this host if already open
                if let Some(existing) = self.registry.list().into_iter().find(|m| {
                    m.state == SessionState::Running
                        && m.destination.as_ref().and_then(|d| d.host_profile_id)
                            == Some(target.meta.id)
                }) {
                    self.record_mcp_history_event(
                        client_name.clone(),
                        "session_open",
                        vec![target_label.clone()],
                        target_ips,
                        &format!("session_open {target_label} (reused)"),
                        risk,
                        "completed",
                        None,
                    );
                    reply_json(
                        Some(tx),
                        Ok(json!({
                            "session_id": existing.id,
                            "reused": true,
                            "title": redact(existing.display_title()).text,
                        })),
                    );
                    return;
                }
                self.launch_saved_host(&target, window, cx);
                let opened = self.active_session;
                if let Some(sid) = opened
                    && config.authorization_scope() == McpAuthorizationScope::SelectedHosts
                {
                    let _ = self.settings_store.update(|s| {
                        s.mcp.allowed_sessions.insert(sid.0);
                    });
                }
                self.record_mcp_history_event(
                    client_name,
                    "session_open",
                    vec![target_label.clone()],
                    target_ips,
                    &format!("session_open {target_label}"),
                    risk,
                    "completed",
                    None,
                );
                reply_json(
                    Some(tx),
                    Ok(json!({
                        "session_id": opened,
                        "reused": false,
                        "host_id": target.meta.id,
                    })),
                );
            }
            "tool_output_read" => {
                let id = args.get("output_id").and_then(|v| v.as_str()).unwrap_or("");
                let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let max_bytes =
                    args.get("max_bytes")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(MAX_INLINE_OUTPUT_BYTES as u64) as usize;
                let res = self
                    .command_control
                    .outputs
                    .read(id, offset, max_bytes)
                    .and_then(|chunk| serde_json::to_value(chunk).map_err(|e| e.to_string()));
                reply_json(Some(tx), res);
            }
            "terminal_read" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let sid = target.session_id();
                let Some(term) = self
                    .registry
                    .get(sid)
                    .and_then(|h| h.runtime_as::<TerminalSession>())
                else {
                    send_reply(Some(tx), Err("Terminal output is unavailable".into()));
                    return;
                };
                let scope = args
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .unwrap_or("scrollback");
                let engine = term.engine();
                match scope {
                    "screen" => {
                        let screen = redact(&engine.visible_screen_text()).text;
                        reply_json(Some(tx), Ok(json!({ "scope": "screen", "output": screen })));
                    }
                    "blocks" => {
                        let limit =
                            args.get("lines").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
                        let blocks: Vec<Value> = engine
                            .recent_command_blocks(limit.clamp(1, 30))
                            .into_iter()
                            .map(|b| {
                                json!({
                                    "id": b.id,
                                    "command": redact(&b.command).text,
                                    "output": redact(&b.output).text,
                                    "exit_code": b.exit_code,
                                })
                            })
                            .collect();
                        reply_json(Some(tx), Ok(json!({ "scope": "blocks", "blocks": blocks })));
                    }
                    _ => {
                        let lines = args
                            .get("lines")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(100)
                            .clamp(1, 500) as usize;
                        let raw = engine.recent_text(lines.max(200));
                        let ctx = pipit_ai::context(&raw, lines, true).text;
                        reply_json(
                            Some(tx),
                            Ok(json!({ "scope": "scrollback", "output": ctx })),
                        );
                    }
                }
            }
            "terminal_exec" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let command = match validate_command_arg(&args) {
                    Ok(c) => c,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let timeout_secs = args
                    .get("timeout_seconds")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(30)
                    .clamp(1, 120);
                let assessment = classify(&command);
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "terminal_exec",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    target.session_id(),
                    command.clone(),
                    assessment,
                    PendingAction::SyncExec {
                        target,
                        command,
                        timeout_secs,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "terminal_exec_many" => {
                let command = match validate_command_arg(&args) {
                    Ok(c) => c,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let timeout_secs = args
                    .get("timeout_seconds")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(30)
                    .clamp(1, 120);
                let Some(arr) = args.get("targets").and_then(|v| v.as_array()) else {
                    send_reply(Some(tx), Err("Missing targets array".into()));
                    return;
                };
                if arr.is_empty() || arr.len() > 8 {
                    send_reply(Some(tx), Err("targets must contain 1..=8 entries".into()));
                    return;
                }
                let mut targets = Vec::with_capacity(arr.len());
                for item in arr {
                    match self.resolve_mcp_target(config, &json!({ "target": item })) {
                        Ok(t) => targets.push(t),
                        Err(e) => {
                            send_reply(Some(tx), Err(e));
                            return;
                        }
                    }
                }
                let labels: Vec<String> = targets.iter().map(ResolvedTarget::label).collect();
                let target_ips = target_ips_for_targets(&targets);
                let audit_target = targets
                    .iter()
                    .map(ResolvedTarget::audit_target)
                    .collect::<Vec<_>>()
                    .join(",");
                let primary_session = targets
                    .first()
                    .map(ResolvedTarget::session_id)
                    .unwrap_or(SessionId(Uuid::nil()));
                let assessment = classify(&command);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "terminal_exec_many",
                    labels,
                    target_ips,
                    audit_target,
                    primary_session,
                    command.clone(),
                    assessment,
                    PendingAction::BatchExec {
                        targets,
                        command,
                        timeout_secs,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "terminal_start" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let command = match validate_command_arg(&args) {
                    Ok(c) => c,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let timeout_secs = args
                    .get("timeout_seconds")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(30)
                    .clamp(1, 3600);
                let assessment = classify(&command);
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "terminal_start",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    target.session_id(),
                    command.clone(),
                    assessment,
                    PendingAction::BackgroundCommand {
                        target,
                        command,
                        timeout_secs,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "terminal_poll" | "terminal_stop" => {
                let stop = tool == "terminal_stop";
                let Some(job_id) = args
                    .get("job_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                else {
                    send_reply(Some(tx), Err("Invalid or missing job_id".into()));
                    return;
                };
                let job = self.command_control.jobs.iter().find(|job| {
                    job.info.job_id == job_id
                        && matches!(job.source, CommandSource::Mcp)
                        && (job.info.session_id.0.is_nil()
                            || in_session_scope(config, job.info.session_id, &self.registry))
                });
                match job {
                    Some(job) if stop => {
                        job.cancel.cancel();
                        reply_json(
                            Some(tx),
                            Ok(json!({ "job_id": job_id, "stop_requested": true })),
                        );
                    }
                    Some(job) => {
                        let offset =
                            args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let max_bytes = args
                            .get("max_bytes")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(MAX_INLINE_OUTPUT_BYTES as u64)
                            as usize;
                        let bytes = job.info.output.as_bytes();
                        let start = offset.min(bytes.len());
                        let mut end = (start + max_bytes).min(bytes.len());
                        while end > start && !job.info.output.is_char_boundary(end) {
                            end -= 1;
                        }
                        reply_json(
                            Some(tx),
                            Ok(json!({
                                "job_id": job.info.job_id,
                                "session_id": job.info.session_id,
                                "state": job.info.state,
                                "exit_code": job.info.exit_code,
                                "output": &job.info.output[start..end],
                                "next_offset": end,
                                "total_bytes": bytes.len(),
                                "truncated": job.info.truncated,
                            })),
                        );
                    }
                    None => send_reply(Some(tx), Err("Job is unavailable".into())),
                }
            }
            "terminal_send" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let sid = target.session_id();
                if self.live_terminal(sid).is_none() {
                    send_reply(
                        Some(tx),
                        Err("terminal_send requires a live visible terminal session".into()),
                    );
                    return;
                }
                let mut data = args
                    .get("data")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec();
                if args.get("enter").and_then(|v| v.as_bool()).unwrap_or(false) {
                    data.push(b'\r');
                }
                if data.is_empty() || data.len() > 8192 {
                    send_reply(Some(tx), Err("Input data is empty or exceeds 8 KiB".into()));
                    return;
                }
                let preview = String::from_utf8_lossy(&data).into_owned();
                let assessment = assess_mcp_action(McpActionKind::TerminalSend);
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "terminal_send",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    sid,
                    format!("send {} bytes: {}", data.len(), redact(&preview).text),
                    assessment,
                    PendingAction::TerminalSend {
                        session_id: sid,
                        bytes: data,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "sftp_list" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".")
                    .to_owned();
                let pool = self.command_control.host_pool.clone();
                let is_bg = matches!(target, ResolvedTarget::Host { .. });
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let sftp = open_sftp_for_target(&target, &pool).await?;
                        let entries = sftp
                            .list_dir(&path)
                            .await
                            .map_err(|e| format!("sftp_list failed: {e}"))?;
                        let items: Vec<Value> = entries
                            .into_iter()
                            .map(|e| {
                                json!({
                                    "name": e.name,
                                    "path": e.path,
                                    "is_dir": e.is_dir,
                                    "size": e.size,
                                    "permissions": e.permissions,
                                    "mtime": e.mtime,
                                })
                            })
                            .collect();
                        Ok(json!({ "path": path, "entries": items, "count": items.len() }))
                    }
                    .await;
                    reply_json(Some(tx), res);
                });
                self.track_host_pool_task(is_bg, task, cx);
            }
            "sftp_read" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let Some(path) = args.get("path").and_then(|v| v.as_str()).map(str::to_owned)
                else {
                    send_reply(Some(tx), Err("Missing path".into()));
                    return;
                };
                let max_bytes = args
                    .get("max_bytes")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(64 * 1024)
                    .min(256 * 1024) as usize;
                let pool = self.command_control.host_pool.clone();
                let outputs = self.command_control.outputs.clone();
                let is_bg = matches!(target, ResolvedTarget::Host { .. });
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let sftp = open_sftp_for_target(&target, &pool).await?;
                        let remote = sftp
                            .read_text(&path)
                            .await
                            .map_err(|e| format!("sftp_read failed: {e}"))?;
                        let redacted = redact(&remote.text).text;
                        let mut end = redacted.len().min(max_bytes);
                        while end > 0 && !redacted.is_char_boundary(end) {
                            end -= 1;
                        }
                        let truncated = end < redacted.len();
                        let output_id = truncated.then(|| outputs.put(redacted.clone()));
                        Ok(json!({
                            "path": path,
                            "content": &redacted[..end],
                            "truncated": truncated,
                            "total_bytes": redacted.len(),
                            "output_id": output_id,
                        }))
                    }
                    .await;
                    reply_json(Some(tx), res);
                });
                self.track_host_pool_task(is_bg, task, cx);
            }
            "sftp_write" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let Some(path) = args.get("path").and_then(|v| v.as_str()).map(str::to_owned)
                else {
                    send_reply(Some(tx), Err("Missing path".into()));
                    return;
                };
                let Some(content) = args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                else {
                    send_reply(Some(tx), Err("Missing content".into()));
                    return;
                };
                if content.len() > 262_144 {
                    send_reply(
                        Some(tx),
                        Err("sftp_write exceeds 256 KiB; use file_transfer_start".into()),
                    );
                    return;
                }
                let overwrite = args
                    .get("overwrite")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let assessment = assess_mcp_action(McpActionKind::SftpWrite { overwrite });
                let summary = format!(
                    "write {path} ({} bytes, overwrite={overwrite})",
                    content.len()
                );
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "sftp_write",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    target.session_id(),
                    summary,
                    assessment,
                    PendingAction::SftpWrite {
                        target,
                        path,
                        content,
                        overwrite,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "sftp_manage" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let Some(action) = args
                    .get("action")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                else {
                    send_reply(Some(tx), Err("Missing action".into()));
                    return;
                };
                let Some(path) = args.get("path").and_then(|v| v.as_str()).map(str::to_owned)
                else {
                    send_reply(Some(tx), Err("Missing path".into()));
                    return;
                };
                let new_path = args
                    .get("new_path")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                let mode = args.get("mode").and_then(|v| v.as_u64()).map(|m| m as u32);
                let assessment = assess_mcp_action(McpActionKind::SftpManage { action: &action });
                let summary = format!("{action} {path}");
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "sftp_manage",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    target.session_id(),
                    summary,
                    assessment,
                    PendingAction::SftpManage {
                        target,
                        action,
                        path,
                        new_path,
                        mode,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "file_transfer_start" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let direction = args
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let is_upload = match direction.as_str() {
                    "upload" => true,
                    "download" => false,
                    other => {
                        send_reply(Some(tx), Err(format!("Unsupported direction '{other}'")));
                        return;
                    }
                };
                let local_str = args
                    .get("local_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let remote_path = args
                    .get("remote_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                if remote_path.is_empty() {
                    send_reply(Some(tx), Err("Missing remote_path".into()));
                    return;
                }
                let local_path = match validate_local_transfer_path(local_str, is_upload) {
                    Ok(p) => p,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let overwrite = args
                    .get("overwrite")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let assessment = assess_mcp_action(McpActionKind::FileTransfer {
                    direction: &direction,
                    overwrite,
                });
                let summary = format!("{direction} {} <-> {remote_path}", local_path.display());
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "file_transfer_start",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    target.session_id(),
                    summary,
                    assessment,
                    PendingAction::FileTransferStart {
                        target,
                        direction,
                        local_path,
                        remote_path,
                        overwrite,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            "file_transfer_control" => {
                let action = args
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("status");
                let guard = self.command_control.transfers.lock();
                if action == "list" {
                    let list: Vec<Value> = guard
                        .values()
                        .map(|t| {
                            json!({
                                "transfer_id": t.id,
                                "direction": t.direction,
                                "target": t.target_label,
                                "remote_path": t.remote_path,
                                "local_path": t.local_path,
                                "bytes_done": t.bytes_done.load(Ordering::Relaxed),
                                "bytes_total": t.bytes_total,
                                "state": t.state,
                                "error": t.error,
                            })
                        })
                        .collect();
                    reply_json(Some(tx), Ok(json!({ "transfers": list })));
                    return;
                }
                let Some(id) = args
                    .get("transfer_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                else {
                    send_reply(Some(tx), Err("Invalid or missing transfer_id".into()));
                    return;
                };
                let Some(rec) = guard.get(&id) else {
                    send_reply(Some(tx), Err("Transfer not found".into()));
                    return;
                };
                if action == "cancel" {
                    rec.cancel.cancel();
                    reply_json(
                        Some(tx),
                        Ok(json!({ "transfer_id": id, "cancel_requested": true })),
                    );
                } else {
                    reply_json(
                        Some(tx),
                        Ok(json!({
                            "transfer_id": rec.id,
                            "direction": rec.direction,
                            "target": rec.target_label,
                            "remote_path": rec.remote_path,
                            "local_path": rec.local_path,
                            "bytes_done": rec.bytes_done.load(Ordering::Relaxed),
                            "bytes_total": rec.bytes_total,
                            "state": rec.state,
                            "error": rec.error,
                        })),
                    );
                }
            }
            "remote_metrics" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                // Return live state for local terminals if no SSH handle
                if let ResolvedTarget::Session {
                    session_id,
                    protocol,
                    ssh: None,
                    ..
                } = &target
                {
                    let state = self
                        .live_terminal(*session_id)
                        .map(|m| m.state.label().to_owned())
                        .unwrap_or_else(|| "unknown".into());
                    reply_json(
                        Some(tx),
                        Ok(json!({
                            "session_id": session_id,
                            "state": state,
                            "protocol": protocol,
                        })),
                    );
                    return;
                }
                let pool = self.command_control.host_pool.clone();
                let is_bg = matches!(target, ResolvedTarget::Host { .. });
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let conn = open_ssh_for_target(&target, &pool).await?;
                        let first = conn
                            .exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 64 * 1024)
                            .await
                            .map_err(|e| format!("Metrics probe failed: {e}"))?;
                        let mut ring = MonitorRingBuffer::new(4);
                        let first_sample = ring.push_from_proc_output(&first, 1.0);
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        let second = conn
                            .exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 64 * 1024)
                            .await
                            .ok();
                        let sample = second
                            .as_deref()
                            .and_then(|s| ring.push_from_proc_output(s, 0.2))
                            .or(first_sample)
                            .ok_or("Host did not return parseable /proc metrics")?;
                        Ok(json!({
                            "target": target.label(),
                            "cpu_percent": sample.cpu_percent,
                            "mem_used_mib": sample.mem_used_mib,
                            "mem_total_mib": sample.mem_total_mib,
                            "load_1m": sample.load_1m,
                            "disk_used_percent": sample.disk_used_percent,
                            "net_rx_bytes_per_sec": sample.net_rx_bytes_per_sec,
                            "net_tx_bytes_per_sec": sample.net_tx_bytes_per_sec,
                        }))
                    }
                    .await;
                    reply_json(Some(tx), res);
                });
                self.track_host_pool_task(is_bg, task, cx);
            }
            "remote_system" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let action = args
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("processes");
                if action == "signal" {
                    let Some(pid) = args.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32)
                    else {
                        send_reply(Some(tx), Err("Missing pid".into()));
                        return;
                    };
                    let sig_str = args
                        .get("signal")
                        .and_then(|v| v.as_str())
                        .unwrap_or("TERM")
                        .to_owned();
                    let signal = match sig_str.to_ascii_uppercase().as_str() {
                        "TERM" | "SIGTERM" => Signal::Terminate,
                        "KILL" | "SIGKILL" => Signal::Kill,
                        other => {
                            send_reply(
                                Some(tx),
                                Err(format!(
                                    "Unsupported signal '{other}' (expected TERM or KILL)"
                                )),
                            );
                            return;
                        }
                    };
                    let assessment =
                        assess_mcp_action(McpActionKind::ProcessSignal { signal: &sig_str });
                    let target_ips = target_ips_for_target(&target);
                    self.evaluate_and_enqueue_mcp(
                        config,
                        client_name,
                        "remote_system",
                        vec![target.label()],
                        target_ips,
                        target.audit_target(),
                        target.session_id(),
                        format!("signal {sig_str} pid={pid}"),
                        assessment,
                        PendingAction::ProcessSignal {
                            target,
                            pid,
                            signal_name: sig_str,
                            signal,
                        },
                        tx,
                        window,
                        cx,
                    );
                    return;
                }
                let action = action.to_owned();
                let pool = self.command_control.host_pool.clone();
                let is_bg = matches!(target, ResolvedTarget::Host { .. });
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let conn = open_ssh_for_target(&target, &pool).await?;
                        let ops = RemoteOps(conn);
                        let stop = CancellationToken::new();
                        match action.as_str() {
                            "processes" => {
                                let procs =
                                    ops.processes(&stop).await.map_err(|e| e.to_string())?;
                                let list: Vec<Value> = procs
                                    .into_iter()
                                    .take(100)
                                    .map(|p| {
                                        json!({
                                            "pid": p.pid,
                                            "ppid": p.ppid,
                                            "user": p.user,
                                            "name": p.name,
                                            "cpu_percent": p.cpu,
                                            "memory_percent": p.memory,
                                            "rss_kib": p.rss_kib,
                                            "elapsed": p.elapsed,
                                            "command": redact(&p.command).text,
                                            "critical": p.critical(),
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "processes": list, "count": list.len() }))
                            }
                            "ports" => {
                                let ports = ops
                                    .listening_ports(&stop)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                let list: Vec<Value> = ports
                                    .into_iter()
                                    .map(|p| {
                                        json!({
                                            "protocol": p.protocol,
                                            "address": p.address,
                                            "port": p.port,
                                            "pid": p.pid,
                                            "process": p.process,
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "ports": list, "count": list.len() }))
                            }
                            other => Err(format!("Unsupported remote_system action '{other}'")),
                        }
                    }
                    .await;
                    reply_json(Some(tx), res);
                });
                self.track_host_pool_task(is_bg, task, cx);
            }
            "remote_containers" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let action = args
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("list");
                if matches!(action, "start" | "stop" | "restart") {
                    let Some(cid) = args
                        .get("container_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                    else {
                        send_reply(Some(tx), Err("Missing container_id".into()));
                        return;
                    };
                    let c_action = match action {
                        "start" => ContainerAction::Start,
                        "stop" => ContainerAction::Stop,
                        _ => ContainerAction::Restart,
                    };
                    let assessment = assess_mcp_action(McpActionKind::ContainerAction { action });
                    let target_ips = target_ips_for_target(&target);
                    self.evaluate_and_enqueue_mcp(
                        config,
                        client_name,
                        "remote_containers",
                        vec![target.label()],
                        target_ips,
                        target.audit_target(),
                        target.session_id(),
                        format!("container {action} {cid}"),
                        assessment,
                        PendingAction::ContainerAction {
                            target,
                            container_id: cid,
                            action_name: action.to_owned(),
                            action: c_action,
                        },
                        tx,
                        window,
                        cx,
                    );
                    return;
                }
                let action = action.to_owned();
                let cid = args
                    .get("container_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                let pool = self.command_control.host_pool.clone();
                let is_bg = matches!(target, ResolvedTarget::Host { .. });
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let conn = open_ssh_for_target(&target, &pool).await?;
                        let ops = RemoteOps(conn);
                        let stop = CancellationToken::new();
                        let engine = match ops.detect_engine(&stop).await.map_err(|e| e.to_string())? {
                            pipit_remote_ops::Availability::Ready(e, _) => e,
                            other => return Err(format!("Container engine unavailable: {other:?}")),
                        };
                        match action.as_str() {
                            "list" => {
                                let inv = ops
                                    .inventory(engine, &stop)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                let list: Vec<Value> = inv
                                    .containers
                                    .into_iter()
                                    .map(|c| {
                                        json!({
                                            "id": c.id,
                                            "name": c.name,
                                            "image": c.image,
                                            "state": c.state,
                                            "project": c.project,
                                            "service": c.service,
                                        })
                                    })
                                    .collect();
                                Ok(json!({
                                    "engine": match engine { Engine::Docker => "docker", Engine::Podman => "podman" },
                                    "containers": list,
                                }))
                            }
                            "inspect" => {
                                let cid = cid.as_deref().ok_or("Missing container_id")?;
                                let details = ops
                                    .inspect_container(engine, cid, &stop)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                Ok(json!({
                                    "id": cid,
                                    "environment": details.environment.iter().map(|e| redact(e).text).collect::<Vec<_>>(),
                                    "mounts": details.mounts.iter().map(ToString::to_string).collect::<Vec<_>>(),
                                }))
                            }
                            other => Err(format!("Unsupported remote_containers action '{other}'")),
                        }
                    }
                    .await;
                    reply_json(Some(tx), res);
                });
                self.track_host_pool_task(is_bg, task, cx);
            }
            "tunnel_list" => {
                let mut tunnels = Vec::new();
                for (&sid, drawer) in &self.session_drawers {
                    if !in_session_scope(config, sid, &self.registry) {
                        continue;
                    }
                    tunnels.push(json!({
                        "session_id": sid,
                        "running_count": drawer.tunnel_manager.running_count(),
                    }));
                }
                reply_json(Some(tx), Ok(json!({ "tunnels": tunnels })));
            }
            "note_query" => {
                reply_json(Some(tx), self.exec_note_query(&args));
            }
            "note_edit" => {
                let action = args
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("update");
                let assessment = assess_mcp_action(McpActionKind::NoteEdit);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "note_edit",
                    vec!["Workspace Notes".into()],
                    Vec::new(),
                    "workspace:notes".into(),
                    SessionId(Uuid::nil()),
                    format!("note_edit {action}"),
                    assessment,
                    PendingAction::NoteEdit { args },
                    tx,
                    window,
                    cx,
                );
            }
            "snippet_query" => {
                reply_json(Some(tx), self.exec_snippet_query(&args));
            }
            "desktop_screenshot" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let sid = target.session_id();
                let res = self.capture_desktop_screenshot(sid, &args, cx);
                send_reply(Some(tx), res);
            }
            "desktop_act" => {
                let target = match self.resolve_mcp_target(config, &args) {
                    Ok(t) => t,
                    Err(e) => {
                        send_reply(Some(tx), Err(e));
                        return;
                    }
                };
                let sid = target.session_id();
                if self.live_desktop(sid).is_none() {
                    send_reply(
                        Some(tx),
                        Err("desktop_act requires a running RDP/VNC desktop session".into()),
                    );
                    return;
                }
                // Check human-takeover guard
                if let Some(fb) = self
                    .panels
                    .get(&sid)
                    .and_then(|panel| panel.read(cx).desktop_framebuffer(cx))
                {
                    let last = fb.last_user_input_ms();
                    let now = now_ms().max(0) as u64;
                    if last > 0 && now.saturating_sub(last) < HUMAN_TAKEOVER_WINDOW_MS {
                        send_reply(
                            Some(tx),
                            Err("Human user recently interacted with this desktop session; stop and ask before continuing.".into()),
                        );
                        return;
                    }
                }
                let Some(actions) = args.get("actions").and_then(|v| v.as_array()).cloned() else {
                    send_reply(Some(tx), Err("Missing actions array".into()));
                    return;
                };
                if actions.is_empty() || actions.len() > 12 {
                    send_reply(Some(tx), Err("actions must contain 1..=12 steps".into()));
                    return;
                }
                let has_system_chord = actions.iter().any(|step| {
                    step.get("key").and_then(|v| v.as_str()).is_some_and(|k| {
                        let low = k.to_ascii_lowercase();
                        low.contains("alt+tab")
                            || low.contains("ctrl+alt+del")
                            || low.contains("meta+")
                            || low.contains("super+")
                    })
                });
                let settle_ms = args
                    .get("settle_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(250)
                    .min(5000);
                let return_screenshot = args
                    .get("screenshot")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let detail = args
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .unwrap_or("standard")
                    .to_owned();
                let assessment = assess_mcp_action(McpActionKind::DesktopAct { has_system_chord });
                let target_ips = target_ips_for_target(&target);
                self.evaluate_and_enqueue_mcp(
                    config,
                    client_name,
                    "desktop_act",
                    vec![target.label()],
                    target_ips,
                    target.audit_target(),
                    sid,
                    format!("desktop_act ({} step(s))", actions.len()),
                    assessment,
                    PendingAction::DesktopAct {
                        session_id: sid,
                        actions,
                        settle_ms,
                        return_screenshot,
                        detail,
                    },
                    tx,
                    window,
                    cx,
                );
            }
            other => {
                send_reply(Some(tx), Err(format!("Unknown MCP tool '{other}'")));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_and_enqueue_mcp(
        &mut self,
        config: &McpSettings,
        client_name: Option<String>,
        tool_name: &str,
        target_labels: Vec<String>,
        target_ips: Vec<String>,
        audit_target: String,
        session_id: SessionId,
        summary: String,
        assessment: Assessment,
        action: PendingAction,
        tx: McpReply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session_low_approved =
            !session_id.0.is_nil() && self.command_control.approved_sessions.contains(&session_id);
        let decision = assessment.mcp_decision(config.access_level, session_low_approved, true);
        let timeout_secs = config.approval_timeout_secs.clamp(15, 300);
        let timeout = Duration::from_secs(timeout_secs);
        let pending = PendingApproval {
            id: Uuid::new_v4(),
            source: CommandSource::Mcp,
            client_name,
            tool_name: tool_name.to_owned(),
            target_labels,
            target_ips,
            audit_target,
            session_id,
            summary,
            assessment,
            ai_note: None,
            deadline: Instant::now() + timeout,
            timeout_secs,
            action,
            reply: Some(tx),
        };
        self.push_mcp_history_entry(McpHistoryEntry::from_pending(&pending, "pending"));

        match decision {
            McpDecision::Deny => {
                self.audit_pending(&pending, "read-only-denied");
                send_reply(
                    pending.reply,
                    Err("Blocked by MCP Read-Only policy. Switch access level in PipitTerm Settings.".into()),
                );
            }
            McpDecision::Allow => {
                self.execute_approved_action(pending, Approval::Automatic, cx);
            }
            McpDecision::Ask => {
                self.enqueue_human_approval(pending, timeout, window, cx);
            }
            McpDecision::AiReview => {
                // "AI 审批" — consult active AI provider asynchronously
                let lang = self.lang();
                let settings = self.settings_store.snapshot();
                let provider = settings.ai.resolve_selection(None).map(|(p, model)| {
                    let mut cloned = p.clone();
                    cloned.model = model;
                    cloned
                });
                let Some(provider) = provider else {
                    let mut escalated = pending;
                    escalated.ai_note = Some(
                        tr(
                            self.lang(),
                            "No AI model configured — escalated to manual review.",
                            "未配置 AI 模型，已转人工审批。",
                        )
                        .to_owned(),
                    );
                    self.enqueue_human_approval(escalated, timeout, window, cx);
                    return;
                };
                self.update_mcp_history(pending.id, "reviewing", None, None);

                let vault = Arc::clone(&self.vault);
                let tool = pending.tool_name.clone();
                let target_str = pending.target_labels.join(", ");
                let summary_str = pending.summary.clone();
                let risk = pending.assessment;
                let handle = self.tokio_handle.clone();

                cx.spawn_in(window, async move |this, cx| {
                    let verdict = handle
                        .spawn(async move {
                            review_mcp_action(
                                &provider,
                                &vault,
                                &tool,
                                &target_str,
                                &summary_str,
                                risk,
                            )
                            .await
                        })
                        .await
                        .unwrap_or_else(|_| AiReviewVerdict::Ask {
                            reason: tr(
                                lang,
                                "AI review task interrupted; escalated to manual approval",
                                "AI 审批任务已中断，已转人工审批",
                            )
                            .into(),
                        });
                    let _ = this.update_in(cx, |this, window, cx| match verdict {
                        AiReviewVerdict::Allow { .. } => {
                            this.execute_approved_action(pending, Approval::Automatic, cx);
                        }
                        AiReviewVerdict::Deny { reason } => {
                            this.audit_pending(&pending, "ai-denied");
                            send_reply(
                                pending.reply,
                                Err(format!("Denied by AI reviewer: {reason}")),
                            );
                        }
                        AiReviewVerdict::Ask { reason } => {
                            let mut escalated = pending;
                            escalated.ai_note = Some(reason);
                            escalated.deadline = Instant::now() + timeout;
                            escalated.timeout_secs = timeout.as_secs().max(1);
                            this.update_mcp_history(escalated.id, "pending", None, None);
                            this.enqueue_human_approval(escalated, timeout, window, cx);
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn enqueue_human_approval(
        &mut self,
        pending: PendingApproval,
        timeout: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.command_control.pending_queue.len() >= MAX_PENDING_QUEUE {
            self.audit_pending(&pending, "approval-queue-full");
            send_reply(
                pending.reply,
                Err("Approval queue is full (max 8 pending requests)".into()),
            );
            return;
        }
        let id = pending.id;
        self.command_control.pending_queue.push_back(pending);
        // Surface the Right Rail approval queue and Approvals tab non-blockingly!
        self.command_control.selected_tab = Some(McpPanelTab::Approvals);
        if self.active_right_tool != Some(RightRailTool::CommandJobs) {
            self.active_right_tool = Some(RightRailTool::CommandJobs);
        }
        self.sync_mcp_runtime_snapshot(cx);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(timeout).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this
                    .command_control
                    .pending_queue
                    .iter()
                    .any(|p| p.id == id)
                {
                    this.resolve_approval_by_id(id, Approval::TimedOut, window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn resolve_approval_by_id(
        &mut self,
        id: Uuid,
        decision: Approval,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self
            .command_control
            .pending_queue
            .iter()
            .position(|p| p.id == id)
        else {
            return;
        };
        let pending = self.command_control.pending_queue.remove(pos).unwrap();
        self.sync_mcp_runtime_snapshot(cx);

        let config = self.settings_store.snapshot();
        if matches!(decision, Approval::Denied | Approval::TimedOut)
            || pending.deadline <= Instant::now()
        {
            let status = if decision == Approval::Denied {
                "denied"
            } else {
                "approval-expired"
            };
            self.audit_pending(&pending, status);
            send_reply(pending.reply, Err(status.into()));
            cx.notify();
            return;
        }
        if self.vault.status() == VaultStatus::Locked
            || (matches!(pending.source, CommandSource::Mcp) && !config.mcp.enabled)
            || pending.reply.as_ref().is_some_and(|tx| tx.is_closed())
        {
            self.audit_pending(&pending, "target-unavailable");
            send_reply(
                pending.reply,
                Err("Command permission or target changed".into()),
            );
            cx.notify();
            return;
        }
        if decision == Approval::Session
            && matches!(pending.source, CommandSource::Mcp)
            && pending.assessment.level == CommandRisk::Low
            && !pending.session_id.0.is_nil()
        {
            self.command_control
                .approved_sessions
                .insert(pending.session_id);
        }
        self.execute_approved_action(pending, decision, cx);
        cx.notify();
    }

    fn execute_approved_action(
        &mut self,
        pending: PendingApproval,
        approval: Approval,
        cx: &mut Context<Self>,
    ) {
        let decision_label = match approval {
            Approval::Once => "allowed-once",
            Approval::Session => "allowed-for-session",
            _ => "allowed-automatically",
        };
        let mut audit = self.audit_pending(&pending, decision_label);
        let PendingApproval {
            id,
            source,
            session_id,
            target_labels,
            action,
            reply,
            ..
        } = pending;

        match action {
            PendingAction::BackgroundCommand {
                target,
                command,
                timeout_secs,
            } => {
                if self
                    .command_control
                    .jobs
                    .iter()
                    .filter(|j| j.info.state == "running")
                    .count()
                    >= MAX_RUNNING
                {
                    self.update_mcp_history(id, "failed", None, None);
                    send_reply(reply, Err("Background command queue is full".into()));
                    return;
                }
                let cancel = CancellationToken::new();
                let label = target_labels
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Terminal".into());
                let host = target.host_info();
                let host_key = HostGroupKey::for_target(&host, session_id, &label);
                self.command_control.jobs.push_front(Job {
                    info: JobInfo {
                        job_id: id,
                        session_id,
                        state: "running",
                        output: String::new(),
                        exit_code: None,
                        truncated: false,
                    },
                    label,
                    host_key,
                    host,
                    source,
                    cancel: cancel.clone(),
                });
                while self.command_control.jobs.len() > MAX_HISTORY {
                    if let Some(pos) = self
                        .command_control
                        .jobs
                        .iter()
                        .rposition(|j| j.info.state != "running")
                    {
                        self.command_control.jobs.remove(pos);
                    } else {
                        break;
                    }
                }
                if reply.is_none() {
                    self.toast_message = Some(
                        tr(
                            self.lang(),
                            "Command started. View it in MCP Tasks.",
                            "命令已启动，可在右上角「MCP 任务」查看。",
                        )
                        .into(),
                    );
                }
                reply_json(reply, Ok(json!({ "job_id": id, "state": "running" })));

                let pool = self.command_control.host_pool.clone();
                let active_ops = Arc::clone(&self.command_control.active_host_ops);
                let live_term = match &target {
                    ResolvedTarget::Session { session_id, .. } => self
                        .live_terminal_runtime(*session_id)
                        .filter(|t| !t.engine().modes().alt_screen),
                    ResolvedTarget::Host { host } => {
                        active_ops.lock().insert(
                            host.meta.id,
                            ActiveHostOp {
                                summary: format!("terminal_start · {}", redact(&command).text),
                                host: McpHostInfo::from_profile(host),
                            },
                        );
                        None
                    }
                    ResolvedTarget::Files { .. } => None,
                };
                let host_id = match &target {
                    ResolvedTarget::Host { host } => Some(host.meta.id),
                    ResolvedTarget::Session { .. } | ResolvedTarget::Files { .. } => None,
                };
                let start = Instant::now();
                let task = self.tokio_handle.spawn(async move {
                    let result = if let Some(term) = live_term {
                        run_command_in_terminal(
                            term,
                            &command,
                            Duration::from_secs(timeout_secs),
                            cancel,
                            MAX_CAPTURE_BYTES,
                        )
                        .await
                        .map_err(|err| (Some(err), String::new()))
                    } else {
                        match resolve_command_target(&target, &pool).await {
                            Ok(ct) => ct
                                .run_capped(
                                    &command,
                                    Duration::from_secs(timeout_secs),
                                    cancel,
                                    MAX_CAPTURE_BYTES,
                                )
                                .await
                                .map_err(|err| (Some(err), String::new())),
                            Err(err) => Err((None, err)),
                        }
                    };
                    if let Some(hid) = host_id {
                        active_ops.lock().remove(&hid);
                    }
                    match result {
                        Ok(result) => JobInfo {
                            job_id: id,
                            session_id,
                            state: "finished",
                            exit_code: result.exit_code,
                            output: redact(&crate::ui_kit::strip_ansi_escapes(
                                &String::from_utf8_lossy(&result.output),
                            ))
                            .text,
                            truncated: result.truncated,
                        },
                        Err((Some(error), _)) => JobInfo {
                            job_id: id,
                            session_id,
                            state: match error {
                                CommandError::Cancelled => "stopped",
                                CommandError::Timeout => "timed-out",
                                CommandError::Failed => "failed",
                            },
                            exit_code: None,
                            output: String::new(),
                            truncated: false,
                        },
                        Err((None, err)) => JobInfo {
                            job_id: id,
                            session_id,
                            state: "failed",
                            exit_code: None,
                            output: err,
                            truncated: false,
                        },
                    }
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(info) = task.await {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(job) = this
                                .command_control
                                .jobs
                                .iter_mut()
                                .find(|j| j.info.job_id == id)
                            {
                                job.info = info.clone();
                            }
                            let history_state = match info.state {
                                "finished" => "completed",
                                "stopped" => "cancelled",
                                "timed-out" => "timed-out",
                                _ => "failed",
                            };
                            this.update_mcp_history(id, history_state, None, info.exit_code);
                            audit.decision = info.state.into();
                            audit.elapsed_ms = Some(start.elapsed().as_millis() as u64);
                            audit.exit_code = info.exit_code;
                            this.write_audit(audit);
                            cx.notify();
                        });
                    }
                })
                .detach();
                cx.notify();
            }
            PendingAction::SyncExec {
                target,
                command,
                timeout_secs,
            } => {
                let pool = self.command_control.host_pool.clone();
                let outputs = self.command_control.outputs.clone();
                let active_ops = Arc::clone(&self.command_control.active_host_ops);
                let exec_cancels = Arc::clone(&self.command_control.active_exec_cancels);
                let cancel = CancellationToken::new();
                let target_sessions = if target.session_id().0.is_nil() {
                    Vec::new()
                } else {
                    vec![target.session_id()]
                };
                exec_cancels
                    .lock()
                    .insert(id, (target_sessions, cancel.clone()));
                let live_term = match &target {
                    ResolvedTarget::Session { session_id, .. } => self
                        .live_terminal_runtime(*session_id)
                        .filter(|t| !t.engine().modes().alt_screen),
                    ResolvedTarget::Host { host } => {
                        active_ops.lock().insert(
                            host.meta.id,
                            ActiveHostOp {
                                summary: format!("terminal_exec · {}", redact(&command).text),
                                host: McpHostInfo::from_profile(host),
                            },
                        );
                        None
                    }
                    ResolvedTarget::Files { .. } => None,
                };
                let host_id = match &target {
                    ResolvedTarget::Host { host } => Some(host.meta.id),
                    ResolvedTarget::Session { .. } | ResolvedTarget::Files { .. } => None,
                };
                let execution_mode = if live_term.is_some() {
                    "inline_pty"
                } else {
                    "ssh_exec"
                };
                let start = Instant::now();
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let out = if let Some(term) = live_term {
                            run_command_in_terminal(
                                term,
                                &command,
                                Duration::from_secs(timeout_secs),
                                cancel.clone(),
                                MAX_CAPTURE_BYTES,
                            )
                            .await
                            .map_err(|e| format!("Command failed: {e}"))?
                        } else {
                            let ct = resolve_command_target(&target, &pool).await?;
                            ct.run_capped(
                                &command,
                                Duration::from_secs(timeout_secs),
                                cancel.clone(),
                                MAX_CAPTURE_BYTES,
                            )
                            .await
                            .map_err(|e| format!("Command failed: {e}"))?
                        };
                        let cleaned = redact(&crate::ui_kit::strip_ansi_escapes(
                            &String::from_utf8_lossy(&out.output),
                        ))
                        .text;
                        let total = cleaned.len();
                        let (preview, output_id, next_offset) = if total <= MAX_INLINE_OUTPUT_BYTES
                        {
                            (cleaned, None, None)
                        } else {
                            let mut end = MAX_INLINE_OUTPUT_BYTES;
                            while end > 0 && !cleaned.is_char_boundary(end) {
                                end -= 1;
                            }
                            let oid = outputs.put(cleaned.clone());
                            (cleaned[..end].to_owned(), Some(oid), Some(end))
                        };
                        Ok(json!({
                            "target": target.label(),
                            "execution_mode": execution_mode,
                            "exit_code": out.exit_code,
                            "elapsed_ms": start.elapsed().as_millis() as u64,
                            "output": preview,
                            "truncated": out.truncated || output_id.is_some(),
                            "output_id": output_id,
                            "next_offset": next_offset,
                            "total_bytes": total,
                        }))
                    }
                    .await;
                    exec_cancels.lock().remove(&id);
                    if let Some(hid) = host_id {
                        active_ops.lock().remove(&hid);
                    }
                    let exit_code = res
                        .as_ref()
                        .ok()
                        .and_then(|value| value.get("exit_code"))
                        .and_then(|value| value.as_i64())
                        .map(|code| code as i32);
                    let ok = res.is_ok();
                    reply_json(reply, res);
                    (ok, exit_code)
                });
                cx.spawn(async move |this, cx| {
                    let (ok, exit_code) = task.await.unwrap_or((false, None));
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            exit_code,
                        );
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            }
            PendingAction::BatchExec {
                targets,
                command,
                timeout_secs,
            } => {
                let pool = self.command_control.host_pool.clone();
                let outputs = self.command_control.outputs.clone();
                let active_ops = Arc::clone(&self.command_control.active_host_ops);
                let exec_cancels = Arc::clone(&self.command_control.active_exec_cancels);
                let cancel = CancellationToken::new();
                let target_sessions: Vec<SessionId> = targets
                    .iter()
                    .map(ResolvedTarget::session_id)
                    .filter(|sid| !sid.0.is_nil())
                    .collect();
                exec_cancels
                    .lock()
                    .insert(id, (target_sessions, cancel.clone()));
                let mut resolved_items = Vec::with_capacity(targets.len());
                for target in targets {
                    let live_term = match &target {
                        ResolvedTarget::Session { session_id, .. } => self
                            .live_terminal_runtime(*session_id)
                            .filter(|t| !t.engine().modes().alt_screen),
                        ResolvedTarget::Host { host } => {
                            active_ops.lock().insert(
                                host.meta.id,
                                ActiveHostOp {
                                    summary: format!(
                                        "terminal_exec_many · {}",
                                        redact(&command).text
                                    ),
                                    host: McpHostInfo::from_profile(host),
                                },
                            );
                            None
                        }
                        ResolvedTarget::Files { .. } => None,
                    };
                    resolved_items.push((target, live_term));
                }
                let task = self.tokio_handle.spawn(async move {
                    let mut results = Vec::with_capacity(resolved_items.len());
                    for (target, live_term) in resolved_items {
                        let label = target.label();
                        let host_id = match &target {
                            ResolvedTarget::Host { host } => Some(host.meta.id),
                            ResolvedTarget::Session { .. } | ResolvedTarget::Files { .. } => None,
                        };
                        let res = if cancel.is_cancelled() {
                            Err(CommandError::Cancelled.to_string())
                        } else if let Some(term) = live_term {
                            run_command_in_terminal(
                                term,
                                &command,
                                Duration::from_secs(timeout_secs),
                                cancel.clone(),
                                MAX_CAPTURE_BYTES,
                            )
                            .await
                            .map_err(|e| e.to_string())
                        } else {
                            async {
                                let ct = resolve_command_target(&target, &pool).await?;
                                ct.run_capped(
                                    &command,
                                    Duration::from_secs(timeout_secs),
                                    cancel.clone(),
                                    MAX_CAPTURE_BYTES,
                                )
                                .await
                                .map_err(|e| e.to_string())
                            }
                            .await
                        };
                        if let Some(hid) = host_id {
                            active_ops.lock().remove(&hid);
                        }
                        match res {
                            Ok(out) => {
                                let cleaned = redact(&crate::ui_kit::strip_ansi_escapes(
                                    &String::from_utf8_lossy(&out.output),
                                ))
                                .text;
                                let total = cleaned.len();
                                let (preview, output_id, next_offset) =
                                    if total <= MAX_INLINE_OUTPUT_BYTES {
                                        (cleaned, None, None)
                                    } else {
                                        let mut end = MAX_INLINE_OUTPUT_BYTES;
                                        while end > 0 && !cleaned.is_char_boundary(end) {
                                            end -= 1;
                                        }
                                        let oid = outputs.put(cleaned.clone());
                                        (cleaned[..end].to_owned(), Some(oid), Some(end))
                                    };
                                results.push(json!({
                                    "target": label,
                                    "ok": true,
                                    "exit_code": out.exit_code,
                                    "output": preview,
                                    "output_id": output_id,
                                    "next_offset": next_offset,
                                    "total_bytes": total,
                                }));
                            }
                            Err(err) => {
                                results.push(json!({
                                    "target": label,
                                    "ok": false,
                                    "error": err,
                                }));
                            }
                        }
                    }
                    exec_cancels.lock().remove(&id);
                    let ok = results
                        .iter()
                        .all(|item| item.get("ok").and_then(|v| v.as_bool()).unwrap_or(false));
                    reply_json(reply, Ok(json!({ "results": results })));
                    ok
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            }
            PendingAction::TerminalSend { session_id, bytes } => {
                let res = self
                    .registry
                    .get(session_id)
                    .and_then(|h| h.runtime_as::<TerminalSession>())
                    .ok_or_else(|| "Terminal session unavailable".to_owned())
                    .and_then(|term| {
                        term.write_input(&bytes)
                            .map_err(|e| format!("Failed to write to terminal: {e}"))?;
                        Ok(json!({ "session_id": session_id, "bytes_sent": bytes.len() }))
                    });
                let ok = res.is_ok();
                reply_json(reply, res);
                self.update_mcp_history(id, if ok { "completed" } else { "failed" }, None, None);
            }
            PendingAction::SftpWrite {
                target,
                path,
                content,
                overwrite,
            } => {
                let pool = self.command_control.host_pool.clone();
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let sftp = open_sftp_for_target(&target, &pool).await?;
                        let policy = if overwrite {
                            match sftp.read_text(&path).await {
                                Ok(existing) => RemoteEditPolicy::Replace(existing.revision),
                                Err(_) => RemoteEditPolicy::Create,
                            }
                        } else {
                            RemoteEditPolicy::Create
                        };
                        sftp.save_text(&path, &content, policy, CancellationToken::new())
                            .await
                            .map_err(|e| format!("sftp_write failed: {e}"))?;
                        Ok(json!({ "path": path, "bytes_written": content.len(), "written": true }))
                    }
                    .await;
                    let ok = res.is_ok();
                    reply_json(reply, res);
                    ok
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
            }
            PendingAction::SftpManage {
                target,
                action,
                path,
                new_path,
                mode,
            } => {
                let pool = self.command_control.host_pool.clone();
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let sftp = open_sftp_for_target(&target, &pool).await?;
                        match action.as_str() {
                            "mkdir" => sftp.mkdir(&path).await.map_err(|e| e.to_string())?,
                            "rename" => {
                                let dst = new_path.as_deref().ok_or("Missing new_path")?;
                                sftp.rename(&path, dst).await.map_err(|e| e.to_string())?;
                            }
                            "chmod" => {
                                let m = mode.ok_or("Missing mode")?;
                                sftp.chmod(&path, m).await.map_err(|e| e.to_string())?;
                            }
                            "delete" => {
                                if sftp.remove_file(&path).await.is_err() {
                                    sftp.remove_dir(&path).await.map_err(|e| e.to_string())?;
                                }
                            }
                            other => {
                                return Err(format!("Unsupported sftp_manage action '{other}'"));
                            }
                        }
                        Ok(json!({ "action": action, "path": path, "ok": true }))
                    }
                    .await;
                    let ok = res.is_ok();
                    reply_json(reply, res);
                    ok
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
            }
            PendingAction::FileTransferStart {
                target,
                direction,
                local_path,
                remote_path,
                overwrite,
            } => {
                let transfer_id = Uuid::new_v4();
                let cancel = CancellationToken::new();
                let bytes_done = Arc::new(AtomicU64::new(0));
                let is_upload = direction == "upload";
                let conflict = if overwrite {
                    ConflictPolicy::Overwrite
                } else {
                    ConflictPolicy::Ask
                };
                let bytes_total = if is_upload {
                    std::fs::metadata(&local_path)
                        .map(|metadata| metadata.len())
                        .unwrap_or(0)
                } else {
                    0
                };
                let host = target.host_info();
                let target_label = target.label();
                let host_key = HostGroupKey::for_target(&host, target.session_id(), &target_label);
                {
                    let mut transfers = self.command_control.transfers.lock();
                    transfers.insert(
                        transfer_id,
                        McpTransferRecord {
                            id: transfer_id,
                            direction: direction.clone(),
                            target_label,
                            host_key,
                            host,
                            remote_path: remote_path.clone(),
                            local_path: local_path.to_string_lossy().into_owned(),
                            bytes_done: Arc::clone(&bytes_done),
                            bytes_total,
                            state: "transferring".into(),
                            error: None,
                            cancel: cancel.clone(),
                        },
                    );
                    while transfers.len() > MAX_HISTORY {
                        let Some(stale_id) = transfers
                            .iter()
                            .find(|(_, rec)| rec.state != "transferring")
                            .map(|(&tid, _)| tid)
                        else {
                            break;
                        };
                        transfers.remove(&stale_id);
                    }
                }
                reply_json(
                    reply,
                    Ok(json!({
                        "transfer_id": transfer_id,
                        "protocol": "sftp",
                        "direction": direction,
                        "bytes_total": bytes_total,
                        "state": "transferring",
                    })),
                );
                let pool = self.command_control.host_pool.clone();
                let transfers = Arc::clone(&self.command_control.transfers);
                let task = self.tokio_handle.spawn(async move {
                    let result = async {
                        let sftp = open_sftp_for_target(&target, &pool).await?;
                        let opts = TransferCopy::new(bytes_done, cancel, conflict);
                        if is_upload {
                            sftp.upload(&local_path, &remote_path, &opts)
                                .await
                                .map(|_| ())
                                .map_err(|error| match error {
                                    TransferError::Conflict => {
                                        "destination already exists; retry with overwrite=true to replace it".to_owned()
                                    }
                                    other => other.to_string(),
                                })
                        } else {
                            sftp.download(&remote_path, &local_path, &opts)
                                .await
                                .map(|_| ())
                                .map_err(|error| match error {
                                    TransferError::Conflict => {
                                        "destination already exists; choose another local_path"
                                            .to_owned()
                                    }
                                    other => other.to_string(),
                                })
                        }
                    }
                    .await;
                    let ok = result.is_ok();
                    if let Some(rec) = transfers.lock().get_mut(&transfer_id) {
                        match result {
                            Ok(()) => rec.state = "completed".into(),
                            Err(err) => {
                                rec.state = "failed".into();
                                rec.error = Some(err);
                            }
                        }
                    }
                    ok
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            }
            PendingAction::ProcessSignal {
                target,
                pid,
                signal_name,
                signal,
            } => {
                let pool = self.command_control.host_pool.clone();
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let conn = open_ssh_for_target(&target, &pool).await?;
                        let ops = RemoteOps(conn);
                        let stop = CancellationToken::new();
                        let details = ops
                            .process_details(pid, &stop)
                            .await
                            .map_err(|e| e.to_string())?;
                        ops.signal(&details, signal, &stop)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(json!({ "pid": pid, "signal": signal_name, "sent": true }))
                    }
                    .await;
                    let ok = res.is_ok();
                    reply_json(reply, res);
                    ok
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
            }
            PendingAction::ContainerAction {
                target,
                container_id,
                action_name,
                action,
            } => {
                let pool = self.command_control.host_pool.clone();
                let task = self.tokio_handle.spawn(async move {
                    let res = async {
                        let conn = open_ssh_for_target(&target, &pool).await?;
                        let ops = RemoteOps(conn);
                        let stop = CancellationToken::new();
                        let engine = match ops.detect_engine(&stop).await.map_err(|e| e.to_string())? {
                            pipit_remote_ops::Availability::Ready(e, _) => e,
                            other => return Err(format!("Container engine unavailable: {other:?}")),
                        };
                        ops.container_action(engine, Some(&container_id), action, &stop)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(json!({ "container_id": container_id, "action": action_name, "ok": true }))
                    }
                    .await;
                    let ok = res.is_ok();
                    reply_json(reply, res);
                    ok
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
            }
            PendingAction::NoteEdit { args } => {
                let res = self.exec_note_edit(&args);
                let ok = res.is_ok();
                reply_json(reply, res);
                self.update_mcp_history(id, if ok { "completed" } else { "failed" }, None, None);
            }
            PendingAction::DesktopAct {
                session_id,
                actions,
                settle_ms,
                return_screenshot,
                detail,
            } => {
                let Some(handle) = self
                    .registry
                    .get(session_id)
                    .and_then(|h| h.desktop_handle())
                else {
                    self.update_mcp_history(id, "failed", None, None);
                    send_reply(reply, Err("Desktop session handle unavailable".into()));
                    return;
                };
                let geom = handle.geometry();
                let executed = execute_desktop_actions(&handle, geom.width, geom.height, &actions);
                if let Err(err) = executed {
                    self.update_mcp_history(id, "failed", None, None);
                    send_reply(reply, Err(err));
                    return;
                }
                if !return_screenshot {
                    self.update_mcp_history(id, "completed", None, None);
                    reply_json(
                        reply,
                        Ok(json!({ "session_id": session_id, "steps_executed": actions.len() })),
                    );
                    return;
                }
                let fb = self
                    .panels
                    .get(&session_id)
                    .and_then(|panel| panel.read(cx).desktop_framebuffer(cx));
                let task = self.tokio_handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(settle_ms)).await;
                    let Some(fb) = fb else {
                        reply_json(
                            reply,
                            Ok(json!({ "session_id": session_id, "steps_executed": actions.len() })),
                        );
                        return true;
                    };
                    let snap = fb.snapshot();
                    let max_w = if detail == "high" { 1920 } else { 1280 };
                    match encode_bgra_png(&snap.bgra, snap.width, snap.height, None, max_w) {
                        Ok((b64, w, h)) => {
                            let caption = json!({
                                "session_id": session_id,
                                "steps_executed": actions.len(),
                                "screen_width": snap.width,
                                "screen_height": snap.height,
                                "image_width": w,
                                "image_height": h,
                            })
                            .to_string();
                            send_reply(reply, Ok(McpCallOutput::image("image/png", b64, Some(caption))));
                            true
                        }
                        Err(e) => {
                            send_reply(reply, Err(e));
                            false
                        }
                    }
                });
                cx.spawn(async move |this, cx| {
                    let ok = task.await.unwrap_or(false);
                    let _ = this.update(cx, |this, cx| {
                        this.update_mcp_history(
                            id,
                            if ok { "completed" } else { "failed" },
                            None,
                            None,
                        );
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn capture_desktop_screenshot(
        &self,
        session_id: SessionId,
        args: &Value,
        cx: &App,
    ) -> Result<McpCallOutput, String> {
        let fb = self
            .panels
            .get(&session_id)
            .and_then(|panel| panel.read(cx).desktop_framebuffer(cx))
            .ok_or("Desktop framebuffer unavailable for this session")?;
        let snap = fb.snapshot();
        let region = args.get("region").and_then(|r| {
            Some((
                r.get("x")?.as_u64()? as u32,
                r.get("y")?.as_u64()? as u32,
                r.get("width")?.as_u64()? as u32,
                r.get("height")?.as_u64()? as u32,
            ))
        });
        let detail = args
            .get("detail")
            .and_then(|v| v.as_str())
            .unwrap_or("standard");
        let max_w = if detail == "high" { 1920 } else { 1280 };
        let (b64, out_w, out_h) =
            encode_bgra_png(&snap.bgra, snap.width, snap.height, region, max_w)?;
        let caption = json!({
            "session_id": session_id,
            "screen_width": snap.width,
            "screen_height": snap.height,
            "image_width": out_w,
            "image_height": out_h,
        })
        .to_string();
        Ok(McpCallOutput::image("image/png", b64, Some(caption)))
    }

    fn exec_note_query(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("search");
        let notes = self
            .vault
            .list_notes()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        if action == "read" {
            let id = args
                .get("note_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("Missing note_id")?;
            let note = notes
                .into_iter()
                .find(|n| n.meta.id == id && !n.meta.is_deleted())
                .ok_or("Note not found")?;
            return Ok(json!({
                "id": note.meta.id,
                "revision": note.meta.revision,
                "title": note.title,
                "tags": note.tags,
                "linked_host_ids": note.linked_host_ids,
                "body": redact(note.body_markdown.expose()).text,
            }));
        }
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let list: Vec<Value> = notes
            .into_iter()
            .filter(|n| !n.meta.is_deleted())
            .filter(|n| {
                query.as_ref().is_none_or(|q| {
                    n.title.to_ascii_lowercase().contains(q)
                        || n.tags.iter().any(|t| t.to_ascii_lowercase().contains(q))
                })
            })
            .take(50)
            .map(|n| {
                json!({
                    "id": n.meta.id,
                    "revision": n.meta.revision,
                    "title": n.title,
                    "tags": n.tags,
                    "linked_host_ids": n.linked_host_ids,
                })
            })
            .collect();
        Ok(json!({ "notes": list, "count": list.len() }))
    }

    fn exec_note_edit(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or("Missing action")?;
        match action {
            "create" => {
                let title = args
                    .get("title")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing title")?
                    .to_owned();
                let body = args
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let tags: Vec<String> = args
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let record = NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title,
                    folder_id: None,
                    tags,
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new(body),
                };
                let saved = self
                    .vault
                    .save_note(record, None)
                    .map_err(|e| format!("Failed to save note: {e}"))?;
                Ok(json!({ "id": saved.meta.id, "revision": saved.meta.revision, "created": true }))
            }
            "update" | "replace" => {
                let id = args
                    .get("note_id")
                    .or_else(|| args.get("id"))
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or("Missing note_id")?;
                let revision = args
                    .get("revision")
                    .and_then(|v| v.as_u64())
                    .ok_or("Missing expected revision")?;
                let mut note = self
                    .vault
                    .list_notes()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|n| n.meta.id == id && !n.meta.is_deleted())
                    .ok_or("Note not found")?;
                if action == "update" {
                    if let Some(t) = args.get("title").and_then(|v| v.as_str()) {
                        note.title = t.to_owned();
                    }
                    if let Some(b) = args.get("body").and_then(|v| v.as_str()) {
                        note.body_markdown = SecretText::new(b.to_owned());
                    }
                } else {
                    let old_text = args
                        .get("old_text")
                        .and_then(|v| v.as_str())
                        .ok_or("Missing old_text")?;
                    let new_text = args
                        .get("new_text")
                        .and_then(|v| v.as_str())
                        .ok_or("Missing new_text")?;
                    let current = note.body_markdown.expose();
                    let matches = current.matches(old_text).count();
                    if matches != 1 {
                        return Err(format!(
                            "replace requires old_text to match exactly once (found {matches})"
                        ));
                    }
                    note.body_markdown = SecretText::new(current.replacen(old_text, new_text, 1));
                }
                let saved = self
                    .vault
                    .save_note(note, Some(revision))
                    .map_err(|e| format!("Failed to update note: {e}"))?;
                Ok(json!({ "id": saved.meta.id, "revision": saved.meta.revision, "updated": true }))
            }
            other => Err(format!("Unsupported note_edit action '{other}'")),
        }
    }

    fn exec_snippet_query(&self, args: &Value) -> Result<Value, String> {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let snippets = self
            .vault
            .list_snippets()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        let list: Vec<Value> = snippets
            .into_iter()
            .filter(|s| !s.meta.is_deleted())
            .filter(|s| {
                query.as_ref().is_none_or(|q| {
                    s.name.to_ascii_lowercase().contains(q)
                        || s.body.to_ascii_lowercase().contains(q)
                        || s.tags.iter().any(|t| t.to_ascii_lowercase().contains(q))
                })
            })
            .take(50)
            .map(|s| {
                json!({
                    "id": s.meta.id,
                    "name": s.name,
                    "description": s.description,
                    "tags": s.tags,
                    "body": redact(&s.body).text,
                })
            })
            .collect();
        Ok(json!({ "snippets": list, "count": list.len() }))
    }

    fn push_mcp_history_entry(&mut self, entry: McpHistoryEntry) {
        self.command_control.mcp_history.push_front(entry);
        prune_mcp_history(&mut self.command_control.mcp_history);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_mcp_history_event(
        &mut self,
        client_name: Option<String>,
        tool_name: &str,
        target_labels: Vec<String>,
        target_ips: Vec<String>,
        summary: &str,
        risk: CommandRisk,
        state: &'static str,
        decision: Option<&'static str>,
    ) {
        let summary: String = redact(summary).text.chars().take(240).collect();
        self.push_mcp_history_entry(McpHistoryEntry {
            id: Uuid::new_v4(),
            timestamp_ms: now_ms(),
            client_name,
            tool_name: tool_name.to_owned(),
            target_labels,
            target_ips,
            summary,
            risk,
            state,
            decision,
            exit_code: None,
        });
    }

    fn update_mcp_history(
        &mut self,
        id: Uuid,
        state: &'static str,
        decision: Option<&'static str>,
        exit_code: Option<i32>,
    ) {
        if let Some(entry) = self
            .command_control
            .mcp_history
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.state = state;
            if decision.is_some() {
                entry.decision = decision;
            }
            if exit_code.is_some() {
                entry.exit_code = exit_code;
            }
        }
    }

    fn audit_pending(&mut self, pending: &PendingApproval, decision: &str) -> AuditEvent {
        let state = mcp_history_state_for_decision(decision);
        let decision_label = Some(mcp_history_decision_label(decision));
        if let Some(index) = self
            .command_control
            .mcp_history
            .iter()
            .position(|entry| entry.id == pending.id)
        {
            let entry = &mut self.command_control.mcp_history[index];
            entry.state = state;
            entry.decision = decision_label;
        } else {
            let mut entry = McpHistoryEntry::from_pending(pending, state);
            entry.decision = decision_label;
            self.push_mcp_history_entry(entry);
        }
        let event = AuditEvent::new_mcp_action(
            pending.source,
            pending.session_id,
            pending.client_name.clone(),
            &pending.audit_target,
            &pending.tool_name,
            &pending.summary,
            pending.assessment.level,
            decision,
        );
        self.write_audit(event.clone());
        event
    }

    fn write_audit(&self, event: AuditEvent) {
        let audit = AuditLog::beside(self.settings_store.path());
        let days = self.settings_store.snapshot().ai.audit_retention_days;
        self.tokio_handle.spawn_blocking(move || {
            if audit.append(event, days).is_err() {
                tracing::warn!("Could not update the AI/MCP audit log");
            }
        });
    }

    fn copy_code_block(
        &self,
        id: SharedString,
        copy_text: String,
        content: String,
        style: CopyCodeStyle,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let copy_hint = tr(lang, "Click to copy", "点击复制");
        let hover_bg = palette.hover;
        let copy_icon_color = palette.text_muted;
        let scroll_id = SharedString::from(format!("{id}-scroll"));
        div()
            .id(id)
            .relative()
            .role(Role::Button)
            .aria_label(copy_hint)
            .focusable()
            .tab_stop(true)
            .w_full()
            .min_w_0()
            .rounded(palette.radius_control())
            .bg(style.code_bg)
            .border_1()
            .border_color(palette.border_hairline)
            .cursor_pointer()
            .hover(move |surface| surface.bg(hover_bg).border_color(palette.accent_line))
            .focus_visible(move |surface| surface.bg(hover_bg).border_color(palette.accent))
            .tooltip(move |window, cx| Tooltip::new(copy_hint).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                this.toast_message =
                    Some(tr(this.lang(), "Copied to clipboard", "已复制到剪贴板").into());
                cx.notify();
            }))
            .child({
                let text_area = div()
                    .id(scroll_id.clone())
                    .w_full()
                    .min_w_0()
                    .px(px(8.0))
                    .py(px(6.0))
                    .pr(px(28.0))
                    .overflow_x_scroll()
                    .when_some(style.max_height, |text_area, max_height| {
                        text_area.max_h(max_height).overflow_y_scroll()
                    })
                    .font_family(crate::actions::ui_mono_font())
                    .text_size(palette.font_micro())
                    .text_color(style.text_color)
                    .child(content);
                if style.max_height.is_some() {
                    text_area.smooth_y_scroll(scroll_id).into_any_element()
                } else {
                    text_area.into_any_element()
                }
            })
            .child(
                div()
                    .absolute()
                    .top(px(4.0))
                    .right(px(4.0))
                    .size(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(palette.radius_badge())
                    .bg(palette.popover.opacity(0.88))
                    .border_1()
                    .border_color(palette.border_hairline)
                    .text_color(copy_icon_color)
                    .child(Icon::new(LucideIcon::Copy).size(px(11.0))),
            )
    }

    pub(super) fn tick_mcp_approval_countdown(&mut self, cx: &mut Context<Self>) {
        if self.active_right_tool == Some(RightRailTool::CommandJobs)
            && self.command_control.has_pending_approvals()
        {
            cx.notify();
        }
    }

    fn set_mcp_enabled(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        let _ = self
            .settings_store
            .update(|settings| settings.mcp.enabled = enabled);
        self.settings = (*self.settings_store.snapshot()).clone();
        self.refresh_command_control(window, cx);
        cx.notify();
    }

    fn set_mcp_access_level(
        &mut self,
        level: McpAccessLevel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() || !self.settings.mcp.enabled {
            return;
        }
        let _ = self
            .settings_store
            .update(|settings| settings.mcp.access_level = level);
        self.settings = (*self.settings_store.snapshot()).clone();
        self.refresh_command_control(window, cx);
        cx.notify();
    }

    fn deny_all_pending_approvals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<Uuid> = self
            .command_control
            .pending_queue
            .iter()
            .map(|pending| pending.id)
            .collect();
        for id in ids {
            self.resolve_approval_by_id(id, Approval::Denied, window, cx);
        }
        cx.notify();
    }

    fn clear_mcp_history(&mut self, cx: &mut Context<Self>) {
        self.command_control
            .mcp_history
            .retain(|entry| matches!(entry.state, "pending" | "reviewing" | "running"));
        let retained: HashSet<Uuid> = self
            .command_control
            .mcp_history
            .iter()
            .map(|entry| entry.id)
            .collect();
        self.command_control
            .expanded_history
            .retain(|id| retained.contains(id));
        cx.notify();
    }

    fn copy_mcp_endpoint(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        let port = self
            .command_control
            .http_port
            .unwrap_or(self.settings.mcp.port);
        let url = pipit_mcp::endpoint_url(port);
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.toast_message = Some(tr(self.lang(), "Copied to clipboard", "已复制到剪贴板").into());
        cx.notify();
    }

    fn copy_mcp_client_snippet(&mut self, client: McpClientExport, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        let mcp = &self.settings.mcp;
        let transport = if mcp.transport_mode.http_enabled() {
            McpExportTransport::Http
        } else {
            McpExportTransport::Stdio
        };
        if transport == McpExportTransport::Http && self.command_control.token.is_empty() {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Unlock workspace to copy token.",
                    "请先解锁工作台以复制令牌。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let current = std::env::current_exe()
            .unwrap_or_else(|_| std::path::PathBuf::from(pipit_plugin_ipc::APP_EXECUTABLE_NAME));
        let binary = current.with_file_name(if cfg!(windows) {
            "pipit-mcp.exe"
        } else {
            "pipit-mcp"
        });
        let port = self.command_control.http_port.unwrap_or(mcp.port);
        let snippet = pipit_mcp::export_client_config(
            client,
            transport,
            port,
            &self.command_control.token,
            false,
            &binary,
            mcp.headless.max_mode,
        );
        cx.write_to_clipboard(ClipboardItem::new_string(snippet));
        self.toast_message = Some(tr(self.lang(), "Copied to clipboard", "已复制到剪贴板").into());
        cx.notify();
    }

    fn mcp_scope_summary(&self, lang: pipit_core::ResolvedLanguage) -> String {
        let mcp = &self.settings.mcp;
        let transport = match mcp.transport_mode {
            pipit_core::ai_settings::McpTransportMode::HttpAndStdio => "HTTP + Stdio",
            pipit_core::ai_settings::McpTransportMode::StreamableHttp => "HTTP",
            pipit_core::ai_settings::McpTransportMode::StdioOnly => "Stdio",
        };
        let saved_hosts = if self.vault.status() == VaultStatus::Unlocked {
            self.vault.list_hosts().ok().map(|hosts| {
                hosts
                    .into_iter()
                    .filter(|h| !h.meta.is_deleted())
                    .collect::<Vec<_>>()
            })
        } else {
            None
        };
        let scope = match mcp.authorization_scope() {
            McpAuthorizationScope::AllHosts => match saved_hosts {
                Some(hosts) if lang.is_zh() => format!("{} 台主机", hosts.len()),
                Some(hosts) if hosts.len() == 1 => "1 host".to_owned(),
                Some(hosts) => format!("{} hosts", hosts.len()),
                None => tr(lang, "All hosts", "全部主机").to_owned(),
            },
            McpAuthorizationScope::AllConnectedHosts => {
                let connected = self
                    .registry
                    .list()
                    .into_iter()
                    .filter(|meta| {
                        meta.kind == SessionKind::Terminal && meta.state == SessionState::Running
                    })
                    .count();
                if lang.is_zh() {
                    format!("{connected} 个已连接")
                } else {
                    format!("{connected} connected")
                }
            }
            McpAuthorizationScope::SelectedHosts => match saved_hosts {
                Some(hosts) => {
                    let selected = hosts
                        .iter()
                        .filter(|h| mcp.allowed_hosts.contains(&h.meta.id))
                        .count();
                    if lang.is_zh() {
                        format!("{selected}/{} 台主机", hosts.len())
                    } else {
                        format!("{selected}/{} hosts", hosts.len())
                    }
                }
                None => {
                    let selected = mcp.allowed_hosts.len();
                    if lang.is_zh() {
                        format!("已选 {selected} 台")
                    } else {
                        format!("{selected} selected")
                    }
                }
            },
        };
        format!("{transport} · {scope}")
    }

    pub(super) fn render_command_jobs_header_extras(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let (chip_label, chip_tone) = if !self.settings.mcp.enabled {
            (tr(lang, "Off", "已停用"), StatusChip::Neutral)
        } else {
            match &self.command_control.runtime_status {
                McpRuntimeStatus::Listening {
                    http_port: Some(_), ..
                } => (tr(lang, "Listening", "监听中"), StatusChip::Ok),
                McpRuntimeStatus::Listening {
                    http_port: None, ..
                } => (tr(lang, "Stdio", "Stdio"), StatusChip::Ok),
                McpRuntimeStatus::PortInUse(_) => {
                    (tr(lang, "Port Busy", "端口冲突"), StatusChip::Error)
                }
                McpRuntimeStatus::Error(_) => (tr(lang, "Error", "异常"), StatusChip::Error),
                McpRuntimeStatus::WaitingForVault => {
                    (tr(lang, "Paused", "已暂停"), StatusChip::Warn)
                }
                McpRuntimeStatus::Stopped => (tr(lang, "Off", "已停用"), StatusChip::Neutral),
            }
        };
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.0))
            .child(status_chip(chip_label, chip_tone, &palette))
            .child(
                Button::new("mcp-panel-open-settings")
                    .ghost()
                    .xsmall()
                    .icon(LucideIcon::Settings2)
                    .tooltip(tr(lang, "MCP Settings", "MCP 服务设置"))
                    .accessibility_label(tr(lang, "MCP Settings", "MCP 服务设置"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_right_tool(None, cx);
                        this.open_settings_tab(SettingsSection::Mcp, window, cx);
                    })),
            )
    }

    /// Render the MCP Control Center Right Rail panel:
    /// **Compact Control Cockpit** + **3-Tab Segmented Body (Approvals / Activity / History)** + **Sticky Emergency Stop Footer**.
    pub(super) fn render_command_jobs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let mcp = &self.settings.mcp;
        let locked = self.workspace_ui_locked();
        let has_ai_provider = self.settings.ai.has_enabled_model();
        let pending_count = self.command_control.pending_queue.len();
        let active_ops = self.command_control.active_host_ops.lock().clone();
        let pooled_hosts = self.command_control.host_pool.active_connections();

        let mut session_by_host = HashMap::new();
        let mut live_session_ids = HashSet::new();
        for meta in self.registry.list() {
            if meta.kind == SessionKind::Terminal && meta.state == SessionState::Running {
                live_session_ids.insert(meta.id);
                if let Some(host_id) = meta
                    .destination
                    .as_ref()
                    .and_then(|destination| destination.host_profile_id)
                {
                    session_by_host.entry(host_id).or_insert(meta.id);
                }
            }
        }
        let job_entries: Vec<_> = self
            .command_control
            .jobs
            .iter()
            .map(|job| ActivityJobEntry {
                key: job.host_key.clone(),
                host: job.host.clone(),
                session_id: job.info.session_id,
                card: JobCardView {
                    info: job.info.clone(),
                    label: job.label.clone(),
                },
            })
            .collect();
        let transfer_entries: Vec<_> = self
            .command_control
            .transfers
            .lock()
            .values()
            .map(|transfer| ActivityTransferEntry {
                key: transfer.host_key.clone(),
                host: transfer.host.clone(),
                card: TransferCardView {
                    id: transfer.id,
                    direction: transfer.direction.clone(),
                    remote_path: transfer.remote_path.clone(),
                    bytes_done: transfer.bytes_done.load(Ordering::Relaxed),
                    bytes_total: transfer.bytes_total,
                    state: transfer.state.clone(),
                    error: transfer.error.clone(),
                },
            })
            .collect();
        let host_groups = build_host_activity_groups(
            pooled_hosts,
            active_ops,
            job_entries,
            transfer_entries,
            session_by_host,
            &live_session_ids,
        );
        let host_group_count = host_groups.len();
        let running_tasks = host_groups
            .iter()
            .map(|group| {
                group
                    .jobs
                    .iter()
                    .filter(|job| job.info.state == "running")
                    .count()
                    + group
                        .transfers
                        .iter()
                        .filter(|transfer| transfer.state == "transferring")
                        .count()
            })
            .sum::<usize>();
        let all_history: Vec<McpHistoryEntry> = self
            .command_control
            .mcp_history
            .iter()
            .filter(|entry| entry.state != "pending")
            .cloned()
            .collect();
        let history_count = all_history.len();
        let clearable_history_count = all_history
            .iter()
            .filter(|entry| !matches!(entry.state, "reviewing" | "running"))
            .count();
        let history_filter = self.command_control.history_filter;
        let filtered_history: Vec<McpHistoryEntry> = all_history
            .into_iter()
            .filter(|entry| match history_filter {
                McpHistoryFilter::All => true,
                McpHistoryFilter::Completed => {
                    matches!(entry.state, "completed" | "running" | "reviewing")
                }
                McpHistoryFilter::Blocked => matches!(
                    entry.state,
                    "denied" | "expired" | "cancelled" | "timed-out" | "failed"
                ),
            })
            .collect();

        let (endpoint_text, status_dot_color, issue_banner) = if !mcp.enabled {
            (
                tr(lang, "MCP Off", "MCP 未启用").to_owned(),
                palette.border_strong,
                Some((
                    palette.bg_2,
                    palette.border_subtle,
                    palette.text_secondary,
                    tr(
                        lang,
                        "MCP service is turned off. Existing tasks remain visible below.",
                        "MCP 服务已停用，现有任务记录仍可在此查看。",
                    )
                    .to_owned(),
                )),
            )
        } else {
            match &self.command_control.runtime_status {
                McpRuntimeStatus::Listening {
                    http_port: Some(port),
                    ..
                } => (format!("127.0.0.1:{port}"), palette.success_dot, None),
                McpRuntimeStatus::Listening {
                    http_port: None, ..
                } => (
                    tr(lang, "Stdio Only", "仅 Stdio").to_owned(),
                    palette.success_dot,
                    None,
                ),
                McpRuntimeStatus::PortInUse(p) => (
                    if lang.is_zh() {
                        format!("端口 {p} 占用")
                    } else {
                        format!("Port {p} Busy")
                    },
                    palette.danger_dot,
                    Some((
                        palette.danger_bg,
                        palette.danger_dot.opacity(0.35),
                        palette.danger_fg,
                        if lang.is_zh() {
                            format!("端口 {p} 已被占用，请在 MCP 设置中更换端口。")
                        } else {
                            format!("Port {p} is already in use. Change it in MCP Settings.")
                        },
                    )),
                ),
                McpRuntimeStatus::Error(msg) => (
                    tr(lang, "MCP Error", "MCP 异常").to_owned(),
                    palette.danger_dot,
                    Some((
                        palette.danger_bg,
                        palette.danger_dot.opacity(0.35),
                        palette.danger_fg,
                        msg.clone(),
                    )),
                ),
                McpRuntimeStatus::Stopped => (
                    tr(lang, "MCP Off", "MCP 未启用").to_owned(),
                    palette.border_strong,
                    None,
                ),
                McpRuntimeStatus::WaitingForVault => (
                    tr(lang, "MCP Paused", "MCP 已暂停").to_owned(),
                    palette.warning_dot,
                    Some((
                        palette.warning_bg,
                        palette.warning_dot.opacity(0.35),
                        palette.warning_fg,
                        tr(
                            lang,
                            "Unlock workspace to resume the fixed-token HTTP bridge.",
                            "解锁工作台以恢复固定令牌 HTTP 服务。",
                        )
                        .to_owned(),
                    )),
                ),
            }
        };

        let scope_summary = self.mcp_scope_summary(lang);
        let has_any_content = pending_count > 0 || host_group_count > 0 || history_count > 0;
        let show_full_status_card = issue_banner.is_some() && !has_any_content;
        let active_tab = self
            .command_control
            .active_tab(host_group_count > 0, history_count > 0);
        let has_active_or_pending = pending_count > 0 || self.command_control.has_running_jobs();
        let can_copy_endpoint = mcp.enabled && mcp.transport_mode.http_enabled() && !locked;
        let code_bg = if palette.is_dark {
            palette.term_bg
        } else {
            palette.bg_2
        };

        let segmented_track_bg = if palette.is_dark {
            palette.bg_2
        } else {
            palette.hover.opacity(0.65)
        };
        let policy_disabled = !mcp.enabled || locked;
        let active_policy_surface = if palette.is_dark {
            palette.hover
        } else {
            palette.card
        };
        let policy_options = [
            (
                "mcp-panel-policy-readonly",
                McpAccessLevel::ReadOnly,
                tr(lang, "Read-Only", "只读"),
                tr(
                    lang,
                    "Read-only queries; blocks writes.",
                    "仅允许读取与查询，拦截写入。",
                ),
                palette.text_primary,
            ),
            (
                "mcp-panel-policy-ask",
                McpAccessLevel::AskEveryTime,
                tr(lang, "Ask", "审批"),
                tr(
                    lang,
                    "Queue mutating calls for manual approval.",
                    "写操作进入人工审批队列。",
                ),
                palette.warning_fg,
            ),
            (
                "mcp-panel-policy-ai",
                McpAccessLevel::AiApprove,
                tr(lang, "AI", "AI审"),
                tr(
                    lang,
                    "AI reviews risk; escalates critical calls.",
                    "AI 自动审核，高危转人工。",
                ),
                palette.accent_ink(active_policy_surface),
            ),
            (
                "mcp-panel-policy-allowall",
                McpAccessLevel::AllowAll,
                tr(lang, "Allow All", "放行"),
                tr(
                    lang,
                    "Auto-allow within authorized scope.",
                    "授权范围内自动放行。",
                ),
                palette.success_fg,
            ),
        ];

        let tab_item = |id: &'static str,
                        tab: McpPanelTab,
                        label: &'static str,
                        count: usize,
                        badge_bg: Hsla,
                        badge_fg: Hsla,
                        cx: &mut Context<Self>| {
            let active = active_tab == tab;
            let active_surface = if palette.is_dark {
                palette.hover
            } else {
                palette.card
            };
            let hover_bg = palette
                .hover
                .opacity(if palette.is_dark { 0.65 } else { 0.75 });
            h_flex()
                .id(id)
                .test_support()
                .role(Role::Tab)
                .aria_label(label)
                .flex_1()
                .min_w_0()
                .h(px(26.0))
                .px(px(4.0))
                .gap(px(4.0))
                .items_center()
                .justify_center()
                .rounded(palette.radius_control_inner())
                .bg(if active {
                    active_surface
                } else {
                    transparent_black()
                })
                .when(active && !palette.is_dark, |el| el.shadow_xs())
                .cursor_pointer()
                .hover(move |s| if active { s } else { s.bg(hover_bg) })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.command_control.selected_tab = Some(tab);
                    cx.notify();
                }))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .whitespace_nowrap()
                        .text_size(palette.font_micro())
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(label),
                )
                .when(count > 0, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(4.0))
                            .py(px(0.5))
                            .rounded(palette.radius_badge())
                            .bg(badge_bg)
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(badge_fg)
                            .child(count.to_string()),
                    )
                })
        };

        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            // Top Compact Control Cockpit (flush, sidebar surface)
            .child(
                v_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .px(px(10.0))
                    .py(px(8.0))
                    .gap(px(8.0))
                    .bg(palette.sidebar)
                    .border_b_1()
                    .border_color(palette.border_hairline)
                    // Row 1: Service Vitals & Power Toggle
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(status_dot_color),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(endpoint_text),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .text_size(palette.font_micro())
                                            .text_color(palette.text_muted)
                                            .child(scope_summary),
                                    ),
                            )
                            .when(can_copy_endpoint, |row| {
                                row.child(
                                    Button::new("mcp-panel-copy-endpoint")
                                        .ghost()
                                        .xsmall()
                                        .icon(LucideIcon::Copy)
                                        .tooltip(tr(lang, "Copy Endpoint URL", "复制服务地址"))
                                        .accessibility_label(tr(
                                            lang,
                                            "Copy Endpoint URL",
                                            "复制服务地址",
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_mcp_endpoint(cx);
                                        })),
                                )
                            })
                            .child(
                                small_switch("mcp-panel-enabled-toggle")
                                    .checked(mcp.enabled)
                                    .disabled(locked)
                                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                        this.set_mcp_enabled(*checked, window, cx);
                                    })),
                            ),
                    )
                    // Row 2: 4-Level Access Policy Quick-Switcher
                    .child(
                        segmented_shell(&palette)
                            .w_full()
                            .min_w_0()
                            .bg(segmented_track_bg)
                            .border_1()
                            .border_color(palette.border_hairline)
                            .children(policy_options.into_iter().map(
                                |(id, level, label, desc, active_fg)| {
                                    let active = mcp.access_level == level;
                                    let hover_bg = palette
                                        .hover
                                        .opacity(if palette.is_dark { 0.65 } else { 0.75 });
                                    h_flex()
                                        .id(id)
                                        .test_support()
                                        .role(Role::Button)
                                        .aria_label(label)
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(24.0))
                                        .px(px(3.0))
                                        .rounded(palette.radius_control_inner())
                                        .items_center()
                                        .justify_center()
                                        .bg(if active {
                                            active_policy_surface
                                        } else {
                                            transparent_black()
                                        })
                                        .when(active && !palette.is_dark, |el| el.shadow_xs())
                                        .when(policy_disabled, |el| el.opacity(0.45).cursor_default())
                                        .when(!policy_disabled, |el| {
                                            el.cursor_pointer()
                                                .hover(move |s| {
                                                    if active { s } else { s.bg(hover_bg) }
                                                })
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(desc).build(window, cx)
                                                })
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.set_mcp_access_level(
                                                            level, window, cx,
                                                        );
                                                    },
                                                ))
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .whitespace_nowrap()
                                                .text_size(palette.font_micro())
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(if active {
                                                    active_fg
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .child(label),
                                        )
                                },
                            )),
                    )
                    .when(
                        mcp.enabled
                            && mcp.access_level == McpAccessLevel::AiApprove
                            && !has_ai_provider,
                        |cockpit| {
                            cockpit.child(
                                div()
                                    .w_full()
                                    .px(px(7.0))
                                    .py(px(4.0))
                                    .rounded(palette.radius_badge())
                                    .bg(palette.warning_bg)
                                    .text_size(palette.font_micro())
                                    .line_height(palette.style.line_height(14.5))
                                    .text_color(palette.warning_fg)
                                    .child(tr(
                                        lang,
                                        "No AI model configured; calls fall back to manual approval.",
                                        "未配置 AI 模型，请求将回退至人工审批。",
                                    )),
                            )
                        },
                    ),
            )
            // Compact banner when service is stopped/errored but tasks/history exist
            .when_some(
                issue_banner.clone().filter(|_| !show_full_status_card),
                |panel, (bg, border, fg, msg)| {
                    panel.child(
                        div()
                            .flex_shrink_0()
                            .w_full()
                            .px(px(10.0))
                            .py(px(6.0))
                            .bg(bg)
                            .border_b_1()
                            .border_color(border)
                            .text_size(palette.font_micro())
                            .line_height(palette.style.line_height(15.0))
                            .text_color(fg)
                            .child(msg),
                    )
                },
            )
            // 3-Tab Segmented Navigation
            .when(!show_full_status_card, |panel| {
                let activity_badge_count = if running_tasks > 0 {
                    running_tasks
                } else {
                    host_group_count
                };
                let accent_ink = palette.accent_ink(palette.card.blend(palette.accent_soft));
                panel.child(
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .px(px(10.0))
                        .pt(px(8.0))
                        .pb(px(6.0))
                        .border_b_1()
                        .border_color(palette.border_hairline)
                        .child(
                            segmented_shell(&palette)
                                .w_full()
                                .min_w_0()
                                .bg(segmented_track_bg)
                                .border_1()
                                .border_color(palette.border_hairline)
                                .child(tab_item(
                                    "mcp-tab-approvals",
                                    McpPanelTab::Approvals,
                                    tr(lang, "Approvals", "审批"),
                                    pending_count,
                                    palette.warning_bg,
                                    palette.warning_fg,
                                    cx,
                                ))
                                .child(tab_item(
                                    "mcp-tab-activity",
                                    McpPanelTab::Activity,
                                    tr(lang, "Activity", "活动"),
                                    activity_badge_count,
                                    palette.accent_soft,
                                    accent_ink,
                                    cx,
                                ))
                                .child(tab_item(
                                    "mcp-tab-history",
                                    McpPanelTab::History,
                                    tr(lang, "History", "记录"),
                                    history_count,
                                    palette.bg_4,
                                    palette.text_secondary,
                                    cx,
                                )),
                        ),
                )
            })
            // Main scrollable body
            .child(
                v_flex()
                    .id("command-jobs-scroll")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(10.0))
                    .gap(px(8.0))
                    // Full-body Disabled / PortInUse / Error / Vault-Locked guidance card
                    .when(show_full_status_card, |el| {
                        let (icon, icon_fg, title, desc, show_enable) = if !mcp.enabled {
                            (
                                LucideIcon::ServerOff,
                                palette.text_muted,
                                tr(lang, "MCP service is disabled", "MCP 服务已停用").to_owned(),
                                tr(
                                    lang,
                                    "Enable MCP to let Claude Code, Codex, or other clients inspect and operate authorized sessions.",
                                    "启用 MCP 后，外部客户端（Claude Code、Codex 等）可接入授权主机与会话。",
                                )
                                .to_owned(),
                                true,
                            )
                        } else {
                            match &self.command_control.runtime_status {
                                McpRuntimeStatus::PortInUse(p) => (
                                    LucideIcon::ServerCrash,
                                    palette.danger_fg,
                                    if lang.is_zh() {
                                        format!("端口 {p} 已被占用")
                                    } else {
                                        format!("Port {p} is in use")
                                    },
                                    tr(
                                        lang,
                                        "Choose another local port in MCP Settings to start the HTTP bridge.",
                                        "请在 MCP 服务设置中更换本地监听端口后重新应用。",
                                    )
                                    .to_owned(),
                                    false,
                                ),
                                McpRuntimeStatus::WaitingForVault => (
                                    LucideIcon::ShieldAlert,
                                    palette.warning_fg,
                                    tr(lang, "Waiting for workspace unlock", "等待工作台解锁")
                                        .to_owned(),
                                    tr(
                                        lang,
                                        "The fixed Bearer token is stored in the Vault. Unlock to resume HTTP listening.",
                                        "固定访问令牌保存在保险库中，解锁后将自动恢复 HTTP 监听。",
                                    )
                                    .to_owned(),
                                    false,
                                ),
                                McpRuntimeStatus::Error(msg) => (
                                    LucideIcon::ServerCrash,
                                    palette.danger_fg,
                                    tr(lang, "Failed to start MCP service", "MCP 服务启动失败")
                                        .to_owned(),
                                    msg.clone(),
                                    false,
                                ),
                                _ => (
                                    LucideIcon::ServerOff,
                                    palette.text_muted,
                                    tr(lang, "MCP service is stopped", "MCP 服务未运行").to_owned(),
                                    String::new(),
                                    true,
                                ),
                            }
                        };
                        el.child(
                            v_flex()
                                .id("mcp-status-empty-card")
                                .test_support()
                                .w_full()
                                .min_w_0()
                                .px(px(14.0))
                                .py(px(24.0))
                                .items_center()
                                .gap(px(8.0))
                                .rounded(palette.radius_card())
                                .bg(palette.card)
                                .border_1()
                                .border_color(palette.border_hairline)
                                .child(Icon::new(icon).size(px(22.0)).text_color(icon_fg))
                                .child(
                                    div()
                                        .text_center()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(title),
                                )
                                .when(!desc.is_empty(), |card| {
                                    card.child(
                                        div()
                                            .text_center()
                                            .text_size(palette.font_micro())
                                            .line_height(palette.style.line_height(15.5))
                                            .text_color(palette.text_muted)
                                            .child(desc),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .justify_center()
                                        .gap(px(6.0))
                                        .pt(px(4.0))
                                        .when(show_enable && !locked, |row| {
                                            row.child(
                                                Button::new("mcp-empty-enable")
                                                    .xsmall()
                                                    .primary()
                                                    .label(tr(lang, "Enable MCP", "启用 MCP"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.set_mcp_enabled(true, window, cx);
                                                    })),
                                            )
                                        })
                                        .when(!locked, |row| {
                                            row.child(
                                                Button::new("mcp-empty-open-settings")
                                                    .xsmall()
                                                    .outline()
                                                    .label(tr(lang, "Open Settings", "打开设置"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.toggle_right_tool(None, cx);
                                                        this.open_settings_tab(
                                                            SettingsSection::Mcp,
                                                            window,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        }),
                                ),
                        )
                    })
                    // --- Tab 1: Approvals ---
                    .when(!show_full_status_card && active_tab == McpPanelTab::Approvals, |el| {
                        let now = Instant::now();
                        el.child(
                            v_flex()
                                .id("mcp-approvals-section")
                                .test_support()
                                .w_full()
                                .min_w_0()
                                .gap(px(8.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(palette.font_micro())
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_secondary)
                                                .child(if lang.is_zh() {
                                                    format!("待审批队列 · {pending_count}")
                                                } else {
                                                    format!("Queue · {pending_count}")
                                                }),
                                        )
                                        .when(pending_count > 1, |row| {
                                            row.child(
                                                Button::new("mcp-deny-all-approvals")
                                                    .xsmall()
                                                    .ghost()
                                                    .text_color(palette.danger_fg)
                                                    .label(tr(lang, "Deny All", "全部拒绝"))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.deny_all_pending_approvals(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                                .when(self.command_control.pending_queue.is_empty(), |sec| {
                                    let policy_hint = match mcp.access_level {
                                        McpAccessLevel::ReadOnly => tr(
                                            lang,
                                            "Read-Only mode blocks mutating calls automatically.",
                                            "当前为只读模式，写操作将被自动拦截。",
                                        ),
                                        McpAccessLevel::AskEveryTime => tr(
                                            lang,
                                            "No pending approvals. Mutating calls will queue here.",
                                            "暂无待审批请求，写操作将在此等待确认。",
                                        ),
                                        McpAccessLevel::AiApprove => tr(
                                            lang,
                                            "AI Approve handles low/medium risk; escalated calls appear here.",
                                            "AI 审批将处理常规操作，高危请求将转至此处。",
                                        ),
                                        McpAccessLevel::AllowAll => tr(
                                            lang,
                                            "Allow All executes authorized calls without prompting.",
                                            "当前为全部放行模式，授权操作将直接执行。",
                                        ),
                                    };
                                    sec.child(
                                        v_flex()
                                            .w_full()
                                            .min_w_0()
                                            .px(px(12.0))
                                            .py(px(20.0))
                                            .items_center()
                                            .gap(px(6.0))
                                            .rounded(palette.radius_card())
                                            .bg(palette.card)
                                            .border_1()
                                            .border_color(palette.border_hairline)
                                            .child(
                                                Icon::new(LucideIcon::ShieldCheck)
                                                    .size(px(18.0))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.font_caption())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.text_secondary)
                                                    .child(tr(lang, "All clear", "暂无待审请求")),
                                            )
                                            .child(
                                                div()
                                                    .text_center()
                                                    .text_size(palette.font_micro())
                                                    .line_height(palette.style.line_height(15.0))
                                                    .text_color(palette.text_muted)
                                                    .child(policy_hint),
                                            ),
                                    )
                                })
                                .children(self.command_control.pending_queue.iter().map(|pending| {
                                    let id = pending.id;
                                    let remaining_secs = pending
                                        .deadline
                                        .saturating_duration_since(now)
                                        .as_secs();
                                    let total_secs = pending.timeout_secs.max(1);
                                    let countdown_fraction =
                                        (remaining_secs as f32 / total_secs as f32).clamp(0.0, 1.0);
                                    let urgent = remaining_secs <= 15;
                                    let (risk_label, risk_tone, stripe_color) =
                                        match pending.assessment.level {
                                            CommandRisk::Low => (
                                                tr(lang, "Low", "低风险"),
                                                StatusChip::Ok,
                                                palette.success_dot,
                                            ),
                                            CommandRisk::Medium => (
                                                tr(lang, "Medium", "中风险"),
                                                StatusChip::Warn,
                                                palette.warning_dot,
                                            ),
                                            CommandRisk::High => (
                                                tr(lang, "High", "高风险"),
                                                StatusChip::Error,
                                                palette.danger_dot,
                                            ),
                                            CommandRisk::Critical => (
                                                tr(lang, "Critical", "高危"),
                                                StatusChip::Error,
                                                palette.danger_dot,
                                            ),
                                        };
                                    let allow_session = matches!(pending.source, CommandSource::Mcp)
                                        && pending.assessment.level == CommandRisk::Low
                                        && !pending.session_id.0.is_nil();
                                    let runs_in_open_terminal = !pending.session_id.0.is_nil()
                                        && self.live_terminal(pending.session_id).is_some();
                                    let targets_text = pending.target_labels.join(" · ");
                                    let client_text = pending
                                        .client_name
                                        .as_deref()
                                        .unwrap_or(tr(lang, "MCP Client", "MCP 客户端"))
                                        .to_owned();
                                    let approval_ip_text = pending.target_ips.join(", ");
                                    let client_meta = if !approval_ip_text.is_empty()
                                        && !targets_text.contains(&approval_ip_text)
                                    {
                                        format!("{client_text} · {approval_ip_text}")
                                    } else {
                                        client_text
                                    };
                                    let approval_summary = redact(&pending.summary).text;
                                    let approval_summary_copy = approval_summary.clone();

                                    h_flex()
                                        .id(SharedString::from(format!("mcp-approval-{id}")))
                                        .test_support()
                                        .w_full()
                                        .min_w_0()
                                        .pl(px(8.0))
                                        .py(px(10.0))
                                        .pr(px(10.0))
                                        .gap(px(8.0))
                                        .rounded(palette.radius_card())
                                        .bg(palette.card)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        // Inset rounded 3px risk indicator bar (never clips outside card radius)
                                        .child(
                                            div()
                                                .w(px(3.0))
                                                .flex_shrink_0()
                                                .self_stretch()
                                                .rounded_full()
                                                .bg(stripe_color),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(6.0))
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(5.0))
                                                        .child(status_chip(
                                                            risk_label, risk_tone, &palette,
                                                        ))
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .px(px(5.0))
                                                                .py(px(1.0))
                                                                .rounded(palette.radius_badge())
                                                                .bg(palette.bg_4)
                                                                .font_family(
                                                                    crate::actions::ui_mono_font(),
                                                                )
                                                                .text_size(palette.font_micro())
                                                                .text_color(palette.text_secondary)
                                                                .child(pending.tool_name.clone()),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .justify_end()
                                                                .items_center()
                                                                .gap(px(3.0))
                                                                .child(
                                                                    Icon::new(LucideIcon::Clock)
                                                                        .size(px(10.0))
                                                                        .text_color(if urgent {
                                                                            palette.danger_fg
                                                                        } else {
                                                                            palette.text_muted
                                                                        }),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .id(SharedString::from(
                                                                            format!(
                                                                                "mcp-approval-countdown-{id}"
                                                                            ),
                                                                        ))
                                                                        .font_family(
                                                                            crate::actions::ui_mono_font(),
                                                                        )
                                                                        .text_size(
                                                                            palette.font_micro(),
                                                                        )
                                                                        .font_weight(if urgent {
                                                                            FontWeight::SEMIBOLD
                                                                        } else {
                                                                            FontWeight::MEDIUM
                                                                        })
                                                                        .text_color(if urgent {
                                                                            palette.danger_fg
                                                                        } else {
                                                                            palette.text_muted
                                                                        })
                                                                        .child(format!(
                                                                            "{remaining_secs}s"
                                                                        )),
                                                                ),
                                                        ),
                                                )
                                                // Thin 2px countdown progress bar
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .h(px(2.0))
                                                        .rounded_full()
                                                        .bg(palette.bg_4)
                                                        .overflow_hidden()
                                                        .child(
                                                            div()
                                                                .h_full()
                                                                .w(relative(countdown_fraction))
                                                                .bg(if urgent {
                                                                    palette.danger_dot
                                                                } else {
                                                                    stripe_color
                                                                }),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(px(6.0))
                                                        .child(
                                                            v_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .child(
                                                                    div()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .whitespace_nowrap()
                                                                        .truncate()
                                                                        .text_size(
                                                                            palette.font_caption(),
                                                                        )
                                                                        .font_weight(
                                                                            FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(
                                                                            palette.text_primary,
                                                                        )
                                                                        .child(targets_text),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .whitespace_nowrap()
                                                                        .truncate()
                                                                        .text_size(
                                                                            palette.font_micro(),
                                                                        )
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child(client_meta),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px(px(5.0))
                                                                .py(px(1.0))
                                                                .rounded(palette.radius_badge())
                                                                .bg(if runs_in_open_terminal {
                                                                    palette.success_bg
                                                                } else {
                                                                    palette.info_bg
                                                                })
                                                                .text_size(palette.font_micro())
                                                                .text_color(
                                                                    if runs_in_open_terminal {
                                                                        palette.success_fg
                                                                    } else {
                                                                        palette.info_fg
                                                                    },
                                                                )
                                                                .child(if runs_in_open_terminal {
                                                                    tr(
                                                                        lang,
                                                                        "In Terminal",
                                                                        "终端内",
                                                                    )
                                                                } else {
                                                                    tr(
                                                                        lang,
                                                                        "Background",
                                                                        "后台池",
                                                                    )
                                                                }),
                                                        ),
                                                )
                                                .child(self.copy_code_block(
                                                    SharedString::from(format!(
                                                        "approval-summary-code-{id}"
                                                    )),
                                                    approval_summary_copy,
                                                    approval_summary,
                                                    CopyCodeStyle {
                                                        max_height: None,
                                                        text_color: palette.text_primary,
                                                        code_bg,
                                                    },
                                                    cx,
                                                ))
                                                .when_some(pending.ai_note.clone(), |card, note| {
                                                    card.child(
                                                        div()
                                                            .w_full()
                                                            .px(px(7.0))
                                                            .py(px(4.0))
                                                            .rounded(palette.radius_badge())
                                                            .bg(palette.accent_soft)
                                                            .text_size(palette.font_micro())
                                                            .text_color(palette.accent_ink(
                                                                palette
                                                                    .card
                                                                    .blend(palette.accent_soft),
                                                            ))
                                                            .child(format!(
                                                                "{}{note}",
                                                                tr(
                                                                    lang,
                                                                    "AI Review: ",
                                                                    "AI 建议："
                                                                )
                                                            )),
                                                    )
                                                })
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .pt(px(2.0))
                                                        .child(
                                                            Button::new(SharedString::from(format!(
                                                                "approve-once-{id}"
                                                            )))
                                                            .xsmall()
                                                            .primary()
                                                            .flex_1()
                                                            .label(tr(lang, "Allow", "允许"))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.resolve_approval_by_id(
                                                                        id,
                                                                        Approval::Once,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                        )
                                                        .when(allow_session, |row| {
                                                            row.child(
                                                                Button::new(SharedString::from(
                                                                    format!(
                                                                        "approve-session-{id}"
                                                                    ),
                                                                ))
                                                                .xsmall()
                                                                .outline()
                                                                .label(tr(
                                                                    lang,
                                                                    "Allow Low",
                                                                    "会话放行",
                                                                ))
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        this.resolve_approval_by_id(
                                                                            id,
                                                                            Approval::Session,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                        })
                                                        .child(
                                                            Button::new(SharedString::from(format!(
                                                                "deny-approval-{id}"
                                                            )))
                                                            .xsmall()
                                                            .ghost()
                                                            .text_color(palette.danger_fg)
                                                            .label(tr(lang, "Deny", "拒绝"))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.resolve_approval_by_id(
                                                                        id,
                                                                        Approval::Denied,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                        ),
                                                ),
                                        )
                                })),
                        )
                    })
                    // --- Tab 2: Activity (Hosts, Jobs, Transfers) ---
                    .when(!show_full_status_card && active_tab == McpPanelTab::Activity, |el| {
                        el.when(host_groups.is_empty(), |area| {
                            area.child(
                                v_flex()
                                    .id("mcp-activity-idle-card")
                                    .test_support()
                                    .w_full()
                                    .min_w_0()
                                    .px(px(12.0))
                                    .py(px(20.0))
                                    .items_center()
                                    .gap(px(8.0))
                                    .rounded(palette.radius_card())
                                    .bg(palette.card)
                                    .border_1()
                                    .border_color(palette.border_hairline)
                                    .child(
                                        Icon::new(LucideIcon::Server)
                                            .size(px(18.0))
                                            .text_color(palette.success_fg),
                                    )
                                    .child(
                                        div()
                                            .text_center()
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(tr(
                                                lang,
                                                "MCP Ready · No active background tasks",
                                                "服务就绪 · 当前无后台活动",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_center()
                                            .text_size(palette.font_micro())
                                            .line_height(palette.style.line_height(15.0))
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                lang,
                                                "Copy a quick client setup snippet to connect:",
                                                "复制客户端配置即可快速接入：",
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .justify_center()
                                            .gap(px(6.0))
                                            .pt(px(2.0))
                                            .child(
                                                Button::new("mcp-quick-copy-claude")
                                                    .xsmall()
                                                    .outline()
                                                    .disabled(locked)
                                                    .icon(LucideIcon::Copy)
                                                    .label("Claude Code")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.copy_mcp_client_snippet(
                                                            McpClientExport::ClaudeCode,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                            .child(
                                                Button::new("mcp-quick-copy-codex")
                                                    .xsmall()
                                                    .outline()
                                                    .disabled(locked)
                                                    .icon(LucideIcon::Copy)
                                                    .label("Codex CLI")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.copy_mcp_client_snippet(
                                                            McpClientExport::Codex,
                                                            cx,
                                                        );
                                                    })),
                                            ),
                                    ),
                            )
                        })
                        .when(!host_groups.is_empty(), |area| {
                            area.child(
                                v_flex()
                                    .id("mcp-host-activity-section")
                                    .test_support()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(8.0))
                                    .children(host_groups.into_iter().map(|group| {
                                        let HostActivityGroup {
                                            key,
                                            host_id,
                                            name,
                                            address,
                                            protocol,
                                            has_pool,
                                            pool_idle_secs,
                                            active_op,
                                            live_session,
                                            jobs,
                                            transfers,
                                        } = group;
                                        let group_key = key.element_slug();
                                        let running_count = jobs
                                            .iter()
                                            .filter(|job| job.info.state == "running")
                                            .count()
                                            + transfers
                                                .iter()
                                                .filter(|transfer| transfer.state == "transferring")
                                                .count();
                                        let is_busy = active_op.is_some() || running_count > 0;
                                        let item_count = jobs.len() + transfers.len();
                                        let status_dot = if is_busy {
                                            palette.info_dot
                                        } else if has_pool {
                                            palette.success_dot
                                        } else {
                                            palette.text_muted
                                        };
                                        let status_text = if let Some(active_op) = active_op {
                                            active_op
                                        } else if running_count > 0 {
                                            if lang.is_zh() {
                                                format!("处理中 · {running_count} 项运行中")
                                            } else {
                                                format!("Active · {running_count} running")
                                            }
                                        } else if let Some(idle_secs) = pool_idle_secs {
                                            if lang.is_zh() {
                                                format!("后台连接 · 空闲 {idle_secs}s")
                                            } else {
                                                format!("Background pool · idle {idle_secs}s")
                                            }
                                        } else if live_session.is_some() && item_count > 0 {
                                            if lang.is_zh() {
                                                format!("终端已打开 · {item_count} 项任务")
                                            } else if item_count == 1 {
                                                "Terminal open · 1 task".to_owned()
                                            } else {
                                                format!("Terminal open · {item_count} tasks")
                                            }
                                        } else if live_session.is_some() {
                                            tr(lang, "Terminal open", "终端已打开").to_owned()
                                        } else if item_count > 0 {
                                            if lang.is_zh() {
                                                format!("{item_count} 项任务")
                                            } else if item_count == 1 {
                                                "1 task".to_owned()
                                            } else {
                                                format!("{item_count} tasks")
                                            }
                                        } else {
                                            tr(lang, "MCP host activity", "MCP 主机活动").to_owned()
                                        };
                                        let show_address = !address.is_empty() && address != name;

                                        v_flex()
                                            .id(SharedString::from(format!(
                                                "mcp-host-group-{group_key}"
                                            )))
                                            .test_support()
                                            .w_full()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .p(px(9.0))
                                            .gap(px(6.0))
                                            .rounded(palette.radius_card())
                                            .bg(palette.card)
                                            .border_1()
                                            .border_color(if is_busy {
                                                palette.accent_line
                                            } else if has_pool {
                                                palette.border_subtle
                                            } else {
                                                palette.border_hairline
                                            })
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .size(px(7.0))
                                                            .rounded_full()
                                                            .bg(status_dot),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "mcp-host-group-name-{group_key}"
                                                            )))
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .truncate()
                                                            .text_size(palette.font_item())
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.text_primary)
                                                            .child(name),
                                                    )
                                                    .child(protocol_badge(&protocol, &palette))
                                                    .when_some(live_session, |row, session_id| {
                                                        let button_id = host_id.map_or_else(
                                                            || {
                                                                SharedString::from(format!(
                                                                    "mcp-host-open-{group_key}"
                                                                ))
                                                            },
                                                            |host_id| {
                                                                SharedString::from(format!(
                                                                    "mcp-bg-open-{host_id}"
                                                                ))
                                                            },
                                                        );
                                                        row.child(
                                                            Button::new(button_id)
                                                                .ghost()
                                                                .xsmall()
                                                                .icon(LucideIcon::Terminal)
                                                                .tooltip(tr(
                                                                    lang,
                                                                    "Show Terminal",
                                                                    "查看终端",
                                                                ))
                                                                .accessibility_label(tr(
                                                                    lang,
                                                                    "Show Terminal",
                                                                    "查看终端",
                                                                ))
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        this.select_session_tab(
                                                                            session_id,
                                                                            window,
                                                                            cx,
                                                                        )
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .when(
                                                        live_session.is_none() && host_id.is_some(),
                                                        |row| {
                                                            let host_id =
                                                                host_id.expect("checked above");
                                                            row.child(
                                                                Button::new(SharedString::from(
                                                                    format!(
                                                                        "mcp-bg-open-{host_id}"
                                                                    ),
                                                                ))
                                                                .ghost()
                                                                .xsmall()
                                                                .icon(LucideIcon::Terminal)
                                                                .tooltip(tr(
                                                                    lang,
                                                                    "Open Terminal",
                                                                    "打开终端",
                                                                ))
                                                                .accessibility_label(tr(
                                                                    lang,
                                                                    "Open Terminal",
                                                                    "打开终端",
                                                                ))
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        this.open_mcp_host_terminal(
                                                                            host_id,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                        },
                                                    )
                                                    .when(has_pool && host_id.is_some(), |row| {
                                                        let host_id =
                                                            host_id.expect("checked above");
                                                        row.child(
                                                            Button::new(SharedString::from(
                                                                format!(
                                                                    "mcp-bg-disconnect-{host_id}"
                                                                ),
                                                            ))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(LucideIcon::Unplug)
                                                            .tooltip(tr(
                                                                lang,
                                                                "Disconnect",
                                                                "断开后台连接",
                                                            ))
                                                            .accessibility_label(tr(
                                                                lang,
                                                                "Disconnect",
                                                                "断开后台连接",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.disconnect_mcp_host(
                                                                        host_id, cx,
                                                                    );
                                                                },
                                                            )),
                                                        )
                                                    }),
                                            )
                                            .when(show_address, |card| {
                                                card.child(
                                                    div()
                                                        .w_full()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .truncate()
                                                        .font_family(crate::actions::ui_mono_font())
                                                        .text_size(palette.font_micro())
                                                        .text_color(palette.text_muted)
                                                        .child(address),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .truncate()
                                                    .text_size(palette.font_micro())
                                                    .text_color(if is_busy {
                                                        palette.accent_ink(palette.card)
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .child(status_text),
                                            )
                                            .when(item_count > 0, |card| {
                                                card.child(
                                                    div()
                                                        .w_full()
                                                        .h(px(1.0))
                                                        .bg(palette.border_hairline),
                                                )
                                                .child(
                                                    v_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .gap(px(6.0))
                                                        .children(jobs.into_iter().map(|job| {
                                                            let JobCardView { info, label } = job;
                                                            let id = info.job_id;
                                                            let session = info.session_id;
                                                            let output_collapsed = self
                                                                .command_control
                                                                .collapsed_job_outputs
                                                                .contains(&id);
                                                            let has_output =
                                                                !info.output.is_empty();
                                                            let (job_state_label, state_chip) =
                                                                match info.state {
                                                                    "running" => (
                                                                        tr(lang, "Running", "运行中"),
                                                                        StatusChip::Accent,
                                                                    ),
                                                                    "finished" => (
                                                                        tr(
                                                                            lang,
                                                                            "Finished",
                                                                            "已完成",
                                                                        ),
                                                                        StatusChip::Ok,
                                                                    ),
                                                                    "stopped" => (
                                                                        tr(lang, "Stopped", "已停止"),
                                                                        StatusChip::Neutral,
                                                                    ),
                                                                    "timed-out" => (
                                                                        tr(
                                                                            lang,
                                                                            "Timed Out",
                                                                            "已超时",
                                                                        ),
                                                                        StatusChip::Error,
                                                                    ),
                                                                    "failed" => (
                                                                        tr(lang, "Failed", "失败"),
                                                                        StatusChip::Error,
                                                                    ),
                                                                    _ => (
                                                                        info.state,
                                                                        StatusChip::Warn,
                                                                    ),
                                                                };
                                                            let job_output_copy =
                                                                info.output.clone();
                                                            v_flex()
                                                                .id(SharedString::from(format!(
                                                                    "mcp-job-{id}"
                                                                )))
                                                                .test_support()
                                                                .w_full()
                                                                .min_w_0()
                                                                .overflow_hidden()
                                                                .gap(px(6.0))
                                                                .p(px(8.0))
                                                                .rounded(palette.radius_control())
                                                                .bg(palette.bg_2)
                                                                .border_1()
                                                                .border_color(
                                                                    palette.border_hairline,
                                                                )
                                                                .child(
                                                                    h_flex()
                                                                        .id(SharedString::from(
                                                                            format!(
                                                                                "mcp-job-toggle-{id}"
                                                                            ),
                                                                        ))
                                                                        .w_full()
                                                                        .min_w_0()
                                                                        .items_center()
                                                                        .gap(px(5.0))
                                                                        .when(has_output, |hdr| {
                                                                            hdr.cursor_pointer()
                                                                                .on_click(
                                                                                    cx.listener(
                                                                                        move |this,
                                                                                              _,
                                                                                              _,
                                                                                              cx| {
                                                                                            if !this
                                                                                                .command_control
                                                                                                .collapsed_job_outputs
                                                                                                .remove(&id)
                                                                                            {
                                                                                                this.command_control
                                                                                                    .collapsed_job_outputs
                                                                                                    .insert(id);
                                                                                            }
                                                                                            cx.notify();
                                                                                        },
                                                                                    ),
                                                                                )
                                                                                .child(
                                                                                    Icon::new(
                                                                                        if output_collapsed {
                                                                                            LucideIcon::ChevronRight
                                                                                        } else {
                                                                                            LucideIcon::ChevronDown
                                                                                        },
                                                                                    )
                                                                                    .size(px(12.0))
                                                                                    .text_color(
                                                                                        palette
                                                                                            .text_muted,
                                                                                    ),
                                                                                )
                                                                        })
                                                                        .child(
                                                                            div()
                                                                                .flex_1()
                                                                                .min_w_0()
                                                                                .overflow_hidden()
                                                                                .whitespace_nowrap()
                                                                                .truncate()
                                                                                .text_size(
                                                                                    palette
                                                                                        .font_caption(),
                                                                                )
                                                                                .font_weight(
                                                                                    FontWeight::SEMIBOLD,
                                                                                )
                                                                                .text_color(
                                                                                    palette
                                                                                        .text_primary,
                                                                                )
                                                                                .child(label),
                                                                        )
                                                                        .child(status_chip(
                                                                            info.exit_code
                                                                                .map_or_else(
                                                                                    || {
                                                                                        job_state_label
                                                                                            .to_owned()
                                                                                    },
                                                                                    |code| {
                                                                                        format!(
                                                                                            "{job_state_label} · {code}"
                                                                                        )
                                                                                    },
                                                                                ),
                                                                            state_chip,
                                                                            &palette,
                                                                        ))
                                                                        .when(
                                                                            info.state == "running",
                                                                            |hdr| {
                                                                                hdr.child(
                                                                                    Button::new(
                                                                                        SharedString::from(
                                                                                            format!(
                                                                                                "stop-command-job-{id}"
                                                                                            ),
                                                                                        ),
                                                                                    )
                                                                                    .xsmall()
                                                                                    .ghost()
                                                                                    .text_color(
                                                                                        palette
                                                                                            .danger_fg,
                                                                                    )
                                                                                    .label(tr(
                                                                                        lang,
                                                                                        "Stop",
                                                                                        "停止",
                                                                                    ))
                                                                                    .on_click(
                                                                                        cx.listener(
                                                                                            move |this,
                                                                                                  _,
                                                                                                  _,
                                                                                                  cx| {
                                                                                                cx.stop_propagation();
                                                                                                if let Some(job) = this
                                                                                                    .command_control
                                                                                                    .jobs
                                                                                                    .iter()
                                                                                                    .find(|job| {
                                                                                                        job.info.job_id == id
                                                                                                    })
                                                                                                {
                                                                                                    job.cancel.cancel();
                                                                                                }
                                                                                                cx.notify();
                                                                                            },
                                                                                        ),
                                                                                    ),
                                                                                )
                                                                            },
                                                                        )
                                                                        .when(
                                                                            !session.0.is_nil(),
                                                                            |hdr| {
                                                                                hdr.child(
                                                                                    Button::new(
                                                                                        SharedString::from(
                                                                                            format!(
                                                                                                "show-job-session-{id}"
                                                                                            ),
                                                                                        ),
                                                                                    )
                                                                                    .xsmall()
                                                                                    .ghost()
                                                                                    .icon(LucideIcon::Terminal)
                                                                                    .tooltip(tr(
                                                                                        lang,
                                                                                        "Show Terminal",
                                                                                        "查看终端",
                                                                                    ))
                                                                                    .accessibility_label(tr(
                                                                                        lang,
                                                                                        "Show Terminal",
                                                                                        "查看终端",
                                                                                    ))
                                                                                    .on_click(
                                                                                        cx.listener(
                                                                                            move |this,
                                                                                                  _,
                                                                                                  window,
                                                                                                  cx| {
                                                                                                cx.stop_propagation();
                                                                                                this.select_session_tab(
                                                                                                    session,
                                                                                                    window,
                                                                                                    cx,
                                                                                                )
                                                                                            },
                                                                                        ),
                                                                                    ),
                                                                                )
                                                                            },
                                                                        ),
                                                                )
                                                                .when(
                                                                    has_output && !output_collapsed,
                                                                    |card| {
                                                                        card.child(
                                                                            self.copy_code_block(
                                                                                SharedString::from(
                                                                                    format!(
                                                                                        "mcp-job-output-{id}"
                                                                                    ),
                                                                                ),
                                                                                job_output_copy,
                                                                                info.output.clone(),
                                                                                CopyCodeStyle {
                                                                                    max_height: Some(
                                                                                        px(120.0),
                                                                                    ),
                                                                                    text_color: palette
                                                                                        .text_secondary,
                                                                                    code_bg,
                                                                                },
                                                                                cx,
                                                                            ),
                                                                        )
                                                                    },
                                                                )
                                                                .when(info.truncated, |card| {
                                                                    card.child(status_chip(
                                                                        tr(
                                                                            lang,
                                                                            "Output limit reached",
                                                                            "已达到输出上限",
                                                                        ),
                                                                        StatusChip::Warn,
                                                                        &palette,
                                                                    ))
                                                                })
                                                        }))
                                                        .children(transfers.into_iter().map(
                                                            |transfer| {
                                                                let TransferCardView {
                                                                    id: tid,
                                                                    direction: dir,
                                                                    remote_path,
                                                                    bytes_done,
                                                                    bytes_total,
                                                                    state,
                                                                    error,
                                                                } = transfer;
                                                                let fraction = if bytes_total > 0 {
                                                                    (bytes_done as f32
                                                                        / bytes_total as f32)
                                                                        .clamp(0.0, 1.0)
                                                                } else {
                                                                    0.0
                                                                };
                                                                let pct_label = (bytes_total > 0)
                                                                    .then(|| {
                                                                        format!(
                                                                            "{:.0}%",
                                                                            fraction * 100.0
                                                                        )
                                                                    });
                                                                let size = if bytes_total > 0 {
                                                                    format!(
                                                                        "{} / {}",
                                                                        super::drawers::format_bytes(
                                                                            bytes_done
                                                                        ),
                                                                        super::drawers::format_bytes(
                                                                            bytes_total
                                                                        )
                                                                    )
                                                                } else {
                                                                    super::drawers::format_bytes(
                                                                        bytes_done,
                                                                    )
                                                                };
                                                                let (
                                                                    transfer_state_label,
                                                                    chip_tone,
                                                                    bar_tone,
                                                                ) = match state.as_str() {
                                                                    "transferring" => (
                                                                        tr(
                                                                            lang,
                                                                            "Transferring",
                                                                            "传输中",
                                                                        ),
                                                                        StatusChip::Accent,
                                                                        ProgressTone::Default,
                                                                    ),
                                                                    "completed" => (
                                                                        tr(
                                                                            lang,
                                                                            "Completed",
                                                                            "已完成",
                                                                        ),
                                                                        StatusChip::Ok,
                                                                        ProgressTone::Ok,
                                                                    ),
                                                                    "cancelled" => (
                                                                        tr(
                                                                            lang,
                                                                            "Cancelled",
                                                                            "已取消",
                                                                        ),
                                                                        StatusChip::Neutral,
                                                                        ProgressTone::Warn,
                                                                    ),
                                                                    _ => (
                                                                        tr(lang, "Failed", "失败"),
                                                                        StatusChip::Error,
                                                                        ProgressTone::Error,
                                                                    ),
                                                                };
                                                                let is_upload = dir == "upload";
                                                                let file_name = remote_path
                                                                    .rsplit('/')
                                                                    .find(|seg| !seg.is_empty())
                                                                    .unwrap_or(&remote_path)
                                                                    .to_owned();
                                                                v_flex()
                                                                    .id(SharedString::from(format!(
                                                                        "mcp-transfer-{tid}"
                                                                    )))
                                                                    .test_support()
                                                                    .w_full()
                                                                    .min_w_0()
                                                                    .overflow_hidden()
                                                                    .p(px(8.0))
                                                                    .gap(px(5.0))
                                                                    .rounded(
                                                                        palette.radius_control(),
                                                                    )
                                                                    .bg(palette.bg_2)
                                                                    .border_1()
                                                                    .border_color(
                                                                        palette.border_hairline,
                                                                    )
                                                                    .child(
                                                                        h_flex()
                                                                            .w_full()
                                                                            .min_w_0()
                                                                            .items_center()
                                                                            .gap(px(5.0))
                                                                            .child(
                                                                                Icon::new(
                                                                                    if is_upload {
                                                                                        LucideIcon::ArrowUp
                                                                                    } else {
                                                                                        LucideIcon::ArrowDown
                                                                                    },
                                                                                )
                                                                                .size(px(12.0))
                                                                                .text_color(
                                                                                    palette
                                                                                        .text_secondary,
                                                                                ),
                                                                            )
                                                                            .child(
                                                                                div()
                                                                                    .flex_1()
                                                                                    .min_w_0()
                                                                                    .overflow_hidden()
                                                                                    .whitespace_nowrap()
                                                                                    .truncate()
                                                                                    .text_size(
                                                                                        palette
                                                                                            .font_caption(),
                                                                                    )
                                                                                    .font_weight(
                                                                                        FontWeight::SEMIBOLD,
                                                                                    )
                                                                                    .text_color(
                                                                                        palette
                                                                                            .text_primary,
                                                                                    )
                                                                                    .child(
                                                                                        file_name,
                                                                                    ),
                                                                            )
                                                                            .when_some(
                                                                                pct_label,
                                                                                |row, pct| {
                                                                                    row.child(
                                                                                        div()
                                                                                            .flex_shrink_0()
                                                                                            .font_family(
                                                                                                crate::actions::ui_mono_font(),
                                                                                            )
                                                                                            .text_size(
                                                                                                palette
                                                                                                    .font_micro(),
                                                                                            )
                                                                                            .font_weight(
                                                                                                FontWeight::MEDIUM,
                                                                                            )
                                                                                            .text_color(
                                                                                                palette
                                                                                                    .text_secondary,
                                                                                            )
                                                                                            .child(
                                                                                                pct,
                                                                                            ),
                                                                                    )
                                                                                },
                                                                            )
                                                                            .when(
                                                                                state
                                                                                    == "transferring",
                                                                                |row| {
                                                                                    row.child(
                                                                                        Button::new(
                                                                                            SharedString::from(
                                                                                                format!(
                                                                                                    "cancel-mcp-transfer-{tid}"
                                                                                                ),
                                                                                            ),
                                                                                        )
                                                                                        .xsmall()
                                                                                        .ghost()
                                                                                        .text_color(
                                                                                            palette
                                                                                                .danger_fg,
                                                                                        )
                                                                                        .label(tr(
                                                                                            lang,
                                                                                            "Cancel",
                                                                                            "取消",
                                                                                        ))
                                                                                        .on_click(
                                                                                            cx.listener(
                                                                                                move |this,
                                                                                                      _,
                                                                                                      _,
                                                                                                      cx| {
                                                                                                    if let Some(rec) = this
                                                                                                        .command_control
                                                                                                        .transfers
                                                                                                        .lock()
                                                                                                        .get(&tid)
                                                                                                    {
                                                                                                        rec.cancel
                                                                                                            .cancel();
                                                                                                    }
                                                                                                    cx.notify();
                                                                                                },
                                                                                            ),
                                                                                        ),
                                                                                    )
                                                                                },
                                                                            )
                                                                            .when(
                                                                                state
                                                                                    != "transferring",
                                                                                |row| {
                                                                                    row.child(
                                                                                        status_chip(
                                                                                            transfer_state_label,
                                                                                            chip_tone,
                                                                                            &palette,
                                                                                        ),
                                                                                    )
                                                                                },
                                                                            ),
                                                                    )
                                                                    .child(progress_bar(
                                                                        fraction, bar_tone, &palette,
                                                                    ))
                                                                    .child(
                                                                        h_flex()
                                                                            .w_full()
                                                                            .min_w_0()
                                                                            .items_center()
                                                                            .justify_between()
                                                                            .gap(px(6.0))
                                                                            .child(
                                                                                div()
                                                                                    .flex_1()
                                                                                    .min_w_0()
                                                                                    .overflow_hidden()
                                                                                    .whitespace_nowrap()
                                                                                    .truncate()
                                                                                    .font_family(
                                                                                        crate::actions::ui_mono_font(),
                                                                                    )
                                                                                    .text_size(
                                                                                        palette
                                                                                            .font_micro(),
                                                                                    )
                                                                                    .text_color(
                                                                                        palette
                                                                                            .text_muted,
                                                                                    )
                                                                                    .child(
                                                                                        remote_path,
                                                                                    ),
                                                                            )
                                                                            .child(
                                                                                div()
                                                                                    .flex_shrink_0()
                                                                                    .font_family(
                                                                                        crate::actions::ui_mono_font(),
                                                                                    )
                                                                                    .text_size(
                                                                                        palette
                                                                                            .font_micro(),
                                                                                    )
                                                                                    .text_color(
                                                                                        palette
                                                                                            .text_muted,
                                                                                    )
                                                                                    .child(size),
                                                                            ),
                                                                    )
                                                                    .when_some(error, |card, msg| {
                                                                        card.child(
                                                                            div()
                                                                                .text_size(
                                                                                    palette
                                                                                        .font_micro(),
                                                                                )
                                                                                .text_color(
                                                                                    palette
                                                                                        .danger_fg,
                                                                                )
                                                                                .child(msg),
                                                                        )
                                                                    })
                                                            },
                                                        )),
                                                )
                                            })
                                    })),
                            )
                        })
                    })
                    // --- Tab 3: History (Filterable Compact Accordion Timeline) ---
                    .when(!show_full_status_card && active_tab == McpPanelTab::History, |el| {
                        let filter_pill_btn = |id: &'static str,
                                               filter: McpHistoryFilter,
                                               label: &'static str,
                                               cx: &mut Context<Self>| {
                            let active = history_filter == filter;
                            let hover_bg = palette.hover;
                            h_flex()
                                .id(id)
                                .test_support()
                                .role(Role::Button)
                                .aria_label(label)
                                .h(px(22.0))
                                .px(px(8.0))
                                .items_center()
                                .justify_center()
                                .rounded(palette.radius_badge())
                                .bg(if active {
                                    palette.text_primary
                                } else {
                                    palette.bg_2
                                })
                                .text_color(if active {
                                    palette.bg_0
                                } else {
                                    palette.text_secondary
                                })
                                .text_size(palette.font_micro())
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .hover(move |s| if active { s } else { s.bg(hover_bg) })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.command_control.history_filter = filter;
                                    cx.notify();
                                }))
                                .child(label)
                        };
                        let filtered_count = filtered_history.len();
                        el.child(
                            v_flex()
                                .id("mcp-history-section")
                                .test_support()
                                .w_full()
                                .min_w_0()
                                .gap(px(8.0))
                                // Filter pills + Clear action toolbar
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(4.0))
                                        .child(
                                            h_flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(filter_pill_btn(
                                                    "mcp-history-filter-all",
                                                    McpHistoryFilter::All,
                                                    tr(lang, "All", "全部"),
                                                    cx,
                                                ))
                                                .child(filter_pill_btn(
                                                    "mcp-history-filter-completed",
                                                    McpHistoryFilter::Completed,
                                                    tr(lang, "Completed", "已执行"),
                                                    cx,
                                                ))
                                                .child(filter_pill_btn(
                                                    "mcp-history-filter-blocked",
                                                    McpHistoryFilter::Blocked,
                                                    tr(lang, "Blocked", "拦截异常"),
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            Button::new("mcp-history-clear")
                                                .ghost()
                                                .xsmall()
                                                .disabled(clearable_history_count == 0)
                                                .icon(LucideIcon::Trash)
                                                .tooltip(tr(lang, "Clear history", "清空历史记录"))
                                                .accessibility_label(tr(
                                                    lang,
                                                    "Clear history",
                                                    "清空历史记录",
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.clear_mcp_history(cx);
                                                })),
                                        ),
                                )
                                .when(filtered_history.is_empty(), |sec| {
                                    sec.child(
                                        v_flex()
                                            .w_full()
                                            .min_w_0()
                                            .px(px(12.0))
                                            .py(px(20.0))
                                            .items_center()
                                            .gap(px(4.0))
                                            .rounded(palette.radius_card())
                                            .bg(palette.card)
                                            .border_1()
                                            .border_color(palette.border_hairline)
                                            .child(
                                                div()
                                                    .text_size(palette.font_caption())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.text_secondary)
                                                    .child(tr(
                                                        lang,
                                                        "No matching history",
                                                        "暂无匹配记录",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.font_micro())
                                                    .text_color(palette.text_muted)
                                                    .child(tr(
                                                        lang,
                                                        "Resolved actions are kept until restart.",
                                                        "历史记录保留至程序重启。",
                                                    )),
                                            ),
                                    )
                                })
                                .when(!filtered_history.is_empty(), |sec| {
                                    let mut timeline = inset_group_card(&palette)
                                        .border_1()
                                        .border_color(palette.border_hairline);
                                    for (idx, entry) in filtered_history.into_iter().enumerate() {
                                        if idx > 0 {
                                            timeline = timeline.child(
                                                div()
                                                    .w_full()
                                                    .h(px(1.0))
                                                    .bg(palette.border_hairline),
                                            );
                                        }
                                        let entry_id = entry.id;
                                        let expanded = self
                                            .command_control
                                            .expanded_history
                                            .contains(&entry_id);
                                        let (dot_color, outcome_base) = match entry.state {
                                            "reviewing" => (
                                                palette.info_dot,
                                                tr(lang, "AI Review", "AI 审核"),
                                            ),
                                            "running" => (
                                                palette.info_dot,
                                                tr(lang, "Running", "执行中"),
                                            ),
                                            "completed" => (
                                                palette.success_dot,
                                                tr(lang, "Completed", "已完成"),
                                            ),
                                            "denied" => (
                                                palette.danger_dot,
                                                tr(lang, "Denied", "已拦截"),
                                            ),
                                            "expired" => (
                                                palette.warning_dot,
                                                tr(lang, "Expired", "已过期"),
                                            ),
                                            "cancelled" => (
                                                palette.border_strong,
                                                tr(lang, "Cancelled", "已中止"),
                                            ),
                                            "timed-out" => (
                                                palette.danger_dot,
                                                tr(lang, "Timed out", "已超时"),
                                            ),
                                            _ => (
                                                palette.danger_dot,
                                                tr(lang, "Failed", "失败"),
                                            ),
                                        };
                                        let outcome_label = match entry.exit_code {
                                            Some(code) => format!("exit {code}"),
                                            None => outcome_base.to_owned(),
                                        };
                                        let (risk_label, risk_tone) = match entry.risk {
                                            CommandRisk::Low => {
                                                (tr(lang, "Low", "低风险"), StatusChip::Ok)
                                            }
                                            CommandRisk::Medium => {
                                                (tr(lang, "Medium", "中风险"), StatusChip::Warn)
                                            }
                                            CommandRisk::High => {
                                                (tr(lang, "High", "高风险"), StatusChip::Error)
                                            }
                                            CommandRisk::Critical => {
                                                (tr(lang, "Critical", "高危"), StatusChip::Error)
                                            }
                                        };
                                        let client_text = entry.client_name.clone().unwrap_or_else(
                                            || tr(lang, "MCP Client", "MCP 客户端").to_owned(),
                                        );
                                        let targets_text = entry.target_labels.join(" · ");
                                        let time_text = Local
                                            .timestamp_millis_opt(entry.timestamp_ms)
                                            .single()
                                            .map(|dt| dt.format("%H:%M").to_string())
                                            .unwrap_or_default();
                                        let decision_text =
                                            entry.decision.and_then(|decision| match decision {
                                                "allowed-once" => {
                                                    Some(tr(lang, "Allowed once", "允许一次"))
                                                }
                                                "allowed-for-session" => Some(tr(
                                                    lang,
                                                    "Allowed for session",
                                                    "本会话允许",
                                                )),
                                                "allowed-automatically" => {
                                                    Some(tr(lang, "Auto-allowed", "自动允许"))
                                                }
                                                "read-only-denied" => Some(tr(
                                                    lang,
                                                    "Read-Only blocked",
                                                    "只读策略拦截",
                                                )),
                                                "ai-denied" => {
                                                    Some(tr(lang, "AI denied", "AI 拒绝"))
                                                }
                                                "approval-expired" => {
                                                    Some(tr(lang, "Approval expired", "审批超时"))
                                                }
                                                "approval-queue-full" => {
                                                    Some(tr(lang, "Queue full", "队列已满"))
                                                }
                                                "target-unavailable" => Some(tr(
                                                    lang,
                                                    "Target unavailable",
                                                    "目标不可用",
                                                )),
                                                "vault-locked" => Some(tr(
                                                    lang,
                                                    "Workspace locked",
                                                    "工作台已锁定",
                                                )),
                                                "emergency-stopped" => {
                                                    Some(tr(lang, "Stopped by user", "用户中止"))
                                                }
                                                "session-closed" => {
                                                    Some(tr(lang, "Session closed", "会话已关闭"))
                                                }
                                                "scope-changed" => {
                                                    Some(tr(lang, "Scope changed", "权限范围变更"))
                                                }
                                                "host-unavailable" => {
                                                    Some(tr(lang, "Host unavailable", "主机不可用"))
                                                }
                                                _ => None,
                                            });
                                        let summary_one_line = entry
                                            .summary
                                            .lines()
                                            .next()
                                            .unwrap_or("")
                                            .trim()
                                            .to_owned();
                                        let ip_text = entry.target_ips.join(", ");
                                        let show_ip = !ip_text.is_empty()
                                            && !targets_text.contains(&ip_text);
                                        let detail_target_text = if show_ip {
                                            if targets_text.is_empty() {
                                                ip_text.clone()
                                            } else {
                                                format!("{targets_text} ({ip_text})")
                                            }
                                        } else {
                                            targets_text.clone()
                                        };
                                        let entry_summary_copy = entry.summary.clone();
                                        let hover_bg = palette.hover.opacity(0.45);
                                        timeline = timeline.child(
                                            v_flex()
                                                .id(SharedString::from(format!(
                                                    "mcp-history-{entry_id}"
                                                )))
                                                .test_support()
                                                .w_full()
                                                .min_w_0()
                                                .px(px(9.0))
                                                .py(px(7.0))
                                                .gap(px(4.0))
                                                .cursor_pointer()
                                                .when(expanded, |row| row.bg(palette.bg_2))
                                                .hover(move |s| s.bg(hover_bg))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if !this
                                                        .command_control
                                                        .expanded_history
                                                        .remove(&entry_id)
                                                    {
                                                        this.command_control
                                                            .expanded_history
                                                            .insert(entry_id);
                                                    }
                                                    cx.notify();
                                                }))
                                                // Line 1: dot + tool_name · target + [flex_shrink_0 IP] + HH:MM
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(5.0))
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .size(px(6.0))
                                                                .rounded_full()
                                                                .bg(dot_color),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .overflow_hidden()
                                                                .whitespace_nowrap()
                                                                .truncate()
                                                                .text_size(palette.font_micro())
                                                                .child(
                                                                    h_flex()
                                                                        .min_w_0()
                                                                        .gap(px(4.0))
                                                                        .child(
                                                                            div()
                                                                                .flex_shrink_0()
                                                                                .font_family(crate::actions::ui_mono_font())
                                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                                .text_color(palette.text_primary)
                                                                                .child(entry.tool_name.clone()),
                                                                        )
                                                                        .when(!targets_text.is_empty(), |r| {
                                                                            r.child(
                                                                                div()
                                                                                    .min_w_0()
                                                                                    .truncate()
                                                                                    .text_color(palette.text_muted)
                                                                                    .child(format!("· {targets_text}")),
                                                                            )
                                                                        }),
                                                                ),
                                                        )
                                                        .when(show_ip, |row| {
                                                            row.child(
                                                                div()
                                                                    .id(SharedString::from(format!(
                                                                        "mcp-history-ip-{entry_id}"
                                                                    )))
                                                                    .test_support()
                                                                    .flex_shrink_0()
                                                                    .px(px(4.0))
                                                                    .py(px(0.5))
                                                                    .rounded(palette.radius_badge())
                                                                    .bg(palette.bg_4)
                                                                    .font_family(
                                                                        crate::actions::ui_mono_font(),
                                                                    )
                                                                    .text_size(px(10.0))
                                                                    .text_color(
                                                                        palette.text_secondary,
                                                                    )
                                                                    .child(ip_text.clone()),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .font_family(
                                                                    crate::actions::ui_mono_font(),
                                                                )
                                                                .text_size(px(10.0))
                                                                .text_color(palette.text_muted)
                                                                .child(time_text),
                                                        ),
                                                )
                                                // Line 2: truncated command + outcome
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .min_w_0()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(px(6.0))
                                                        .pl(px(11.0))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .overflow_hidden()
                                                                .whitespace_nowrap()
                                                                .truncate()
                                                                .font_family(
                                                                    crate::actions::ui_mono_font(),
                                                                )
                                                                .text_size(palette.font_micro())
                                                                .text_color(palette.text_secondary)
                                                                .child(if summary_one_line.is_empty() {
                                                                    "—".to_owned()
                                                                } else {
                                                                    summary_one_line
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .font_family(
                                                                    crate::actions::ui_mono_font(),
                                                                )
                                                                .text_size(px(10.0))
                                                                .text_color(
                                                                    if matches!(
                                                                        entry.state,
                                                                        "denied"
                                                                            | "timed-out"
                                                                            | "failed"
                                                                    ) {
                                                                        palette.danger_fg
                                                                    } else if entry.state
                                                                        == "expired"
                                                                    {
                                                                        palette.warning_fg
                                                                    } else if entry.state
                                                                        == "completed"
                                                                    {
                                                                        palette.success_fg
                                                                    } else {
                                                                        palette.text_muted
                                                                    },
                                                                )
                                                                .child(outcome_label),
                                                        ),
                                                )
                                                // Expanded accordion details
                                                .when(expanded, |row| {
                                                    row.child(
                                                        v_flex()
                                                            .id(SharedString::from(format!(
                                                                "mcp-history-detail-{entry_id}"
                                                            )))
                                                            .test_support()
                                                            .w_full()
                                                            .min_w_0()
                                                            .pt(px(4.0))
                                                            .pl(px(11.0))
                                                            .gap(px(5.0))
                                                            .child(
                                                                h_flex()
                                                                    .w_full()
                                                                    .flex_wrap()
                                                                    .items_center()
                                                                    .gap(px(5.0))
                                                                    .child(status_chip(
                                                                        risk_label, risk_tone,
                                                                        &palette,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(
                                                                                palette
                                                                                    .font_micro(),
                                                                            )
                                                                            .text_color(
                                                                                palette
                                                                                    .text_secondary,
                                                                            )
                                                                            .child(client_text),
                                                                    )
                                                                    .when_some(
                                                                        decision_text,
                                                                        |meta, dec| {
                                                                            meta.child(
                                                                                div()
                                                                                    .text_size(
                                                                                        palette
                                                                                            .font_micro(),
                                                                                    )
                                                                                    .text_color(
                                                                                        palette
                                                                                            .text_muted,
                                                                                    )
                                                                                    .child(format!(
                                                                                        "· {dec}"
                                                                                    )),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                            .when(
                                                                !detail_target_text.is_empty(),
                                                                |detail| {
                                                                    detail.child(
                                                                        div()
                                                                            .w_full()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .font_family(
                                                                                crate::actions::ui_mono_font(),
                                                                            )
                                                                            .text_size(px(10.0))
                                                                            .text_color(
                                                                                palette
                                                                                    .text_secondary,
                                                                            )
                                                                            .child(detail_target_text),
                                                                    )
                                                                },
                                                            )
                                                            .when(
                                                                !entry.summary.is_empty(),
                                                                |detail| {
                                                                    detail.child(
                                                                        self.copy_code_block(
                                                                            SharedString::from(
                                                                                format!(
                                                                                    "mcp-history-code-{entry_id}"
                                                                                ),
                                                                            ),
                                                                            entry_summary_copy,
                                                                            entry.summary.clone(),
                                                                            CopyCodeStyle {
                                                                                max_height: Some(
                                                                                    px(100.0),
                                                                                ),
                                                                                text_color: palette
                                                                                    .text_primary,
                                                                                code_bg,
                                                                            },
                                                                            cx,
                                                                        ),
                                                                    )
                                                                },
                                                            ),
                                                    )
                                                }),
                                        );
                                    }
                                    sec.child(timeline).when(filtered_count > 0, |s| {
                                        s.child(
                                            div()
                                                .px(px(2.0))
                                                .text_size(px(10.0))
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    lang,
                                                    "Click a row to inspect details. Kept until restart.",
                                                    "点击任意记录展开详情，保留至程序重启。",
                                                )),
                                        )
                                    })
                                }),
                        )
                    })
                    .smooth_y_scroll("command-jobs-scroll"),
            )
            // Bottom Sticky Emergency Stop Footer (only when pending > 0 or running > 0)
            .when(has_active_or_pending, |panel| {
                let mut summary_parts = Vec::new();
                if pending_count > 0 {
                    summary_parts.push(if lang.is_zh() {
                        format!("{pending_count} 待审批")
                    } else {
                        format!("{pending_count} pending")
                    });
                }
                if running_tasks > 0 {
                    summary_parts.push(if lang.is_zh() {
                        format!("{running_tasks} 运行中")
                    } else {
                        format!("{running_tasks} running")
                    });
                }
                if summary_parts.is_empty() {
                    summary_parts.push(tr(lang, "Active execution", "任务执行中").to_owned());
                }
                panel.child(
                    h_flex()
                        .id("mcp-emergency-footer")
                        .test_support()
                        .flex_shrink_0()
                        .w_full()
                        .min_w_0()
                        .px(px(10.0))
                        .py(px(8.0))
                        .gap(px(8.0))
                        .items_center()
                        .justify_between()
                        .bg(palette.sidebar)
                        .border_t_1()
                        .border_color(palette.border_hairline)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.font_micro())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if pending_count > 0 {
                                    palette.warning_fg
                                } else {
                                    palette.text_secondary
                                })
                                .child(summary_parts.join(" · ")),
                        )
                        .child(
                            Button::new("mcp-emergency-stop-all")
                                .xsmall()
                                .danger()
                                .icon(Icon::new(LucideIcon::SquareStop).xsmall())
                                .label(tr(lang, "Stop All", "全部中止"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.emergency_stop_all_mcp(cx);
                                })),
                        ),
                )
            })
    }
}

/// Execute a command directly inside a live visible terminal PTY and capture its output.
///
/// Uses OSC 133 `CommandBoundary::Finished` when shell integration is active for exact
/// exit-code and output capture; falls back to prompt-return / quiet-settle detection
/// when talking to shells without OSC 133 integration.
async fn run_command_in_terminal(
    term: Arc<TerminalSession>,
    command: &str,
    timeout: Duration,
    cancel: CancellationToken,
    max_bytes: usize,
) -> Result<CommandOutput, CommandError> {
    if cancel.is_cancelled() {
        return Err(CommandError::Cancelled);
    }
    let engine = term.engine();
    let mut events = engine.subscribe_events();
    let before_text = engine.recent_text(400);
    let before_prompt = last_non_empty_line(&before_text).map(str::to_owned);
    let had_osc133 = engine.latest_command_block_id().is_some();

    let clean = command
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .to_owned();
    let modes = engine.modes();
    let payload = if clean.contains('\n') {
        if modes.bracketed_paste {
            let mut bytes = pipit_terminal::encode_paste(&clean, modes);
            bytes.push(b'\r');
            bytes
        } else {
            let mut bytes = clean.replace('\n', "\r").into_bytes();
            bytes.push(b'\r');
            bytes
        }
    } else {
        let mut bytes = clean.clone().into_bytes();
        bytes.push(b'\r');
        bytes
    };

    term.write_input(&payload)
        .map_err(|_| CommandError::Failed)?;

    let deadline = tokio::time::Instant::now() + timeout;
    let started = Instant::now();
    // The engine does not emit `TerminalEvent::Wakeup` for bytes fed directly through
    // `feed_bytes`, so the prompt-return fallback cannot depend on wakeups. Poll the
    // recent text and require it to stay unchanged for a quiet window instead.
    let mut last_seen_text = before_text.clone();
    let mut last_text_change = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = term.write_input(&[0x03]);
                return Err(CommandError::Cancelled);
            }
            _ = tokio::time::sleep_until(deadline) => {
                let _ = term.write_input(&[0x03]);
                return Err(CommandError::Timeout);
            }
            event = events.recv() => {
                match event {
                    Ok(TerminalEvent::CommandBoundary { generation, mark: CommandMark::Finished(exit_code) }) => {
                        let raw = engine
                            .copy_command_block(generation, true)
                            .unwrap_or_else(|| {
                                extract_new_terminal_output(&before_text, &engine.recent_text(400), &clean)
                            });
                        return Ok(capped_command_output(raw, exit_code, max_bytes));
                    }
                    Ok(TerminalEvent::Exited(exit_code)) => {
                        let raw = extract_new_terminal_output(&before_text, &engine.recent_text(400), &clean);
                        return Ok(capped_command_output(raw, exit_code, max_bytes));
                    }
                    Ok(TerminalEvent::Wakeup) => {}
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        let raw = extract_new_terminal_output(&before_text, &engine.recent_text(400), &clean);
                        return Ok(capped_command_output(raw, None, max_bytes));
                    }
                }
            }
            _ = tick.tick() => {
                if !had_osc133 && started.elapsed() >= Duration::from_millis(200) {
                    let after_text = engine.recent_text(400);
                    if after_text != last_seen_text {
                        last_seen_text = after_text.clone();
                        last_text_change = Instant::now();
                    }
                    if after_text != before_text {
                        let prompt_back = looks_like_prompt_returned(before_prompt.as_deref(), &after_text);
                        if prompt_back && last_text_change.elapsed() >= Duration::from_millis(250) {
                            let raw = extract_new_terminal_output(&before_text, &after_text, &clean);
                            return Ok(capped_command_output(raw, None, max_bytes));
                        }
                    }
                }
            }
        }
    }
}

fn capped_command_output(text: String, exit_code: Option<i32>, max_bytes: usize) -> CommandOutput {
    let bytes = text.into_bytes();
    let truncated = bytes.len() > max_bytes;
    let output = if truncated {
        bytes[..max_bytes].to_vec()
    } else {
        bytes
    };
    CommandOutput {
        output,
        exit_code,
        truncated,
    }
}

fn last_non_empty_line(text: &str) -> Option<&str> {
    text.lines()
        .rev()
        .map(str::trim_end)
        .find(|l| !l.is_empty())
}

fn looks_like_prompt_returned(before_prompt: Option<&str>, after_text: &str) -> bool {
    let Some(last) = last_non_empty_line(after_text) else {
        return false;
    };
    if let Some(prev) = before_prompt {
        if last == prev {
            return true;
        }
        if let Some((prefix, _)) = prev.split_once(':')
            && !prefix.is_empty()
            && last.starts_with(prefix)
            && (last.ends_with('#')
                || last.ends_with('$')
                || last.ends_with('%')
                || last.ends_with('>'))
        {
            return true;
        }
    }
    let trimmed = last.trim_end();
    trimmed.ends_with("$") || trimmed.ends_with("#") || trimmed.ends_with("❯")
}

fn extract_new_terminal_output(before: &str, after: &str, command: &str) -> String {
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();
    let mut common = 0;
    while common < before_lines.len()
        && common < after_lines.len()
        && before_lines[common] == after_lines[common]
    {
        common += 1;
    }
    let mut slice: Vec<&str> = after_lines[common..].to_vec();
    // Strip echoed command line at the start if present.
    let first_cmd_line = command.lines().next().unwrap_or("").trim();
    if !first_cmd_line.is_empty()
        && slice
            .first()
            .is_some_and(|line| line.contains(first_cmd_line))
    {
        slice.remove(0);
    }
    // Strip trailing blank lines and returned shell prompt line if present.
    while slice.last().is_some_and(|line| line.trim().is_empty()) {
        slice.pop();
    }
    if !slice.is_empty()
        && looks_like_prompt_returned(last_non_empty_line(before), slice.last().unwrap_or(&""))
    {
        slice.pop();
    }
    slice.join("\n")
}

#[cfg(test)]
mod inline_exec_tests {
    use super::{extract_new_terminal_output, looks_like_prompt_returned};

    #[test]
    fn prompt_detection_handles_standard_and_dir_changing_prompts() {
        assert!(looks_like_prompt_returned(
            Some("root@k8s-master:~#"),
            "root@k8s-master:~# free -h\nMem: 16Gi\nroot@k8s-master:~#"
        ));
        assert!(looks_like_prompt_returned(
            Some("root@k8s-master:~#"),
            "root@k8s-master:~# cd /etc\nroot@k8s-master:/etc#"
        ));
        assert!(!looks_like_prompt_returned(
            Some("root@k8s-master:~#"),
            "root@k8s-master:~# sleep 5"
        ));
        assert!(looks_like_prompt_returned(
            Some("[ypg@host-192-168-50-154 ~]$"),
            "[ypg@host-192-168-50-154 ~]$ uname -a\nLinux host 3.10.0\n[ypg@host-192-168-50-154 ~]$"
        ));
        assert!(!looks_like_prompt_returned(
            Some("[ypg@host-192-168-50-154 ~]$"),
            "[ypg@host-192-168-50-154 ~]$ echo done\ndone\nstill running"
        ));
    }

    #[test]
    fn extracts_clean_command_output_without_echo_or_prompt() {
        let before = "root@k8s-master:~#";
        let after = "root@k8s-master:~# free -h\n              total        used\nMem:           15Gi       4.2Gi\nroot@k8s-master:~#";
        let out = extract_new_terminal_output(before, after, "free -h");
        assert_eq!(
            out,
            "              total        used\nMem:           15Gi       4.2Gi"
        );

        let silent_after = "root@k8s-master:~# touch /tmp/x\nroot@k8s-master:~#";
        assert_eq!(
            extract_new_terminal_output(before, silent_after, "touch /tmp/x"),
            ""
        );
    }
}

#[cfg(test)]
mod mcp_fixed_token_tests {
    use std::sync::Arc;

    use pipit_vault::VaultService;

    fn vault(dir: &std::path::Path) -> Arc<VaultService> {
        Arc::new(VaultService::open(&dir.join("vault.db")).unwrap())
    }

    #[test]
    fn locked_vault_never_yields_a_random_fixed_token() {
        let temp = tempfile::tempdir().unwrap();
        let vault = vault(temp.path());
        vault.initialize("fixture master password").unwrap();
        vault.store_mcp_fixed_token("fixed-token-value").unwrap();
        vault.lock_for_inactivity();

        // A locked Vault cannot read the stored token, so construction must not fall back to a
        // freshly generated one.
        assert!(vault.load_mcp_fixed_token().is_err());
    }

    #[test]
    fn fixed_token_survives_lock_and_unlock_cycles() {
        let temp = tempfile::tempdir().unwrap();
        let vault = vault(temp.path());
        vault.initialize("fixture master password").unwrap();
        vault.store_mcp_fixed_token("fixed-token-value").unwrap();

        for _ in 0..3 {
            vault.lock_for_inactivity();
            vault
                .unlock_with_password("fixture master password")
                .unwrap();
            let loaded = vault.load_mcp_fixed_token().unwrap().unwrap();
            assert_eq!(loaded.as_str(), "fixed-token-value");
        }
    }

    #[test]
    fn reopened_vault_still_serves_the_same_fixed_token() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vault.db");
        {
            let vault = Arc::new(VaultService::open(&path).unwrap());
            vault.initialize("fixture master password").unwrap();
            vault.store_mcp_fixed_token("fixed-token-value").unwrap();
        }

        // Simulates an application restart: a fresh service over the same database.
        let reopened = Arc::new(VaultService::open(&path).unwrap());
        assert!(reopened.load_mcp_fixed_token().is_err());
        reopened
            .unlock_with_password("fixture master password")
            .unwrap();
        let loaded = reopened.load_mcp_fixed_token().unwrap().unwrap();
        assert_eq!(loaded.as_str(), "fixed-token-value");
    }
}

fn validate_command_arg(args: &Value) -> Result<String, String> {
    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if command.is_empty()
        || command.len() > 8192
        || command
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err("Command is empty or exceeds supported limits".into());
    }
    Ok(command)
}

async fn resolve_command_target(
    target: &ResolvedTarget,
    pool: &HostPool,
) -> Result<CommandTarget, String> {
    match target {
        ResolvedTarget::Session {
            protocol,
            ssh: Some(conn),
            ..
        } if protocol == "SSH" => Ok(CommandTarget::Ssh(conn.clone())),
        ResolvedTarget::Session { protocol, .. } if protocol == "Local PTY" => {
            Ok(CommandTarget::Local)
        }
        ResolvedTarget::Session { protocol, .. } => Err(format!(
            "Session protocol '{protocol}' does not support direct command execution"
        )),
        ResolvedTarget::Files { .. } => {
            Err("SFTP-only sessions do not support command execution".into())
        }
        ResolvedTarget::Host { host } => {
            let (_, conn) = pool.get_ssh(host.meta.id).await?;
            Ok(CommandTarget::Ssh(conn))
        }
    }
}

async fn open_ssh_for_target(
    target: &ResolvedTarget,
    pool: &HostPool,
) -> Result<SshConnectionHandle, String> {
    match target {
        ResolvedTarget::Session {
            ssh: Some(conn), ..
        } => Ok(conn.clone()),
        ResolvedTarget::Session { .. } => {
            Err("Target session does not have an active SSH connection".into())
        }
        ResolvedTarget::Files { .. } => {
            Err("SFTP-only sessions do not support SSH command channels".into())
        }
        ResolvedTarget::Host { host } => {
            let (_, conn) = pool.get_ssh(host.meta.id).await?;
            Ok(conn)
        }
    }
}

async fn open_sftp_for_target(
    target: &ResolvedTarget,
    pool: &HostPool,
) -> Result<Arc<SftpService>, String> {
    match target {
        ResolvedTarget::Files { sftp, .. } => Ok(Arc::clone(sftp)),
        ResolvedTarget::Session {
            ssh: Some(conn), ..
        } => SftpService::from_ssh(conn)
            .await
            .map(Arc::new)
            .map_err(|e| format!("Failed to open SFTP channel: {e}")),
        ResolvedTarget::Session { .. } => Err("Target session does not support SFTP".into()),
        ResolvedTarget::Host { host } => {
            let (_, sftp) = pool.get_sftp(host.meta.id).await?;
            Ok(sftp)
        }
    }
}

fn execute_desktop_actions(
    handle: &pipit_core::DesktopSessionHandle,
    width: u32,
    height: u32,
    actions: &[Value],
) -> Result<(), String> {
    let map_x = |v: u64| -> i32 { ((v.min(1000) * width.saturating_sub(1) as u64) / 1000) as i32 };
    let map_y = |v: u64| -> i32 { ((v.min(1000) * height.saturating_sub(1) as u64) / 1000) as i32 };
    for step in actions {
        let kind = step.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "move" => {
                let x = map_x(step.get("x").and_then(|v| v.as_u64()).unwrap_or(0));
                let y = map_y(step.get("y").and_then(|v| v.as_u64()).unwrap_or(0));
                let _ = handle.send_input(DesktopInputEvent::PointerMove { x, y });
            }
            "click" => {
                let x = map_x(step.get("x").and_then(|v| v.as_u64()).unwrap_or(0));
                let y = map_y(step.get("y").and_then(|v| v.as_u64()).unwrap_or(0));
                let button = match step
                    .get("button")
                    .and_then(|v| v.as_str())
                    .unwrap_or("left")
                {
                    "right" => 2,
                    "middle" => 3,
                    _ => 1,
                };
                let count = step
                    .get("count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .min(3);
                let _ = handle.send_input(DesktopInputEvent::PointerMove { x, y });
                for _ in 0..count {
                    let _ = handle.send_input(DesktopInputEvent::PointerButton {
                        button,
                        pressed: true,
                        x,
                        y,
                    });
                    let _ = handle.send_input(DesktopInputEvent::PointerButton {
                        button,
                        pressed: false,
                        x,
                        y,
                    });
                }
            }
            "scroll" => {
                let dx = step.get("dx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let dy = step.get("dy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let _ = handle.send_input(DesktopInputEvent::PointerScroll {
                    delta_x: dx,
                    delta_y: dy,
                });
            }
            "type" => {
                let text = step.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if !text.is_empty() {
                    for ch in text.chars() {
                        if let Some((sc, shifted)) = ascii_to_xt_scancode(ch) {
                            if shifted {
                                let _ = handle.send_input(DesktopInputEvent::Key {
                                    scancode: 0x2A,
                                    pressed: true,
                                });
                            }
                            let _ = handle.send_input(DesktopInputEvent::Key {
                                scancode: sc,
                                pressed: true,
                            });
                            let _ = handle.send_input(DesktopInputEvent::Key {
                                scancode: sc,
                                pressed: false,
                            });
                            if shifted {
                                let _ = handle.send_input(DesktopInputEvent::Key {
                                    scancode: 0x2A,
                                    pressed: false,
                                });
                            }
                        } else {
                            let _ =
                                handle.send_input(DesktopInputEvent::ClipboardText(ch.to_string()));
                        }
                    }
                }
            }
            "key" => {
                let key = step.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let scancode = match key.to_ascii_lowercase().as_str() {
                    "enter" | "return" => Some(0x1C),
                    "escape" | "esc" => Some(0x01),
                    "tab" => Some(0x0F),
                    "backspace" => Some(0x0E),
                    "space" => Some(0x39),
                    "home" => Some(0xE047),
                    "up" | "arrowup" => Some(0xE048),
                    "pageup" => Some(0xE049),
                    "left" | "arrowleft" => Some(0xE04B),
                    "right" | "arrowright" => Some(0xE04D),
                    "end" => Some(0xE04F),
                    "down" | "arrowdown" => Some(0xE050),
                    "pagedown" => Some(0xE051),
                    "insert" => Some(0xE052),
                    "delete" | "del" => Some(0xE053),
                    "f1" => Some(0x3B),
                    "f2" => Some(0x3C),
                    "f3" => Some(0x3D),
                    "f4" => Some(0x3E),
                    "f5" => Some(0x3F),
                    "f6" => Some(0x40),
                    "f7" => Some(0x41),
                    "f8" => Some(0x42),
                    "f9" => Some(0x43),
                    "f10" => Some(0x44),
                    "f11" => Some(0x57),
                    "f12" => Some(0x58),
                    _ => None,
                };
                let Some(sc) = scancode else {
                    return Err(format!("Unsupported desktop_act key '{key}'"));
                };
                let _ = handle.send_input(DesktopInputEvent::Key {
                    scancode: sc,
                    pressed: true,
                });
                let _ = handle.send_input(DesktopInputEvent::Key {
                    scancode: sc,
                    pressed: false,
                });
            }
            "wait" => {}
            other => return Err(format!("Unsupported desktop_act step type '{other}'")),
        }
    }
    Ok(())
}

fn ascii_to_xt_scancode(ch: char) -> Option<(u32, bool)> {
    match ch {
        'a'..='z' => {
            const MAP: [u32; 26] = [
                0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31,
                0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
            ];
            Some((MAP[(ch as u8 - b'a') as usize], false))
        }
        'A'..='Z' => ascii_to_xt_scancode(ch.to_ascii_lowercase()).map(|(sc, _)| (sc, true)),
        '1'..='9' => Some((0x02 + (ch as u32 - '1' as u32), false)),
        '0' => Some((0x0B, false)),
        '!' => Some((0x02, true)),
        '@' => Some((0x03, true)),
        '#' => Some((0x04, true)),
        '$' => Some((0x05, true)),
        '%' => Some((0x06, true)),
        '^' => Some((0x07, true)),
        '&' => Some((0x08, true)),
        '*' => Some((0x09, true)),
        '(' => Some((0x0A, true)),
        ')' => Some((0x0B, true)),
        '\n' | '\r' => Some((0x1C, false)),
        '\t' => Some((0x0F, false)),
        ' ' => Some((0x39, false)),
        '-' => Some((0x0C, false)),
        '_' => Some((0x0C, true)),
        '=' => Some((0x0D, false)),
        '+' => Some((0x0D, true)),
        '[' => Some((0x1A, false)),
        '{' => Some((0x1A, true)),
        ']' => Some((0x1B, false)),
        '}' => Some((0x1B, true)),
        ';' => Some((0x27, false)),
        ':' => Some((0x27, true)),
        '\'' => Some((0x28, false)),
        '"' => Some((0x28, true)),
        '`' => Some((0x29, false)),
        '~' => Some((0x29, true)),
        '\\' => Some((0x2B, false)),
        '|' => Some((0x2B, true)),
        ',' => Some((0x33, false)),
        '<' => Some((0x33, true)),
        '.' => Some((0x34, false)),
        '>' => Some((0x34, true)),
        '/' => Some((0x35, false)),
        '?' => Some((0x35, true)),
        _ => None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use parking_lot::RwLock;
    use pipit_core::ai_settings::{McpAccessLevel, McpTransportMode};
    use pipit_core::{SessionRegistry, SettingsStore};
    use pipit_vault::VaultService;
    use tokio::runtime::Runtime;
    use tokio::task::JoinHandle;

    use super::{AppShell, Approval, Duration, Instant, TerminalSession, Uuid, Value, json};
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};

    fn request(runtime: &Runtime, path: &Path, name: &str, args: Value) -> JoinHandle<Value> {
        let request = json!({"jsonrpc":"2.0", "id":2, "method":"tools/call",
            "params":{"name":name, "arguments":args}});
        let path = path.to_owned();
        runtime.spawn(async move {
            pipit_mcp::response(request.to_string().as_bytes(), &path)
                .await
                .unwrap()
        })
    }

    fn poll(
        cx: &mut TestAppContext,
        runtime: &Runtime,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            runtime.block_on(async { tokio::time::sleep(Duration::from_millis(1)).await });
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "MCP fixture timed out");
        }
    }

    fn await_response(
        cx: &mut TestAppContext,
        runtime: &Runtime,
        task: JoinHandle<Value>,
    ) -> Value {
        poll(cx, runtime, |_| task.is_finished());
        runtime.block_on(task).unwrap()["result"].clone()
    }

    fn payload(result: &Value) -> Value {
        assert_ne!(result["isError"], true, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[gpui_kit::test]
    fn mcp_scope_right_rail_approval_redaction_and_stop_reach_the_app_shell(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(temp.path().join("settings.json")));
        store
            .update(|settings| {
                settings.default_shell = "/bin/sh".into();
                settings.mcp.transport_mode = McpTransportMode::StdioOnly;
                settings.mcp.access_level = McpAccessLevel::AskEveryTime;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&temp.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let sessions = Arc::new(SessionRegistry::new());
        let (window_handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        sessions.clone(),
                        vault.clone(),
                        store.clone(),
                        Arc::new(RwLock::new(crate::ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let descriptor = pipit_mcp::descriptor_path(store.path());
        let disabled = request(&runtime, &descriptor, "list_sessions", json!({}));
        assert_eq!(await_response(cx, &runtime, disabled)["isError"], true);
        let (session, other) = cx
            .update_window(window_handle, |_, window, cx| {
                shell.update(cx, |this, cx| {
                    this.spawn_local_pty_tab(None, window, cx);
                    let first = this.active_session.unwrap();
                    this.spawn_local_pty_tab(None, window, cx);
                    (first, this.active_session.unwrap())
                })
            })
            .unwrap();
        assert_ne!(session, other);
        store
            .update(|settings| {
                settings.mcp.enabled = true;
                settings.mcp.allowed_sessions.insert(session.0);
            })
            .unwrap();
        poll(cx, &runtime, |_| descriptor.exists());
        let listed = request(&runtime, &descriptor, "list_sessions", json!({}));
        let listed = payload(&await_response(cx, &runtime, listed));
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["session_id"], json!(session));
        let denied = request(
            &runtime,
            &descriptor,
            "read_output",
            json!({"session_id":other}),
        );
        assert_eq!(await_response(cx, &runtime, denied)["isError"], true);
        sessions
            .get(session)
            .unwrap()
            .runtime_as::<TerminalSession>()
            .unwrap()
            .engine()
            .feed_bytes(b"\r\nPASSWORD=fixture-masked-secret\r\n");
        let answer = request(
            &runtime,
            &descriptor,
            "read_output",
            json!({"session_id":session}),
        );
        let answer = payload(&await_response(cx, &runtime, answer));
        assert!(!answer.to_string().contains("fixture-masked-secret"));
        assert!(answer.to_string().contains("[REDACTED_SECRET]"));

        // Enqueue into Right Rail approval queue
        let job = request(
            &runtime,
            &descriptor,
            "start_job",
            json!({"session_id":session,"command":"sleep 20"}),
        );
        poll(cx, &runtime, |cx| {
            cx.update(|cx| shell.read(cx).command_control.pending_count() == 1)
        });
        assert!(!job.is_finished());
        let pending_id = cx.update(|cx| shell.read(cx).command_control.pending_queue[0].id);
        cx.update_window(window_handle, |_, window, cx| {
            shell.update(cx, |this, cx| {
                this.resolve_approval_by_id(pending_id, Approval::Once, window, cx);
            })
        })
        .unwrap();
        let job = payload(&await_response(cx, &runtime, job));
        let id: Uuid = serde_json::from_value(job["job_id"].clone()).unwrap();
        let stop = request(&runtime, &descriptor, "stop_job", json!({"job_id":id}));
        assert_eq!(
            payload(&await_response(cx, &runtime, stop))["stop_requested"],
            true
        );
        poll(cx, &runtime, |cx| {
            cx.update(|cx| {
                shell
                    .read(cx)
                    .command_control
                    .jobs
                    .iter()
                    .any(|job| job.info.job_id == id && job.info.state == "stopped")
            })
        });
        let status = request(&runtime, &descriptor, "job_status", json!({"job_id":id}));
        assert_eq!(
            payload(&await_response(cx, &runtime, status))["state"],
            "stopped"
        );
        vault.lock();
        let locked = request(&runtime, &descriptor, "list_sessions", json!({}));
        assert_eq!(await_response(cx, &runtime, locked)["isError"], true);
        store
            .update(|settings| settings.mcp.enabled = false)
            .unwrap();
        poll(cx, &runtime, |_| !descriptor.exists());
    }

    #[gpui_kit::test]
    fn mcp_host_activity_groups_tasks_and_pulses_the_rail_indicator(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::{Bounds, SharedString, WindowBounds, px, size};

        use super::{
            ActiveHostOp, HostGroupKey, Job, JobInfo, McpHostInfo, McpTransferRecord, RightRailTool,
        };

        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(temp.path().join("settings.json")));
        store
            .update(|settings| {
                settings.default_shell = "/bin/sh".into();
                // Keep the right inspector fully open for the grouping assertions; the
                // pulse assertions below explicitly turn motion back on.
                settings.reduce_motion = true;
                settings.mcp.transport_mode = McpTransportMode::StdioOnly;
                settings.mcp.access_level = McpAccessLevel::AllowAll;
                settings.mcp.enabled = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&temp.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let sessions = Arc::new(SessionRegistry::new());
        let (window_handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            sessions.clone(),
                            vault.clone(),
                            store.clone(),
                            Arc::new(RwLock::new(crate::ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });

        let host_id = Uuid::new_v4();
        let job_id = Uuid::new_v4();
        let transfer_id = Uuid::new_v4();
        let job_session = super::SessionId::new();
        cx.update_window(window_handle, |_, window, cx| {
            shell.update(cx, |this, cx| {
                this.spawn_local_pty_tab(None, window, cx);
                let host = McpHostInfo {
                    host_id: Some(host_id),
                    name: "prod-web".into(),
                    address: "root@10.0.0.5:22".into(),
                    protocol: "SSH".into(),
                };
                this.command_control.active_host_ops.lock().insert(
                    host_id,
                    ActiveHostOp {
                        summary: "terminal_exec · uptime".into(),
                        host: host.clone(),
                    },
                );
                this.command_control.jobs.push_front(Job {
                    info: JobInfo {
                        job_id,
                        session_id: job_session,
                        state: "running",
                        output: "up 3 days".into(),
                        exit_code: None,
                        truncated: false,
                    },
                    label: "prod-web".into(),
                    host_key: HostGroupKey::Saved(host_id),
                    host: host.clone(),
                    source: pipit_ai::CommandSource::Mcp,
                    cancel: super::CancellationToken::new(),
                });
                this.command_control.transfers.lock().insert(
                    transfer_id,
                    McpTransferRecord {
                        id: transfer_id,
                        direction: "upload".into(),
                        target_label: "prod-web".into(),
                        host_key: HostGroupKey::Saved(host_id),
                        host,
                        remote_path: "/root/upload.bin".into(),
                        local_path: "/tmp/upload.bin".into(),
                        bytes_done: Arc::new(std::sync::atomic::AtomicU64::new(42)),
                        bytes_total: 100,
                        state: "transferring".into(),
                        error: None,
                        cancel: super::CancellationToken::new(),
                    },
                );
                this.active_right_tool = Some(RightRailTool::CommandJobs);
                cx.notify();
            });
        })
        .unwrap();

        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("titlebar-command-jobs-dot").visible(),
                "background MCP hosts must show the rail indicator"
            );
            assert!(window.find("mcp-host-activity-section").visible());
            let group_id = SharedString::from(format!("mcp-host-group-host-{host_id}"));
            let job_id = SharedString::from(format!("mcp-job-{job_id}"));
            let transfer_id = SharedString::from(format!("mcp-transfer-{transfer_id}"));
            let group = window.within(group_id);
            assert!(
                group.find(job_id).visible(),
                "the host group must contain its background job"
            );
            assert!(
                group.find(transfer_id).visible(),
                "the host group must contain its file transfer"
            );
        })
        .unwrap();

        cx.update(|cx| {
            shell.update(cx, |shell, _| shell.settings.reduce_motion = false);
        });
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|cx| assert!(shell.read(cx).mcp_host_pulse_on));
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|cx| assert!(!shell.read(cx).mcp_host_pulse_on));

        cx.update(|cx| {
            shell.update(cx, |shell, _| shell.settings.reduce_motion = true);
        });
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|cx| assert!(shell.read(cx).mcp_host_pulse_on));
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|cx| assert!(shell.read(cx).mcp_host_pulse_on));

        cx.update_window(window_handle, |_, window, cx| {
            shell.update(cx, |this, cx| {
                this.command_control.active_host_ops.lock().clear();
                this.command_control.jobs.clear();
                this.command_control.transfers.lock().clear();
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("titlebar-command-jobs-dot").is_none());
            assert!(window.try_find("mcp-host-activity-section").is_none());
            window.remove_window();
        })
        .unwrap();
    }
}

#[cfg(test)]
mod mcp_history_ui_tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::ai_settings::{CommandRisk, McpTransportMode};
    use pipit_core::{SessionRegistry, SettingsStore};
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{AppShell, McpHistoryEntry, RightRailTool};
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn mcp_history_renders_in_the_right_rail(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(temp.path().join("settings.json")));
        store
            .update(|settings| {
                settings.reduce_motion = true;
                settings.mcp.transport_mode = McpTransportMode::StdioOnly;
                settings.mcp.enabled = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&temp.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let sessions = Arc::new(SessionRegistry::new());
        let (window_handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            sessions.clone(),
                            vault.clone(),
                            store.clone(),
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });

        let entry_id = Uuid::new_v4();
        cx.update_window(window_handle, |_, window, cx| {
            shell.update(cx, |this, cx| {
                this.command_control
                    .mcp_history
                    .push_front(McpHistoryEntry {
                        id: entry_id,
                        timestamp_ms: pipit_core::now_ms(),
                        client_name: Some("Codex".into()),
                        tool_name: "terminal_exec".into(),
                        target_labels: vec!["prod-web".into()],
                        target_ips: vec!["10.24.0.10".into()],
                        summary: "uptime".into(),
                        risk: CommandRisk::Low,
                        state: "completed",
                        decision: Some("allowed-once"),
                        exit_code: Some(0),
                    });
                this.active_right_tool = Some(RightRailTool::CommandJobs);
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("mcp-history-section").visible());
            let entry_id = SharedString::from(format!("mcp-history-{entry_id}"));
            assert!(window.find(entry_id).visible());
            window.remove_window();
        })
        .unwrap();
    }
}

#[cfg(test)]
mod mcp_control_center_ui_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
    };
    use parking_lot::RwLock;
    use pipit_ai::{Assessment, CommandSource};
    use pipit_core::ai_settings::{CommandRisk, McpAccessLevel, McpTransportMode};
    use pipit_core::{AppLanguage, SessionId, SessionRegistry, SettingsStore};
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{
        AppShell, HostGroupKey, Job, JobInfo, McpHistoryEntry, McpHostInfo, McpPanelTab,
        McpRuntimeStatus, PendingAction, PendingApproval, RightRailTool, extract_host_endpoint,
    };
    use crate::themes::ThemeRegistry;

    fn make_pending(summary: &str, timeout_secs: u64) -> PendingApproval {
        PendingApproval {
            id: Uuid::new_v4(),
            source: CommandSource::Mcp,
            client_name: Some("Claude Code".into()),
            tool_name: "terminal_exec".into(),
            target_labels: vec!["prod-web".into()],
            target_ips: vec!["10.24.0.10".into()],
            audit_target: "host:test".into(),
            session_id: SessionId(Uuid::nil()),
            summary: summary.into(),
            assessment: Assessment {
                level: CommandRisk::Medium,
                reason: "fixture approval",
            },
            ai_note: None,
            deadline: Instant::now() + Duration::from_secs(timeout_secs),
            timeout_secs,
            action: PendingAction::NoteEdit {
                args: serde_json::json!({}),
            },
            reply: None,
        }
    }

    fn open_test_shell(
        cx: &mut TestAppContext,
        runtime: &tokio::runtime::Runtime,
        enabled: bool,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<AppShell>,
        Arc<SettingsStore>,
    ) {
        cx.update(gpui_kit::init);
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(temp.path().join("settings.json")));
        store
            .update(|settings| {
                settings.language = AppLanguage::En;
                settings.reduce_motion = true;
                settings.mcp.transport_mode = McpTransportMode::StdioOnly;
                settings.mcp.access_level = McpAccessLevel::AskEveryTime;
                settings.mcp.enabled = enabled;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&temp.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let sessions = Arc::new(SessionRegistry::new());
        let (window_handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            sessions.clone(),
                            vault.clone(),
                            store.clone(),
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        std::mem::forget(temp);
        (window_handle, shell, store)
    }

    #[gpui_kit::test]
    fn mcp_titlebar_priority_and_pending_pill_open_approvals(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (window_handle, shell, _) = open_test_shell(cx, &runtime, false);

        cx.update_window(window_handle, |_, window, cx| {
            // Stopped -> no active dot and no ready dot
            window.render_frame(cx);
            assert!(window.try_find("titlebar-command-jobs-dot").is_none());
            assert!(window.try_find("titlebar-command-jobs-ready-dot").is_none());

            // Listening idle -> clean icon with neither alert dot nor ready bar
            shell.update(cx, |this, cx| {
                this.settings.mcp.enabled = true;
                this.command_control.runtime_status = McpRuntimeStatus::Listening {
                    http_port: None,
                    ipc_active: true,
                };
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("titlebar-command-jobs-dot").is_none());
            assert!(window.try_find("titlebar-command-jobs-ready-dot").is_none());

            // PortInUse -> error dot (no ready dot)
            shell.update(cx, |this, cx| {
                this.command_control.runtime_status = McpRuntimeStatus::PortInUse(19222);
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("titlebar-command-jobs-dot").visible());
            assert!(window.try_find("titlebar-command-jobs-ready-dot").is_none());

            // Running job -> active dot + running pill label
            let job_id = Uuid::new_v4();
            let host = McpHostInfo {
                host_id: None,
                name: "db-1".into(),
                address: "10.0.0.9:22".into(),
                protocol: "SSH".into(),
            };
            shell.update(cx, |this, cx| {
                this.command_control.runtime_status = McpRuntimeStatus::Listening {
                    http_port: None,
                    ipc_active: true,
                };
                this.command_control.jobs.push_front(Job {
                    info: JobInfo {
                        job_id,
                        session_id: SessionId(Uuid::nil()),
                        state: "running",
                        output: String::new(),
                        exit_code: None,
                        truncated: false,
                    },
                    label: "db-1".into(),
                    host_key: HostGroupKey::Label("db-1".into()),
                    host,
                    source: CommandSource::Mcp,
                    cancel: super::CancellationToken::new(),
                });
                cx.notify();
            });
            window.render_frame(cx);
            let mcp_btn = window.find("titlebar-command-jobs");
            assert_eq!(mcp_btn.label(), Some("MCP Tasks"));
            assert!(window.find("titlebar-command-jobs-dot").visible());

            // Pending approval takes highest priority and clicking opens Approvals tab
            shell.update(cx, |this, cx| {
                this.command_control.selected_tab = Some(McpPanelTab::History);
                this.command_control
                    .pending_queue
                    .push_back(make_pending("systemctl restart nginx", 60));
                cx.notify();
            });
            window.render_frame(cx);
            window.click("titlebar-command-jobs", cx);
            window.render_frame(cx);
            assert!(window.find("mcp-approvals-section").visible());
            assert!(window.find("mcp-emergency-footer").visible());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn mcp_policy_toggle_history_filter_accordion_and_deny_all(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (window_handle, shell, store) = open_test_shell(cx, &runtime, true);

        let completed_id = Uuid::new_v4();
        let denied_id = Uuid::new_v4();
        let running_id = Uuid::new_v4();

        cx.update_window(window_handle, |_, window, cx| {
            // Idle activity view shows quick copy buttons and hides emergency footer
            shell.update(cx, |this, cx| {
                this.active_right_tool = Some(RightRailTool::CommandJobs);
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("mcp-activity-idle-card").visible());
            assert!(window.find("mcp-quick-copy-claude").visible());
            assert!(window.find("mcp-quick-copy-codex").visible());
            assert!(window.try_find("mcp-emergency-footer").is_none());

            // Policy quick-switcher updates settings store
            window.click("mcp-panel-policy-allowall", cx);
            window.render_frame(cx);
            assert_eq!(store.snapshot().mcp.access_level, McpAccessLevel::AllowAll);
            assert_eq!(
                shell.read(cx).settings.mcp.access_level,
                McpAccessLevel::AllowAll
            );

            window.click("mcp-panel-policy-readonly", cx);
            window.render_frame(cx);
            assert_eq!(store.snapshot().mcp.access_level, McpAccessLevel::ReadOnly);

            // Power toggle turns MCP off and shows full status empty card when empty
            window.click("mcp-panel-enabled-toggle", cx);
            window.render_frame(cx);
            assert!(!store.snapshot().mcp.enabled);
            assert!(window.find("mcp-status-empty-card").visible());

            // Re-enable MCP
            window.click("mcp-panel-enabled-toggle", cx);
            window.render_frame(cx);
            assert!(store.snapshot().mcp.enabled);

            // History filter, accordion expand, and clear (retaining running entry)
            shell.update(cx, |this, cx| {
                this.command_control
                    .mcp_history
                    .push_front(McpHistoryEntry {
                        id: completed_id,
                        timestamp_ms: pipit_core::now_ms(),
                        client_name: Some("Codex".into()),
                        tool_name: "terminal_exec".into(),
                        target_labels: vec!["web-1".into()],
                        target_ips: vec!["10.24.0.10".into()],
                        summary: "uptime".into(),
                        risk: CommandRisk::Low,
                        state: "completed",
                        decision: Some("allowed-once"),
                        exit_code: Some(0),
                    });
                this.command_control
                    .mcp_history
                    .push_front(McpHistoryEntry {
                        id: denied_id,
                        timestamp_ms: pipit_core::now_ms(),
                        client_name: Some("Claude Code".into()),
                        tool_name: "terminal_exec".into(),
                        target_labels: vec!["web-1".into()],
                        target_ips: vec!["10.24.0.11".into()],
                        summary: "rm -rf /tmp/foo".into(),
                        risk: CommandRisk::High,
                        state: "denied",
                        decision: Some("read-only-denied"),
                        exit_code: None,
                    });
                this.command_control
                    .mcp_history
                    .push_front(McpHistoryEntry {
                        id: running_id,
                        timestamp_ms: pipit_core::now_ms(),
                        client_name: Some("Codex".into()),
                        tool_name: "terminal_start".into(),
                        target_labels: vec!["web-1".into()],
                        target_ips: vec!["10.24.0.12".into()],
                        summary: "tail -f /var/log/syslog".into(),
                        risk: CommandRisk::Low,
                        state: "running",
                        decision: Some("allowed-once"),
                        exit_code: None,
                    });
                this.command_control.selected_tab = Some(McpPanelTab::History);
                cx.notify();
            });
            window.render_frame(cx);
            let completed_row = SharedString::from(format!("mcp-history-{completed_id}"));
            let denied_row = SharedString::from(format!("mcp-history-{denied_id}"));
            let running_row = SharedString::from(format!("mcp-history-{running_id}"));
            let completed_detail = SharedString::from(format!("mcp-history-detail-{completed_id}"));

            assert!(window.find(completed_row.clone()).visible());
            assert!(window.find(denied_row.clone()).visible());
            let completed_ip = SharedString::from(format!("mcp-history-ip-{completed_id}"));
            assert!(window.find(completed_ip).visible());
            assert!(window.try_find(completed_detail.clone()).is_none());

            // Expand accordion row
            window.click(completed_row.clone(), cx);
            window.render_frame(cx);
            assert!(window.find(completed_detail.clone()).visible());

            // Filter Completed
            window.click("mcp-history-filter-completed", cx);
            window.render_frame(cx);
            assert!(window.find(completed_row.clone()).visible());
            assert!(window.try_find(denied_row.clone()).is_none());

            // Filter Blocked
            window.click("mcp-history-filter-blocked", cx);
            window.render_frame(cx);
            assert!(window.try_find(completed_row.clone()).is_none());
            assert!(window.find(denied_row.clone()).visible());

            // Back to All and clear history -> running entry stays
            window.click("mcp-history-filter-all", cx);
            window.click("mcp-history-clear", cx);
            window.render_frame(cx);
            assert!(window.try_find(completed_row).is_none());
            assert!(window.try_find(denied_row).is_none());
            assert!(window.find(running_row).visible());

            // Multiple pending approvals -> Deny All clears queue and hides footer
            shell.update(cx, |this, cx| {
                this.command_control
                    .pending_queue
                    .push_back(make_pending("cmd1", 60));
                this.command_control
                    .pending_queue
                    .push_back(make_pending("cmd2", 12));
                this.command_control.selected_tab = Some(McpPanelTab::Approvals);
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("mcp-deny-all-approvals").visible());
            assert!(window.find("mcp-emergency-footer").visible());
            window.click("mcp-deny-all-approvals", cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).command_control.pending_count(), 0);
            assert!(window.try_find("mcp-emergency-footer").is_none());

            // Clicking MCP Settings closes the MCP drawer and opens Settings
            window.click("mcp-panel-open-settings", cx);
            window.render_frame(cx);
            assert!(window.try_find("mcp-panel-open-settings").is_none());
            assert!(shell.read(cx).active_right_tool.is_none());
            assert!(shell.read(cx).settings_tab.is_some());

            window.remove_window();
        })
        .unwrap();
    }

    #[test]
    fn extract_host_endpoint_normalizes_user_and_port() {
        assert_eq!(
            extract_host_endpoint("root@10.24.0.10:22").as_deref(),
            Some("10.24.0.10")
        );
        assert_eq!(
            extract_host_endpoint("10.24.0.10:2222").as_deref(),
            Some("10.24.0.10:2222")
        );
        assert_eq!(
            extract_host_endpoint("root@[::1]:22").as_deref(),
            Some("::1")
        );
        assert_eq!(
            extract_host_endpoint("root@[::1]:2222").as_deref(),
            Some("[::1]:2222")
        );
        assert_eq!(extract_host_endpoint("Local PTY"), None);
        assert_eq!(extract_host_endpoint("local"), None);
        assert_eq!(extract_host_endpoint(""), None);
    }
}

#[cfg(test)]
mod ui_lock_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{SessionRegistry, SettingsStore, VaultStatus};
    use pipit_vault::VaultService;

    use super::{
        ActiveHostOp, AppShell, CancellationToken, HostGroupKey, Job, JobInfo, McpHostInfo,
        McpTransferRecord,
    };
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn ui_lock_keeps_mcp_jobs_and_transfers_running(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.mcp.enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            Arc::new(SessionRegistry::new()),
                            vault.clone(),
                            settings.clone(),
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });

        vault.set_idle_lock_timeout(Some(Duration::from_millis(30)));
        std::thread::sleep(Duration::from_millis(60));
        assert!(vault.idle_lock_due());
        settings
            .update(|settings| settings.mcp.enabled = true)
            .unwrap();
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |this, cx| {
                this.on_mcp_request(
                    pipit_mcp::Incoming {
                        call: pipit_mcp::McpCall::ListTools,
                        reply: reply_tx,
                    },
                    window,
                    cx,
                );
            });
        })
        .unwrap();
        assert!(!vault.idle_lock_due());
        assert!(runtime.block_on(reply_rx).unwrap().is_ok());
        settings
            .update(|settings| settings.mcp.enabled = false)
            .unwrap();
        vault.set_idle_lock_timeout(None);

        let host_id = uuid::Uuid::new_v4();
        let job_id = uuid::Uuid::new_v4();
        let transfer_id = uuid::Uuid::new_v4();
        let job_cancel = CancellationToken::new();
        let transfer_cancel = CancellationToken::new();
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |this, _| {
                let host = McpHostInfo {
                    host_id: Some(host_id),
                    name: "prod-web".into(),
                    address: "root@10.0.0.5:22".into(),
                    protocol: "SSH".into(),
                };
                this.command_control.active_host_ops.lock().insert(
                    host_id,
                    ActiveHostOp {
                        summary: "terminal_exec · uptime".into(),
                        host: host.clone(),
                    },
                );
                this.command_control.jobs.push_front(Job {
                    info: JobInfo {
                        job_id,
                        session_id: super::SessionId::new(),
                        state: "running",
                        output: "up 3 days".into(),
                        exit_code: None,
                        truncated: false,
                    },
                    label: "prod-web".into(),
                    host_key: HostGroupKey::Saved(host_id),
                    host: host.clone(),
                    source: pipit_ai::CommandSource::Mcp,
                    cancel: job_cancel.clone(),
                });
                this.command_control.transfers.lock().insert(
                    transfer_id,
                    McpTransferRecord {
                        id: transfer_id,
                        direction: "upload".into(),
                        target_label: "prod-web".into(),
                        host_key: HostGroupKey::Saved(host_id),
                        host,
                        remote_path: "/root/upload.bin".into(),
                        local_path: "/tmp/upload.bin".into(),
                        bytes_done: Arc::new(std::sync::atomic::AtomicU64::new(42)),
                        bytes_total: 100,
                        state: "transferring".into(),
                        error: None,
                        cancel: transfer_cancel.clone(),
                    },
                );
            });

            assert!(shell.read(cx).has_active_mcp_operations());
            shell.update(cx, |this, cx| this.lock_ui(window, cx));
            assert_eq!(vault.status(), VaultStatus::Unlocked);
            assert!(shell.read(cx).vault_lock_screen);
            assert_eq!(shell.read(cx).command_control.jobs.len(), 1);
            assert_eq!(shell.read(cx).command_control.transfers.lock().len(), 1);
            assert!(
                shell
                    .read(cx)
                    .command_control
                    .active_host_ops
                    .lock()
                    .contains_key(&host_id)
            );
            assert!(!job_cancel.is_cancelled());
            assert!(!transfer_cancel.is_cancelled());

            window.render_frame(cx);
            assert!(window.find("home-vault-form").visible());
            window.click("titlebar-command-jobs", cx);
            window.render_frame(cx);
            assert!(window.find("mcp-panel-open-settings").visible());
            let group_id = SharedString::from(format!("mcp-host-group-host-{host_id}"));
            let job_element_id = SharedString::from(format!("mcp-job-{job_id}"));
            let transfer_element_id = SharedString::from(format!("mcp-transfer-{transfer_id}"));
            let group = window.within(group_id);
            assert!(group.find(job_element_id).visible());
            assert!(group.find(transfer_element_id).visible());
            window.remove_window();
        })
        .unwrap();
    }
}
