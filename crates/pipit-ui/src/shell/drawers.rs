use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, TimeZone};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    SessionId, SessionKind, SshFileTransferProtocol, TunnelDirection, TunnelRule, VaultRecordMeta,
    VaultStatus,
};
use pipit_terminal::TerminalSession;
use pipit_transport::{
    ConflictPolicy, MonitorStatus, RemoteFileOperation, SftpEntry, SftpService,
    SshConnectionHandle, TransferJob, TransferMode, TransferOperation, TransferState,
    TunnelManager,
};
use pipit_ui_controls::Button;
use uuid::Uuid;

use super::file_transfers::TransferFilter;
use super::sftp_browser::SftpBrowser;
use super::{
    ActiveContextMenu, ActiveWorkspaceView, AppShell, DragPreview, ShellAsyncMessage,
};
use crate::design_tokens::{
    LEFT_SFTP_COLLAPSED_WIDTH_PX, RIGHT_INSPECTOR_DEFAULT_WIDTH_PX, RIGHT_UTILITY_RAIL_WIDTH_PX,
    SPACE_1, SPACE_2, SPACE_3,
};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, ProgressTone, StatusChip, progress_bar, segmented_option,
    segmented_shell, small_input, small_switch, status_chip, surface_card,
};
use crate::ui_theme::UiSemanticPalette;

#[allow(dead_code)]
pub(crate) const RIGHT_DRAWER_WIDTH_PX: f32 = RIGHT_INSPECTOR_DEFAULT_WIDTH_PX;

pub(super) fn left_sftp_collapsed_width(palette: &UiSemanticPalette) -> Pixels {
    px(LEFT_SFTP_COLLAPSED_WIDTH_PX).max(palette.style.control_h_sm() + px(SPACE_2))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyRecordingEntry {
    pub path: PathBuf,
    pub name: String,
    pub size: Option<u64>,
}

/// Tools housed in the far-right `38px` Utility Icon Rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RightRailTool {
    Monitor,
    Tunnels,
    Recordings,
    Sessions,
    #[allow(dead_code)]
    Workspaces,
    Assistant,
    CommandJobs,
    Containers,
    Processes,
    Notes,
    Snippets,
    Credentials,
    Transfers,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum TunnelFormMode {
    #[default]
    Local,
    Remote,
    Dynamic,
}

impl RightRailTool {
    pub(super) fn available_on_hosts(self) -> bool {
        matches!(self, Self::Sessions | Self::Snippets | Self::Credentials)
    }

    pub fn id_key(self) -> &'static str {
        match self {
            Self::Monitor => "monitor",
            Self::Tunnels => "tunnels",
            Self::Recordings => "recordings",
            Self::Sessions => "sessions",
            Self::Workspaces => "workspaces",
            Self::Assistant => "assistant",
            Self::CommandJobs => "command-jobs",
            Self::Containers => "containers",
            Self::Processes => "processes",
            Self::Notes => "notes",
            Self::Snippets => "snippets",
            Self::Credentials => "credentials",
            Self::Transfers => "transfers",
        }
    }

    pub fn title(self, lang: pipit_core::ResolvedLanguage) -> &'static str {
        match self {
            Self::Monitor => tr(lang, "Remote Monitor", "远程主机监控"),
            Self::Tunnels => tr(lang, "Port Tunnels", "端口转发隧道"),
            Self::Recordings => tr(lang, "Recordings", "会话录像"),
            Self::Sessions => tr(lang, "Sessions and Connection Logs", "会话与连接日志"),
            Self::Workspaces => tr(lang, "Workspace Templates", "工作区模板"),
            Self::Assistant => tr(lang, "AI Assistant", "AI 助手"),
            Self::CommandJobs => tr(lang, "MCP Tasks", "MCP 任务"),
            Self::Containers => tr(lang, "Containers and Compose", "容器与 Compose"),
            Self::Processes => tr(lang, "Processes and Ports", "进程与端口"),
            Self::Notes => tr(lang, "Notes", "笔记"),
            Self::Snippets => tr(lang, "Snippets", "快捷片段"),
            Self::Credentials => tr(lang, "Credentials", "凭据"),
            Self::Transfers => tr(lang, "Transfers", "传输记录"),
        }
    }

    pub fn icon(self) -> LucideIcon {
        match self {
            Self::Monitor => LucideIcon::Cpu,
            Self::Tunnels => LucideIcon::Network,
            Self::Recordings => LucideIcon::Video,
            Self::Sessions => LucideIcon::ScrollText,
            Self::Workspaces => LucideIcon::Layers,
            Self::Assistant => LucideIcon::Sparkles,
            Self::CommandJobs => LucideIcon::Waypoints,
            Self::Containers => LucideIcon::Container,
            Self::Processes => LucideIcon::Activity,
            Self::Notes => LucideIcon::FileText,
            Self::Snippets => LucideIcon::Code,
            Self::Credentials => LucideIcon::KeyRound,
            Self::Transfers => LucideIcon::ArrowUpDown,
        }
    }

    pub fn tooltip(self, lang: pipit_core::ResolvedLanguage) -> SharedString {
        match self {
            Self::Assistant => format!(
                "{} ({})",
                self.title(lang),
                crate::actions::shortcut_label("⌘⇧A", "Ctrl+Shift+A")
            )
            .into(),
            Self::Recordings => format!(
                "{} ({})",
                self.title(lang),
                crate::actions::shortcut_label("⌘⇧R", "Ctrl+Shift+R")
            )
            .into(),
            Self::Snippets => format!(
                "{} ({})",
                self.title(lang),
                crate::actions::shortcut_label("⌘⇧J", "Ctrl+Shift+J")
            )
            .into(),
            _ => self.title(lang).into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrawerTab {
    Sftp,
    Monitor,
    Tunnels,
    Recordings,
}

impl DrawerTab {
    pub const ALL: [Self; 4] = [Self::Sftp, Self::Monitor, Self::Tunnels, Self::Recordings];

    pub fn id_key(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Monitor => "monitor",
            Self::Tunnels => "tunnels",
            Self::Recordings => "rec",
        }
    }

    pub fn label(self, lang: pipit_core::ResolvedLanguage) -> &'static str {
        match self {
            Self::Sftp => tr(lang, "Files", "文件"),
            Self::Monitor => tr(lang, "Monitor", "监控"),
            Self::Tunnels => tr(lang, "Tunnels", "隧道"),
            Self::Recordings => tr(lang, "Rec", "录像"),
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Sftp => IconName::FolderOpen,
            Self::Monitor => IconName::Cpu,
            Self::Tunnels => IconName::Network,
            Self::Recordings => IconName::Play,
        }
    }
}

/// Per-`SessionId` contextual drawer state preserved across tab switches and torn down on close.
pub(crate) struct SessionDrawerState {
    pub ssh_conn: Option<SshConnectionHandle>,
    pub sftp: Option<Arc<SftpService>>,
    pub file_transfer_protocol: Option<SshFileTransferProtocol>,
    pub sftp_visible: bool,
    pub sftp_navigation: SftpNavigation,
    pub(super) browser: SftpBrowser,
    pub sftp_entries: Vec<SftpEntry>,
    pub sftp_error: Option<String>,
    pub follow_terminal_cwd: bool,
    pub last_terminal_cwd: Option<String>,
    pub remote_home: Option<String>,
    pub tunnel_manager: Arc<TunnelManager>,
}

impl SessionDrawerState {
    pub(super) fn new(
        ssh_conn: Option<SshConnectionHandle>,
        auto_open: bool,
        browser: SftpBrowser,
    ) -> Self {
        let file_transfer_protocol = ssh_conn
            .as_ref()
            .and_then(SshConnectionHandle::file_transfer_protocol);
        Self {
            sftp_visible: ssh_conn.is_some() && auto_open,
            ssh_conn,
            sftp: None,
            file_transfer_protocol,
            sftp_navigation: SftpNavigation::new(),
            browser,
            sftp_entries: Vec::new(),
            sftp_error: None,
            follow_terminal_cwd: true,
            last_terminal_cwd: None,
            remote_home: None,
            tunnel_manager: Arc::new(TunnelManager::new()),
        }
    }

    pub(crate) fn effective_file_transfer_protocol(&self) -> Option<SshFileTransferProtocol> {
        self.sftp
            .as_ref()
            .map(|service| service.protocol())
            .or(self.file_transfer_protocol)
    }

    pub fn teardown(&mut self) {
        self.tunnel_manager.stop_all();
        self.sftp = None;
    }
}

pub(crate) struct SftpNavigation {
    pub(super) cwd: String,
    history: Vec<String>,
    request_id: u64,
    pub(super) pending: Option<(String, bool)>,
}

impl SftpNavigation {
    fn new() -> Self {
        Self {
            cwd: "/".to_owned(),
            history: Vec::new(),
            request_id: 0,
            pending: None,
        }
    }

    fn begin(&mut self, path: String, back: bool) -> u64 {
        self.request_id = self.request_id.wrapping_add(1);
        self.pending = Some((path, back));
        self.request_id
    }

    pub(crate) fn complete(&mut self, request_id: u64, resolved_path: Option<String>) -> bool {
        if request_id != self.request_id {
            return false;
        }
        let Some((destination, back)) = self.pending.take() else {
            return false;
        };
        let destination = resolved_path.unwrap_or(destination);
        if destination != self.cwd {
            let previous = std::mem::replace(&mut self.cwd, destination);
            if back {
                self.history.pop();
            } else {
                if self.history.len() == 100 {
                    self.history.remove(0);
                }
                self.history.push(previous);
            }
        }
        true
    }

    pub(crate) fn fail(&mut self, request_id: u64) -> bool {
        request_id == self.request_id && self.pending.take().is_some()
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::SftpNavigation;

    #[test]
    fn late_directory_results_and_failed_back_do_not_change_current_directory() {
        let mut a = SftpNavigation::new();
        let mut b = SftpNavigation::new();
        let stale = a.begin("/stale".to_owned(), false);
        let current = a.begin("/etc".to_owned(), false);
        let b_request = b.begin("/tmp".to_owned(), false);
        assert!(b.complete(b_request, None));
        assert!(!a.complete(stale, None));
        assert!(!a.fail(stale));
        assert!(a.complete(current, None));
        assert!(!a.complete(current, None));
        assert_eq!(a.cwd, "/etc");
        assert_eq!(b.cwd, "/tmp");

        let back = a.begin(a.history.last().unwrap().clone(), true);
        assert!(a.fail(back));
        assert_eq!(a.cwd, "/etc");
        let retry = a.begin(a.history.last().unwrap().clone(), true);
        assert!(a.complete(retry, None));
        assert_eq!(a.cwd, "/");
        assert!(a.history.is_empty());
    }

    #[test]
    fn resolved_directory_is_used_only_for_the_current_request() {
        let mut navigation = SftpNavigation::new();
        let stale = navigation.begin("/link/..".to_owned(), false);
        let current = navigation.begin("/other/../etc".to_owned(), false);
        assert!(!navigation.complete(stale, Some("/wrong".to_owned())));
        assert!(navigation.complete(current, Some("/etc".to_owned())));
        assert_eq!(navigation.cwd, "/etc");
    }
}

pub(super) fn target_matches_host_scope(
    target: &pipit_transport::TransferTarget,
    scope: Option<&(SessionId, Option<pipit_core::SessionDestination>)>,
) -> bool {
    match scope {
        Some((session, Some(destination))) => target.matches(*session, destination),
        Some((session, None)) => target.session == *session,
        None => true,
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub(super) fn format_transfer_time(timestamp_ms: i64) -> Option<(String, String)> {
    let dt = Local.timestamp_millis_opt(timestamp_ms).single()?;
    let compact = if dt.date_naive() == Local::now().date_naive() {
        dt.format("%H:%M:%S").to_string()
    } else {
        dt.format("%m-%d %H:%M").to_string()
    };
    let full = dt.format("%Y-%m-%d %H:%M:%S").to_string();
    Some((compact, full))
}

pub(super) fn format_transfer_size_stats(job: &TransferJob, is_active: bool, percent: f32) -> String {
    if is_active {
        if job.bytes_total > 0 {
            format!(
                "{:.0}% · {} / {}",
                percent * 100.0,
                format_bytes(job.bytes_done),
                format_bytes(job.bytes_total)
            )
        } else {
            format_bytes(job.bytes_done)
        }
    } else if job.bytes_total > 0 {
        if job.bytes_done == 0
            || matches!(job.state, TransferState::Conflict | TransferState::Skipped)
        {
            format_bytes(job.bytes_total)
        } else if job.bytes_done < job.bytes_total {
            format!(
                "{} / {}",
                format_bytes(job.bytes_done),
                format_bytes(job.bytes_total)
            )
        } else {
            format_bytes(job.bytes_done)
        }
    } else {
        format_bytes(job.bytes_done)
    }
}

pub(super) fn format_transfer_route(
    operation: &TransferOperation,
    lang: pipit_core::ResolvedLanguage,
) -> (String, Vec<String>) {
    let route = match operation {
        TransferOperation::Upload { local, remote }
        | TransferOperation::UploadDirectory { local, remote } => {
            format!("{} → {remote}", local.display())
        }
        TransferOperation::Download { remote, local, .. }
        | TransferOperation::DownloadDirectory { remote, local } => {
            format!("↓ {remote} → {}", local.display())
        }
        TransferOperation::Stream { label, .. } => label.clone(),
        TransferOperation::File(action) => match action {
            RemoteFileOperation::CreateFile(path) => {
                format!("{} · {path}", tr(lang, "Create file", "新建文件"))
            }
            RemoteFileOperation::Mkdir(path) => {
                format!("{} · {path}", tr(lang, "Create folder", "新建文件夹"))
            }
            RemoteFileOperation::Rename { from, to } => format!("{from} → {to}"),
            RemoteFileOperation::Permissions { path, mode } => {
                format!("{} · {path} · {mode:o}", tr(lang, "Permissions", "权限"))
            }
            RemoteFileOperation::Delete { path, .. } => {
                format!("{} · {path}", tr(lang, "Delete", "删除"))
            }
        },
    };
    let tooltip_lines = match operation {
        TransferOperation::Upload { local, remote }
        | TransferOperation::UploadDirectory { local, remote } => vec![
            format!("{}: {}", tr(lang, "Local", "本地"), local.display()),
            format!("{}: {remote}", tr(lang, "Remote", "远端")),
        ],
        TransferOperation::Download { remote, local, .. }
        | TransferOperation::DownloadDirectory { remote, local } => vec![
            format!("{}: {remote}", tr(lang, "Remote", "远端")),
            format!("{}: {}", tr(lang, "Local", "本地"), local.display()),
        ],
        TransferOperation::File(RemoteFileOperation::Rename { from, to }) => {
            vec![from.clone(), format!("→ {to}")]
        }
        _ => vec![route.clone()],
    };
    (route, tooltip_lines)
}

pub(super) fn format_kib(kib: u64) -> String {
    format_bytes(kib.saturating_mul(1024))
}

pub(super) fn format_mib(mib: u64) -> String {
    if mib < 1024 {
        format!("{mib} MiB")
    } else {
        format!("{:.1} GiB", mib as f64 / 1024.0)
    }
}

pub(super) fn format_uptime(secs: u64, lang: pipit_core::ResolvedLanguage) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        if lang.is_zh() {
            format!("{days}天 {hours}时")
        } else {
            format!("{days}d {hours}h")
        }
    } else if hours > 0 {
        if lang.is_zh() {
            format!("{hours}时 {mins}分")
        } else {
            format!("{hours}h {mins}m")
        }
    } else if lang.is_zh() {
        format!("{mins}分")
    } else {
        format!("{mins}m")
    }
}

pub(super) fn refresh_countdown_secs(
    last: Option<std::time::Instant>,
    interval: Duration,
) -> Option<u64> {
    let elapsed = last?.elapsed();
    Some(interval.saturating_sub(elapsed).as_secs())
}

pub(super) fn shell_escape(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

impl AppShell {
    pub(crate) fn is_right_tool_selected(&self, tool: RightRailTool) -> bool {
        self.active_right_tool == Some(tool)
            || (tool == RightRailTool::Notes && self.notes.library)
            || (tool == RightRailTool::Snippets && self.snippets.library)
    }

    pub(crate) fn collapse_right_tool(&mut self) {
        if self.workspace_ui_locked() {
            return;
        }
        self.active_right_tool = None;
        self.notes.library = false;
        self.snippets.library = false;
        self.right_drawer_open = false;
        self.remote_views.reset_ops_view();
        self.pause_all_monitors();
    }

    pub(crate) fn open_right_tool(&mut self, tool: RightRailTool, cx: &mut Context<Self>) {
        if self.active_right_tool == Some(tool) && !self.notes.library && !self.snippets.library {
            return;
        }
        self.toggle_right_tool(Some(tool), cx);
    }

    pub(crate) fn toggle_right_tool(
        &mut self,
        tool: Option<RightRailTool>,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() && tool.is_some_and(|tool| tool != RightRailTool::CommandJobs)
        {
            return;
        }
        self.active_context_menu = None;
        if tool == Some(RightRailTool::Snippets) {
            if self.snippets.library {
                self.active_right_tool = None;
                self.snippets.library = false;
                cx.notify();
                return;
            }
            self.show_snippets_library(cx);
            return;
        }
        self.snippets.library = false;
        if tool == Some(RightRailTool::Notes) && self.notes.library {
            self.notes.library = false;
            self.active_right_tool = None;
            cx.notify();
            return;
        }
        if self.active_right_tool == tool {
            self.active_right_tool = None;
            self.remote_views.reset_ops_view();
            self.pause_all_monitors();
        } else {
            let was_ops = matches!(
                self.active_right_tool,
                Some(RightRailTool::Containers | RightRailTool::Processes)
            );
            let is_ops = matches!(
                tool,
                Some(RightRailTool::Containers | RightRailTool::Processes)
            );
            if was_ops || is_ops {
                self.remote_views.reset_ops_view();
            }
            self.notes.library = false;
            self.active_right_tool = tool;
            self.ensure_active_drawer_ready(cx);
            if tool == Some(RightRailTool::Recordings) {
                self.refresh_legacy_recordings(cx);
            }
            if tool != Some(RightRailTool::Monitor) {
                self.pause_all_monitors();
            }
        }
        cx.notify();
    }

    #[allow(dead_code)]
    pub(crate) fn toggle_right_drawer(&mut self, tab: DrawerTab, cx: &mut Context<Self>) {
        match tab {
            DrawerTab::Sftp => self.toggle_left_sftp(cx),
            DrawerTab::Monitor => self.toggle_right_tool(Some(RightRailTool::Monitor), cx),
            DrawerTab::Tunnels => self.toggle_right_tool(Some(RightRailTool::Tunnels), cx),
            DrawerTab::Recordings => self.toggle_right_tool(Some(RightRailTool::Recordings), cx),
        }
    }

    pub(crate) fn pause_all_monitors(&mut self) {
        self.remote_views.monitors.pause();
    }

    pub(crate) fn ensure_active_drawer_ready(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        let active_sid = match self.active_view {
            ActiveWorkspaceView::Session(sid) => Some(sid),
            ActiveWorkspaceView::HostsHome | ActiveWorkspaceView::Settings => None,
        };

        let Some(sid) = active_sid else {
            return;
        };

        // Auto-load Left SFTP lazily whenever the Left SFTP panel is visible for this tab's SSH session.
        let sftp_sid = self.sftp_drawer_session(sid);
        if self.is_left_sftp_visible(sid) || self.files.session() == Some(sftp_sid) {
            let needs_initial = self.session_drawers.get(&sftp_sid).is_some_and(|st| {
                st.sftp.is_none() && st.sftp_navigation.pending.is_none() && st.sftp_error.is_none()
            });
            let follow_enabled = sftp_sid == sid
                && self
                    .session_drawers
                    .get(&sftp_sid)
                    .is_some_and(|st| st.follow_terminal_cwd);
            let detected_cwd = if follow_enabled {
                self.detect_session_terminal_cwd(sftp_sid, true)
            } else {
                None
            };
            if needs_initial {
                self.load_sftp_dir(sftp_sid, detected_cwd, cx);
            } else if let Some(path) = detected_cwd
                && self.session_drawers.get(&sftp_sid).is_some_and(|st| {
                    st.sftp_navigation.cwd != path
                        && !st
                            .sftp_navigation
                            .pending
                            .as_ref()
                            .is_some_and(|(pending, _)| pending == &path)
                })
            {
                if let Some(st) = self.session_drawers.get_mut(&sftp_sid) {
                    st.last_terminal_cwd = Some(path.clone());
                }
                self.load_sftp_dir(sftp_sid, Some(path), cx);
            }
        }
    }

    pub(crate) fn load_sftp_dir(
        &mut self,
        sid: SessionId,
        target_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.request_sftp_dir(sid, target_path, false, false, cx);
    }

    /// User-initiated SFTP directory navigation: automatically disables terminal CWD follow.
    pub(crate) fn navigate_sftp_dir_manually(
        &mut self,
        sid: SessionId,
        target_path: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(st) = self.session_drawers.get_mut(&sid) {
            st.follow_terminal_cwd = false;
        }
        self.request_sftp_dir(sid, Some(target_path), false, true, cx);
    }

    pub(super) fn detect_session_terminal_cwd(
        &self,
        sid: SessionId,
        allow_prompt: bool,
    ) -> Option<String> {
        let remote_home = self
            .session_drawers
            .get(&sid)
            .and_then(|st| st.remote_home.as_deref());
        let handle = self.registry.get(sid);
        let meta = handle.as_ref().map(|h| h.metadata());
        if let Some(path) = meta
            .as_ref()
            .and_then(|m| m.cwd.as_deref())
            .and_then(|raw| normalize_remote_path(raw, remote_home))
        {
            return Some(path);
        }
        // Prefer the live shell prompt over the window title, because many default
        // Linux prompts (e.g. Debian `root@debian:/var/log#`) never emit OSC 7/2
        // and may leave a stale login title behind.
        if allow_prompt
            && let Some(ts) = handle
                .as_ref()
                .and_then(|h| h.runtime_as::<TerminalSession>())
            && let Some(path) = extract_cwd_from_terminal_prompt(&ts, remote_home)
        {
            return Some(path);
        }
        if let Some(path) = meta
            .as_ref()
            .and_then(|m| extract_cwd_from_title(&m.title, remote_home))
        {
            return Some(path);
        }
        self.session_drawers
            .get(&sid)
            .and_then(|st| st.last_terminal_cwd.clone())
    }

    pub(super) fn poll_sftp_follow_terminal_cwd(
        &mut self,
        sid: SessionId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let ready = self.session_drawers.get(&sid).is_some_and(|st| {
            st.follow_terminal_cwd
                && st.sftp.is_some()
                && st.sftp_navigation.pending.is_none()
                && st.sftp_error.is_none()
                && !st
                    .browser
                    .is_interacting(&st.sftp_navigation.cwd, window, cx)
        });
        if !ready {
            return;
        }
        let Some(path) = self.detect_session_terminal_cwd(sid, true) else {
            return;
        };
        let should_load = if let Some(st) = self.session_drawers.get_mut(&sid) {
            let changed = st.last_terminal_cwd.as_deref() != Some(&path);
            st.last_terminal_cwd = Some(path.clone());
            changed
                && st.sftp_navigation.cwd != path
                && !st
                    .sftp_navigation
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| pending == &path)
        } else {
            false
        };
        if should_load {
            self.load_sftp_dir(sid, Some(path), cx);
        }
    }

    pub(super) fn sync_sftp_to_terminal_cwd(&mut self, sid: SessionId, cx: &mut Context<Self>) {
        let Some(path) = self.detect_session_terminal_cwd(sid, true) else {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Could not detect the terminal's current directory.",
                    "无法识别终端当前目录。",
                )
                .into(),
            );
            cx.notify();
            return;
        };
        self.request_sftp_dir(sid, Some(path), false, true, cx);
    }

    pub(super) fn toggle_sftp_follow_cwd(&mut self, sid: SessionId, cx: &mut Context<Self>) {
        let now_enabled = {
            let Some(st) = self.session_drawers.get_mut(&sid) else {
                return;
            };
            st.follow_terminal_cwd = !st.follow_terminal_cwd;
            st.follow_terminal_cwd
        };
        if now_enabled && let Some(path) = self.detect_session_terminal_cwd(sid, true) {
            let should_load = if let Some(st) = self.session_drawers.get_mut(&sid) {
                st.last_terminal_cwd = Some(path.clone());
                st.sftp_navigation.cwd != path
                    && !st
                        .sftp_navigation
                        .pending
                        .as_ref()
                        .is_some_and(|(pending, _)| pending == &path)
            } else {
                false
            };
            if should_load {
                self.load_sftp_dir(sid, Some(path), cx);
                return;
            }
        }
        cx.notify();
    }

    pub(crate) fn follow_sftp_terminal_directory(
        &mut self,
        sid: SessionId,
        cwd: Option<String>,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let remote_home = self
            .session_drawers
            .get(&sid)
            .and_then(|st| st.remote_home.as_deref());
        let resolved = cwd
            .as_deref()
            .and_then(|raw| normalize_remote_path(raw, remote_home))
            .or_else(|| {
                title
                    .as_deref()
                    .and_then(|t| extract_cwd_from_title(t, remote_home))
            });
        let Some(path) = resolved else {
            return;
        };
        let visible = self.is_left_sftp_visible(sid) || self.files.session() == Some(sid);
        let Some(st) = self.session_drawers.get_mut(&sid) else {
            return;
        };
        let changed = st.last_terminal_cwd.as_deref() != Some(&path);
        st.last_terminal_cwd = Some(path.clone());
        if st.follow_terminal_cwd
            && visible
            && (changed || st.sftp_navigation.cwd != path)
            && st.sftp_navigation.cwd != path
            && !st
                .sftp_navigation
                .pending
                .as_ref()
                .is_some_and(|(pending, _)| pending == &path)
        {
            self.load_sftp_dir(sid, Some(path), cx);
        }
    }

    pub(super) fn switch_file_transfer_protocol(
        &mut self,
        sid: SessionId,
        protocol: SshFileTransferProtocol,
        cx: &mut Context<Self>,
    ) {
        let Some(st) = self.session_drawers.get_mut(&sid) else {
            return;
        };
        if st.file_transfer_protocol == Some(protocol)
            && st
                .sftp
                .as_ref()
                .is_some_and(|service| service.protocol() == protocol)
            && st.sftp_error.is_none()
            && st.sftp_navigation.pending.is_none()
        {
            return;
        }
        let target_path = st
            .sftp_navigation
            .pending
            .as_ref()
            .map(|(path, _)| path.clone());
        let has_conn = st.ssh_conn.is_some();
        st.file_transfer_protocol = Some(protocol);
        st.sftp = None;
        st.sftp_entries.clear();
        st.sftp_error = None;
        st.browser.clear_selection();
        if let Some(conn) = st.ssh_conn.as_ref() {
            conn.set_file_transfer_protocol(Some(protocol));
        }
        self.set_ssh_fallback_file_transfer_protocol(sid, protocol);
        if has_conn {
            self.request_sftp_dir(sid, target_path, false, false, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn render_file_transfer_protocol_switcher(
        &self,
        id: &'static str,
        session_id: SessionId,
        protocol: SshFileTransferProtocol,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let shell = cx.weak_entity();
        Button::new(id)
            .ghost()
            .xsmall()
            .tab_stop(true)
            .label(protocol.label())
            .dropdown_caret(true)
            .tooltip(tr(
                lang,
                "Switch file transfer protocol",
                "切换文件传输协议",
            ))
            .dropdown_menu(move |menu, _, _| {
                SshFileTransferProtocol::ALL
                    .into_iter()
                    .fold(menu, |menu, option| {
                        let shell = shell.clone();
                        menu.item(
                            PopupMenuItem::new(option.label())
                                .checked(option == protocol)
                                .on_click(move |_, _, cx| {
                                    let _ = shell.update(cx, |shell, cx| {
                                        shell.switch_file_transfer_protocol(
                                            session_id, option, cx,
                                        );
                                    });
                                }),
                        )
                    })
            })
    }

    fn request_sftp_dir(
        &mut self,
        sid: SessionId,
        target_path: Option<String>,
        back: bool,
        manual: bool,
        cx: &mut Context<Self>,
    ) {
        let is_current_file_workspace = self.files.session() == Some(sid);
        let Some(st) = self.session_drawers.get_mut(&sid) else {
            return;
        };
        let Some(conn) = st.ssh_conn.clone() else {
            return;
        };
        st.browser
            .auto_refresh
            .reset(cx.background_executor().now());
        let existing_sftp = st.sftp.clone();
        let requested_protocol = st.file_transfer_protocol;
        let need_home = st.remote_home.is_none();
        let path = target_path.unwrap_or_else(|| st.sftp_navigation.cwd.clone());
        let directory_changed = path != st.sftp_navigation.cwd;
        st.browser
            .begin_path_sync(&st.sftp_navigation.cwd, manual, cx);
        let request_id = st.sftp_navigation.begin(path.clone(), back);
        st.sftp_error = None;
        st.browser.clear_selection();
        if directory_changed && is_current_file_workspace {
            self.files.reset_remote_scroll();
        }
        let tx = self.async_tx.clone();
        let lang = self.lang();
        cx.notify();

        self.tokio_handle.spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                let sftp = match existing_sftp {
                    Some(sftp) => sftp,
                    None => match requested_protocol {
                        Some(protocol) => {
                            Arc::new(SftpService::from_ssh_with_protocol(&conn, protocol).await?)
                        }
                        None => Arc::new(SftpService::from_ssh(&conn).await?),
                    },
                };
                conn.set_file_transfer_protocol(Some(sftp.protocol()));
                let remote_home = if need_home {
                    sftp.realpath(".").await.ok()
                } else {
                    None
                };
                // Resolve dot components on the server so `..` follows remote symlinks
                // correctly and parent navigation uses the resulting absolute path.
                let resolved_path = if path.split('/').any(|part| part == "." || part == "..") {
                    sftp.realpath(&path)
                        .await
                        .ok()
                        .filter(|path| path.starts_with('/'))
                } else {
                    None
                };
                let entries = sftp
                    .list_dir(resolved_path.as_deref().unwrap_or(&path))
                    .await?;
                Ok::<_, pipit_core::CoreError>((sftp, entries, remote_home, resolved_path))
            })
            .await;
            let message = match result {
                Ok(Ok((sftp, entries, remote_home, resolved_path))) => {
                    ShellAsyncMessage::SftpDirLoaded {
                        session_id: sid,
                        request_id,
                        sftp,
                        entries,
                        remote_home,
                        resolved_path,
                    }
                }
                other => ShellAsyncMessage::SftpError {
                    session_id: sid,
                    request_id,
                    error: match other {
                        Ok(Err(error)) => error.to_string(),
                        _ => tr(
                            lang,
                            "Remote directory request timed out.",
                            "远程目录请求超时。",
                        )
                        .to_owned(),
                    },
                },
            };
            let _ = tx.send(message).await;
        });
    }

    pub(crate) fn toggle_active_recording(&mut self, cx: &mut Context<Self>) {
        self.toggle_recording_for(self.contextual_session(), cx);
    }

    pub(super) fn contextual_session(&self) -> Option<SessionId> {
        match self.active_view {
            ActiveWorkspaceView::Session(id) => Some(id),
            _ => None,
        }
    }

    fn toggle_recording_for(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        if let Some(session) = session {
            self.request_recording(session, cx);
        } else {
            self.toast_message =
                Some(tr(self.lang(), "Open a terminal first.", "请先打开终端。").into());
            cx.notify();
        }
    }

    pub(crate) fn refresh_legacy_recordings(&mut self, cx: &mut Context<Self>) {
        self.legacy_recordings_generation = self.legacy_recordings_generation.wrapping_add(1);
        let generation = self.legacy_recordings_generation;
        self.legacy_recordings_loading = true;
        let rec_dir = self.recordings_directory.clone();
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn_blocking(move || {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&rec_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("cast"))
                .collect();
            files.sort();
            files.reverse();
            let entries = files
                .into_iter()
                .take(20)
                .map(|path| {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("recording.cast")
                        .to_string();
                    let size = std::fs::metadata(&path).ok().map(|m| m.len());
                    LegacyRecordingEntry { path, name, size }
                })
                .collect();
            let _ = tx.send_blocking(ShellAsyncMessage::LegacyRecordingsLoaded {
                generation,
                entries,
            });
        });
        cx.notify();
    }

    pub(crate) fn is_active_session_recording(&self) -> bool {
        let Some(sid) = self.contextual_session() else {
            return false;
        };
        self.registry
            .get(sid)
            .and_then(|h| h.runtime_as::<TerminalSession>())
            .is_some_and(|ts| ts.is_recording())
    }

    pub(crate) fn render_left_sftp_collapsed(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let width = left_sftp_collapsed_width(&palette);
        let label = tr(self.lang(), "Expand Files", "展开文件");

        v_flex()
            .id("left-sftp-collapsed")
            .test_support()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border_hairline)
            .child(
                h_flex()
                    .w_full()
                    .h(width)
                    .flex_shrink_0()
                    .justify_center()
                    .items_center()
                    .child(
                        Button::new("left-sftp-expand")
                            .ghost()
                            .xsmall()
                            .icon(IconName::PanelLeftOpen)
                            .accessibility_label(label)
                            .aria_expanded(false)
                            .tooltip(format!(
                                "{} ({})",
                                label,
                                crate::actions::shortcut_label("⌘B", "Ctrl+Shift+B")
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_active_sftp(cx);
                                this.restore_workspace_focus(window, cx);
                            })),
                    ),
            )
    }

    /// Full-height Left SFTP File Browser panel auto-opened for SSH/Mosh(+AuxSSH) sessions.
    pub(crate) fn render_left_sftp_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let width = self.settings.clamped_sftp_width();
        let is_resizing = self.sftp_resizing.is_some();
        let drawer_session = self
            .contextual_session()
            .map(|id| self.sftp_drawer_session(id));
        let protocol = drawer_session.and_then(|id| {
            self.session_drawers
                .get(&id)
                .and_then(SessionDrawerState::effective_file_transfer_protocol)
                .map(|protocol| (id, protocol))
        });
        let drop_target = drawer_session
            .and_then(|sid| self.ready_sftp_directory(sid).map(|cwd| (sid, cwd)));

        v_flex()
            .id("left-sftp-panel")
            .group("left-sftp-panel")
            .test_support()
            .relative()
            .w(px(width))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border_hairline)
            .when_some(drop_target.clone(), |panel, (sid, drop_directory)| {
                panel.on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                    this.drop_sftp_upload(sid, &drop_directory, paths.paths().to_vec(), cx);
                }))
            })
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|shell, hovered, _, cx| {
                shell.set_sftp_auto_refresh_hover(
                    super::sftp_auto_refresh::SftpRefreshSurface::Drawer,
                    *hovered,
                    cx,
                );
            }))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .h(px(36.0))
                    .px(px(SPACE_2))
                    .gap(px(SPACE_1))
                    .border_b_1()
                    .border_color(palette.border_hairline)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .items_center()
                            .child(
                                div().flex_shrink_0().child(
                                    Icon::new(IconName::FolderOpen)
                                        .xsmall()
                                        .text_color(palette.text_secondary),
                                ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Files", "文件")),
                            )
                            .when_some(protocol, |row, (sid, protocol)| {
                                row.child(self.render_file_transfer_protocol_switcher(
                                    "sftp-protocol-switch",
                                    sid,
                                    protocol,
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        Button::new("left-sftp-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::PanelLeftClose)
                            .accessibility_label(tr(lang, "Collapse Files", "收起文件"))
                            .aria_expanded(true)
                            .tooltip(format!(
                                "{} ({})",
                                tr(lang, "Collapse Files", "收起文件"),
                                crate::actions::shortcut_label("⌘B", "Ctrl+Shift+B")
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_left_sftp(cx);
                                this.restore_workspace_focus(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("left-sftp-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(10.0))
                    .text_color(palette.text_primary)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let Some(active) = this.active_session else {
                                return;
                            };
                            let sid = this.sftp_drawer_session(active);
                            let Some(st) = this.session_drawers.get(&sid) else {
                                return;
                            };
                            if st.ssh_conn.is_none() || st.sftp.is_none() {
                                return;
                            }
                            let directory = st.sftp_navigation.cwd.clone();
                            cx.stop_propagation();
                            this.context_menu_selected = 0;
                            this.active_context_menu = Some(ActiveContextMenu::SftpBlank {
                                session_id: sid,
                                directory,
                                position: event.position,
                            });
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .child(self.render_sftp_drawer(cx))
                    .smooth_y_scroll("left-sftp-scroll"),
            )
            .when(cx.has_active_drag(), |panel| {
                panel.when_some(drop_target, |panel, (_, drop_directory)| {
                    let accent = palette.accent;
                    let accent_bg = palette.accent.opacity(0.08);
                    panel.child(
                        div()
                            .id("left-sftp-drop-overlay")
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p(px(12.0))
                            .opacity(0.0)
                            .border_2()
                            .border_dashed()
                            .border_color(transparent_black())
                            .bg(transparent_black())
                            .group_drag_over::<ExternalPaths>("left-sftp-panel", move |style| {
                                style.opacity(1.0).border_color(accent).bg(accent_bg)
                            })
                            .child(
                                v_flex()
                                    .max_w_full()
                                    .gap(px(4.0))
                                    .items_center()
                                    .px(px(14.0))
                                    .py(px(10.0))
                                    .rounded(palette.radius_control())
                                    .bg(palette.popover)
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .shadow_md()
                                    .child(
                                        h_flex()
                                            .gap(px(6.0))
                                            .items_center()
                                            .text_color(palette.accent_ink(palette.popover))
                                            .text_size(palette.font_body())
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(Icon::new(IconName::ArrowUp).small())
                                            .child(tr(
                                                lang,
                                                "Drop here to upload",
                                                "拖动到此处上传",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .max_w_full()
                                            .truncate()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_muted)
                                            .child(drop_directory),
                                    ),
                            )
                            .test_support(),
                    )
                })
            })
            .child({
                let accent_line = palette.accent_line;
                let line_bg = if is_resizing {
                    accent_line
                } else {
                    transparent_black()
                };
                div()
                    .id("sftp-resize-handle")
                    .group("sftp-resize-handle-group")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(6.0))
                    .occlude()
                    .cursor_col_resize()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(2.0))
                            .h_full()
                            .bg(line_bg)
                            .group_hover("sftp-resize-handle-group", move |s| s.bg(accent_line)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.begin_sftp_resize(f32::from(event.position.x), cx);
                        }),
                    )
            })
    }

    /// Collapsible `280px` Right Inspector Drawer bound to the selected `RightRailTool`.
    pub(crate) fn render_right_inspector(
        &self,
        tool: RightRailTool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let body: AnyElement = match tool {
            RightRailTool::Monitor => self.render_monitor_drawer(cx).into_any_element(),
            RightRailTool::Tunnels => self.render_tunnels_drawer(cx).into_any_element(),
            RightRailTool::Recordings => self.render_recordings_drawer(cx).into_any_element(),
            RightRailTool::Sessions => self.render_session_activity(cx).into_any_element(),
            RightRailTool::Workspaces => self.render_workspaces(cx).into_any_element(),
            RightRailTool::Assistant => self.render_ai_assistant(cx).into_any_element(),
            RightRailTool::CommandJobs => self.render_command_jobs(cx).into_any_element(),
            RightRailTool::Notes => self.render_notes_drawer(cx),
            RightRailTool::Containers => self.render_containers_drawer(cx),
            RightRailTool::Processes => self.render_processes_drawer(cx),
            RightRailTool::Snippets => self.render_snippets_sidebar(cx).into_any_element(),
            RightRailTool::Credentials => self.render_credentials_sidebar(cx).into_any_element(),
            RightRailTool::Transfers => self.render_transfer_center(cx),
        };

        let width = self.clamped_right_inspector_width();
        let is_resizing = self.right_inspector_resizing.is_some();
        let self_scrolling = matches!(
            tool,
            RightRailTool::Assistant
                | RightRailTool::CommandJobs
                | RightRailTool::Transfers
                | RightRailTool::Containers
                | RightRailTool::Processes
        );

        let flush_body = matches!(tool, RightRailTool::CommandJobs | RightRailTool::Assistant);
        let content_area: AnyElement = if self_scrolling {
            v_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_hidden()
                .when(!flush_body, |area| area.p(px(SPACE_2)))
                .text_color(palette.text_primary)
                .child(body)
                .into_any_element()
        } else {
            div()
                .id("right-inspector-scroll")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .p(px(SPACE_2))
                .text_color(palette.text_primary)
                .child(
                    if matches!(tool, RightRailTool::Monitor | RightRailTool::Tunnels) {
                        body
                    } else {
                        surface_card(&palette)
                            .w_full()
                            .min_w_0()
                            .p(px(SPACE_2))
                            .child(body)
                            .into_any_element()
                    },
                )
                .smooth_y_scroll("right-inspector-scroll")
                .into_any_element()
        };

        let show_target_bar = matches!(
            tool,
            RightRailTool::Monitor
                | RightRailTool::Containers
                | RightRailTool::Processes
                | RightRailTool::Tunnels
                | RightRailTool::Recordings
        );

        let header_title = if tool == RightRailTool::CommandJobs {
            tr(lang, "MCP Control Center", "MCP 控制中心")
        } else {
            tool.title(lang)
        };
        let command_jobs_header_extras = (tool == RightRailTool::CommandJobs)
            .then(|| self.render_command_jobs_header_extras(cx).into_any_element());
        let assistant_header_extras = (tool == RightRailTool::Assistant)
            .then(|| self.render_assistant_header_extras(cx).into_any_element());

        v_flex()
            .relative()
            .w(px(width))
            .h_full()
            .min_h_0()
            .min_w_0()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(palette.canvas)
            .border_l_1()
            .border_color(palette.border_hairline)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .h(px(36.0))
                    .px(px(SPACE_2))
                    .gap(px(SPACE_1))
                    .when(!show_target_bar, |row| {
                        row.border_b_1().border_color(palette.border_hairline)
                    })
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .items_center()
                            .child(
                                div().flex_shrink_0().child(
                                    Icon::new(tool.icon())
                                        .xsmall()
                                        .text_color(palette.text_secondary),
                                ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(header_title),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(2.0))
                            .when_some(command_jobs_header_extras, |row, extras| row.child(extras))
                            .when_some(assistant_header_extras, |row, extras| row.child(extras))
                            .child(
                                Button::new("right-inspector-close")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .tooltip(tr(lang, "Close Inspector", "收起检查器"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_right_tool(None, cx);
                                        this.restore_workspace_focus(window, cx);
                                    })),
                            ),
                    ),
            )
            .when(show_target_bar, |panel| {
                let target = self
                    .contextual_session()
                    .and_then(|id| self.registry.get(id))
                    .map(|session| {
                        let metadata = session.metadata();
                        metadata
                            .destination
                            .map_or(metadata.title, |target| target.address)
                    });
                panel.child(
                    div()
                        .w_full()
                        .px(px(SPACE_2))
                        .pb(px(SPACE_2))
                        .border_b_1()
                        .border_color(palette.border_hairline)
                        .text_size(palette.font_caption())
                        .truncate()
                        .text_color(palette.text_muted)
                        .child(target.unwrap_or_else(|| {
                            tr(lang, "No session selected", "未选中会话").into()
                        })),
                )
            })
            .child(content_area)
            .child({
                let accent_line = palette.accent_line;
                let line_bg = if is_resizing {
                    accent_line
                } else {
                    transparent_black()
                };
                div()
                    .id("right-inspector-resize-handle")
                    .group("right-inspector-resize-handle-group")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(6.0))
                    .occlude()
                    .cursor_col_resize()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(2.0))
                            .h_full()
                            .bg(line_bg)
                            .group_hover("right-inspector-resize-handle-group", move |s| {
                                s.bg(accent_line)
                            }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.begin_right_inspector_resize(f32::from(event.position.x), cx);
                        }),
                    )
            })
    }

    fn right_tool_badge_color(
        &self,
        tool: RightRailTool,
        palette: &UiSemanticPalette,
    ) -> Option<Hsla> {
        match tool {
            RightRailTool::Recordings => self
                .is_active_session_recording()
                .then_some(palette.danger_dot),
            RightRailTool::Tunnels => self
                .contextual_session()
                .and_then(|sid| self.session_drawers.get(&sid))
                .is_some_and(|st| st.tunnel_manager.running_count() > 0)
                .then_some(palette.success_dot),
            RightRailTool::Transfers => {
                let host_scope = self.transfer_center_host_scope();
                let jobs: Vec<_> = self
                    .transfer_manager
                    .list()
                    .into_iter()
                    .filter(|job| target_matches_host_scope(&job.target, host_scope.as_ref()))
                    .collect();
                if jobs.iter().any(|job| job.state.is_active()) {
                    Some(palette.info_dot)
                } else {
                    jobs.iter()
                        .any(|job| TransferFilter::Attention.matches(&job.state))
                        .then_some(palette.warning_dot)
                }
            }
            _ => None,
        }
    }

    pub(super) fn right_rail_session_tools(&self) -> Vec<RightRailTool> {
        let mut session_tools: Vec<RightRailTool> = Vec::new();
        match self.active_view {
            ActiveWorkspaceView::Session(sid) => {
                if self.session_supports_sftp(self.sftp_drawer_session(sid)) {
                    session_tools.extend([
                        RightRailTool::Monitor,
                        RightRailTool::Containers,
                        RightRailTool::Processes,
                        RightRailTool::Tunnels,
                        RightRailTool::Recordings,
                        RightRailTool::Transfers,
                    ]);
                } else if self
                    .registry
                    .get(sid)
                    .is_some_and(|h| h.kind() == SessionKind::Terminal)
                {
                    session_tools.push(RightRailTool::Recordings);
                }
            }
            ActiveWorkspaceView::HostsHome | ActiveWorkspaceView::Settings => {}
        }
        // Keep any currently-open session tool visible on active sessions so it always has an active toggle.
        if matches!(self.active_view, ActiveWorkspaceView::Session(_)) {
            for candidate in [
                RightRailTool::Monitor,
                RightRailTool::Containers,
                RightRailTool::Processes,
                RightRailTool::Tunnels,
                RightRailTool::Recordings,
                RightRailTool::Transfers,
            ] {
                if self.is_right_tool_selected(candidate) && !session_tools.contains(&candidate) {
                    session_tools.push(candidate);
                }
            }
        }
        session_tools
    }

    /// Far-right `38px` Apple Utility Icon Rail unifying session inspectors.
    pub(crate) fn render_right_utility_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let session_tools = self.right_rail_session_tools();

        let rail_btn = |tool: RightRailTool, cx: &mut Context<Self>| {
            let selected = self.is_right_tool_selected(tool);
            let badge = self.right_tool_badge_color(tool, &palette);
            let label = tool.tooltip(lang);
            let hover_bg = palette.hover;
            let active_bg = palette.active_pill;
            let active_fg = palette.active_pill_fg;
            let idle_fg = palette.text_secondary;
            let hover_fg = palette.text_primary;
            div()
                .id(SharedString::from(format!("right-rail-{}", tool.id_key())))
                .relative()
                .flex_shrink_0()
                .size(px(28.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "right-rail-btn-{}",
                            tool.id_key()
                        )))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .size(px(28.0))
                        .rounded(palette.radius_control())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(if selected {
                            active_bg
                        } else {
                            transparent_black()
                        })
                        .text_color(if selected { active_fg } else { idle_fg })
                        .hover(move |s| {
                            if selected {
                                s.bg(active_bg)
                            } else {
                                s.bg(hover_bg).text_color(hover_fg)
                            }
                        })
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(label.clone())
                                .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let closing = this.is_right_tool_selected(tool);
                            this.toggle_right_tool(Some(tool), cx);
                            if closing {
                                this.restore_workspace_focus(window, cx);
                            }
                        }))
                        .child(Icon::new(tool.icon()).xsmall())
                        .test_support(),
                )
                .when_some(badge, |el, dot_color| {
                    el.child(
                        div()
                            .id(SharedString::from(format!(
                                "right-rail-{}-dot",
                                tool.id_key()
                            )))
                            .absolute()
                            .top(px(2.0))
                            .right(px(2.0))
                            .size(px(9.0))
                            .rounded_full()
                            .bg(palette.sidebar)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                            .test_support(),
                    )
                })
        };

        v_flex()
            .w(px(RIGHT_UTILITY_RAIL_WIDTH_PX))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .id("workspace-utility-rail")
            .overflow_y_scroll()
            .bg(palette.sidebar)
            .when(palette.sidebar == palette.canvas, |rail| {
                rail.border_l_1().border_color(palette.border_hairline)
            })
            .py(px(SPACE_2))
            .gap(px(SPACE_1))
            .items_center()
            .children(session_tools.into_iter().map(|t| rail_btn(t, cx)))
            .smooth_y_scroll("workspace-utility-rail")
            .without_scrollbar()
    }

    #[allow(dead_code)]
    pub(crate) fn render_right_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let border = palette.border_subtle;
        let bg = palette.sidebar;
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let hover_bg = palette.hover;
        let active_tab = self.right_drawer_tab;

        let body: AnyElement = match active_tab {
            DrawerTab::Sftp => self.render_sftp_drawer(cx).into_any_element(),
            DrawerTab::Monitor => self.render_monitor_drawer(cx).into_any_element(),
            DrawerTab::Tunnels => self.render_tunnels_drawer(cx).into_any_element(),
            DrawerTab::Recordings => self.render_recordings_drawer(cx).into_any_element(),
        };

        v_flex()
            .w(px(RIGHT_DRAWER_WIDTH_PX))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(bg)
            .border_l_1()
            .border_color(border)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .overflow_hidden()
                    .px(px(8.0))
                    .py(px(6.0))
                    .gap(px(4.0))
                    .border_b_1()
                    .border_color(border)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.0))
                            .items_center()
                            .children(DrawerTab::ALL.map(|tab| {
                                let selected = tab == active_tab;
                                h_flex()
                                    .id(SharedString::from(format!("drawer-tab-{}", tab.id_key())))
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(24.0))
                                    .px(px(5.0))
                                    .gap(px(3.0))
                                    .rounded(palette.radius_badge())
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .overflow_hidden()
                                    .text_size(palette.font_caption())
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .bg(if selected {
                                        palette.active_pill
                                    } else {
                                        transparent_black()
                                    })
                                    .text_color(if selected {
                                        palette.active_pill_fg
                                    } else {
                                        palette.text_secondary
                                    })
                                    .hover(move |s| {
                                        if selected {
                                            s
                                        } else {
                                            s.bg(hover_bg).text_color(fg)
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.right_drawer_tab = tab;
                                        this.ensure_active_drawer_ready(cx);
                                        cx.notify();
                                    }))
                                    .child(
                                        div().flex_shrink_0().child(Icon::new(tab.icon()).xsmall()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .child(tab.label(lang)),
                                    )
                            })),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Button::new("drawer-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.right_drawer_open = false;
                                    this.pause_all_monitors();
                                    cx.notify();
                                })),
                        ),
                    ),
            )
            .child(
                div()
                    .id("right-drawer-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(10.0))
                    .text_color(fg)
                    .child(body)
                    .smooth_y_scroll("right-drawer-scroll"),
            )
            .when(self.active_session.is_none(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .pb(px(8.0))
                        .text_size(palette.font_caption())
                        .text_color(muted)
                        .child(tr(lang, "No active session.", "当前无活跃会话。")),
                )
            })
    }

    // -----------------------------------------------------------------------
    // SFTP Drawer
    // -----------------------------------------------------------------------
    fn render_sftp_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_sftp_drawer_with_width(
            self.contextual_session()
                .map(|sid| self.sftp_drawer_session(sid)),
            self.settings.clamped_sftp_width(),
            false,
            cx,
        )
    }

    pub(super) fn render_sftp_drawer_with_width(
        &self,
        sid: Option<SessionId>,
        panel_width: f32,
        workspace: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let muted = palette.text_muted;

        let Some(sid) = sid else {
            return v_flex()
                .w_full()
                .min_w_0()
                .text_size(palette.font_caption())
                .text_color(muted)
                .child(tr(
                    lang,
                    "Open an SSH session to use SFTP.",
                    "请先打开一个 SSH 会话以使用 SFTP 文件浏览。",
                ))
                .into_any_element();
        };

        let Some(st) = self.session_drawers.get(&sid) else {
            return v_flex()
                .w_full()
                .min_w_0()
                .text_size(palette.font_caption())
                .text_color(muted)
                .child(tr(
                    lang,
                    "SFTP requires an active SSH or Mosh (auxiliary SSH) session.",
                    "SFTP 需要活跃的 SSH 或 Mosh（辅助 SSH）会话。",
                ))
                .into_any_element();
        };

        if st.ssh_conn.is_none() {
            return v_flex()
                .w_full()
                .min_w_0()
                .text_size(palette.font_caption())
                .text_color(muted)
                .child(tr(
                    lang,
                    "SFTP requires an active SSH or Mosh (auxiliary SSH) session.",
                    "SFTP 需要活跃的 SSH 或 Mosh（辅助 SSH）会话。",
                ))
                .into_any_element();
        }

        self.render_sftp_directory_view(sid, st, panel_width, workspace, cx)
    }

    pub(super) fn render_sftp_directory_view(
        &self,
        sid: SessionId,
        st: &SessionDrawerState,
        panel_width: f32,
        workspace: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let hover_bg = palette.hover;
        let cwd = st.sftp_navigation.cwd.clone();
        let parent_dir = if cwd == "/" {
            "/".to_string()
        } else {
            let trimmed = cwd.trim_end_matches('/');
            match trimmed.rfind('/') {
                Some(0) | None => "/".to_string(),
                Some(idx) => trimmed[..idx].to_string(),
            }
        };
        let panel_width = if workspace {
            panel_width - 22.0
        } else {
            panel_width
        };
        let entries = st.browser.entries(&st.sftp_entries, cx);
        let can_transfer =
            st.sftp.is_some() && st.sftp_navigation.pending.is_none() && st.sftp_error.is_none();
        let columns = self.sftp_columns(workspace);
        let (show_size, show_permissions, show_modified) =
            super::sftp_browser::effective_sftp_columns(columns, panel_width);

        let mut list = v_flex().w_full().min_w_0().gap(px(2.0));
        let row_h = palette.style.row_height(28.0, 24.0);
        let active_pill = palette.active_pill;
        if st.sftp_navigation.pending.is_some() {
            list = list.child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(muted)
                    .child(tr(lang, "Loading remote directory…", "正在加载远程目录…")),
            );
        } else if let Some(ref err) = st.sftp_error {
            list = list.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(palette.font_caption())
                    .text_color(palette.danger_fg)
                    .child(err.clone()),
            );
            if st.sftp.is_none() {
                let hint = match st.file_transfer_protocol {
                    Some(SshFileTransferProtocol::Sftp) => tr(
                        lang,
                        "SFTP is unavailable on this host. Switch to SCP from the header above if the host supports SCP.",
                        "当前主机无法连接 SFTP。若主机支持 SCP，可在顶部切换为 SCP。",
                    ),
                    Some(SshFileTransferProtocol::Scp) => tr(
                        lang,
                        "SCP is unavailable on this host. SCP requires an existing scp command and a compatible shell; you can switch to SFTP from the header above.",
                        "当前主机无法使用 SCP（需要主机已有 scp 命令和兼容的 Shell），可在顶部切换为 SFTP。",
                    ),
                    None => tr(
                        lang,
                        "SFTP and SCP were both unavailable. SCP requires an existing scp command and a compatible shell; no server packages are installed automatically.",
                        "SFTP 和 SCP 均不可用。SCP 需要主机已有 scp 命令和兼容的 Shell；不会自动安装服务。",
                    ),
                };
                list = list.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(hint),
                );
            }
        } else {
            if cwd != "/" {
                let up_dir = parent_dir.clone();
                list = list.child(
                    h_flex()
                        .id("sftp-ent-parent")
                        .w_full()
                        .min_w_0()
                        .h(row_h)
                        .overflow_hidden()
                        .px(px(SPACE_2))
                        .gap(px(SPACE_1))
                        .rounded(palette.radius_control())
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            if event.click_count() >= 2 {
                                this.navigate_sftp_dir_manually(sid, up_dir.clone(), cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(6.0))
                                .items_center()
                                .child(
                                    Icon::new(IconName::FolderOpen)
                                        .xsmall()
                                        .text_color(palette.info_fg),
                                )
                                .child(
                                    div()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(".."),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.font_caption())
                                .text_color(muted)
                                .child(tr(lang, "Parent", "上级目录")),
                        )
                        .test_support(),
                );
            }
            if entries.is_empty() {
                list = list.child(
                    div()
                        .px(px(6.0))
                        .py(px(SPACE_1))
                        .text_size(palette.font_caption())
                        .text_color(muted)
                        .child(if st.sftp_entries.is_empty() {
                            tr(lang, "(Empty directory)", "（空目录）")
                        } else {
                            tr(lang, "No matching files", "没有符合筛选条件的文件")
                        }),
                );
            }
            for entry in entries {
                let e_path = entry.path.clone();
                let ctx_entry = entry.clone();
                let dbl_entry = entry.clone();
                let e_is_dir = entry.is_dir;
                let is_selected = st.browser.checked.contains(&entry.path);
                let check_entry = entry.clone();
                let (icon_name, icon_color) =
                    super::sftp_browser::sftp_entry_icon(&entry, &palette);
                let size_str = if e_is_dir {
                    "-".to_string()
                } else {
                    format_bytes(entry.size)
                };
                let mode_str = entry
                    .permissions
                    .map(super::sftp_browser::format_mode_octal)
                    .unwrap_or_else(|| "-".to_owned());
                let mtime_str = super::sftp_browser::format_mtime(entry.mtime);

                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("sftp-ent-{}", entry.path)))
                        .w_full()
                        .min_w_0()
                        .h(row_h)
                        .overflow_hidden()
                        .px(px(SPACE_2))
                        .gap(px(SPACE_1))
                        .rounded(palette.radius_control())
                        .items_center()
                        .cursor_pointer()
                        .when(is_selected, |el| el.bg(active_pill))
                        .when(workspace, |el| {
                            el.on_drag(
                                super::file_workspace::RemoteDrag {
                                    session: sid,
                                    entry: entry.clone(),
                                },
                                |drag, _, _, cx| {
                                    let preview_label = if drag.entry.name.trim().is_empty() {
                                        drag.entry.path.clone()
                                    } else {
                                        drag.entry.name.clone()
                                    };
                                    cx.new(|_| DragPreview::new(preview_label))
                                },
                            )
                        })
                        .hover(move |s| {
                            if is_selected {
                                s.bg(active_pill)
                            } else {
                                s.bg(hover_bg)
                            }
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.select_sftp_entry(sid, ctx_entry.clone(), cx);
                                this.context_menu_selected = 0;
                                this.active_context_menu = Some(ActiveContextMenu::SftpEntry {
                                    session_id: sid,
                                    entry: ctx_entry.clone(),
                                    position: event.position,
                                });
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            if e_is_dir && event.click_count() >= 2 {
                                this.navigate_sftp_dir_manually(sid, e_path.clone(), cx);
                            } else if !e_is_dir && event.click_count() >= 2 {
                                this.open_remote_editor(sid, &dbl_entry, false, window, cx);
                            } else {
                                this.select_sftp_entry(sid, dbl_entry.clone(), cx);
                            }
                        }))
                        .when(workspace, |row| {
                            row.child(
                                gpui_kit::component::checkbox::Checkbox::new(SharedString::from(
                                    format!("remote-check-{}", entry.path),
                                ))
                                .small()
                                .accessibility_label(entry.name.clone())
                                .checked(is_selected)
                                .on_change(cx.listener(
                                    move |shell, checked: &bool, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(state) = shell.session_drawers.get_mut(&sid) {
                                            let browser = &mut state.browser;
                                            if *checked {
                                                browser.checked.insert(check_entry.path.clone());
                                            } else {
                                                browser.checked.remove(&check_entry.path);
                                            }
                                            browser.selected = None;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w(px(72.0))
                                .gap(px(6.0))
                                .items_center()
                                .overflow_hidden()
                                .child(
                                    div().flex_shrink_0().child(
                                        Icon::new(icon_name).xsmall().text_color(icon_color),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_size(palette.font_item())
                                        .text_color(fg)
                                        .child(entry.name.clone()),
                                ),
                        )
                        .when(show_size, |el| {
                            el.child(
                                h_flex()
                                    .w(px(super::sftp_browser::SFTP_COL_SIZE_WIDTH))
                                    .flex_shrink_0()
                                    .justify_end()
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(muted)
                                            .child(size_str),
                                    ),
                            )
                        })
                        .when(show_permissions, |el| {
                            el.child(
                                h_flex()
                                    .w(px(super::sftp_browser::SFTP_COL_MODE_WIDTH))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .font_family(crate::actions::ui_mono_font())
                                            .font_features(super::sftp_browser::tabular_features())
                                            .text_size(palette.font_caption())
                                            .text_color(muted)
                                            .child(mode_str),
                                    ),
                            )
                        })
                        .when(show_modified, |el| {
                            el.child(
                                h_flex()
                                    .w(px(super::sftp_browser::SFTP_COL_MTIME_WIDTH))
                                    .flex_shrink_0()
                                    .justify_end()
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(muted)
                                            .child(mtime_str),
                                    ),
                            )
                        })
                        .test_support(),
                );
            }
        }

        let drop_directory = cwd.clone();
        v_flex()
            .id("sftp-transfer-drop")
            .w_full()
            .min_w_0()
            .when(!workspace, |element| element.min_h_full())
            .gap(px(6.0))
            .rounded(palette.radius_control())
            .when(can_transfer && !workspace, |element| {
                element.on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                    this.drop_sftp_upload(sid, &drop_directory, paths.paths().to_vec(), cx);
                }))
            })
            .child(self.render_sftp_controls(sid, st, can_transfer, workspace, cx))
            .child(self.render_sftp_table_header(sid, &st.browser, columns, panel_width, cx))
            .child(list)
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    fn transfer_center_host_scope(
        &self,
    ) -> Option<(SessionId, Option<pipit_core::SessionDestination>)> {
        let session = self.contextual_session()?;
        let destination = self
            .registry
            .get(session)
            .and_then(|handle| handle.metadata().destination);
        Some((session, destination))
    }

    fn render_transfer_center(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let host_scope = self.transfer_center_host_scope();
        let jobs: Vec<_> = self
            .transfer_manager
            .list()
            .into_iter()
            .filter(|job| target_matches_host_scope(&job.target, host_scope.as_ref()))
            .collect();
        let has_host_scope = host_scope.is_some();
        let clear_scope = host_scope;
        let active_count = jobs.iter().filter(|job| job.state.is_active()).count();
        let attention_count = jobs
            .iter()
            .filter(|job| {
                matches!(
                    &job.state,
                    TransferState::Conflict
                        | TransferState::Interrupted
                        | TransferState::Paused
                        | TransferState::Failed(_)
                )
            })
            .count();
        let has_completed = jobs.iter().any(|job| job.state.can_clear());
        let history_error = self.transfer_manager.history_error();
        let bytes_per_second: u64 = jobs
            .iter()
            .filter(|job| job.state.is_active())
            .map(|job| job.bytes_per_second)
            .sum();
        let mut visible_jobs: Vec<_> = jobs
            .iter()
            .filter(|job| self.transfer_center.filter.matches(&job.state))
            .collect();
        visible_jobs.sort_by_key(|job| !job.state.is_active());
        let visible_limit = self.transfer_center.visible_limit;
        let remaining_count = visible_jobs.len().saturating_sub(visible_limit);

        let summary = v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_size(palette.font_px(22.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(format!("{}/s", format_bytes(bytes_per_second))),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "{} {}",
                                        active_count,
                                        tr(lang, "active transfers", "项传输进行中")
                                    )),
                            ),
                    )
                    .child(
                        Button::new("transfer-clear-completed")
                            .ghost()
                            .xsmall()
                            .disabled(!has_completed)
                            .label(tr(lang, "Clear completed", "清除已完成"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.transfer_manager
                                    .clear_completed_matching(|target| {
                                        target_matches_host_scope(target, clear_scope.as_ref())
                                    });
                                cx.notify();
                            })),
                    ),
            )
            .child(
                segmented_shell(&palette).w_full().children(
                    [
                        (TransferFilter::All, jobs.len(), tr(lang, "All", "全部")),
                        (
                            TransferFilter::Active,
                            active_count,
                            tr(lang, "Active", "进行中"),
                        ),
                        (
                            TransferFilter::Attention,
                            attention_count,
                            tr(lang, "Issues", "待处理"),
                        ),
                        (
                            TransferFilter::History,
                            jobs.len().saturating_sub(active_count),
                            tr(lang, "History", "历史"),
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (filter, count, label))| {
                        segmented_option(
                            SharedString::from(format!("transfer-filter-{index}")),
                            label,
                            self.transfer_center.filter == filter,
                            &palette,
                        )
                        .flex_1()
                        .px(px(4.0))
                        .aria_label(format!("{label} {count}"))
                        .test_support()
                        .justify_center()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.transfer_center.filter = filter;
                            this.transfer_center.visible_limit = 100;
                            cx.notify();
                        }))
                    }),
                ),
            );

        let mut list = v_flex().w_full().min_w_0().gap(px(SPACE_1));
        if visible_jobs.is_empty() {
            list = list.child(
                v_flex()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .py(px(28.0))
                    .gap(px(SPACE_1))
                    .child(
                        Icon::new(LucideIcon::ArrowUpDown)
                            .size(px(20.0))
                            .text_color(palette.text_faint),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(if jobs.is_empty() {
                                if has_host_scope {
                                    tr(
                                        lang,
                                        "No transfers for this host.",
                                        "当前主机暂无传输记录。",
                                    )
                                } else {
                                    tr(
                                        lang,
                                        "Transfers started from SFTP or terminal sessions will appear here.",
                                        "从 SFTP 或终端会话发起的传输会显示在这里。",
                                    )
                                }
                            } else {
                                tr(lang, "No matching transfers.", "没有匹配的传输记录。")
                            }),
                    ),
            );
        } else {
            for job in visible_jobs.into_iter().take(visible_limit) {
                let id = job.id;
                let is_active = job.state.is_active();
                let upload = job.operation.is_upload();
                let direction_icon = if job.operation.is_file_operation() {
                    IconName::FileText
                } else if upload {
                    IconName::ArrowUp
                } else {
                    IconName::ArrowDown
                };
                let direction_label = if job.operation.is_file_operation() {
                    tr(lang, "Remote operation", "远程操作")
                } else if upload {
                    tr(lang, "Upload", "上传")
                } else {
                    tr(lang, "Download", "下载")
                };
                let filename = job.operation.filename();
                let (route, route_tooltip_lines) = format_transfer_route(&job.operation, lang);
                let copy_route = route.clone();
                let local_path = match &job.operation {
                    TransferOperation::Download { local, .. }
                    | TransferOperation::DownloadDirectory { local, .. }
                        if job.state.is_complete() =>
                    {
                        Some(local.clone())
                    }
                    TransferOperation::Upload { local, .. }
                    | TransferOperation::UploadDirectory { local, .. } => Some(local.clone()),
                    _ => None,
                };
                let (state_label, state_tone, state_detail) = match &job.state {
                    TransferState::Queued => (
                        tr(lang, "Queued", "排队中"),
                        StatusChip::Neutral,
                        tr(
                            lang,
                            "Waiting for an available transfer slot.",
                            "等待可用传输槽位。",
                        )
                        .to_owned(),
                    ),
                    TransferState::Running => (
                        tr(lang, "In progress", "进行中"),
                        StatusChip::Warn,
                        String::new(),
                    ),
                    TransferState::Conflict => (
                        tr(lang, "Conflict", "文件冲突"),
                        StatusChip::Error,
                        tr(lang, "Destination already exists.", "目标文件已存在。").to_owned(),
                    ),
                    TransferState::Completed { warning, .. } => (
                        tr(lang, "Completed", "已完成"),
                        if warning.is_some() {
                            StatusChip::Warn
                        } else {
                            StatusChip::Ok
                        },
                        warning.clone().unwrap_or_default(),
                    ),
                    TransferState::Skipped => (
                        tr(lang, "Skipped", "已跳过"),
                        StatusChip::Neutral,
                        tr(lang, "Skipped by conflict policy.", "根据冲突策略跳过。").to_owned(),
                    ),
                    TransferState::Paused => (
                        tr(lang, "Paused", "已暂停"),
                        StatusChip::Warn,
                        tr(lang, "The transfer is paused.", "传输已暂停。").to_owned(),
                    ),
                    TransferState::Cancelled => (
                        tr(lang, "Cancelled", "已取消"),
                        StatusChip::Neutral,
                        String::new(),
                    ),
                    TransferState::Interrupted => (
                        tr(lang, "Interrupted", "已中断"),
                        StatusChip::Error,
                        tr(
                            lang,
                            "The previous session ended before completion.",
                            "上次会话在传输完成前结束。",
                        )
                        .to_owned(),
                    ),
                    TransferState::Failed(error) => {
                        (tr(lang, "Failed", "失败"), StatusChip::Error, error.clone())
                    }
                };
                let target_address = job.target.destination.address.trim();
                let target_title = job.target.title.trim();
                let host_display = if target_address.is_empty() {
                    target_title.to_owned()
                } else {
                    target_address.to_owned()
                };
                let host_tooltip_lines: Vec<String> = if !target_address.is_empty()
                    && !target_title.is_empty()
                    && target_title != target_address
                {
                    vec![target_address.to_owned(), target_title.to_owned()]
                } else {
                    vec![host_display.clone()]
                };
                let host_tooltip_aria = host_tooltip_lines.join(" · ");
                let time_display = job
                    .updated_at_ms
                    .or(job.created_at_ms)
                    .and_then(format_transfer_time);
                let route_display = if job.operation.is_file_operation() {
                    route.clone()
                } else {
                    format!("{direction_label} · {route}")
                };
                let route_tooltip_aria = route_tooltip_lines.join(" | ");
                let filename_tooltip = filename.clone();
                let tooltip_mono_font = crate::actions::ui_mono_font();
                let tooltip_text_size = palette.font_micro();
                let can_retry = !is_active
                    && !job.state.is_complete()
                    && !job.operation.is_stream()
                    && !job.operation.is_file_operation();
                let is_conflict = job.state == TransferState::Conflict;
                let can_resume = job.can_resume();
                let mode_badge = match job.mode {
                    TransferMode::ArchiveStream => Some((
                        tr(lang, "Archive", "打包加速"),
                        StatusChip::Ok,
                    )),
                    TransferMode::ArchiveFallback => Some((
                        tr(lang, "SFTP", "SFTP 回退"),
                        StatusChip::Neutral,
                    )),
                    TransferMode::Standard => None,
                };
                let can_pause_job = is_active
                    && !job.operation.is_stream()
                    && !job.operation.is_file_operation();
                let can_cancel_saved = !is_active
                    && !job.state.is_complete()
                    && (can_resume && !job.operation.is_stream()
                        || matches!(job.state, TransferState::Failed(_)));
                let cancel_target = job.target.clone();
                let retry_target = job.target.clone();
                let overwrite_target = job.target.clone();
                let percent = if job.bytes_total > 0 {
                    (job.bytes_done as f32 / job.bytes_total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let mut card = surface_card(&palette)
                    .w_full()
                    .min_w_0()
                    .p(px(SPACE_2))
                    .gap(px(SPACE_1))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .child(Icon::new(direction_icon).xsmall().text_color(
                                if job.operation.is_file_operation() {
                                    palette.text_muted
                                } else if upload {
                                    palette.info_dot
                                } else {
                                    palette.success_dot
                                },
                            ))
                            .child(
                                div()
                                    .id(SharedString::from(format!("transfer-name-{id}")))
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_caption())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(
                                            filename_tooltip.clone(),
                                        )
                                        .build(window, cx)
                                    })
                                    .child(filename),
                            )
                            .when_some(mode_badge, |row, (label, tone)| {
                                row.child(status_chip(label, tone, &palette))
                            })
                            .child(status_chip(state_label, state_tone, &palette)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("transfer-route-{id}")))
                            .aria_label(route_tooltip_aria.clone())
                            .test_support()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .tooltip(move |window, cx| {
                                let lines = route_tooltip_lines.clone();
                                let font = tooltip_mono_font;
                                let aria = route_tooltip_aria.clone();
                                gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                                    v_flex()
                                        .id(SharedString::from(format!(
                                            "transfer-route-tooltip-{id}"
                                        )))
                                        .aria_label(aria.clone())
                                        .max_w(px(520.0))
                                        .gap(px(2.0))
                                        .font_family(font)
                                        .text_size(tooltip_text_size)
                                        .children(lines.iter().cloned().map(|line| {
                                            div().whitespace_normal().child(line)
                                        }))
                                        .test_support()
                                })
                                .build(window, cx)
                            })
                            .child(route_display),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .id(SharedString::from(format!("transfer-host-{id}")))
                                    .aria_label(host_display.clone())
                                    .test_support()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .tooltip(move |window, cx| {
                                        let lines = host_tooltip_lines.clone();
                                        let aria = host_tooltip_aria.clone();
                                        gpui_kit::component::tooltip::Tooltip::element(
                                            move |_, _| {
                                                v_flex()
                                                    .id(SharedString::from(format!(
                                                        "transfer-host-tooltip-{id}"
                                                    )))
                                                    .aria_label(aria.clone())
                                                    .max_w(px(460.0))
                                                    .gap(px(2.0))
                                                    .text_size(tooltip_text_size)
                                                    .children(lines.iter().cloned().map(|line| {
                                                        div().whitespace_normal().child(line)
                                                    }))
                                                    .test_support()
                                            },
                                        )
                                        .build(window, cx)
                                    })
                                    .child(host_display),
                            )
                            .when_some(time_display, |row, (compact_time, full_time)| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("transfer-time-{id}")))
                                        .aria_label(full_time.clone())
                                        .test_support()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .text_color(palette.text_muted)
                                        .tooltip(move |window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(
                                                full_time.clone(),
                                            )
                                            .build(window, cx)
                                        })
                                        .child(compact_time),
                                )
                            }),
                    );
                if job.bytes_total > 0 && (is_active || can_retry || is_conflict) {
                    card = card.child(progress_bar(percent, ProgressTone::Default, &palette));
                }
                let transfer_stats = format_transfer_size_stats(job, is_active, percent);
                if is_active {
                    card = card.child(
                        div()
                            .id(SharedString::from(format!("transfer-progress-{id}")))
                            .aria_label(transfer_stats.clone())
                            .test_support()
                            .w_full()
                            .min_w_0()
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_secondary)
                            .child(transfer_stats.clone()),
                    );
                }
                if is_active
                    || job.bytes_done > 0
                    || job.bytes_total > 0
                    || can_retry
                    || is_conflict
                    || local_path.is_some()
                {
                    card = card.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .id(SharedString::from(format!("transfer-stats-{id}")))
                                    .aria_label(if is_active {
                                        format!("{}/s", format_bytes(job.bytes_per_second))
                                    } else {
                                        transfer_stats.clone()
                                    })
                                    .test_support()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .child(if is_active {
                                        format!("{}/s", format_bytes(job.bytes_per_second))
                                    } else {
                                        transfer_stats
                                    }),
                            )
                            .child(Button::new(SharedString::from(format!("transfer-copy-path-{id}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(tr(lang, "Copy paths", "复制传输路径"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy_route.clone()));
                                })))
                            .when_some(local_path, |row, path| {
                                row.child(Button::new(SharedString::from(format!("transfer-show-file-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::FolderOpen)
                                    .tooltip(tr(lang, "Show in folder", "在文件夹中显示"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.reveal_path(&path);
                                    })))
                            })
                            .when(can_pause_job, |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("transfer-pause-{id}")))
                                        .ghost()
                                        .xsmall()
                                        .label(tr(lang, "Pause", "暂停"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.transfer_manager.pause_job(id);
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(is_active && !(job.operation.is_file_operation() && job.state == TransferState::Running), |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("transfer-cancel-{id}")))
                                        .ghost()
                                        .xsmall()
                                        .label(tr(lang, "Cancel", "取消"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.transfer_manager.cancel(id);
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(can_cancel_saved, |row| {
                                let cancel_target = cancel_target.clone();
                                row.child(
                                    Button::new(SharedString::from(format!("transfer-cancel-saved-{id}")))
                                        .ghost()
                                        .xsmall()
                                        .label(tr(lang, "Cancel", "取消"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let conn = this
                                                .transfer_connection_for_target(&cancel_target)
                                                .map(|(_, c)| c);
                                            this.transfer_manager
                                                .cancel_with_connection(id, conn);
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(is_conflict, |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("transfer-skip-{id}")))
                                        .outline()
                                        .xsmall()
                                        .label(tr(lang, "Skip", "跳过"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.transfer_manager.skip_conflict(id, false);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "transfer-overwrite-{id}"
                                    )))
                                    .danger()
                                    .xsmall()
                                    .label(tr(lang, "Overwrite", "覆盖"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let Some((target, connection)) = this
                                            .transfer_connection_for_target(&overwrite_target)
                                        else {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Open a matching SSH session to continue this transfer.",
                                                    "请打开对应的 SSH 会话后继续此传输。",
                                                )
                                                .into(),
                                            );
                                            cx.notify();
                                            return;
                                        };
                                        if !this.transfer_manager.restart(
                                            id,
                                            &target,
                                            connection,
                                            Some(ConflictPolicy::Overwrite),
                                            false,
                                        ) {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Could not restart transfer.",
                                                    "无法重新开始传输。",
                                                )
                                                .into(),
                                            );
                                        }
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(can_retry && !is_conflict, |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("transfer-retry-{id}")))
                                        .ghost()
                                        .xsmall()
                                        .label(if can_resume {
                                            tr(lang, "Resume", "继续")
                                        } else {
                                            tr(lang, "Retry", "重试")
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let Some((target, connection)) = this
                                                .transfer_connection_for_target(&retry_target)
                                            else {
                                                this.toast_message = Some(
                                                    tr(
                                                        this.lang(),
                                                        "Open a matching SSH session to continue this transfer.",
                                                        "请打开对应的 SSH 会话后继续此传输。",
                                                    )
                                                    .into(),
                                                );
                                                cx.notify();
                                                return;
                                            };
                                            if !this.transfer_manager.restart(
                                                id,
                                                &target,
                                                connection,
                                                None,
                                                false,
                                            ) {
                                                this.toast_message = Some(
                                                    tr(
                                                        this.lang(),
                                                        "Could not restart transfer.",
                                                        "无法重新开始传输。",
                                                    )
                                                    .into(),
                                                );
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    );
                }
                if !state_detail.is_empty() {
                    card = card.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(palette.font_micro())
                            .text_color(if matches!(state_tone, StatusChip::Error) {
                                palette.danger_fg
                            } else {
                                palette.text_muted
                            })
                            .child(state_detail),
                    );
                }
                list = list.child(card);
            }
            if remaining_count > 0 {
                list = list.child(
                    Button::new("transfer-load-older")
                        .outline()
                        .small()
                        .w_full()
                        .label(format!(
                            "{} · {remaining_count}",
                            tr(lang, "Load older transfers", "加载更早的记录")
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.transfer_center.visible_limit =
                                this.transfer_center.visible_limit.saturating_add(100);
                            cx.notify();
                        })),
                );
            }
        }

        let mut content = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .p(px(SPACE_2))
            .gap(px(SPACE_2))
            .child(summary);
        if let Some(error) = history_error {
            content = content.child(
                surface_card(&palette)
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_1))
                    .p(px(SPACE_2))
                    .border_color(palette.danger_fg.opacity(0.5))
                    .bg(palette.danger_bg)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(palette.danger_fg),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(palette.font_caption())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.danger_fg)
                                    .child(tr(
                                        lang,
                                        "Transfer history unavailable",
                                        "传输历史不可用",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(palette.font_micro())
                            .text_color(palette.danger_fg)
                            .child(error),
                    ),
            );
        }
        content
            .child(
                div()
                    .id("transfer-center-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(list)
                    .smooth_y_scroll("transfer-center-scroll"),
            )
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    fn render_monitor_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let muted = palette.text_muted;

        let Some(sid) = self.contextual_session() else {
            return v_flex().w_full().min_w_0().gap(px(6.0)).child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(muted)
                    .child(tr(
                        lang,
                        "Open an SSH session to inspect remote host telemetry.",
                        "请先打开一个 SSH 会话以查看远程主机监控指标。",
                    )),
            );
        };

        let Some(mon) = self.remote_views.monitors.view(sid) else {
            return v_flex().w_full().min_w_0().gap(px(6.0)).child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(muted)
                    .child(tr(
                        lang,
                        "Remote Host Monitor requires an active SSH session.",
                        "远程主机监控需要活跃的 SSH 会话。",
                    )),
            );
        };
        let (status_label, status_tone) = match &mon.status {
            MonitorStatus::Unsupported => (tr(lang, "Unsupported", "不支持"), StatusChip::Neutral),
            MonitorStatus::Error(_) => (tr(lang, "Error", "错误"), StatusChip::Error),
            MonitorStatus::Idle => (tr(lang, "Paused", "已暂停"), StatusChip::Neutral),
            _ if mon.samples.is_empty() => (tr(lang, "Waiting", "采样中"), StatusChip::Neutral),
            _ if mon.last_sample.is_some_and(|sample| {
                sample.elapsed()
                    > self.settings.remote_monitoring.metrics_interval() * 3
                        + Duration::from_secs(5)
            }) =>
            {
                (tr(lang, "Delayed", "更新延迟"), StatusChip::Warn)
            }
            _ => (tr(lang, "Live", "实时"), StatusChip::Ok),
        };
        let freshness = mon.last_sample.map(|sampled| {
            let seconds = sampled.elapsed().as_secs();
            if seconds < 2 {
                tr(lang, "Updated just now", "刚刚更新").to_owned()
            } else {
                format!("{} {seconds}s", tr(lang, "Updated", "更新于"))
            }
        });

        let metrics_interval = self.settings.remote_monitoring.metrics_interval();
        let countdown_secs = refresh_countdown_secs(mon.last_sample, metrics_interval);
        let refresh_label = match countdown_secs {
            Some(secs) if secs > 0 => format!("{secs}s"),
            Some(_) => "…".to_owned(),
            None => "—".to_owned(),
        };
        let refresh_tooltip = if lang.is_zh() {
            format!("立即刷新 · 每 {} 秒自动刷新", metrics_interval.as_secs())
        } else {
            format!(
                "Refresh now · Auto-refresh every {}s",
                metrics_interval.as_secs()
            )
        };

        let status_bar = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_1))
            .child(status_chip(status_label, status_tone, &palette))
            .when_some(freshness, |row, label| {
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(palette.font_micro())
                        .text_color(muted)
                        .child(label),
                )
            })
            .child(
                Button::new("monitor-refresh-btn")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .font_family(crate::actions::ui_mono_font())
                    .label(refresh_label)
                    .tooltip(refresh_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.remote_views.monitors.refresh();
                        this.sync_remote_ops(window.is_visible(), cx);
                        cx.notify();
                    })),
            );

        let content = match mon.status {
            MonitorStatus::Unsupported => v_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.0))
                .text_size(palette.font_caption())
                .text_color(muted)
                .child(tr(
                    lang,
                    "Telemetry unavailable on this host (requires Linux /proc).",
                    "该主机不支持远程监控采样（需要 Linux /proc）。",
                )),
            MonitorStatus::Error(err) => v_flex()
                .w_full()
                .min_w_0()
                .p(px(SPACE_2))
                .rounded(palette.radius_control())
                .bg(palette.danger_bg)
                .border_1()
                .border_color(palette.danger_fg.opacity(0.45))
                .gap(px(SPACE_1))
                .text_size(palette.font_caption())
                .text_color(palette.danger_fg)
                .child(format!("{}: {err}", tr(lang, "Monitor error", "监控错误"))),
            _ => {
                let samples = &mon.samples;
                let latest = samples.last();
                let (
                    cpu,
                    cpu_iowait,
                    mem_used,
                    mem_total,
                    mem_buffers,
                    mem_cached,
                    swap_used,
                    swap_total,
                    disk,
                    load,
                    load_5m,
                    load_15m,
                    rx,
                    tx,
                    rx_total,
                    tx_total,
                    disk_read_bps,
                    disk_write_bps,
                    cpu_available,
                    memory_available,
                    disk_available,
                    load_available,
                    network_available,
                ) = match latest {
                    Some(m) => (
                        m.cpu_percent,
                        m.cpu_iowait_percent,
                        m.mem_used_mib,
                        m.mem_total_mib,
                        m.mem_buffers_mib,
                        m.mem_cached_mib,
                        m.swap_used_mib,
                        m.swap_total_mib,
                        m.disk_used_percent,
                        m.load_1m,
                        m.load_5m,
                        m.load_15m,
                        m.net_rx_bytes_per_sec,
                        m.net_tx_bytes_per_sec,
                        m.net_rx_total_bytes,
                        m.net_tx_total_bytes,
                        m.disk_read_bytes_per_sec,
                        m.disk_write_bytes_per_sec,
                        m.available.cpu,
                        m.available.memory,
                        m.available.disk,
                        m.available.load,
                        m.available.network,
                    ),
                    None => (
                        0.0, 0.0, 0, 0, 0, 0, 0, 0, 0.0, 0.0, 0.0, 0.0, 0, 0, 0, 0, None, None,
                        false, false, false, false, false,
                    ),
                };
                let mem_pct = if memory_available && mem_total > 0 {
                    (mem_used as f32 / mem_total as f32 * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let swap_pct = if swap_total > 0 {
                    (swap_used as f32 / swap_total as f32 * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let tone_for = |pct: f32| {
                    if pct >= 90.0 {
                        ProgressTone::Error
                    } else if pct >= 75.0 {
                        ProgressTone::Warn
                    } else {
                        ProgressTone::Default
                    }
                };

                let sub_card = || {
                    v_flex()
                        .min_w_0()
                        .overflow_hidden()
                        .p(px(12.0))
                        .rounded(palette.radius_card())
                        .bg(palette.card)
                        .when(palette.card == palette.canvas, |card| {
                            card.border_1().border_color(palette.border_hairline)
                        })
                };
                let gauge = |label: &str, value_str: String, pct: Option<f32>| {
                    let mut card = sub_card()
                        .flex_1()
                        .gap(px(SPACE_2))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.font_micro())
                                .text_color(palette.text_secondary)
                                .child(label.to_string()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::actions::ui_mono_font())
                                .text_size(palette.font_px(24.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(value_str),
                        );
                    if let Some(pct) = pct {
                        card = card.child(progress_bar(pct / 100.0, tone_for(pct), &palette));
                    }
                    card
                };

                // Compact system identity strip: kernel, CPU cores, uptime, tasks.
                let sys_chips: Vec<(&'static str, String)> = {
                    let mut items = Vec::new();
                    if let Some(m) = latest {
                        if m.cpu_cores > 0 {
                            items.push((tr(lang, "Cores", "核心"), format!("{}C", m.cpu_cores)));
                        }
                        if let Some(uptime) = m.uptime_secs {
                            items.push((tr(lang, "Uptime", "运行"), format_uptime(uptime, lang)));
                        }
                        if m.tasks_total > 0 {
                            items.push((
                                tr(lang, "Tasks", "进程"),
                                format!("{}/{}", m.tasks_running, m.tasks_total),
                            ));
                        }
                    }
                    items
                };
                let kernel_label = latest.and_then(|m| m.kernel.clone());
                let sys_strip = (!sys_chips.is_empty() || kernel_label.is_some()).then(|| {
                    sub_card()
                        .w_full()
                        .p(px(10.0))
                        .gap(px(6.0))
                        .when_some(kernel_label, |card, kernel| {
                            card.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        Icon::new(IconName::HardDrive)
                                            .xsmall()
                                            .flex_shrink_0()
                                            .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(kernel),
                                    ),
                            )
                        })
                        .when(!sys_chips.is_empty(), |card| {
                            card.child(h_flex().w_full().min_w_0().gap(px(SPACE_2)).children(
                                sys_chips.into_iter().map(|(label, value)| {
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(palette.font_micro())
                                                .text_color(muted)
                                                .truncate()
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .font_family(crate::actions::ui_mono_font())
                                                .text_size(palette.font_caption())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .truncate()
                                                .child(value),
                                        )
                                }),
                            ))
                        })
                });

                let cpu_samples: Vec<_> = samples
                    .iter()
                    .filter(|sample| sample.available.cpu)
                    .collect();
                let cpu_sample_count = cpu_samples.len().min(60);
                let sparkline: AnyElement = if cpu_samples.is_empty() {
                    h_flex()
                        .h(px(56.0))
                        .w_full()
                        .items_center()
                        .justify_center()
                        .px(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_2)
                        .text_size(palette.font_caption())
                        .text_color(muted)
                        .child(tr(
                            lang,
                            "Waiting for CPU telemetry samples…",
                            "正在等待 CPU 监控采样数据…",
                        ))
                        .into_any_element()
                } else {
                    h_flex()
                        .h(px(56.0))
                        .w_full()
                        .overflow_hidden()
                        .items_end()
                        .gap(px(2.0))
                        .p(px(SPACE_1))
                        .children(
                            (cpu_sample_count..60)
                                .map(|_| div().flex_1().h(px(1.0)).bg(palette.border_hairline)),
                        )
                        .children(cpu_samples.into_iter().rev().take(60).rev().map(|s| {
                            let h = (s.cpu_percent / 100.0).clamp(0.02, 1.0);
                            div()
                                .flex_1()
                                .h(relative(h))
                                .rounded(palette.radius_indicator())
                                .bg(if s.cpu_percent >= 90.0 {
                                    palette.danger_dot
                                } else if s.cpu_percent >= 75.0 {
                                    palette.warning_fg
                                } else {
                                    palette.info_dot
                                })
                        }))
                        .into_any_element()
                };

                // Network mini sparkline (combined RX+TX normalized to recent peak).
                let net_samples: Vec<_> = samples
                    .iter()
                    .filter(|s| s.available.network)
                    .rev()
                    .take(40)
                    .collect();
                let net_peak = net_samples
                    .iter()
                    .map(|s| {
                        s.net_rx_bytes_per_sec
                            .saturating_add(s.net_tx_bytes_per_sec)
                    })
                    .max()
                    .unwrap_or(0)
                    .max(1024);
                let net_sparkline = (!net_samples.is_empty()).then(|| {
                    let count = net_samples.len();
                    h_flex()
                        .h(px(32.0))
                        .w_full()
                        .overflow_hidden()
                        .items_end()
                        .gap(px(2.0))
                        .px(px(2.0))
                        .pt(px(2.0))
                        .rounded(palette.radius_badge())
                        .bg(palette.bg_2)
                        .children(
                            (count..40)
                                .map(|_| div().flex_1().h(px(1.0)).bg(palette.border_hairline)),
                        )
                        .children(net_samples.into_iter().rev().map(|s| {
                            let total = s
                                .net_rx_bytes_per_sec
                                .saturating_add(s.net_tx_bytes_per_sec);
                            let h = (total as f32 / net_peak as f32).clamp(0.04, 1.0);
                            div()
                                .flex_1()
                                .h(relative(h))
                                .rounded(palette.radius_indicator())
                                .bg(palette.accent.opacity(0.72))
                        }))
                });

                // Multi-disk breakdown card.
                let disks = latest.map(|m| m.disks.as_slice()).unwrap_or(&[]);
                let disk_io_label = match (disk_read_bps, disk_write_bps) {
                    (Some(r), Some(w)) => {
                        Some(format!("R {}/s · W {}/s", format_bytes(r), format_bytes(w)))
                    }
                    _ => None,
                };
                let disks_card = sub_card()
                    .w_full()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_1))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(tr(lang, "Disks", "磁盘")),
                                    )
                                    .when(disks.len() > 1, |row| {
                                        row.child(status_chip(
                                            format!(
                                                "{} {}",
                                                disks.len(),
                                                tr(lang, "mounts", "挂载")
                                            ),
                                            StatusChip::Neutral,
                                            &palette,
                                        ))
                                    }),
                            )
                            .when_some(disk_io_label, |row, io| {
                                row.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .text_color(muted)
                                        .child(io),
                                )
                            }),
                    )
                    .map(|card| {
                        if !disks.is_empty() {
                            card.children(disks.iter().enumerate().map(|(ix, d)| {
                                let dev_hint = d
                                    .filesystem
                                    .rsplit('/')
                                    .next()
                                    .unwrap_or(&d.filesystem)
                                    .to_owned();
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(4.0))
                                    .when(ix > 0, |el| {
                                        el.pt(px(6.0))
                                            .border_t_1()
                                            .border_color(palette.border_hairline)
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(SPACE_1))
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .font_family(
                                                                crate::actions::ui_mono_font(),
                                                            )
                                                            .text_size(palette.font_caption())
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(fg)
                                                            .child(d.mount.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .font_family(
                                                                crate::actions::ui_mono_font(),
                                                            )
                                                            .text_size(palette.font_micro())
                                                            .text_color(muted)
                                                            .child(dev_hint),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(crate::actions::ui_mono_font())
                                                    .text_size(palette.font_caption())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if d.used_percent >= 90.0 {
                                                        palette.danger_fg
                                                    } else {
                                                        fg
                                                    })
                                                    .child(format!("{:.0}%", d.used_percent)),
                                            ),
                                    )
                                    .child(progress_bar(
                                        d.used_percent / 100.0,
                                        tone_for(d.used_percent),
                                        &palette,
                                    ))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .justify_between()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(muted)
                                            .child(format!(
                                                "{} / {}",
                                                format_kib(d.used_kib),
                                                format_kib(d.total_kib)
                                            ))
                                            .child(format!(
                                                "{} {}",
                                                tr(lang, "free", "可用"),
                                                format_kib(d.avail_kib)
                                            )),
                                    )
                            }))
                        } else {
                            card.child(
                                h_flex()
                                    .w_full()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(fg)
                                            .child("/"),
                                    )
                                    .child(
                                        div()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
                                            .child(if disk_available {
                                                format!("{disk:.0}%")
                                            } else {
                                                "—".to_owned()
                                            }),
                                    ),
                            )
                            .when(disk_available, |el| {
                                el.child(progress_bar(disk / 100.0, tone_for(disk), &palette))
                            })
                        }
                    });

                let net_ifaces = latest.map(|m| m.net_interfaces.as_slice()).unwrap_or(&[]);

                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .when_some(sys_strip, |col, strip| col.child(strip))
                    .child(
                        gauge(
                            "CPU",
                            if cpu_available {
                                format!("{cpu:.1}%")
                            } else {
                                "—".to_owned()
                            },
                            cpu_available.then_some(cpu),
                        )
                        .w_full()
                        .flex_shrink_0()
                        .child(sparkline)
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .justify_between()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .text_color(muted)
                                        .child(if load_available {
                                            format!(
                                                "{} {load:.2} · {load_5m:.2} · {load_15m:.2}",
                                                tr(lang, "Load", "负载")
                                            )
                                        } else {
                                            tr(lang, "Load unavailable", "负载不可用").to_owned()
                                        }),
                                )
                                .when(cpu_available && cpu_iowait >= 0.1, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(if cpu_iowait >= 20.0 {
                                                palette.warning_fg
                                            } else {
                                                muted
                                            })
                                            .child(format!("IO {cpu_iowait:.1}%")),
                                    )
                                }),
                        ),
                    )
                    .child(
                        sub_card()
                            .w_full()
                            .gap(px(SPACE_2))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(tr(lang, "Memory", "内存")),
                                    )
                                    .child(
                                        div()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
                                            .child(if memory_available {
                                                format!("{mem_pct:.1}%")
                                            } else {
                                                "—".to_owned()
                                            }),
                                    ),
                            )
                            .when(memory_available, |card| {
                                card.child(progress_bar(
                                    mem_pct / 100.0,
                                    tone_for(mem_pct),
                                    &palette,
                                ))
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .justify_between()
                                    .gap(px(SPACE_1))
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(muted)
                                    .child(if memory_available {
                                        format!(
                                            "{} / {}",
                                            format_mib(mem_used),
                                            format_mib(mem_total)
                                        )
                                    } else {
                                        tr(lang, "Unavailable", "不可用").to_owned()
                                    })
                                    .when(mem_cached > 0 || mem_buffers > 0, |row| {
                                        row.child(format!(
                                            "{} {}",
                                            tr(lang, "Cache", "缓存"),
                                            format_mib(mem_cached.saturating_add(mem_buffers))
                                        ))
                                    }),
                            )
                            .when(swap_total > 0, |card| {
                                card.child(
                                    v_flex()
                                        .w_full()
                                        .pt(px(6.0))
                                        .border_t_1()
                                        .border_color(palette.border_hairline)
                                        .gap(px(4.0))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .justify_between()
                                                .font_family(crate::actions::ui_mono_font())
                                                .text_size(palette.font_micro())
                                                .child(
                                                    div()
                                                        .text_color(palette.text_secondary)
                                                        .child("Swap"),
                                                )
                                                .child(div().text_color(muted).child(format!(
                                                    "{} / {} ({swap_pct:.0}%)",
                                                    format_mib(swap_used),
                                                    format_mib(swap_total)
                                                ))),
                                        )
                                        .child(progress_bar(
                                            swap_pct / 100.0,
                                            tone_for(swap_pct),
                                            &palette,
                                        )),
                                )
                            }),
                    )
                    .child(disks_card)
                    .child(
                        sub_card()
                            .w_full()
                            .gap(px(SPACE_2))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(SPACE_2))
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(tr(lang, "Network", "网络")),
                                    )
                                    .when(rx_total > 0 || tx_total > 0, |row| {
                                        row.child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(crate::actions::ui_mono_font())
                                                .text_size(palette.font_micro())
                                                .text_color(muted)
                                                .child(format!(
                                                    "↓{} · ↑{}",
                                                    format_bytes(rx_total),
                                                    format_bytes(tx_total)
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                h_flex().w_full().min_w_0().gap(px(SPACE_2)).children(
                                    [
                                        (tr(lang, "↓ Download", "↓ 接收"), rx),
                                        (tr(lang, "↑ Upload", "↑ 发送"), tx),
                                    ]
                                    .into_iter()
                                    .map(|(label, bytes)| {
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(SPACE_1))
                                            .child(
                                                div()
                                                    .text_size(palette.font_micro())
                                                    .text_color(muted)
                                                    .child(label),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(crate::actions::ui_mono_font())
                                                    .text_size(palette.font_item())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(fg)
                                                    .child(if network_available {
                                                        format!("{}/s", format_bytes(bytes))
                                                    } else {
                                                        "—".to_owned()
                                                    }),
                                            )
                                    }),
                                ),
                            )
                            .when_some(net_sparkline, |card, spark| card.child(spark))
                            .when(net_ifaces.len() > 1, |card| {
                                card.child(
                                    v_flex()
                                        .w_full()
                                        .pt(px(6.0))
                                        .border_t_1()
                                        .border_color(palette.border_hairline)
                                        .gap(px(3.0))
                                        .children(net_ifaces.iter().take(4).map(|iface| {
                                            h_flex()
                                                .w_full()
                                                .min_w_0()
                                                .justify_between()
                                                .gap(px(SPACE_1))
                                                .font_family(crate::actions::ui_mono_font())
                                                .text_size(palette.font_micro())
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_color(palette.text_secondary)
                                                        .child(iface.name.clone()),
                                                )
                                                .child(
                                                    div().flex_shrink_0().text_color(muted).child(
                                                        format!(
                                                            "↓{}/s ↑{}/s",
                                                            format_bytes(iface.rx_bytes_per_sec),
                                                            format_bytes(iface.tx_bytes_per_sec)
                                                        ),
                                                    ),
                                                )
                                        })),
                                )
                            }),
                    )
                    .child(self.render_accelerators(&mon.accelerators, cx))
            }
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(status_bar)
            .child(content)
    }

    // -----------------------------------------------------------------------
    // Port Forwarding Tunnels Drawer
    // -----------------------------------------------------------------------
    fn open_tunnel_form(
        &mut self,
        rule: Option<TunnelRule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mode, bind_host, bind_port, endpoint) = match rule.as_ref().map(|rule| &rule.direction)
        {
            Some(TunnelDirection::Local {
                bind_host,
                bind_port,
                remote_host,
                remote_port,
            }) => (
                TunnelFormMode::Local,
                bind_host.clone(),
                *bind_port,
                format_tunnel_endpoint(remote_host, *remote_port),
            ),
            Some(TunnelDirection::Remote {
                bind_host,
                bind_port,
                local_host,
                local_port,
            }) => (
                TunnelFormMode::Remote,
                bind_host.clone(),
                *bind_port,
                format_tunnel_endpoint(local_host, *local_port),
            ),
            Some(TunnelDirection::Dynamic {
                bind_host,
                bind_port,
            }) => (
                TunnelFormMode::Dynamic,
                bind_host.clone(),
                *bind_port,
                String::new(),
            ),
            None => (
                TunnelFormMode::Local,
                "127.0.0.1".into(),
                15432,
                "127.0.0.1:5432".into(),
            ),
        };
        self.tunnel_name_input.update(cx, |input, cx| {
            input.set_value(
                rule.as_ref()
                    .map_or(String::new(), |rule| rule.name.clone()),
                window,
                cx,
            )
        });
        self.tunnel_bind_host_input
            .update(cx, |input, cx| input.set_value(bind_host, window, cx));
        self.tunnel_local_port_input.update(cx, |input, cx| {
            input.set_value(bind_port.to_string(), window, cx)
        });
        self.tunnel_remote_addr_input
            .update(cx, |input, cx| input.set_value(endpoint, window, cx));
        self.tunnel_form_mode = mode;
        self.tunnel_editing = rule;
        self.tunnel_form_open = true;
        cx.notify();
    }

    fn start_inspector_tunnel(
        &mut self,
        session: SessionId,
        rule: TunnelRule,
        connection: SshConnectionHandle,
        cx: &mut Context<Self>,
    ) {
        let key = (session, rule.meta.id);
        if self.starting_tunnels.contains(&key) {
            return;
        }
        let Some(drawer) = self.session_drawers.get(&session) else {
            return;
        };
        let manager = Arc::clone(&drawer.tunnel_manager);
        let cleanup = Arc::clone(&manager);
        let original_connection = connection.clone();
        self.starting_tunnels.insert(key);
        let runtime = self.tokio_handle.clone();
        let task = self
            .tokio_handle
            .spawn(async move { manager.start_tunnel(&rule, connection, &runtime).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.starting_tunnels.remove(&key);
                let connected = this.registry.get(session).is_some_and(|session| {
                    session.metadata().state == pipit_core::SessionState::Running
                }) && this
                    .session_drawers
                    .get(&session)
                    .and_then(|drawer| drawer.ssh_conn.as_ref())
                    .is_some_and(|connection| connection.same_connection(&original_connection));
                let saved = this
                    .vault
                    .list_tunnels()
                    .map(|rules| rules.iter().any(|rule| rule.meta.id == key.1))
                    .unwrap_or(true);
                if !connected || !saved {
                    cleanup.stop_tunnel(key.1);
                }
                if let Err(error) = result
                    .map_err(|error| error.to_string())
                    .and_then(|result| result.map_err(|error| error.to_string()))
                {
                    this.toast_message = Some(format!(
                        "{} · {error}",
                        tr(this.lang(), "Tunnel failed", "隧道启动失败")
                    ));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_tunnels_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let border = palette.border_subtle;

        let in_hub = self.active_view == ActiveWorkspaceView::HostsHome;
        let live_ssh: Vec<_> = if in_hub {
            self.registry
                .list()
                .into_iter()
                .filter(|meta| {
                    meta.state == pipit_core::SessionState::Running
                        && self
                            .session_drawers
                            .get(&meta.id)
                            .is_some_and(|state| state.ssh_conn.is_some())
                })
                .collect()
        } else {
            Vec::new()
        };
        let sid = self.contextual_session().or_else(|| {
            self.home_tunnel_session
                .or(self.active_session)
                .filter(|id| live_ssh.iter().any(|meta| meta.id == *id))
                .or_else(|| live_ssh.first().map(|meta| meta.id))
        });
        let conn_opt = sid
            .and_then(|sid| self.session_drawers.get(&sid))
            .and_then(|state| state.ssh_conn.clone());

        let vault_status = self.vault.status();
        if vault_status != VaultStatus::Unlocked {
            let (title, hint, action_label) = match vault_status {
                VaultStatus::Uninitialized => (
                    tr(lang, "Set Master Password", "设置主密码"),
                    tr(
                        lang,
                        "Set a Master Password to save and manage port forwarding tunnel rules.",
                        "设置主密码后即可保存与管理端口转发隧道规则。",
                    ),
                    tr(lang, "Set Master Password", "设置密码"),
                ),
                VaultStatus::Locked | VaultStatus::Unlocked => (
                    tr(lang, "Workspace is Locked", "工作台已锁定"),
                    tr(
                        lang,
                        "Unlock the workspace to view saved tunnel rules or create new port forwards.",
                        "解锁工作台以查看已保存的隧道规则或创建新的端口转发。",
                    ),
                    tr(lang, "Unlock Workspace", "解锁"),
                ),
            };
            return v_flex()
                .w_full()
                .min_w_0()
                .p(px(SPACE_3))
                .rounded(palette.radius_control())
                .bg(palette.bg_2)
                .border_1()
                .border_color(palette.border_hairline)
                .gap(px(SPACE_2))
                .child(
                    div()
                        .text_size(palette.font_item())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .line_height(palette.style.line_height(17.0))
                        .text_color(muted)
                        .child(hint),
                )
                .child(
                    Button::new("tun-vault-unlock-btn")
                        .primary()
                        .small()
                        .w_full()
                        .label(action_label)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_vault_modal(window, cx);
                        })),
                );
        }

        let rules = self.vault.list_tunnels().unwrap_or_default();
        let has_rules = !rules.is_empty();
        let show_form = self.tunnel_form_open || !has_rules;
        let running_count = sid
            .and_then(|sid| self.session_drawers.get(&sid))
            .map(|state| {
                rules
                    .iter()
                    .filter(|rule| state.tunnel_manager.stats(rule.meta.id).running)
                    .count()
            })
            .unwrap_or_default();
        let selected_host = sid
            .and_then(|id| self.registry.get(id))
            .map(|handle| {
                let metadata = handle.metadata();
                metadata
                    .destination
                    .map_or(metadata.title, |target| target.address)
            })
            .unwrap_or_else(|| tr(lang, "No SSH session selected", "未选择 SSH 会话").into());

        let mut list =
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_2))
                .child(
                    surface_card(&palette)
                        .w_full()
                        .min_w_0()
                        .p(px(SPACE_2))
                        .gap(px(SPACE_1))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_caption())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(selected_host),
                                )
                                .child(status_chip(
                                    format!("{} / {}", running_count, rules.len()),
                                    if running_count == 0 {
                                        StatusChip::Neutral
                                    } else {
                                        StatusChip::Ok
                                    },
                                    &palette,
                                )),
                        )
                        .child(
                            div()
                                .text_size(palette.font_micro())
                                .text_color(muted)
                                .child(tr(
                                    lang,
                                    "Running tunnels / saved rules",
                                    "运行中隧道 / 已保存规则",
                                )),
                        )
                        .when(conn_opt.is_none(), |card| {
                            card.child(
                                div()
                                    .text_size(palette.font_micro())
                                    .line_height(palette.style.line_height(16.0))
                                    .text_color(palette.text_secondary)
                                    .child(tr(
                                        lang,
                                        "Connect an SSH session to start a tunnel. Saved rules remain available here.",
                                        "连接 SSH 会话后即可启动隧道。已保存规则仍可在此管理。",
                                    )),
                            )
                        }),
                )
                .when(in_hub && !live_ssh.is_empty(), |list| {
                    list.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(tr(lang, "SSH session", "SSH 会话")),
                            )
                            .child(h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(live_ssh.into_iter().map(|meta| {
                                let id = meta.id;
                                let button = Button::new(SharedString::from(format!(
                                    "hub-tunnel-session-{id}"
                                )))
                                .small()
                                .label(meta.destination.as_ref().map_or_else(
                                    || meta.title.clone(),
                                    |destination| format!("{} · {}", meta.title, destination.address),
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.home_tunnel_session = Some(id);
                                    cx.notify();
                                }));
                                if sid == Some(id) {
                                    button.secondary()
                                } else {
                                    button.ghost()
                                }
                            }))),
                    )
                });
        list = list.when(!show_form, |list| {
            list.child(
                Button::new("tunnel-create-rule")
                    .outline()
                    .small()
                    .w_full()
                    .icon(IconName::Plus)
                    .label(tr(lang, "New tunnel", "新建转发规则"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tunnel_form(None, window, cx);
                    })),
            )
        });
        if rules.is_empty() {
            list = list.child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(muted)
                    .child(tr(
                        lang,
                        "Saved rules will appear here after creating a port forward or SOCKS5 proxy.",
                        "创建端口转发或 SOCKS5 代理后，规则会保存在这里。",
                    )),
            );
        } else {
            for rule in rules {
                let rid = rule.meta.id;
                let stats = sid
                    .and_then(|sid| self.session_drawers.get(&sid))
                    .map(|st| st.tunnel_manager.stats(rid));
                let running = stats.as_ref().is_some_and(|s| s.running);
                let starting =
                    sid.is_some_and(|session| self.starting_tunnels.contains(&(session, rid)));
                let deleting_disabled = self.starting_tunnels.iter().any(|(_, id)| *id == rid);
                let direction_label = match &rule.direction {
                    TunnelDirection::Local { .. } => tr(lang, "LOCAL · -L", "本地 · -L"),
                    TunnelDirection::Remote { .. } => tr(lang, "REMOTE · -R", "远程 · -R"),
                    TunnelDirection::Dynamic { .. } => tr(lang, "SOCKS · -D", "SOCKS · -D"),
                };
                let summary = match &rule.direction {
                    TunnelDirection::Local {
                        bind_host,
                        bind_port,
                        remote_host,
                        remote_port,
                    } => format!(
                        "-L {} → {}",
                        format_tunnel_endpoint(bind_host, *bind_port),
                        format_tunnel_endpoint(remote_host, *remote_port)
                    ),
                    TunnelDirection::Remote {
                        bind_host,
                        bind_port,
                        local_host,
                        local_port,
                    } => format!(
                        "-R {} → {}",
                        format_tunnel_endpoint(bind_host, *bind_port),
                        format_tunnel_endpoint(local_host, *local_port)
                    ),
                    TunnelDirection::Dynamic {
                        bind_host,
                        bind_port,
                    } => format!(
                        "-D {} (SOCKS5)",
                        format_tunnel_endpoint(bind_host, *bind_port)
                    ),
                };
                let rule_clone = rule.clone();
                let edit_rule = rule.clone();
                let conn_c = conn_opt.clone();
                let can_toggle = running || conn_c.is_some();

                let rule_name_prompt = rule.name.clone();
                let danger_fg = palette.danger_fg;
                let danger_bg = palette.danger_bg;
                list = list.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_2)
                        .border_1()
                        .border_color(palette.border_hairline)
                        .gap(px(SPACE_1))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(rule.name.clone()),
                                )
                                .child(status_chip(direction_label, StatusChip::Neutral, &palette))
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap(px(4.0))
                                        .items_center()
                                        .child(
                                            Button::new(SharedString::from(format!("tun-edit-{rid}")))
                                                .ghost()
                                                .xsmall()
                                                .icon(LucideIcon::Pencil)
                                                .tooltip(tr(lang, "Edit Rule", "编辑规则"))
                                                .disabled(deleting_disabled)
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.open_tunnel_form(Some(edit_rule.clone()), window, cx);
                                                })),
                                        )
                                        .child(
                                            small_switch(SharedString::from(format!(
                                                "tun-sw-{rid}"
                                            )))
                                            .checked(running)
                                            .disabled(!can_toggle || starting)
                                            .on_click(cx.listener(
                                                move |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        let Some(conn) = conn_c.clone() else {
                                                            this.toast_message = Some(
                                                                tr(
                                                                    this.lang(),
                                                                    "Active tab is not an SSH session.",
                                                                    "当前标签页不是 SSH 会话。",
                                                                )
                                                                .to_string(),
                                                            );
                                                            cx.notify();
                                                            return;
                                                        };
                                                        if let Some(session) = sid {
                                                            this.start_inspector_tunnel(session, rule_clone.clone(), conn, cx);
                                                        }
                                                    } else if let Some(st) =
                                                        sid.and_then(|sid| this.session_drawers.get(&sid))
                                                    {
                                                        st.tunnel_manager.stop_tunnel(rid);
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                        )
                                        .child(
                                            div()
                                                .rounded(palette.radius_control_inner())
                                                .hover(move |s| s.bg(danger_bg))
                                                .child(
                                                    Button::new(SharedString::from(format!(
                                                        "tun-del-{rid}"
                                                    )))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(
                                                        Icon::new(IconName::Delete)
                                                            .xsmall()
                                                            .text_color(danger_fg),
                                                    )
                                                    .tooltip(tr(lang, "Delete Rule", "删除规则"))
                                                    .disabled(deleting_disabled)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            let lang = this.lang();
                                                            let answer = this.request_confirmation(
                                                                ConfirmAction::new(
                                                                    tr(
                                                                        lang,
                                                                        "Delete this tunnel rule?",
                                                                        "删除此隧道规则？",
                                                                    ),
                                                                    tr(lang, "Delete", "删除"),
                                                                    ConfirmTone::Danger,
                                                                )
                                                                .code(rule_name_prompt.clone()),
                                                                cx,
                                                            );
                                                            cx.spawn(async move |this, cx| {
                                                                if answer.await.ok() != Some(true) {
                                                                    return;
                                                                }
                                                                let _ = this.update(cx, |this, cx| {
                                                                    match this.vault.delete_tunnel(rid) {
                                                                        Ok(()) => {
                                                                            for state in this.session_drawers.values() {
                                                                                state.tunnel_manager.stop_tunnel(rid);
                                                                            }
                                                                            if this.tunnel_editing.as_ref().is_some_and(|rule| rule.meta.id == rid) {
                                                                                this.tunnel_editing = None;
                                                                                this.tunnel_form_open = false;
                                                                            }
                                                                        }
                                                                        Err(error) => {
                                                                            this.toast_message = Some(format!(
                                                                                "{}: {error}",
                                                                                tr(
                                                                                    this.lang(),
                                                                                    "Failed to delete tunnel",
                                                                                    "删除隧道失败"
                                                                                )
                                                                            ));
                                                                        }
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            })
                                                            .detach();
                                                        },
                                                    )),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .font_family(crate::actions::ui_mono_font())
                                .text_size(palette.font_caption())
                                .text_color(muted)
                                .child(summary),
                        )
                        .when(starting, |card| card.child(status_chip(
                            tr(lang, "Starting…", "正在启动…"), StatusChip::Warn, &palette)))
                        .when_some(stats.filter(|s| s.running), |el, s| {
                            el.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(status_chip(
                                        tr(lang, "Active", "运行中"),
                                        StatusChip::Ok,
                                        &palette,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(palette.success_fg)
                                            .child(format!(
                                                "{} · ↑ {} ↓ {}",
                                                s.active_connections,
                                                format_bytes(s.bytes_tx),
                                                format_bytes(s.bytes_rx)
                                            )),
                                    ),
                            )
                        }),
                );
            }
        }

        let form_mode = self.tunnel_form_mode;
        let mode_description = match form_mode {
            TunnelFormMode::Local => tr(
                lang,
                "Expose a port on this device and reach a service through the SSH host.",
                "在本机开放端口，通过 SSH 主机访问远端服务。",
            ),
            TunnelFormMode::Remote => tr(
                lang,
                "Expose a port on the SSH host and forward it back to a service on this device.",
                "在 SSH 主机开放端口，并转发回本机服务。",
            ),
            TunnelFormMode::Dynamic => tr(
                lang,
                "Create a local SOCKS5 proxy routed through the selected SSH host.",
                "创建经由所选 SSH 主机转发的本地 SOCKS5 代理。",
            ),
        };
        let port_label = match form_mode {
            TunnelFormMode::Local => tr(lang, "Local Port", "本地端口"),
            TunnelFormMode::Remote => tr(lang, "Remote Port", "远端端口"),
            TunnelFormMode::Dynamic => tr(lang, "SOCKS5 Port", "SOCKS5 端口"),
        };
        let endpoint_label = match form_mode {
            TunnelFormMode::Local => tr(lang, "Remote Endpoint", "远端服务地址"),
            TunnelFormMode::Remote => tr(lang, "Local Endpoint", "本机服务地址"),
            TunnelFormMode::Dynamic => tr(lang, "Endpoint", "服务地址"),
        };
        let save_label = if self.tunnel_editing.is_some() {
            tr(lang, "Save Changes", "保存修改")
        } else {
            match form_mode {
                TunnelFormMode::Local => tr(lang, "Save Local Forward", "保存本地转发"),
                TunnelFormMode::Remote => tr(lang, "Save Remote Forward", "保存远程转发"),
                TunnelFormMode::Dynamic => tr(lang, "Save SOCKS5 Proxy", "保存 SOCKS5 代理"),
            }
        };
        let editing_running = self.tunnel_editing.as_ref().is_some_and(|rule| {
            self.session_drawers
                .values()
                .any(|state| state.tunnel_manager.stats(rule.meta.id).running)
        });
        let editing_starting = self.tunnel_editing.as_ref().is_some_and(|rule| {
            self.starting_tunnels
                .iter()
                .any(|(_, id)| *id == rule.meta.id)
        });
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.0))
            .when(show_form, |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(border)
                        .gap(px(6.0))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(fg)
                                        .child(if self.tunnel_editing.is_some() {
                                            tr(lang, "Edit tunnel", "编辑转发规则")
                                        } else {
                                            tr(lang, "Create a tunnel", "创建转发规则")
                                        }),
                                )
                                .when(has_rules, |header| {
                                    header.child(
                                        Button::new("tunnel-close-form")
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Close)
                                            .tooltip(tr(lang, "Close form", "收起表单"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.tunnel_form_open = false;
                                                this.tunnel_editing = None;
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .child(
                            segmented_shell(&palette)
                                .child(
                                    segmented_option(
                                        "tunnel-mode-local",
                                        tr(lang, "Local · -L", "本地 · -L"),
                                        form_mode == TunnelFormMode::Local,
                                        &palette,
                                    )
                                    .test_support()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.tunnel_form_mode = TunnelFormMode::Local;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    segmented_option(
                                        "tunnel-mode-remote",
                                        tr(lang, "Remote · -R", "远程 · -R"),
                                        form_mode == TunnelFormMode::Remote,
                                        &palette,
                                    )
                                    .test_support()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.tunnel_form_mode = TunnelFormMode::Remote;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    segmented_option(
                                        "tunnel-mode-dynamic",
                                        tr(lang, "SOCKS · -D", "SOCKS · -D"),
                                        form_mode == TunnelFormMode::Dynamic,
                                        &palette,
                                    )
                                    .test_support()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.tunnel_form_mode = TunnelFormMode::Dynamic;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.font_micro())
                                .line_height(palette.style.line_height(16.0))
                                .text_color(palette.text_muted)
                                .child(mode_description),
                        )
                        .when(editing_running, |form| form.child(
                            div()
                                .text_size(palette.font_micro())
                                .text_color(palette.warning_fg)
                                .child(tr(lang,
                                    "Saving stops this rule’s running tunnels. Start it again to apply the changes.",
                                    "保存后将停止此规则正在运行的隧道，请重新启动以应用修改。")),
                        ))
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(palette.font_micro())
                                        .text_color(muted)
                                        .child(tr(lang, "Rule Name", "规则名称")),
                                )
                                .child(small_input(&self.tunnel_name_input).id("tunnel-name")),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(div().text_size(palette.font_micro()).text_color(muted)
                                    .child(tr(lang, "Bind Address", "监听地址")))
                                .child(small_input(&self.tunnel_bind_host_input).id("tunnel-bind-host")),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(
                                    v_flex()
                                        .w(px(88.0))
                                        .flex_shrink_0()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(palette.font_micro())
                                                .text_color(muted)
                                                .child(port_label),
                                        )
                                        .child(small_input(&self.tunnel_local_port_input).id("tunnel-port")),
                                )
                                .when(form_mode != TunnelFormMode::Dynamic, |row| {
                                    row.child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(palette.font_micro())
                                                    .text_color(muted)
                                                    .child(endpoint_label),
                                            )
                                            .child(small_input(&self.tunnel_remote_addr_input).id("tunnel-endpoint")),
                                    )
                                }),
                        )
                        .child(
                            Button::new("tun-add-btn")
                                .primary()
                                .small()
                                .w_full()
                                .label(save_label)
                                .disabled(editing_starting)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let lang = this.lang();
                                    if this.tunnel_editing.as_ref().is_some_and(|rule| {
                                        this.starting_tunnels.iter().any(|(_, id)| *id == rule.meta.id)
                                    }) {
                                        return;
                                    }
                                    let name =
                                        this.tunnel_name_input.read(cx).value().trim().to_string();
                                    let mode = this.tunnel_form_mode;
                                    let bind_host = this.tunnel_bind_host_input.read(cx).value().trim().to_string();
                                    if (bind_host.is_empty() && mode != TunnelFormMode::Remote) || bind_host.contains(char::is_whitespace) || bind_host.contains(['[', ']', '/', '\\']) {
                                        this.toast_message = Some(tr(lang, "Enter a bind address, such as 127.0.0.1 or ::1.", "请输入监听地址，如 127.0.0.1 或 ::1。").into());
                                        cx.notify();
                                        return;
                                    }
                                    let bind_port = this
                                        .tunnel_local_port_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<u16>()
                                        .ok()
                                        .filter(|port| *port != 0);
                                    let endpoint = if mode == TunnelFormMode::Dynamic {
                                        Some((String::new(), 0))
                                    } else {
                                        parse_tunnel_endpoint(
                                            &this.tunnel_remote_addr_input.read(cx).value(),
                                        )
                                    };
                                    let Some(bind_port) = bind_port else {
                                        this.toast_message = Some(
                                            tr(
                                                lang,
                                                "Enter a valid port from 1 to 65535.",
                                                "请输入 1 到 65535 之间的有效端口。",
                                            )
                                            .into(),
                                        );
                                        cx.notify();
                                        return;
                                    };
                                    let Some((host, port)) = endpoint else {
                                        this.toast_message = Some(
                                            tr(
                                                lang,
                                                "Enter an endpoint in host:port format.",
                                                "请输入 host:port 格式的服务地址。",
                                            )
                                            .into(),
                                        );
                                        cx.notify();
                                        return;
                                    };
                                    if name.is_empty() {
                                        this.toast_message = Some(
                                            tr(lang, "Enter a rule name.", "请输入规则名称。")
                                                .into(),
                                        );
                                        cx.notify();
                                        return;
                                    }
                                    let direction = match mode {
                                        TunnelFormMode::Local => TunnelDirection::Local {
                                            bind_host,
                                            bind_port,
                                            remote_host: host,
                                            remote_port: port,
                                        },
                                        TunnelFormMode::Remote => TunnelDirection::Remote {
                                            bind_host,
                                            bind_port,
                                            local_host: host,
                                            local_port: port,
                                        },
                                        TunnelFormMode::Dynamic => TunnelDirection::Dynamic {
                                            bind_host,
                                            bind_port,
                                        },
                                    };
                                    let mut rule = this.tunnel_editing.clone().unwrap_or_else(|| TunnelRule {
                                        meta: VaultRecordMeta::new(Uuid::nil()),
                                        name: String::new(),
                                        host_id: Uuid::nil(),
                                        direction: direction.clone(),
                                        auto_start: false,
                                    });
                                    rule.name = name;
                                    rule.direction = direction;
                                    let edited_id = this.tunnel_editing.as_ref().map(|rule| rule.meta.id);
                                    if let Err(error) = this.vault.save_tunnel(rule) {
                                        this.toast_message = Some(format!(
                                            "{}: {error}",
                                            tr(lang, "Failed to save tunnel", "保存隧道失败")
                                        ));
                                    } else {
                                        let mut stopped = false;
                                        if let Some(id) = edited_id {
                                            for state in this.session_drawers.values() {
                                                stopped |= state.tunnel_manager.stats(id).running;
                                                state.tunnel_manager.stop_tunnel(id);
                                            }
                                        }
                                        if stopped {
                                            this.toast_message = Some(tr(lang, "Changes saved. Restart the tunnel to apply them.", "修改已保存，请重新启动隧道以应用新配置。").into());
                                        }
                                        this.tunnel_editing = None;
                                        this.tunnel_form_open = false;
                                        this.tunnel_name_input.update(cx, |input, cx| {
                                            input.set_value(String::new(), window, cx)
                                        });
                                        this.tunnel_local_port_input.update(cx, |input, cx| {
                                            input.set_value(String::new(), window, cx)
                                        });
                                        this.tunnel_remote_addr_input.update(cx, |input, cx| {
                                            input.set_value(String::new(), window, cx)
                                        });
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(list)
    }

    // -----------------------------------------------------------------------
    // Session Recordings Drawer + Embedded Playback Trigger
    // -----------------------------------------------------------------------
    fn render_recordings_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let recording = self.is_active_session_recording();

        let rec_shortcut = crate::actions::shortcut_label("⌘⇧R", "Ctrl+Shift+R");
        let mut list = v_flex().w_full().min_w_0().gap(px(6.0));
        if !self.legacy_recordings_loaded && self.legacy_recordings_loading {
            list = list.child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(muted)
                    .child(tr(
                        lang,
                        "Loading local recordings…",
                        "正在加载本地录像…",
                    )),
            );
        } else if self.legacy_recordings.is_empty() {
            list = list.child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(muted)
                    .child(if lang.is_zh() {
                        format!("暂无本地 .cast 录像文件，按 {rec_shortcut} 开始录制。")
                    } else {
                        format!("No local .cast recordings yet. Press {rec_shortcut} to record.")
                    }),
            );
        } else {
            for entry in &self.legacy_recordings {
                let fname = entry.name.clone();
                let size_label = entry.size.map(format_bytes).unwrap_or_default();
                let p_play = entry.path.clone();
                let p_del = entry.path.clone();
                let fname_prompt = fname.clone();
                let danger_fg = palette.danger_fg;
                let danger_bg = palette.danger_bg;

                list = list.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(6.0))
                        .p(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_2)
                        .border_1()
                        .border_color(palette.border_hairline)
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_size(palette.font_item())
                                        .text_color(fg)
                                        .child(fname.clone()),
                                )
                                .when(!size_label.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(muted)
                                            .child(size_label),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(SPACE_1))
                                .child(
                                    Button::new(SharedString::from(format!("rec-play-{fname}")))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Play)
                                        .tooltip(tr(lang, "Replay Recording", "回放录像"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_legacy_recording(p_play.clone(), window, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .rounded(palette.radius_control_inner())
                                        .hover(move |s| s.bg(danger_bg))
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "rec-del-{fname}"
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::Delete)
                                                    .xsmall()
                                                    .text_color(danger_fg),
                                            )
                                            .tooltip(tr(lang, "Delete Recording", "删除录像"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let lang = this.lang();
                                                let answer = this.request_confirmation(
                                                    ConfirmAction::new(
                                                        tr(
                                                            lang,
                                                            "Delete this recording?",
                                                            "删除此录像？",
                                                        ),
                                                        tr(lang, "Delete", "删除"),
                                                        ConfirmTone::Danger,
                                                    )
                                                    .message(tr(
                                                        lang,
                                                        "This will permanently remove the local .cast file.",
                                                        "此操作将永久删除本地 .cast 文件。",
                                                    ))
                                                    .code(fname_prompt.clone()),
                                                    cx,
                                                );
                                                let path = p_del.clone();
                                                let rt = this.tokio_handle.clone();
                                                cx.spawn(async move |this, cx| {
                                                    if answer.await.ok() != Some(true) {
                                                        return;
                                                    }
                                                    let result = rt
                                                        .spawn_blocking(move || {
                                                            std::fs::remove_file(&path)
                                                        })
                                                        .await
                                                        .unwrap_or_else(|err| {
                                                            Err(std::io::Error::other(
                                                                err.to_string(),
                                                            ))
                                                        });
                                                    let _ = this.update(cx, |this, cx| {
                                                        if let Err(err) = result {
                                                            this.toast_message = Some(format!(
                                                                "{}: {err}",
                                                                tr(
                                                                    this.lang(),
                                                                    "Failed to delete recording",
                                                                    "删除录像失败"
                                                                )
                                                            ));
                                                        } else {
                                                            this.refresh_legacy_recordings(cx);
                                                        }
                                                        cx.notify();
                                                    });
                                                })
                                                .detach();
                                            })),
                                        ),
                                ),
                        ),
                );
            }
        }

        let recording_target = self.contextual_session();
        let has_terminal_session = recording_target
            .and_then(|sid| self.registry.get(sid))
            .is_some_and(|h| {
                h.kind() == SessionKind::Terminal
                    && (recording || h.metadata().state == pipit_core::SessionState::Running)
            });

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.0))
            .when(recording, |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(status_chip(
                            tr(lang, "Recording", "正在录制"),
                            StatusChip::Error,
                            &palette,
                        )),
                )
            })
            .child(
                Button::new("rec-toggle-btn")
                    .w_full()
                    .map(|b| if recording { b.danger() } else { b.primary() })
                    .small()
                    .disabled(!has_terminal_session)
                    .icon(if recording {
                        IconName::Square
                    } else {
                        IconName::Play
                    })
                    .label(if recording {
                        format!(
                            "{} ({rec_shortcut})",
                            tr(lang, "Stop Recording", "停止录制")
                        )
                    } else {
                        format!(
                            "{} ({rec_shortcut})",
                            tr(lang, "Start Recording", "开始录制")
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_recording_for(recording_target, cx);
                        this.restore_workspace_focus(window, cx);
                    })),
            )
            .when(!has_terminal_session, |el| {
                el.child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(muted)
                        .child(tr(
                            lang,
                            "Open a terminal session to start recording.",
                            "请先打开一个终端会话后再开始录制。",
                        )),
                )
            })
            .child(list)
    }
}

fn normalize_remote_path(raw: &str, remote_home: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let expanded = if trimmed == "~" {
        remote_home?.to_owned()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = remote_home?.trim_end_matches('/');
        if home.is_empty() {
            format!("/{rest}")
        } else {
            format!("{home}/{rest}")
        }
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        return None;
    };
    if !expanded.starts_with('/') || expanded.contains('\0') {
        return None;
    }
    let cleaned = expanded.trim_end_matches('/');
    Some(if cleaned.is_empty() {
        "/".to_owned()
    } else {
        cleaned.to_owned()
    })
}

fn format_tunnel_endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn parse_tunnel_endpoint(raw: &str) -> Option<(String, u16)> {
    let (host, port) = raw.trim().rsplit_once(':')?;
    let host = host.trim();
    let host = if let Some(host) = host.strip_prefix('[') {
        host.strip_suffix(']')?
    } else {
        host
    };
    let port = port.trim().parse::<u16>().ok()?;
    if host.is_empty()
        || host.chars().any(char::is_whitespace)
        || host.chars().any(char::is_control)
        || host.contains('[')
        || host.contains(']')
        || host.contains('/')
        || host.contains(':') && host.parse::<std::net::Ipv6Addr>().is_err()
        || port == 0
    {
        return None;
    }
    Some((host.to_owned(), port))
}

fn extract_cwd_from_title(title: &str, remote_home: Option<&str>) -> Option<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Common bash/zsh title formats:
    // - "user@host: /var/log" or "user@host:/var/log"
    // - "user@host: ~/project" or "user@host:~/project"
    // - "user@host: ~"
    if let Some((_, rhs)) = trimmed.split_once(':') {
        let candidate = rhs.trim();
        if let Some(path) = normalize_remote_path(candidate, remote_home) {
            return Some(path);
        }
    }
    // Bracketed prompt-style title: "[user@host /var/log]"
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Some((_, rhs)) = inner.rsplit_once(' ')
        && let Some(path) = normalize_remote_path(rhs, remote_home)
    {
        return Some(path);
    }
    normalize_remote_path(trimmed, remote_home)
}

fn extract_cwd_from_prompt_line(line: &str, remote_home: Option<&str>) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Look for standard prompt markers: "user@host:/path$ ", "user@host:~/dir# ", "[user@host /path]# "
    if let Some(at_pos) = trimmed.find('@') {
        let after_at = &trimmed[at_pos + 1..];
        if let Some(colon_pos) = after_at.find(':') {
            let after_colon = after_at[colon_pos + 1..].trim_start();
            let end = after_colon
                .find(['$', '#', '%', '>', ' '])
                .unwrap_or(after_colon.len());
            let candidate = after_colon[..end].trim_end_matches(']');
            if let Some(path) = normalize_remote_path(candidate, remote_home) {
                return Some(path);
            }
        }
        if let Some(space_pos) = after_at.find(' ') {
            let after_space = after_at[space_pos + 1..].trim_start();
            let end = after_space
                .find([']', '$', '#', '%', '>', ' '])
                .unwrap_or(after_space.len());
            let candidate = &after_space[..end];
            if let Some(path) = normalize_remote_path(candidate, remote_home) {
                return Some(path);
            }
        }
    }
    None
}

fn extract_cwd_from_terminal_prompt(
    session: &TerminalSession,
    remote_home: Option<&str>,
) -> Option<String> {
    for line in session.engine().cursor_prompt_lines(3) {
        if let Some(path) = extract_cwd_from_prompt_line(&line, remote_home) {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod cwd_tracking_tests {
    use super::{
        extract_cwd_from_prompt_line, extract_cwd_from_title, format_tunnel_endpoint,
        normalize_remote_path, parse_tunnel_endpoint,
    };

    #[test]
    fn parses_tunnel_endpoints_and_rejects_invalid_ports() {
        assert_eq!(
            parse_tunnel_endpoint("db.internal:5432"),
            Some(("db.internal".to_owned(), 5432))
        );
        assert_eq!(
            parse_tunnel_endpoint("[::1]:8080"),
            Some(("::1".to_owned(), 8080))
        );
        assert_eq!(parse_tunnel_endpoint("localhost:0"), None);
        assert_eq!(parse_tunnel_endpoint("localhost:65536"), None);
        assert_eq!(parse_tunnel_endpoint("bad host:80"), None);
        assert_eq!(parse_tunnel_endpoint("https://host:443"), None);
        assert_eq!(parse_tunnel_endpoint("a:b:80"), None);
        assert_eq!(format_tunnel_endpoint("::1", 8080), "[::1]:8080");
    }

    #[test]
    fn parses_osc2_titles_and_expands_tilde() {
        assert_eq!(
            extract_cwd_from_title("ubuntu@web-1: /var/log/nginx", Some("/home/ubuntu")),
            Some("/var/log/nginx".to_owned())
        );
        assert_eq!(
            extract_cwd_from_title("ubuntu@web-1:~/app/", Some("/home/ubuntu")),
            Some("/home/ubuntu/app".to_owned())
        );
        assert_eq!(
            extract_cwd_from_title("root@box: ~", Some("/root")),
            Some("/root".to_owned())
        );
        assert_eq!(
            extract_cwd_from_title("[root@box /etc/systemd]", Some("/root")),
            Some("/etc/systemd".to_owned())
        );
        assert_eq!(extract_cwd_from_title("vim notes.txt", Some("/root")), None);
    }

    #[test]
    fn parses_standard_shell_prompt_lines() {
        assert_eq!(
            extract_cwd_from_prompt_line("root@prod:/var/log# ls", Some("/root")),
            Some("/var/log".to_owned())
        );
        assert_eq!(
            extract_cwd_from_prompt_line("ubuntu@dev:~/src/app$ ", Some("/home/ubuntu")),
            Some("/home/ubuntu/src/app".to_owned())
        );
        assert_eq!(
            extract_cwd_from_prompt_line("[root@centos /etc/nginx]# ", Some("/root")),
            Some("/etc/nginx".to_owned())
        );
        assert_eq!(
            normalize_remote_path("/", Some("/root")),
            Some("/".to_owned())
        );
    }
}
