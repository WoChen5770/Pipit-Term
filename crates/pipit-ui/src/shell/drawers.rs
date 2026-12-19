use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    SessionId, SessionKind, TunnelDirection, TunnelRule, VaultRecordMeta, VaultStatus,
};
use pipit_terminal::TerminalSession;
use pipit_transport::{MonitorStatus, SftpEntry, SftpService, SshConnectionHandle, TunnelManager};
use uuid::Uuid;

use super::sftp_browser::SftpBrowser;
use super::{ActiveContextMenu, ActiveWorkspaceView, AppShell, DragPreview, ShellAsyncMessage};
use crate::design_tokens::{
    RIGHT_INSPECTOR_DEFAULT_WIDTH_PX, RIGHT_UTILITY_RAIL_WIDTH_PX, SPACE_1, SPACE_2, SPACE_3,
};
use crate::i18n::tr;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, ProgressTone, StatusChip, progress_bar, small_input, small_switch,
    status_chip, surface_card,
};
use crate::ui_theme::UiSemanticPalette;

#[allow(dead_code)]
pub(crate) const RIGHT_DRAWER_WIDTH_PX: f32 = RIGHT_INSPECTOR_DEFAULT_WIDTH_PX;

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
            Self::CommandJobs => tr(lang, "MCP Approvals & Tasks", "MCP 审批与后台任务"),
            Self::Containers => tr(lang, "Containers and Compose", "容器与 Compose"),
            Self::Processes => tr(lang, "Processes and Ports", "进程与端口"),
            Self::Notes => tr(lang, "Notes", "笔记"),
            Self::Snippets => tr(lang, "Snippets", "快捷片段"),
            Self::Credentials => tr(lang, "Credentials", "凭据"),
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
            Self::CommandJobs => LucideIcon::ListTodo,
            Self::Containers => LucideIcon::Container,
            Self::Processes => LucideIcon::Activity,
            Self::Notes => LucideIcon::FileText,
            Self::Snippets => LucideIcon::Code,
            Self::Credentials => LucideIcon::KeyRound,
        }
    }

    pub fn tooltip(self, lang: pipit_core::ResolvedLanguage) -> SharedString {
        match self {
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
        Self {
            sftp_visible: ssh_conn.is_some() && auto_open,
            ssh_conn,
            sftp: None,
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

pub(super) fn shell_escape(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

impl AppShell {
    pub(crate) fn is_right_tool_selected(&self, tool: RightRailTool) -> bool {
        self.active_right_tool == Some(tool)
            || (tool == RightRailTool::Notes && self.notes.library)
            || (tool == RightRailTool::Snippets && self.snippets.library)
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
        if let Some(path) = meta
            .as_ref()
            .and_then(|m| extract_cwd_from_title(&m.title, remote_home))
        {
            return Some(path);
        }
        if allow_prompt
            && let Some(ts) = handle
                .as_ref()
                .and_then(|h| h.runtime_as::<TerminalSession>())
            && let Some(path) = extract_cwd_from_terminal_prompt(&ts, remote_home)
        {
            return Some(path);
        }
        self.session_drawers
            .get(&sid)
            .and_then(|st| st.last_terminal_cwd.clone())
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

    fn request_sftp_dir(
        &mut self,
        sid: SessionId,
        target_path: Option<String>,
        back: bool,
        manual: bool,
        cx: &mut Context<Self>,
    ) {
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
        let need_home = st.remote_home.is_none();
        let path = target_path.unwrap_or_else(|| st.sftp_navigation.cwd.clone());
        st.browser
            .begin_path_sync(&st.sftp_navigation.cwd, manual, cx);
        let request_id = st.sftp_navigation.begin(path.clone(), back);
        st.sftp_error = None;
        st.browser.clear_selection();
        let tx = self.async_tx.clone();
        let lang = self.lang();
        cx.notify();

        self.tokio_handle.spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(20), async {
                let sftp = match existing_sftp {
                    Some(sftp) => sftp,
                    None => Arc::new(SftpService::from_ssh(&conn).await?),
                };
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

    pub(crate) fn is_active_session_recording(&self) -> bool {
        let Some(sid) = self.contextual_session() else {
            return false;
        };
        self.registry
            .get(sid)
            .and_then(|h| h.runtime_as::<TerminalSession>())
            .is_some_and(|ts| ts.is_recording())
    }

    /// Full-height Left SFTP File Browser panel auto-opened for SSH/Mosh(+AuxSSH) sessions.
    pub(crate) fn render_left_sftp_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let width = self.settings.clamped_sftp_width();
        let is_resizing = self.sftp_resizing.is_some();
        let protocol = self.contextual_session()
            .map(|id| self.sftp_drawer_session(id))
            .and_then(|id| self.session_drawers.get(&id))
            .and_then(|state| state.sftp.as_ref())
            .map_or(tr(lang, "Auto", "自动"), |service| service.protocol_label());

        v_flex()
            .id("left-sftp-panel")
            .test_support()
            .relative()
            .w(px(width))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border_subtle)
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
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(protocol),
                            ),
                    )
                    .child(
                        Button::new("left-sftp-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(format!(
                                "{} ({})",
                                tr(lang, "Hide Left SFTP", "收起左侧 SFTP"),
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
                    .child(self.render_sftp_drawer(cx)),
            )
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
        };

        let width = self.clamped_right_inspector_width();
        let is_resizing = self.right_inspector_resizing.is_some();
        let self_scrolling = matches!(
            tool,
            RightRailTool::Assistant
                | RightRailTool::CommandJobs
                | RightRailTool::Containers
                | RightRailTool::Processes
        );

        let content_area: AnyElement = if self_scrolling {
            v_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_hidden()
                .p(px(SPACE_2))
                .text_color(palette.text_primary)
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .w_full()
                        .overflow_hidden()
                        .rounded(palette.radius_card())
                        .bg(palette.card)
                        .border_1()
                        .border_color(palette.border_hairline)
                        .child(body),
                )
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
                    surface_card(&palette)
                        .w_full()
                        .min_w_0()
                        .p(px(SPACE_2))
                        .child(body),
                )
                .test_support()
                .into_any_element()
        };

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
                                    .child(tool.title(lang)),
                            ),
                    )
                    .child(
                        div().flex_shrink_0().child(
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
            .when(
                matches!(
                    tool,
                    RightRailTool::Monitor
                        | RightRailTool::Containers
                        | RightRailTool::Processes
                        | RightRailTool::Tunnels
                        | RightRailTool::Recordings
                ),
                |panel| {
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
                            .py(px(SPACE_1))
                            .border_b_1()
                            .border_color(palette.border_hairline)
                            .text_size(palette.font_caption())
                            .truncate()
                            .text_color(palette.text_muted)
                            .child(target.unwrap_or_else(|| {
                                tr(lang, "No session selected", "未选中会话").into()
                            })),
                    )
                },
            )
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
            RightRailTool::Assistant => self.ai_panel.is_busy().then_some(palette.info_dot),
            _ => None,
        }
    }

    /// Far-right `38px` Apple Utility Icon Rail unifying session inspectors and Vault assets.
    pub(crate) fn render_right_utility_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();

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
        // Keep any currently-open session tool visible so it always has an active toggle.
        for candidate in [
            RightRailTool::Monitor,
            RightRailTool::Containers,
            RightRailTool::Processes,
            RightRailTool::Tunnels,
            RightRailTool::Recordings,
        ] {
            if self.is_right_tool_selected(candidate) && !session_tools.contains(&candidate) {
                session_tools.push(candidate);
            }
        }

        let workspace_tools: Vec<RightRailTool> = vec![RightRailTool::Assistant];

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
                        .child(Icon::new(tool.icon()).xsmall()),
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

        let divider = || {
            div()
                .flex_shrink_0()
                .w(px(18.0))
                .h(px(1.0))
                .my(px(SPACE_1))
                .bg(palette.border_hairline)
        };

        let mut rail = v_flex()
            .w(px(RIGHT_UTILITY_RAIL_WIDTH_PX))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .id("workspace-utility-rail")
            .overflow_y_scroll()
            .bg(palette.sidebar)
            .border_l_1()
            .border_color(palette.border_hairline)
            .py(px(SPACE_2))
            .gap(px(SPACE_1))
            .items_center();

        if !session_tools.is_empty() {
            rail = rail
                .children(session_tools.into_iter().map(|t| rail_btn(t, cx)))
                .child(divider());
        }

        rail.children(workspace_tools.into_iter().map(|t| rail_btn(t, cx)))
            .test_support()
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
                    .child(body),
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
            self.active_session.map(|sid| self.sftp_drawer_session(sid)),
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
                    .child(tr(
                        lang,
                        "Loading remote directory…",
                        "正在加载远程目录…",
                    )),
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
                list = list.child(
                    div().w_full().min_w_0().text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(lang,
                            "SFTP and SCP were both unavailable. SCP requires an existing scp command and a compatible shell; no server packages are installed automatically.",
                            "SFTP 和 SCP 均不可用。SCP 需要主机已有 scp 命令和兼容的 Shell；不会自动安装服务。")),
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
        let accent_line = palette.accent_line;
        v_flex()
            .id("sftp-transfer-drop")
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .rounded(palette.radius_control())
            .when(can_transfer && !workspace, |element| {
                element
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.bg(hover_bg).border_1().border_color(accent_line)
                    })
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                        this.drop_sftp_upload(sid, &drop_directory, paths.paths().to_vec(), cx);
                    }))
            })
            .child(self.render_sftp_controls(sid, st, can_transfer, workspace, cx))
            .child(self.render_sftp_table_header(sid, &st.browser, columns, panel_width, cx))
            .child(list)
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    // Remote Host Monitor Drawer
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
            _ if mon.samples.is_empty() => (tr(lang, "Waiting", "采样中"), StatusChip::Neutral),
            _ => (tr(lang, "Live", "实时"), StatusChip::Ok),
        };

        let status_bar = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_1))
            .child(status_chip(status_label, status_tone, &palette))
            .child(
                Button::new("monitor-refresh-btn")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .tooltip(tr(lang, "Refresh Metrics", "刷新指标"))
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
                let (cpu, mem_used, mem_total, disk, load, rx, tx) = match latest {
                    Some(m) => (
                        m.cpu_percent,
                        m.mem_used_mib,
                        m.mem_total_mib,
                        m.disk_used_percent,
                        m.load_1m,
                        m.net_rx_bytes_per_sec,
                        m.net_tx_bytes_per_sec,
                    ),
                    None => (0.0, 0, 0, 0.0, 0.0, 0, 0),
                };
                let mem_pct = if mem_total > 0 {
                    (mem_used as f32 / mem_total as f32 * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };

                // Unified recessed sub-card style for all 4 telemetry blocks (no nested shadows).
                let sub_card = || {
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_2)
                        .border_1()
                        .border_color(palette.border_hairline)
                };
                let gauge = |label: &str, value_str: String, pct: f32| {
                    let tone = if pct >= 90.0 {
                        ProgressTone::Error
                    } else {
                        ProgressTone::Default
                    };
                    sub_card()
                        .gap(px(SPACE_1))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(SPACE_2))
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_secondary)
                                        .child(label.to_string()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_primary)
                                        .child(value_str),
                                ),
                        )
                        .child(progress_bar(pct / 100.0, tone, &palette))
                };

                let sparkline: AnyElement = if samples.is_empty() {
                    h_flex()
                        .h(px(38.0))
                        .w_full()
                        .items_center()
                        .justify_center()
                        .px(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_2)
                        .border_1()
                        .border_color(palette.border_hairline)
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
                        .h(px(38.0))
                        .w_full()
                        .overflow_hidden()
                        .items_end()
                        .gap(px(2.0))
                        .p(px(SPACE_1))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_2)
                        .border_1()
                        .border_color(palette.border_hairline)
                        .children(samples.iter().rev().take(30).rev().map(|s| {
                            let h = (s.cpu_percent / 100.0).clamp(0.08, 1.0);
                            div()
                                .flex_1()
                                .h(relative(h))
                                .rounded(palette.radius_indicator())
                                .bg(palette.info_dot)
                        }))
                        .into_any_element()
                };

                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(gauge(
                        &format!("CPU · {}", tr(lang, "load", "负载")),
                        format!("{cpu:.1}% · {load:.2}"),
                        cpu,
                    ))
                    .child(sparkline)
                    .child(self.render_accelerators(&mon.accelerators, cx))
                    .child(gauge(
                        tr(lang, "Memory", "内存"),
                        format!("{mem_used} / {mem_total} MiB · {mem_pct:.0}%"),
                        mem_pct,
                    ))
                    .child(gauge(
                        tr(lang, "Root Disk (/)", "根磁盘 (/)"),
                        format!("{disk:.0}%"),
                        disk,
                    ))
                    .child(
                        sub_card().child(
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
                                        .text_color(palette.text_secondary)
                                        .child(tr(lang, "Network", "网络")),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_caption())
                                        .text_color(fg)
                                        .child(format!(
                                            "↑ {}/s ↓ {}/s",
                                            format_bytes(tx),
                                            format_bytes(rx)
                                        )),
                                ),
                        ),
                    )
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

        let mut list =
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.0))
                .when(in_hub && !live_ssh.is_empty(), |list| {
                    list.child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(live_ssh.into_iter().map(|meta| {
                                let id = meta.id;
                                let button = Button::new(SharedString::from(format!(
                                    "hub-tunnel-session-{id}"
                                )))
                                .small()
                                .label(meta.title)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.home_tunnel_session = Some(id);
                                    cx.notify();
                                }));
                                if sid == Some(id) {
                                    button.secondary()
                                } else {
                                    button.ghost()
                                }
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
                        "No saved tunnel rules yet. Create a Local (-L) forward below.",
                        "暂无已保存隧道规则，可在下方创建本地转发 (-L)。",
                    )),
            );
        } else {
            for rule in rules {
                let rid = rule.meta.id;
                let stats = sid
                    .and_then(|sid| self.session_drawers.get(&sid))
                    .map(|st| st.tunnel_manager.stats(rid));
                let running = stats.as_ref().is_some_and(|s| s.running);
                let summary = match &rule.direction {
                    TunnelDirection::Local {
                        bind_host,
                        bind_port,
                        remote_host,
                        remote_port,
                    } => format!("-L {bind_host}:{bind_port} → {remote_host}:{remote_port}"),
                    TunnelDirection::Remote {
                        bind_host,
                        bind_port,
                        local_host,
                        local_port,
                    } => format!("-R {bind_host}:{bind_port} → {local_host}:{local_port}"),
                    TunnelDirection::Dynamic {
                        bind_host,
                        bind_port,
                    } => format!("-D {bind_host}:{bind_port} (SOCKS5)"),
                };
                let rule_clone = rule.clone();
                let conn_c = conn_opt.clone();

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
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap(px(4.0))
                                        .items_center()
                                        .child(
                                            small_switch(SharedString::from(format!(
                                                "tun-sw-{rid}"
                                            )))
                                            .checked(running)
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
                                                        if let Some(st) =
                                                            sid.and_then(|sid| this.session_drawers.get(&sid))
                                                        {
                                                            let tm = Arc::clone(&st.tunnel_manager);
                                                            let r = rule_clone.clone();
                                                            let rt = this.tokio_handle.clone();
                                                            let task = this.tokio_handle.spawn(async move {
                                                                tm.start_tunnel(&r, conn, &rt).await
                                                            });
                                                            cx.spawn(async move |this, cx| {
                                                                let res = task.await;
                                                                let _ = this.update(cx, |this, cx| {
                                                                    if let Ok(Err(e)) = res {
                                                                        this.toast_message = Some(format!(
                                                                            "{}: {e}",
                                                                            tr(
                                                                                this.lang(),
                                                                                "Tunnel failed",
                                                                                "隧道启动失败"
                                                                            )
                                                                        ));
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            })
                                                            .detach();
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
                                                                    if let Some(st) = sid.and_then(|sid| {
                                                                        this.session_drawers.get(&sid)
                                                                    }) {
                                                                        st.tunnel_manager
                                                                            .stop_tunnel(rid);
                                                                    }
                                                                    if let Err(e) =
                                                                        this.vault.delete_tunnel(rid)
                                                                    {
                                                                        this.toast_message = Some(format!(
                                                                            "{}: {e}",
                                                                            tr(
                                                                                this.lang(),
                                                                                "Failed to delete tunnel",
                                                                                "删除隧道失败"
                                                                            )
                                                                        ));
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

        v_flex().w_full().min_w_0().gap(px(10.0)).child(list).when(
            self.vault.status() == VaultStatus::Unlocked,
            |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(border)
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr(lang, "Quick Local Forward (-L)", "快速本地转发 (-L)")),
                        )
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
                                .child(small_input(&self.tunnel_name_input)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(
                                    v_flex()
                                        .w(px(84.0))
                                        .flex_shrink_0()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(palette.font_micro())
                                                .text_color(muted)
                                                .child(tr(lang, "Local Port", "本地端口")),
                                        )
                                        .child(small_input(&self.tunnel_local_port_input)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(palette.font_micro())
                                                .text_color(muted)
                                                .child(tr(lang, "Remote Address", "远程地址")),
                                        )
                                        .child(small_input(&self.tunnel_remote_addr_input)),
                                ),
                        )
                        .child(
                            Button::new("tun-add-btn")
                                .primary()
                                .small()
                                .w_full()
                                .label(tr(lang, "Save Tunnel Rule", "保存规则"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let name =
                                        this.tunnel_name_input.read(cx).value().trim().to_string();
                                    let lport: u16 = this
                                        .tunnel_local_port_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse()
                                        .unwrap_or(0);
                                    let remote = this
                                        .tunnel_remote_addr_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_string();
                                    let (rhost, rport) = match remote.rsplit_once(':') {
                                        Some((h, p)) => {
                                            (h.to_string(), p.parse::<u16>().unwrap_or(0))
                                        }
                                        None => (remote, 0),
                                    };
                                    if name.is_empty()
                                        || lport == 0
                                        || rhost.is_empty()
                                        || rport == 0
                                    {
                                        this.toast_message = Some(
                                            tr(
                                                this.lang(),
                                                "Enter name, local port, and remote host:port.",
                                                "请输入名称、本地端口与远程 host:port。",
                                            )
                                            .to_string(),
                                        );
                                        cx.notify();
                                        return;
                                    }
                                    let rule = TunnelRule {
                                        meta: VaultRecordMeta::new(Uuid::nil()),
                                        name,
                                        host_id: Uuid::nil(),
                                        direction: TunnelDirection::Local {
                                            bind_host: "127.0.0.1".to_string(),
                                            bind_port: lport,
                                            remote_host: rhost,
                                            remote_port: rport,
                                        },
                                        auto_start: false,
                                    };
                                    if let Err(e) = this.vault.save_tunnel(rule) {
                                        this.toast_message = Some(format!(
                                            "{}: {e}",
                                            tr(
                                                this.lang(),
                                                "Failed to save tunnel",
                                                "保存隧道失败"
                                            )
                                        ));
                                    } else {
                                        this.tunnel_name_input.update(cx, |s, cx| {
                                            s.set_value(String::new(), window, cx)
                                        });
                                        this.tunnel_local_port_input.update(cx, |s, cx| {
                                            s.set_value(String::new(), window, cx)
                                        });
                                        this.tunnel_remote_addr_input.update(cx, |s, cx| {
                                            s.set_value(String::new(), window, cx)
                                        });
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            },
        )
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

        let rec_dir = self.recordings_directory.clone();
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

        let rec_shortcut = crate::actions::shortcut_label("⌘⇧R", "Ctrl+Shift+R");
        let mut list = v_flex().w_full().min_w_0().gap(px(6.0));
        if files.is_empty() {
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
            for path in files.into_iter().take(20) {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("recording.cast")
                    .to_string();
                let size_label = std::fs::metadata(&path)
                    .map(|m| format_bytes(m.len()))
                    .unwrap_or_default();
                let p_play = path.clone();
                let p_del = path.clone();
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
                                                cx.spawn(async move |this, cx| {
                                                    if answer.await.ok() != Some(true) {
                                                        return;
                                                    }
                                                    let result = std::fs::remove_file(&path);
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
                        format!("{} ({rec_shortcut})", tr(lang, "Stop Recording", "停止录制"))
                    } else {
                        format!("{} ({rec_shortcut})", tr(lang, "Start Recording", "开始录制"))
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
    let snapshot = session.engine().snapshot(false);
    let cursor_row = snapshot
        .cursor
        .row
        .min(snapshot.cells.len().saturating_sub(1));
    for offset in 0..=2 {
        let Some(row_idx) = cursor_row.checked_sub(offset) else {
            break;
        };
        let Some(row) = snapshot.cells.get(row_idx) else {
            continue;
        };
        let line: String = row.iter().map(|cell| cell.c).collect();
        if let Some(path) = extract_cwd_from_prompt_line(&line, remote_home) {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod cwd_tracking_tests {
    use super::{extract_cwd_from_prompt_line, extract_cwd_from_title, normalize_remote_path};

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
