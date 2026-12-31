mod adb_sessions;
mod ai_panel;
mod android;
mod command_control;
mod credential_fill;
mod drawers;
pub(crate) mod editor_window;
mod external_links;
#[cfg(any(windows, target_os = "macos"))]
mod external_tools;
mod file_transfers;
mod file_workspace;
mod history_services;
mod home_hub;
mod home_omnibox;
mod home_page;
mod home_telemetry;
mod host_color;
mod host_editor;
mod host_import;
mod host_inventory;
mod host_os_icon;
mod input_tools;
mod inventory_batch;
mod library_ui;
mod modals;
mod notes;
mod quick_connect;
mod recent_page;
mod remote_editor;
mod remote_ops;
mod session_activity;
mod session_tabs;
mod sftp_auto_refresh;
mod sftp_browser;
mod sidebar;
mod snippets;
mod ssh_sessions;
mod statusbar;
mod titlebar;
mod tmux;
mod vault_password;
mod vault_views;
mod workspaces;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::Placement;
use gpui_kit::base::dock::{DockAreaRenderer, DockContext, TabGroupContext, TabGroupRenderer};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::dock::{
    DockArea, DockPlacement, DockSkin, InsertTarget, PaneNode, PaneRef, PanelHandle, PanelId,
};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, ThemeMode, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppSettings, AuthMethod, AuthPromptKind, AuthPromptRequest, AuthPromptResponse, CoreError,
    CoreResult, DesktopSessionHandle, DesktopTransport, HostKeyChallenge, HostKeyDecision, HostOs,
    HostProfile, ProtocolConfig, ProxyJumpSpec, SessionDestination, SessionEvent, SessionId,
    SessionKind, SessionMetadata, SessionRegistry, SessionState, SettingsEvent, SettingsStore,
    SidebarMode, SshHostConfig, SyncStatus, TerminalSize, TerminalTransport, VaultEvent,
    VaultStatus,
};
use pipit_desktop::{RdpCertVerifier, RdpServerCert, RdpSession, VncSession};
use pipit_terminal::{HighlightMatcher, TerminalSession};
use pipit_terminal_gpui::{BroadcastTargets, LinkTarget};
use pipit_transport::{
    AuthPromptCallback, HostKeyChallengeCallback, HostKeyStore, LocalPtyConfig, LocalPtyTransport,
    SerialTransport, SftpEntry, SftpService, SshConnectOptions, SshConnectionHandle, SshFailure,
    SshProgress, SshRoute, StoredHostKey, TelnetTransport, TransferManager, inline_jump,
};
use pipit_ui_controls::Button;
use pipit_vault::{PreparedVaultUnlock, VaultResult, VaultService, VaultUnlockAttempt};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::oneshot;
use tracing::error;
use uuid::Uuid;

use crate::actions::{
    CloseTab, CycleSidebarMode, CycleTheme, FillCredential, FocusHostsHome, NewGroup, NewHost,
    NewTab, OpenSettings, OpenSyncSettings, QuickConnect, Quit, SplitDown, SplitRight,
    ToggleAppearance, ToggleAssistant, ToggleBroadcast, ToggleCommandPalette, ToggleRecording,
    ToggleSearch, ToggleSftpDrawer, ToggleSidebar, ToggleVaultLock, ZoomIn, ZoomOut, ZoomReset,
};
use crate::design_tokens::{
    HOSTS_HUB_NAV_WIDTH_PX, RIGHT_INSPECTOR_MAX_WIDTH_PX, RIGHT_INSPECTOR_MIN_WIDTH_PX,
    RIGHT_UTILITY_RAIL_WIDTH_PX,
};
use crate::i18n::tr;
use crate::motion::{self, PresenceKind};
use crate::session_panel::{SessionPanel, SessionPanelEvent};
use crate::settings_window::{SettingsSection, SettingsWindow};
use crate::smooth_scroll::CaptureScrollActivity;
use crate::themes::ThemeRegistry;
use crate::ui_kit::{ConfirmAction, ConfirmTone};
use crate::ui_theme::UiSemanticPalette;
use crate::vault_bridge::VaultHostKeyStore;

use self::credential_fill::CredentialFillSource;
use self::drawers::{DrawerTab, RightRailTool, SessionDrawerState, TunnelFormMode};
use self::home_page::{HomeGroupFilter, HostSort};
use self::vault_password::VaultPasswordEntry;

/// Build the localized native application menu bar shared by app startup and live language switches.
pub fn build_app_menus(
    lang: pipit_core::ResolvedLanguage,
    workspace_lock_enabled: bool,
) -> Vec<Menu> {
    let mut app_items = vec![
        MenuItem::action(tr(lang, "Settings…", "偏好设置…"), OpenSettings),
        MenuItem::separator(),
    ];
    if workspace_lock_enabled {
        app_items.push(MenuItem::action(
            tr(lang, "Lock / Unlock Workspace", "锁定 / 解锁工作台"),
            ToggleVaultLock,
        ));
    }
    app_items.extend([
        MenuItem::action(
            tr(lang, "Cloud Sync Settings…", "云同步设置…"),
            OpenSyncSettings,
        ),
        MenuItem::action(
            tr(
                lang,
                "Toggle Light / Dark Appearance",
                "切换浅色 / 深色外观",
            ),
            ToggleAppearance,
        ),
        MenuItem::action(tr(lang, "Cycle Theme", "切换下一个主题"), CycleTheme),
        MenuItem::separator(),
        MenuItem::action(tr(lang, "Quit PipitTerm", "退出 PipitTerm"), Quit),
    ]);

    vec![
        Menu {
            name: "PipitTerm".into(),
            items: app_items,
            disabled: false,
        },
        Menu {
            name: tr(lang, "Shell", "终端").into(),
            items: vec![
                MenuItem::action(tr(lang, "Quick Connect…", "快速连接…"), QuickConnect),
                MenuItem::action(
                    tr(lang, "Command Palette…", "命令面板…"),
                    ToggleCommandPalette,
                ),
                MenuItem::action(tr(lang, "Fill Credential…", "填充凭据…"), FillCredential),
                MenuItem::action(
                    tr(lang, "Open Remote Files", "打开远程文件"),
                    ToggleSftpDrawer,
                ),
                MenuItem::action(
                    tr(lang, "Toggle AI Assistant", "显示 / 隐藏 AI 助手"),
                    ToggleAssistant,
                ),
                MenuItem::action(
                    tr(lang, "Start / Stop Recording", "开始 / 停止会话录制"),
                    ToggleRecording,
                ),
                MenuItem::separator(),
                MenuItem::action(tr(lang, "New Local Tab", "新建本地标签页"), NewTab),
                MenuItem::action(tr(lang, "Split Right", "向右分屏"), SplitRight),
                MenuItem::action(tr(lang, "Split Down", "向下分屏"), SplitDown),
                MenuItem::separator(),
                MenuItem::action(tr(lang, "New Host…", "新建主机…"), NewHost),
                MenuItem::action(tr(lang, "New Host Group…", "新建主机分组…"), NewGroup),
                MenuItem::separator(),
                MenuItem::action(tr(lang, "Close Tab", "关闭标签页"), CloseTab),
            ],
            disabled: false,
        },
        Menu {
            name: tr(lang, "View", "视图").into(),
            items: vec![
                MenuItem::action(tr(lang, "Hosts Home", "主机首页"), FocusHostsHome),
                MenuItem::action(
                    tr(lang, "Toggle Left Panel", "显示 / 隐藏左侧面板"),
                    ToggleSidebar,
                ),
                MenuItem::action(tr(lang, "Sync Input Group", "同步输入组"), ToggleBroadcast),
                MenuItem::action(tr(lang, "Find in Terminal", "终端内查找"), ToggleSearch),
                MenuItem::separator(),
                MenuItem::action(tr(lang, "Zoom In", "放大字号"), ZoomIn),
                MenuItem::action(tr(lang, "Zoom Out", "缩小字号"), ZoomOut),
                MenuItem::action(tr(lang, "Reset Zoom", "重置字号"), ZoomReset),
            ],
            disabled: false,
        },
    ]
}

/// Floating preview painted by GPUI at the pointer during an in-window drag.
pub(super) struct DragPreview {
    label: SharedString,
    width: f32,
}

impl DragPreview {
    pub(super) fn new(label: impl Into<SharedString>) -> Self {
        let label = label.into();
        let display_units: f32 = label
            .chars()
            .map(|ch| if ch.is_ascii() { 1.0 } else { 1.85 })
            .sum();
        let width = (display_units * 8.0 + 52.0).clamp(128.0, 264.0);
        Self { label, width }
    }
}

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let shadow_color =
            Hsla::from(rgb(0x000000)).opacity(if palette.is_dark { 0.45 } else { 0.16 });
        h_flex()
            .id("drag-preview")
            .aria_label(self.label.clone())
            .items_center()
            .gap(px(8.0))
            .w(px(self.width))
            .h(palette.style.control_h_primary())
            .px(px(12.0))
            .overflow_hidden()
            .rounded(palette.radius_control())
            .border_1()
            .border_color(palette.accent_line)
            .bg(palette.popover)
            .text_color(palette.text_primary)
            .text_size(palette.font_item())
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_grabbing()
            .shadow(vec![
                BoxShadow::new(px(0.0), px(7.0), shadow_color).blur_radius(px(16.0)),
            ])
            .child(
                div()
                    .w(px(3.0))
                    .h(px(16.0))
                    .flex_shrink_0()
                    .rounded(palette.radius_indicator())
                    .bg(palette.accent),
            )
            .child(
                div()
                    .id("drag-preview-label")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(self.label.clone()),
            )
            .test_support()
    }
}

struct TablessDockSkin(Rc<DockSkin>);

impl DockAreaRenderer for TablessDockSkin {
    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(TablessTabGroupRenderer)
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.0.render_dock(dock, content, window, cx)
    }
}

struct TablessTabGroupRenderer;

impl TabGroupRenderer for TablessTabGroupRenderer {
    fn render_tab_bar(&self, _: &TabGroupContext, _: &mut Window, _: &mut App) -> AnyElement {
        gpui_kit::Empty.into_any_element()
    }
}

/// A top-level workspace tab that owns an independent split-pane `DockArea`.
pub(crate) struct SessionTab {
    pub(crate) id: SessionId,
    pub(crate) dock_area: Entity<DockArea>,
    pub(crate) sessions: Vec<SessionId>,
    pub(crate) active_session: SessionId,
}

/// Top-level active workspace view orthogonal to `DockArea` session ownership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveWorkspaceView {
    HostsHome,
    Session(SessionId),
    Settings,
}

/// Result of a foreground Vault authentication attempt.
pub(crate) enum VaultAuthOutcome {
    /// A cold unlock that must still be committed through `complete_unlock`.
    Prepared(PreparedVaultUnlock),
    /// A UI-only unlock whose password or biometric was verified without
    /// replacing the already unlocked Vault state.
    UiUnlockVerified,
}

/// Messages sent from background Tokio tasks to the foreground GPUI `AppShell`.
pub(crate) enum ShellAsyncMessage {
    HostTelemetryChanged,
    LocalDirectoryLoaded {
        request_id: u64,
        path: std::path::PathBuf,
        result: Result<Vec<file_workspace::LocalEntry>, String>,
    },
    LegacyRecordingsLoaded {
        generation: u64,
        entries: Vec<drawers::LegacyRecordingEntry>,
    },
    AiReply(ai_panel::ReplyFrame),
    AiTitle(ai_panel::TitleFrame),
    AiToolReviewed(ai_panel::ToolReviewFrame),
    AiToolFinished(ai_panel::ToolExecutionFrame),
    VaultPasswordChecked {
        attempt: VaultUnlockAttempt,
        entry: VaultPasswordEntry,
        result: VaultResult<VaultAuthOutcome>,
    },
    HostKeyChallenge {
        source: ssh_sessions::PromptSource,
        challenge: HostKeyChallenge,
        reply: oneshot::Sender<HostKeyDecision>,
    },
    AuthPrompt {
        source: ssh_sessions::PromptSource,
        request: AuthPromptRequest,
        reply: oneshot::Sender<Option<AuthPromptResponse>>,
    },
    SshLive(ssh_sessions::SshEvent),
    #[cfg(any(windows, target_os = "macos"))]
    ExternalTool(external_tools::ExternalToolEvent),
    SshTestProgress(SshProgress),
    SshTestFinished {
        test_id: Uuid,
        result: Result<(), SshFailure>,
    },
    HostOsDetected {
        profile_id: Uuid,
        address: String,
        system: Option<HostOs>,
    },
    TelnetConnected {
        title: String,
        group: Option<String>,
        destination: SessionDestination,
        transport: Arc<TelnetTransport>,
        initial_size: TerminalSize,
        workspace_slot: Option<SessionId>,
    },
    TelnetFailed {
        workspace_slot: Option<SessionId>,
        error: String,
    },
    OpenWorkspacePane(SessionId),
    SftpDirLoaded {
        session_id: SessionId,
        request_id: u64,
        sftp: Arc<SftpService>,
        entries: Vec<SftpEntry>,
        remote_home: Option<String>,
        resolved_path: Option<String>,
    },
    SftpError {
        session_id: SessionId,
        request_id: u64,
        error: String,
    },
    SftpAutoRefreshLoaded {
        session_id: SessionId,
        request_id: Uuid,
        result: Result<Vec<SftpEntry>, String>,
    },
    SftpSilentRefreshLoaded {
        session_id: SessionId,
        request_id: Uuid,
        directory: String,
        result: Option<Vec<SftpEntry>>,
    },
    TerminalTransferOffer(SessionId, pipit_terminal::zmodem::Offer),
    TmuxLayout(SessionId, pipit_transport::tmux::TmuxSnapshot),
    RemoteEditor(remote_editor::EditorEvent),
    #[allow(dead_code)]
    SyncStatusChanged(SyncStatus),
}

/// Captured trigger button bounds so status bar popups open directly above them.
#[derive(Default)]
pub(crate) struct StatusBarAnchors {
    pub(crate) encoding: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub(crate) theme: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub(crate) font_size: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
}

/// Active context menu displayed at a mouse position or anchored to a trigger button.
#[derive(Debug, Clone)]
pub(crate) enum ActiveContextMenu {
    Terminal {
        session_id: SessionId,
        position: Point<Pixels>,
        block_id: Option<u64>,
    },
    ActionLink {
        session_id: SessionId,
        position: Point<Pixels>,
        target: LinkTarget,
    },
    Host {
        host: Box<HostProfile>,
        position: Point<Pixels>,
    },
    HostGroup {
        group_id: Uuid,
        position: Point<Pixels>,
    },
    SessionTab {
        session_id: SessionId,
        position: Point<Pixels>,
    },
    SnippetFolder {
        folder_id: Option<Uuid>,
        position: Point<Pixels>,
    },
    NoteFolder {
        folder_id: Option<Uuid>,
        position: Point<Pixels>,
    },
    SnippetItem {
        snippet_id: Uuid,
        favorite: bool,
        line_by_line: bool,
        position: Point<Pixels>,
    },
    NoteItem {
        note_id: Uuid,
        pinned: bool,
        position: Point<Pixels>,
    },
    Encoding {
        session_id: SessionId,
        position: Point<Pixels>,
        anchor: Option<Bounds<Pixels>>,
    },
    Theme {
        position: Point<Pixels>,
        anchor: Option<Bounds<Pixels>>,
    },
    FontSize {
        position: Point<Pixels>,
        anchor: Option<Bounds<Pixels>>,
    },
    LocalEntry {
        entry: file_workspace::LocalEntry,
        position: Point<Pixels>,
        upload: bool,
    },
    SftpEntry {
        session_id: SessionId,
        entry: SftpEntry,
        position: Point<Pixels>,
    },
    SftpBlank {
        session_id: SessionId,
        directory: String,
        position: Point<Pixels>,
    },
    #[allow(dead_code)]
    WorkspaceTools { position: Point<Pixels> },
}

/// Active modal dialog overlay displayed on top of `AppShell`.
pub(crate) enum ActiveModal {
    ExternalLink(pipit_core::ExternalConnection),
    #[cfg(any(windows, target_os = "macos"))]
    ExternalTool(Uuid),
    Android,
    RemoteConfirmation,
    VaultSetup {
        password_input: Entity<InputState>,
        confirm_input: Entity<InputState>,
        error: Option<String>,
        _subs: [Subscription; 2],
    },
    QuickConnect {
        query_input: Entity<InputState>,
        temporary: bool,
        open_files: bool,
        selected: Option<pipit_core::QuickConnectTarget>,
        previous_focus: Option<FocusHandle>,
        _sub: Subscription,
    },
    CredentialFill {
        session_id: SessionId,
        selected: Option<CredentialFillSource>,
    },
    HostEditor(Box<host_editor::HostEditor>),
    HostImport(Box<host_import::HostImportModal>),
    RemoteEditor(Uuid),
    FileConflict {
        job: Box<pipit_transport::TransferJob>,
        all: bool,
    },
    SftpPermissions {
        session_id: SessionId,
        entry: SftpEntry,
        mode: u32,
        mode_input: Entity<InputState>,
        _sub: Subscription,
    },
    Diagnostics(String),
    WorkspaceName {
        existing: Option<Uuid>,
        input: Entity<InputState>,
    },
    RepairWorkspacePane(SessionId),
    LegacyMosh(Box<HostProfile>),
    CommandPalette {
        query_input: Entity<InputState>,
        _sub: Subscription,
    },
    SessionHistoryPreferences,
    RecordingConsent {
        session: Option<SessionId>,
        host: Option<Uuid>,
    },
    HistoryCleanup {
        selector: pipit_vault::HistoryDelete,
        include_recordings: bool,
    },
    GroupEditor {
        name_input: Entity<InputState>,
        parent_id: Option<Uuid>,
        group_id: Option<Uuid>,
        error: Option<String>,
    },
    ConfirmDeleteGroup {
        group_id: Uuid,
        group_name: String,
    },
    MoveHosts {
        ids: Vec<Uuid>,
    },
    SyncGroup {
        members: HashSet<SessionId>,
    },
    TabColor {
        session_id: SessionId,
    },
    ConfirmDeleteHost {
        host_id: Uuid,
        host_name: String,
    },
    ConfirmPrompt {
        action: ConfirmAction,
        reply: Option<oneshot::Sender<bool>>,
    },
    HostKeyChallenge {
        source: ssh_sessions::PromptSource,
        challenge: HostKeyChallenge,
        reply: Option<oneshot::Sender<HostKeyDecision>>,
        resume_editor: Option<Box<host_editor::HostEditor>>,
        error: Option<String>,
    },
    AuthPrompt {
        source: ssh_sessions::PromptSource,
        request: AuthPromptRequest,
        secret_input: Entity<InputState>,
        reply: Option<oneshot::Sender<Option<AuthPromptResponse>>>,
        resume_editor: Option<Box<host_editor::HostEditor>>,
    },
    MultilinePasteConfirm {
        session_id: SessionId,
        text: String,
        line_count: usize,
    },
    SnippetLinesConfirm {
        request: Option<pipit_terminal_gpui::SnippetExpansionRequest>,
        text: pipit_core::SecretText,
        draft_targets: Vec<(SessionId, std::sync::Weak<TerminalSession>)>,
        draft_source: Option<(uuid::Uuid, u64)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum McpRuntimeStatus {
    #[default]
    Stopped,
    WaitingForVault,
    Listening {
        http_port: Option<u16>,
        ipc_active: bool,
    },
    PortInUse(u16),
    Error(String),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct McpRuntimeSnapshot {
    pub status: McpRuntimeStatus,
    pub token: String,
    pub pending_approvals: usize,
}

pub(crate) struct WorkspaceServices {
    transfers: Arc<TransferManager>,
    shell: WeakEntity<AppShell>,
    window: AnyWindowHandle,
    mcp_snapshot: Arc<RwLock<McpRuntimeSnapshot>>,
    _vault_idle_lock: Task<()>,
}

impl Global for WorkspaceServices {}

pub(crate) fn mcp_runtime_snapshot(cx: &App) -> McpRuntimeSnapshot {
    WorkspaceServices::mcp_runtime_snapshot(cx)
}

pub(crate) fn regenerate_mcp_token(cx: &mut App) {
    WorkspaceServices::regenerate_mcp_token(cx)
}

impl WorkspaceServices {
    pub(crate) fn mcp_runtime_snapshot(cx: &App) -> McpRuntimeSnapshot {
        cx.try_global::<Self>()
            .map(|services| services.mcp_snapshot.read().clone())
            .unwrap_or_default()
    }

    pub(super) fn set_mcp_runtime_snapshot(snapshot: McpRuntimeSnapshot, cx: &App) {
        if let Some(services) = cx.try_global::<Self>() {
            *services.mcp_snapshot.write() = snapshot;
        }
    }

    pub(crate) fn regenerate_mcp_token(cx: &mut App) {
        let Some((shell, window_handle)) = cx
            .try_global::<Self>()
            .map(|services| (services.shell.clone(), services.window))
        else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, window, cx| {
            if let Some(view) = shell.upgrade() {
                view.update(cx, |shell, cx| {
                    shell.regenerate_mcp_token(window, cx);
                });
            }
        });
    }

    pub(crate) fn has_attached_shell(cx: &App) -> bool {
        cx.try_global::<Self>()
            .and_then(|services| services.shell.upgrade())
            .is_some()
    }

    /// Hide the attached workspace behind its unlock screen without locking
    /// the Vault service or interrupting MCP/background work.
    pub(crate) fn lock_ui_in_window(window: &mut Window, cx: &mut App) {
        let Some(shell) = cx
            .try_global::<Self>()
            .map(|services| services.shell.clone())
        else {
            return;
        };
        if let Some(view) = shell.upgrade() {
            view.update(cx, |shell, cx| {
                shell.lock_ui(window, cx);
            });
        }
    }

    pub(crate) fn lock_ui(cx: &mut App) {
        let Some(window_handle) = cx.try_global::<Self>().map(|services| services.window) else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, window, cx| {
            Self::lock_ui_in_window(window, cx);
        });
    }

    pub(crate) fn open_settings_tab(section: SettingsSection, cx: &mut App) {
        let Some((shell, window_handle)) = cx
            .try_global::<Self>()
            .map(|services| (services.shell.clone(), services.window))
        else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, window, cx| {
            if let Some(view) = shell.upgrade() {
                view.update(cx, |shell, cx| {
                    shell.open_settings_tab(section, window, cx);
                });
            }
            window.activate_window();
        });
    }

    pub(crate) fn open_vault_setup_modal(cx: &mut App) {
        let Some((shell, window_handle)) = cx
            .try_global::<Self>()
            .map(|services| (services.shell.clone(), services.window))
        else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, window, cx| {
            if let Some(view) = shell.upgrade() {
                view.update(cx, |shell, cx| {
                    if shell.vault.status() == VaultStatus::Uninitialized {
                        shell.open_vault_modal(window, cx);
                    }
                });
            }
        });
    }

    pub(super) fn open_connection_logs(cx: &mut App) {
        let Some((shell, window_handle)) = cx
            .try_global::<Self>()
            .map(|services| (services.shell.clone(), services.window))
        else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, window, cx| {
            if let Some(view) = shell.upgrade() {
                view.update(cx, |shell, cx| {
                    shell.activity.show_logs();
                    shell.active_right_tool = Some(drawers::RightRailTool::Sessions);
                    cx.notify();
                });
            }
            window.activate_window();
        });
    }

    pub(crate) fn refresh_remote_directory(session: SessionId, directory: &str, cx: &mut App) {
        let Some((shell, window_handle)) = cx
            .try_global::<Self>()
            .map(|services| (services.shell.clone(), services.window))
        else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, _, cx| {
            if let Some(view) = shell.upgrade() {
                view.update(cx, |shell, cx| {
                    shell.refresh_sftp_directory(session, directory, cx);
                });
            }
        });
    }

    fn attach_shell(
        settings: &Arc<SettingsStore>,
        vault: &Arc<VaultService>,
        runtime: &TokioHandle,
        window: &Window,
        cx: &mut Context<AppShell>,
    ) -> Arc<TransferManager> {
        let shell = cx.weak_entity();
        let window_handle = window.window_handle();
        if cx.has_global::<Self>() {
            let services = cx.global_mut::<Self>();
            services.shell = shell;
            services.window = window_handle;
            return Arc::clone(&services.transfers);
        }

        let initial_ssh = settings.snapshot().ssh_defaults.clone();
        let transfers = Arc::new(TransferManager::open_with_options(
            settings.path().with_file_name("transfers.json"),
            initial_ssh.clamped_max_concurrent_uploads() as usize,
            initial_ssh.sftp_directory_archive_mode,
            runtime.clone(),
        ));

        for wake in [false, true] {
            let vault = Arc::clone(vault);
            let settings = Arc::clone(settings);
            let lock = move |cx: &mut App| {
                let vault_security = settings.snapshot().vault_security.clone();
                if vault_security.workspace_lock_enabled
                    && vault_security.lock_on_sleep
                    && vault.status() == VaultStatus::Unlocked
                {
                    WorkspaceServices::lock_ui(cx);
                }
            };
            if wake {
                cx.on_system_wake(lock).detach();
            } else {
                cx.on_system_sleep(lock).detach();
            }
        }

        let vault = Arc::clone(vault);
        let settings = Arc::clone(settings);
        let vault_idle_lock = cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let vault_security = settings.snapshot().vault_security.clone();
                let mins = vault_security.auto_lock_minutes;
                vault.set_idle_lock_timeout(
                    (vault_security.workspace_lock_enabled && mins > 0)
                        .then(|| Duration::from_secs(u64::from(mins) * 60)),
                );
                if vault_security.workspace_lock_enabled
                    && vault.status() == VaultStatus::Unlocked
                    && vault.idle_lock_due()
                {
                    let (already_locked, mcp_active) = cx.update(|cx| {
                        cx.try_global::<Self>()
                            .and_then(|services| services.shell.upgrade())
                            .map(|view| {
                                let shell = view.read(cx);
                                (
                                    shell.workspace_ui_locked(),
                                    shell.has_active_mcp_operations(),
                                )
                            })
                            .unwrap_or((false, false))
                    });
                    if already_locked {
                        continue;
                    }
                    if mcp_active {
                        vault.touch_activity();
                    } else {
                        cx.update(|cx| WorkspaceServices::lock_ui(cx));
                    }
                }
            }
        });
        cx.set_global(Self {
            transfers: Arc::clone(&transfers),
            shell,
            window: window_handle,
            mcp_snapshot: Arc::new(RwLock::new(McpRuntimeSnapshot::default())),
            _vault_idle_lock: vault_idle_lock,
        });
        transfers
    }
}

/// Main Motty-inspired PipitTerm workspace shell.
pub struct AppShell {
    pub(crate) registry: Arc<SessionRegistry>,
    pub(crate) vault: Arc<VaultService>,
    pub(crate) settings_store: Arc<SettingsStore>,
    pub(crate) tokio_handle: TokioHandle,
    pub(crate) settings: AppSettings,
    pub(crate) themes: Arc<RwLock<ThemeRegistry>>,
    pub(crate) sync_status: SyncStatus,
    pub(crate) highlighter: Option<Arc<HighlightMatcher>>,
    pub(crate) broadcast_targets: BroadcastTargets,
    pub(crate) paused_sync_group: HashSet<SessionId>,
    pub(crate) command_bar: input_tools::CommandBar,
    ai_panel: ai_panel::AssistantState,
    command_control: command_control::CommandControl,
    remote_views: remote_ops::RemoteViews,
    notes: notes::Notes,
    snippets: snippets::Snippets,
    snippet_index: Arc<RwLock<pipit_core::SnippetTriggerIndex>>,
    pub(crate) sidebar_mode: SidebarMode,
    pub(crate) active_view: ActiveWorkspaceView,
    pub(crate) settings_tab: Option<Entity<SettingsWindow>>,
    pub(crate) settings_tab_position: usize,
    view_before_settings: Option<ActiveWorkspaceView>,
    files: file_workspace::FileWorkspace,
    pub(crate) home_group_filter: HomeGroupFilter,
    home_group_drag_preview: Option<WeakEntity<DragPreview>>,
    home_tunnel_session: Option<SessionId>,
    home_metrics_scroll: ScrollHandle,
    home_gallery_scroll: ScrollHandle,
    host_telemetry_probes: pipit_remote_ops::HostProbeCoordinator,
    host_telemetry_tx: async_channel::Sender<ShellAsyncMessage>,
    home_host_sort: HostSort,
    pub(crate) home_focused_host: Option<Uuid>,
    home_focused_group: Option<Uuid>,
    home_group_focus_handle: FocusHandle,
    pub(crate) home_selected_hosts: HashSet<Uuid>,
    home_batch_color_open: bool,
    inventory_filters: inventory_batch::InventoryFilters,
    pub(crate) home_left_sidebar_open: bool,
    pub(crate) home_vault_password_input: Entity<InputState>,
    pub(crate) home_vault_error: Option<String>,
    pub(crate) vault_auth_attempt: Option<(VaultUnlockAttempt, VaultPasswordEntry)>,
    pub(crate) vault_lock_screen: bool,
    last_user_pointer: Option<Point<Pixels>>,
    pub(crate) brand_logo_hovered: bool,
    pub(crate) recent_host_ids: Vec<Uuid>,
    pub(crate) recent_host_times_ms: HashMap<Uuid, u64>,
    host_probes: HashSet<Uuid>,
    pub(crate) active_right_tool: Option<RightRailTool>,
    pub(crate) right_drawer_open: bool,
    pub(crate) right_drawer_tab: DrawerTab,
    pub(crate) session_drawers: HashMap<SessionId, SessionDrawerState>,
    sftp_auto_refresh_hovered: HashSet<sftp_auto_refresh::SftpRefreshSurface>,
    transfer_manager: Arc<TransferManager>,
    transfer_center: file_transfers::TransferCenter,
    remote_editors: HashMap<Uuid, remote_editor::RemoteEditor>,
    tmux_workspaces: HashMap<SessionId, tmux::TmuxWorkspace>,
    ssh_sessions: HashMap<SessionId, ssh_sessions::LiveSshSession>,
    adb_sessions: HashMap<SessionId, adb_sessions::LiveAdbSession>,
    activity: session_activity::SessionActivity,
    local_history: Arc<pipit_vault::LocalHistoryStore>,
    shared_history: Arc<RwLock<Option<pipit_core::command_history::HistorySnapshot>>>,
    recent_page: recent_page::RecentPage,
    recordings_directory: std::path::PathBuf,
    legacy_recordings: Vec<drawers::LegacyRecordingEntry>,
    legacy_recordings_loaded: bool,
    legacy_recordings_loading: bool,
    legacy_recordings_generation: u64,
    workspaces: workspaces::WorkspaceStore,
    workspace_panes: HashMap<SessionId, workspaces::RestoredPane>,
    pub(crate) tunnel_name_input: Entity<InputState>,
    tunnel_bind_host_input: Entity<InputState>,
    pub(crate) tunnel_local_port_input: Entity<InputState>,
    pub(crate) tunnel_remote_addr_input: Entity<InputState>,
    tunnel_form_mode: TunnelFormMode,
    tunnel_form_open: bool,
    tunnel_editing: Option<pipit_core::TunnelRule>,
    starting_tunnels: HashSet<(SessionId, Uuid)>,
    pub(crate) cred_name_input: Entity<InputState>,
    pub(crate) cred_user_input: Entity<InputState>,
    pub(crate) cred_secret_input: Entity<InputState>,
    pub(crate) new_cred_is_key_file: bool,
    #[allow(dead_code)]
    pub(crate) collapsed_groups: HashSet<Uuid>,
    home_search_collapsed_groups: HashSet<Uuid>,
    pub(crate) home_nav_collapsed_groups: HashSet<Uuid>,
    #[allow(dead_code)]
    pub(crate) collapsed_tab_groups: HashSet<String>,
    pub(crate) host_filter_input: Entity<InputState>,
    pub(crate) dock_area: Entity<DockArea>,
    pub(crate) session_tabs: Vec<SessionTab>,
    _dock_skin: Rc<DockSkin>,
    pub(crate) panels: HashMap<SessionId, Entity<SessionPanel>>,
    pub(crate) rename_tab: Option<session_tabs::TabRename>,
    pub(crate) active_session: Option<SessionId>,
    pub(crate) active_modal: Option<ActiveModal>,
    closing_modal: Option<ActiveModal>,
    external_links: std::collections::VecDeque<pipit_core::ExternalConnection>,
    #[cfg(any(windows, target_os = "macos"))]
    external_tools: external_tools::ExternalToolsState,
    android: Option<android::AndroidWorkspace>,
    pub(crate) active_context_menu: Option<ActiveContextMenu>,
    last_context_menu: Option<(ActiveContextMenu, usize)>,
    pub(crate) context_menu_selected: usize,
    pub(crate) status_bar_anchors: StatusBarAnchors,
    pub(crate) toast_message: Option<String>,
    toast_dismiss_task: Option<Task<()>>,
    last_toast: Option<String>,
    last_right_tool: Option<RightRailTool>,
    mcp_host_indicator_active: bool,
    mcp_host_pulse_on: bool,
    left_sftp_layout_width: Pixels,
    pub(super) sftp_resizing: Option<(f32, f32)>,
    right_inspector_width_px: f32,
    pub(super) right_inspector_resizing: Option<(f32, f32)>,
    right_inspector_layout_width: Pixels,
    pub(crate) tab_counter: usize,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) async_tx: async_channel::Sender<ShellAsyncMessage>,
    panel_subscriptions: HashMap<SessionId, Subscription>,
    _subscriptions: Vec<Subscription>,
    _background_tasks: Vec<Task<()>>,
}

impl AppShell {
    /// Returns the workspace transfer queue shared by terminal sessions and SFTP.
    pub fn transfer_manager(&self) -> Arc<TransferManager> {
        Arc::clone(&self.transfer_manager)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        registry: Arc<SessionRegistry>,
        vault: Arc<VaultService>,
        settings_store: Arc<SettingsStore>,
        themes: Arc<RwLock<ThemeRegistry>>,
        tokio_handle: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = (*settings_store.snapshot()).clone();
        if !settings.vault_security.workspace_lock_enabled && vault.status() == VaultStatus::Locked
        {
            let _ = vault.try_device_auto_unlock();
        }
        let activity = session_activity::SessionActivity::open(
            settings_store.path().with_file_name("connections.json"),
        );
        let local_history = pipit_vault::LocalHistoryStore::new(
            settings_store.path().with_file_name("local-history"),
            &vault,
        );
        local_history.configure(
            settings.session_history.save_commands,
            settings.session_history.retention(),
        );
        let shared_history = Arc::new(RwLock::new(None));
        let lang = settings.language.resolve();
        let recent_page = recent_page::RecentPage::new(lang, window, cx);
        let recordings_directory = settings_store.path().with_file_name("recordings");
        let workspaces = workspaces::WorkspaceStore::open(
            settings_store.path().with_file_name("workspaces.json"),
        );
        let transfer_manager =
            WorkspaceServices::attach_shell(&settings_store, &vault, &tokio_handle, window, cx);
        let system_is_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let resolved_theme = {
            let mut reg = themes.write();
            reg.resolve_active_theme(
                settings.appearance_mode,
                &settings.dark_theme_id,
                &settings.light_theme_id,
                system_is_dark,
            )
            .clone()
        };
        settings.palette = resolved_theme.palette.clone();
        crate::ui_theme::apply_ui_theme_from_settings(
            if resolved_theme.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            &resolved_theme,
            &settings,
            cx,
        );

        let mut dock_skin_slot = None;
        let dock_area = cx.new(|cx| {
            let skin = DockSkin::new(cx);
            dock_skin_slot = Some(skin.clone());
            DockArea::new("pipit-dock", Some(1), window, cx)
                .with_renderer(Rc::new(TablessDockSkin(skin)))
        });
        let dock_skin = dock_skin_slot.expect("DockSkin created in DockArea constructor");
        dock_skin.set_close_button_visible(true, cx);
        dock_skin.set_toggle_button_visible(false, cx);

        let focus_handle = cx.focus_handle();
        let host_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search hosts, IP or tags",
                "搜索主机、IP 或标签",
            ))
        });
        let home_vault_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Enter Master Password", "输入主密码"))
                .masked(true)
        });
        let tunnel_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Tunnel name (e.g. Postgres)",
                "隧道名称（如 Postgres）",
            ))
        });
        let tunnel_local_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("15432")
                .default_value("15432")
        });
        let tunnel_bind_host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("127.0.0.1")
                .default_value("127.0.0.1")
        });
        let tunnel_remote_addr_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("127.0.0.1:5432")
                .default_value("127.0.0.1:5432")
        });
        let cred_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Credential name", "凭据名称"))
        });
        let cred_user_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Default username (optional)",
                "默认用户名（可选）",
            ))
        });
        let cred_secret_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "Password or ~/.ssh/id_ed25519",
                    "密码或私钥路径 ~/.ssh/id_ed25519",
                ))
                .masked(true)
        });

        let mut subscriptions = Vec::new();
        if let Some(updates) = crate::settings_window::UpdatePanel::get(cx) {
            subscriptions.push(cx.observe(&updates, |_, _, cx| cx.notify()));
        }
        #[cfg(target_os = "macos")]
        {
            crate::mac_window_controls::install(window);
            subscriptions.push(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
            subscriptions.push(cx.observe_window_bounds(window, |_, _, cx| cx.notify()));
        }
        let filter_sub = cx.subscribe(&host_filter_input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.active_context_menu = None;
                this.home_search_collapsed_groups.clear();
                this.home_focused_group = None;
                cx.notify();
            }
        });
        subscriptions.push(filter_sub);
        subscriptions.push(cx.subscribe_in(
            &home_vault_password_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_vault_password(VaultPasswordEntry::Workspace, window, cx);
                }
            },
        ));

        let mut background_tasks = Vec::new();

        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this
                    .update_in(cx, |shell, window, cx| {
                        shell.tick_sftp_auto_refresh(window, cx);
                        shell.tick_mcp_approval_countdown(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // Pulse the MCP indicator while approvals, active operations, or background host
        // connections are live. In reduced-motion mode the indicator stays static.
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(550))
                    .await;
                if this
                    .update_in(cx, |shell, _window, cx| {
                        let active = shell.command_control.has_pulsing_indicator();
                        let reduced = motion::reduced_motion(shell.settings.reduce_motion, cx);
                        let next_pulse = if active && !reduced {
                            !shell.mcp_host_pulse_on
                        } else {
                            active
                        };
                        let changed = shell.mcp_host_indicator_active != active
                            || shell.mcp_host_pulse_on != next_pulse;
                        shell.mcp_host_indicator_active = active;
                        shell.mcp_host_pulse_on = next_pulse;
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        let mut uploads = transfer_manager.subscribe_uploads();
        background_tasks.push(cx.spawn(async move |this, cx| {
            loop {
                let (target, directory) = match uploads.recv().await {
                    Ok(update) => update,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if this
                    .update(cx, |shell, cx| {
                        for entry in shell.registry.list() {
                            if entry
                                .destination
                                .as_ref()
                                .is_some_and(|destination| target.matches(entry.id, destination))
                            {
                                shell.refresh_sftp_directory(entry.id, &directory, cx);
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        let mut downloads = transfer_manager.subscribe_downloads();
        background_tasks.push(cx.spawn(async move |this, cx| {
            loop {
                let directory = match downloads.recv().await {
                    Ok(directory) => directory,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if this
                    .update(cx, |shell, cx| {
                        if shell.file_workspace_visible() && shell.files.cwd == directory {
                            shell.load_local_directory(directory, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // 1. Bridge SessionRegistry broadcast events to GPUI redraws.
        let mut reg_rx = registry.subscribe();
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                let event = match reg_rx.recv().await {
                    Ok(event) => Some(event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if this
                    .update_in(cx, |shell, window, cx| {
                        if let Some(event) = &event {
                            #[cfg(any(windows, target_os = "macos"))]
                            shell.handle_external_tool_session_event(event, cx);
                            shell.activity.handle(event);
                            shell.handle_history_session_event(event, cx);
                        }
                        match event {
                            Some(SessionEvent::MetadataUpdated(meta)) => {
                                shell.follow_sftp_terminal_directory(
                                    meta.id,
                                    meta.cwd,
                                    Some(meta.title),
                                    cx,
                                );
                            }
                            Some(SessionEvent::Registered(meta))
                                if matches!(meta.state, pipit_core::SessionState::Running) =>
                            {
                                shell.record_recent_connection(&meta);
                            }
                            Some(SessionEvent::StateChanged {
                                id,
                                state: pipit_core::SessionState::Running,
                            }) => {
                                if let Some(session) = shell.registry.get(id) {
                                    shell.record_recent_connection(&session.metadata());
                                }
                            }
                            Some(SessionEvent::Closed { id }) => {
                                shell.invalidate_library_drafts(window, cx);
                                if shell.files.session() == Some(id) {
                                    shell.files.close();
                                }
                                shell.remote_views.monitors.release(id);
                                shell.cancel_ssh_attempt(id, window, cx);
                                shell.ssh_sessions.remove(&id);
                                shell.adb_sessions.remove(&id);
                                shell.workspace_panes.remove(&id);
                                shell.close_remote_editors(id, window, cx);
                                if let Some(mut drawer) = shell.session_drawers.remove(&id) {
                                    drawer.teardown();
                                }
                                shell.panels.remove(&id);
                                shell.panel_subscriptions.remove(&id);
                                shell.remove_sync_member(id, cx);
                                if shell.active_session == Some(id) {
                                    shell.active_session =
                                        shell.registry.list().first().map(|session| session.id);
                                }
                                if shell.active_view == ActiveWorkspaceView::Session(id) {
                                    shell.select_after_session_close(window, cx);
                                }
                                shell.ensure_active_drawer_ready(cx);
                            }
                            _ => {}
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // 2. Bridge VaultService broadcast events to GPUI redraws.
        let mut vault_rx = vault.subscribe();
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                let (clear_passwords, purge_probes, actual_unlocked) = match vault_rx.recv().await {
                    Ok(VaultEvent::Locked)
                    | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        (true, true, false)
                    }
                    Ok(VaultEvent::Unlocked) => (true, false, true),
                    Ok(VaultEvent::PasswordChanged) => (true, false, false),
                    Ok(_) => (false, false, false),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if this
                    .update_in(cx, |shell, window, cx| {
                        shell.reconcile_home_inventory_selection();
                        shell.refresh_snippet_index();
                        shell.local_history.refresh();
                        shell.refresh_history_sessions(cx);
                        shell.invalidate_library_drafts(window, cx);
                        if purge_probes {
                            shell.host_telemetry_probes.purge();
                        }
                        if clear_passwords {
                            shell.clear_vault_password_inputs(window, cx);
                            shell.home_vault_error = None;
                            if shell.vault.status() != VaultStatus::Unlocked {
                                shell.recent_page.lock(window, cx);
                                *shell.shared_history.write() = None;
                                for handle in shell
                                    .registry
                                    .list()
                                    .into_iter()
                                    .filter_map(|meta| shell.registry.get(meta.id))
                                {
                                    if let Some(terminal) = handle.runtime_as::<TerminalSession>() {
                                        terminal.stop_recording();
                                        terminal.invalidate_shell_input();
                                    }
                                }
                                shell.home_group_filter = HomeGroupFilter::All;
                                shell.inventory_filters = Default::default();
                                shell.home_selected_hosts.clear();
                                shell.home_focused_host = None;
                                shell.home_focused_group = None;
                                shell.home_search_collapsed_groups.clear();
                                shell.rename_tab = None;
                                shell.cancel_vault_password_attempt();
                                shell.pause_saved_ssh_attempts(cx);
                                shell.pause_adb_attempts("Workspace locked");
                                shell.command_control_lock();
                                let lang = shell.lang();
                                shell.ai_panel.clear_private_context(lang, window, cx);
                                shell.remote_views.clear_cache();
                                shell.command_bar = input_tools::CommandBar::new(window, cx);
                                let notes_open = shell.notes.library;
                                let snippets_open = shell.snippets.library;
                                shell.notes = notes::Notes::new(lang, window, cx);
                                shell.snippets = snippets::Snippets::new(lang, window, cx);
                                shell.notes.library = notes_open;
                                shell.snippets.library = snippets_open;
                                shell.vault_lock_screen = shell
                                    .settings_store
                                    .snapshot()
                                    .vault_security
                                    .workspace_lock_enabled;
                                editor_window::EditorWindowManager::set_locked(true, cx);
                                shell.set_terminal_snippet_access(false, cx);
                                shell.toast_message = None;
                                shell.last_toast = None;
                                shell.active_context_menu = None;
                                if !matches!(
                                    shell.active_modal,
                                    Some(ActiveModal::VaultSetup { .. })
                                ) {
                                    shell.dismiss_modal(window, cx);
                                    if matches!(
                                        shell.active_modal,
                                        Some(
                                            ActiveModal::HostEditor(_) | ActiveModal::HostImport(_)
                                        )
                                    ) {
                                        shell.active_modal = None;
                                    }
                                }
                                shell.closing_modal = None;
                                shell.last_context_menu = None;
                                shell.active_right_tool = None;
                                shell.last_right_tool = None;
                                crate::ui_kit::reset_secret_input(
                                    &shell.cred_secret_input,
                                    tr(
                                        shell.lang(),
                                        "Password or ~/.ssh/id_ed25519",
                                        "密码或私钥路径 ~/.ssh/id_ed25519",
                                    ),
                                    window,
                                    cx,
                                );
                                shell.restore_workspace_focus(window, cx);
                            } else {
                                if actual_unlocked {
                                    shell.vault_lock_screen = false;
                                }
                                if shell.workspace_ui_unlocked() {
                                    editor_window::EditorWindowManager::set_locked(false, cx);
                                    shell.set_terminal_snippet_access(true, cx);
                                    shell.refresh_history_sessions(cx);
                                }
                                if shell.snippets.library {
                                    shell.show_snippets_library(cx);
                                }
                                // A fixed MCP token becomes readable again; restore the HTTP
                                // transport with the same token the user already configured.
                                shell.refresh_command_control(window, cx);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // 3. Bridge SettingsStore cross-window updates live into AppShell & open sessions.
        // Publish immutable snapshots on the GPUI executor; workers never wake a foreground task.
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                if this
                    .update_in(cx, |shell, _, cx| {
                        let next = shell.local_history.snapshot();
                        let changed = shell
                            .shared_history
                            .read()
                            .as_ref()
                            .map(|snapshot| snapshot.version())
                            != next.as_ref().map(|snapshot| snapshot.version());
                        *shell.shared_history.write() = next;
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        let managed_recordings_directory = recordings_directory.clone();
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                tick += 1;
                if tick % 10 == 1 {
                    let policy = match this.update_in(cx, |shell, _, _| {
                        if shell.vault.status() != VaultStatus::Unlocked {
                            return None;
                        }
                        Some((
                            shell.settings.session_history.clone(),
                            shell
                                .activity
                                .timeline_entries()
                                .into_iter()
                                .filter(|row| row.state.is_active())
                                .map(|row| row.attempt.id)
                                .collect::<HashSet<_>>(),
                            shell.recent_page.request_generation,
                        ))
                    }) {
                        Ok(policy) => policy,
                        Err(_) => break,
                    };
                    if let Some((policy, active, generation)) = policy {
                        let directory = managed_recordings_directory.clone();
                        let loaded = cx
                            .background_executor()
                            .spawn(async move {
                                pipit_terminal::recover_interrupted_recordings(
                                    &directory, &active,
                                )?;
                                let removed = pipit_terminal::cleanup_managed_recordings(
                                    &directory,
                                    pipit_core::now_ms().max(0) as u64,
                                    policy.recording_retention_days,
                                    u64::from(policy.recording_max_mib) * 1024 * 1024,
                                )?;
                                Ok::<_, std::io::Error>((
                                    pipit_terminal::load_recording_indexes(&directory)?,
                                    removed,
                                ))
                            })
                            .await;
                        if this
                            .update_in(cx, |shell, _, cx| {
                                if shell.vault.status() == VaultStatus::Unlocked
                                    && generation == shell.recent_page.request_generation
                                {
                                    match loaded {
                                        Ok((indexes, removed)) => {
                                            let changed = shell.recent_page.recordings != indexes;
                                            if changed {
                                                shell.recent_page.recordings = indexes;
                                            }
                                            let removed_any = !removed.is_empty();
                                            if removed_any {
                                                let _ = shell
                                                    .local_history
                                                    .remove_recording_anchors(removed);
                                            }
                                            if changed || removed_any {
                                                cx.notify();
                                            }
                                        }
                                        Err(error) => {
                                            shell.toast_message = Some(error.to_string());
                                            cx.notify();
                                        }
                                    }
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                if this
                    .update_in(cx, |shell, window, cx| {
                        shell.tick_history_playback(window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        let mut settings_rx = settings_store.subscribe();
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                let next = match settings_rx.recv().await {
                    Ok(SettingsEvent::Updated(next)) => next,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        match this.update(cx, |shell, _| shell.settings_store.snapshot()) {
                            Ok(next) => next,
                            Err(_) => break,
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                let alive = this.update_in(cx, |shell, window, cx| {
                    shell.apply_live_settings(&next, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        }));

        // 4. Bridge async SSH connect messages (HostKeyChallenge, AuthPrompt, Connected, Error).
        let (async_tx, async_rx) = async_channel::unbounded::<ShellAsyncMessage>();
        crate::cloud_sync::CloudSyncRuntime::start(
            Arc::clone(&settings_store),
            Arc::clone(&vault),
            tokio_handle.clone(),
            async_tx.clone(),
            cx,
        );
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(msg) = async_rx.recv().await {
                let alive = this.update_in(cx, |shell, window, cx| {
                    shell.handle_async_message(msg, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        }));

        let (host_telemetry_tx, host_telemetry_rx) = async_channel::bounded(16);
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(message) = host_telemetry_rx.recv().await {
                if this
                    .update_in(cx, |shell, window, cx| {
                        shell.handle_async_message(message, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        let default_hl = if settings.highlighting.enabled {
            HighlightMatcher::compile(settings.highlighting.rules.clone())
                .ok()
                .map(Arc::new)
        } else {
            None
        };

        let (mcp_tx, mut mcp_rx) = tokio::sync::mpsc::channel(16);
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Some(request) = mcp_rx.recv().await {
                if this
                    .update_in(cx, |shell, window, cx| {
                        shell.on_mcp_request(request, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        subscriptions.push(cx.on_release(|this, _| {
            this.close_workspace_sessions();
        }));
        let shell_view = cx.weak_entity();
        subscriptions.push(window.observe_window_visibility(move |visibility, _, cx| {
            if let Some(view) = shell_view.upgrade() {
                view.update(cx, |this, cx| {
                    this.sync_remote_ops(visibility.is_visible(), cx);
                    cx.notify();
                });
            }
        }));
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.settings.appearance_mode == pipit_core::AppearanceMode::System {
                let system_is_dark = matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                );
                let resolved = {
                    let mut reg = this.themes.write();
                    reg.resolve_active_theme(
                        this.settings.appearance_mode,
                        &this.settings.dark_theme_id,
                        &this.settings.light_theme_id,
                        system_is_dark,
                    )
                    .clone()
                };
                crate::ui_theme::apply_ui_theme_from_settings(
                    if resolved.is_dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    &resolved,
                    &this.settings,
                    cx,
                );
                this.settings.palette = resolved.palette.clone();
                for meta in this.registry.list() {
                    if let Some(h) = this.registry.get(meta.id)
                        && let Some(ts) = h.runtime_as::<TerminalSession>()
                    {
                        ts.engine().set_palette(resolved.palette.clone());
                        ts.mark_dirty();
                    }
                }
                cx.refresh_windows();
                cx.notify();
            }
        }));
        background_tasks.push(cx.spawn_in(window, async move |this, cx| {
            let mut had_active_transfers = false;
            let mut had_file_conflict = false;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        let monitor = matches!(
                            this.active_right_tool,
                            Some(RightRailTool::Monitor | RightRailTool::Tunnels)
                        );
                        let inline = this.host_inventory_available()
                            && !this.recent_page_visible()
                            && !this.ssh_sessions.is_empty();
                        let active_transfers = this.transfer_manager.has_active();
                        let refresh_transfers = active_transfers || had_active_transfers;
                        had_active_transfers = active_transfers;
                        let file_conflict =
                            this.visible_transfer_session().is_some_and(|session| {
                                this.transfer_manager.list().iter().any(|job| {
                                    job.target.session == session
                                        && job.state == pipit_transport::TransferState::Conflict
                                })
                            });
                        let refresh_file_conflict = file_conflict != had_file_conflict;
                        had_file_conflict = file_conflict;
                        if (monitor || inline || refresh_transfers || refresh_file_conflict)
                            && window.is_visible()
                        {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        let sidebar_mode = settings.sidebar_mode;
        let initial_right_inspector_width_px = settings.clamped_right_inspector_width();
        let sync_status = SyncStatus::Disabled;

        let snippet_read_epoch = vault.read_epoch();
        let snippet_observed_epoch = snippet_read_epoch.load(std::sync::atomic::Ordering::Acquire);
        let snippet_records = vault.list_snippets().unwrap_or_default();
        let snippet_index = Arc::new(RwLock::new(
            pipit_core::SnippetTriggerIndex::build(1, &snippet_records)
                .with_read_epoch_at(snippet_read_epoch, snippet_observed_epoch),
        ));
        let initially_locked = vault.status() == VaultStatus::Locked;
        let mcp_vault = Arc::clone(&vault);
        let mcp_token_mode = settings.mcp.token_mode;
        let mut shell = Self {
            registry,
            vault,
            settings_store,
            tokio_handle,
            settings,
            themes,
            sync_status,
            highlighter: default_hl,
            broadcast_targets: Arc::new(RwLock::new(HashSet::new())),
            paused_sync_group: HashSet::new(),
            command_bar: input_tools::CommandBar::new(window, cx),
            ai_panel: ai_panel::AssistantState::new(lang, window, cx),
            command_control: command_control::CommandControl::new(
                mcp_tx,
                Arc::clone(&mcp_vault),
                mcp_token_mode,
            ),
            remote_views: remote_ops::RemoteViews::new(lang, window, cx),
            notes: notes::Notes::new(lang, window, cx),
            snippets: snippets::Snippets::new(lang, window, cx),
            snippet_index,
            sidebar_mode,
            active_view: ActiveWorkspaceView::HostsHome,
            settings_tab: None,
            settings_tab_position: 0,
            view_before_settings: None,
            files: file_workspace::FileWorkspace::new(lang, window, cx),
            home_group_filter: HomeGroupFilter::All,
            home_group_drag_preview: None,
            home_tunnel_session: None,
            home_metrics_scroll: ScrollHandle::new(),
            home_gallery_scroll: ScrollHandle::new(),
            host_telemetry_probes: Default::default(),
            host_telemetry_tx,
            home_host_sort: HostSort::default(),
            home_focused_host: None,
            home_focused_group: None,
            home_group_focus_handle: cx.focus_handle(),
            home_selected_hosts: HashSet::new(),
            home_batch_color_open: false,
            inventory_filters: Default::default(),
            home_left_sidebar_open: true,
            home_vault_password_input,
            home_vault_error: None,
            vault_auth_attempt: None,
            vault_lock_screen: initially_locked,
            last_user_pointer: None,
            brand_logo_hovered: false,
            recent_host_ids: Vec::new(),
            recent_host_times_ms: HashMap::new(),
            host_probes: HashSet::new(),
            active_right_tool: None,
            right_drawer_open: false,
            right_drawer_tab: DrawerTab::Sftp,
            session_drawers: HashMap::new(),
            sftp_auto_refresh_hovered: HashSet::new(),
            transfer_manager,
            transfer_center: file_transfers::TransferCenter::default(),
            remote_editors: HashMap::new(),
            ssh_sessions: HashMap::new(),
            adb_sessions: HashMap::new(),
            tmux_workspaces: HashMap::new(),
            activity,
            local_history,
            shared_history,
            recent_page,
            recordings_directory,
            legacy_recordings: Vec::new(),
            legacy_recordings_loaded: false,
            legacy_recordings_loading: false,
            legacy_recordings_generation: 0,
            workspaces,
            workspace_panes: HashMap::new(),
            tunnel_name_input,
            tunnel_bind_host_input,
            tunnel_local_port_input,
            tunnel_remote_addr_input,
            tunnel_form_mode: TunnelFormMode::Local,
            tunnel_form_open: false,
            tunnel_editing: None,
            starting_tunnels: HashSet::new(),
            cred_name_input,
            cred_user_input,
            cred_secret_input,
            new_cred_is_key_file: false,
            collapsed_groups: HashSet::new(),
            home_search_collapsed_groups: HashSet::new(),
            home_nav_collapsed_groups: HashSet::new(),
            collapsed_tab_groups: HashSet::new(),
            host_filter_input,
            dock_area,
            session_tabs: Vec::new(),
            _dock_skin: dock_skin,
            panels: HashMap::new(),
            rename_tab: None,
            active_session: None,
            active_modal: None,
            closing_modal: None,
            external_links: Default::default(),
            #[cfg(any(windows, target_os = "macos"))]
            external_tools: Default::default(),
            android: None,
            active_context_menu: None,
            last_context_menu: None,
            context_menu_selected: 0,
            status_bar_anchors: StatusBarAnchors::default(),
            toast_message: None,
            toast_dismiss_task: None,
            last_toast: None,
            last_right_tool: None,
            mcp_host_indicator_active: false,
            mcp_host_pulse_on: false,
            left_sftp_layout_width: px(0.0),
            sftp_resizing: None,
            right_inspector_width_px: initial_right_inspector_width_px,
            right_inspector_resizing: None,
            right_inspector_layout_width: px(0.0),
            tab_counter: 0,
            focus_handle,
            async_tx,
            panel_subscriptions: HashMap::new(),
            _subscriptions: subscriptions,
            _background_tasks: background_tasks,
        };

        // Ensure the root AppShell receives global shortcut actions immediately on launch.
        window.focus(&shell.focus_handle, cx);

        // Start on the Hosts Home Page (`主机资产`).
        shell.refresh_command_control(window, cx);
        shell
    }

    /// Release sessions owned by the closed main window before opening a new one.
    pub fn close_workspace_sessions(&mut self) {
        self.cancel_vault_password_attempt();
        self.broadcast_targets.write().clear();
        self.paused_sync_group.clear();
        self.clear_session_tabs();
        self.panels.clear();
        self.panel_subscriptions.clear();
        self.ssh_sessions.clear();
        self.adb_sessions.clear();
        self.remote_editors.clear();
        self.workspace_panes.clear();
        for drawer in self.session_drawers.values_mut() {
            drawer.teardown();
        }
        self.session_drawers.clear();
        for session in self.registry.list() {
            let _ = self.registry.close_session(session.id);
        }
    }

    pub(super) fn create_dock_area(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DockArea> {
        let skin = self._dock_skin.clone();
        cx.new(|cx| {
            DockArea::new("pipit-dock", Some(1), window, cx)
                .with_renderer(Rc::new(TablessDockSkin(skin)))
        })
    }

    pub(super) fn tab_for_session(&self, id: SessionId) -> Option<&SessionTab> {
        self.session_tabs
            .iter()
            .find(|tab| tab.id == id || tab.sessions.contains(&id))
    }

    pub(super) fn tab_index_for_session(&self, id: SessionId) -> Option<usize> {
        self.session_tabs
            .iter()
            .position(|tab| tab.id == id || tab.sessions.contains(&id))
    }

    pub(super) fn push_session_tab(&mut self, tab: SessionTab) {
        self.session_tabs.push(tab);
    }

    pub(super) fn remove_session_tab_at(&mut self, index: usize) {
        if self.settings_tab.is_some() && index < self.settings_tab_position {
            self.settings_tab_position -= 1;
        }
        self.session_tabs.remove(index);
        self.settings_tab_position = self.settings_tab_position.min(self.session_tabs.len());
    }

    pub(super) fn clear_session_tabs(&mut self) {
        self.session_tabs.clear();
        self.settings_tab_position = 0;
    }

    pub(super) fn sync_pane_focus_states(&self, cx: &mut Context<Self>) {
        let active = self.active_session;
        for (&sid, panel) in &self.panels {
            let is_split = self
                .tab_for_session(sid)
                .is_some_and(|tab| tab.sessions.len() > 1);
            let is_focused = active == Some(sid);
            panel.update(cx, |p, cx| p.set_pane_focus_state(is_focused, is_split, cx));
        }
    }

    pub(crate) fn split_active_session(
        &mut self,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked()
            && !matches!(
                self.active_view,
                ActiveWorkspaceView::Session(id) if self.is_local_terminal_session(id)
            )
        {
            self.focus_vault_unlock_entry(window, cx);
            return;
        }
        if let Some(anchor) = self.active_session {
            self.split_session(anchor, placement, window, cx);
        } else {
            self.spawn_local_pty_tab(None, window, cx);
        }
    }

    pub(crate) fn split_session(
        &mut self,
        anchor_id: SessionId,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session_is_locked(anchor_id) {
            self.focus_vault_unlock_entry(window, cx);
            return;
        }
        if self
            .registry
            .get(anchor_id)
            .is_some_and(|session| session.metadata().ephemeral)
        {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Request a new external-tool authorization to open another session.",
                    "请重新发起外部工具授权以打开新的会话。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if !self.panels.contains_key(&anchor_id) {
            self.spawn_local_pty_tab(None, window, cx);
            return;
        }
        self.select_session_tab(anchor_id, window, cx);
        if self.duplicate_adb_session(anchor_id, placement, window, cx) {
            return;
        }
        if self.is_live_ssh(anchor_id) {
            self.duplicate_live_ssh_with_split(anchor_id, Some(placement), window, cx);
            return;
        }
        if let Some(meta) = self.registry.get(anchor_id).map(|s| s.metadata())
            && let Some(host_id) = meta
                .destination
                .as_ref()
                .and_then(|target| target.host_profile_id)
        {
            match self.vault.get_host(host_id) {
                Ok(host) => {
                    if let ProtocolConfig::Ssh(config) = host.protocol {
                        self.launch_ssh_session_with_split(
                            host.name,
                            meta.group,
                            config,
                            Some(host.meta.id),
                            false,
                            false,
                            Some(placement),
                            window,
                            cx,
                        );
                        return;
                    }
                }
                Err(_) => {
                    self.open_vault_modal(window, cx);
                    return;
                }
            }
        }
        self.spawn_local_pty_tab(Some(placement), window, cx);
    }

    pub(crate) fn workspace_lock_enabled(&self) -> bool {
        self.settings.vault_security.workspace_lock_enabled
    }

    pub(crate) fn workspace_ui_locked(&self) -> bool {
        self.vault_lock_screen || self.vault.status() == VaultStatus::Locked
    }

    pub(crate) fn workspace_ui_unlocked(&self) -> bool {
        self.vault.status() == VaultStatus::Unlocked && !self.vault_lock_screen
    }

    pub(crate) fn displayed_vault_status(&self) -> VaultStatus {
        if self.workspace_ui_locked() {
            VaultStatus::Locked
        } else {
            self.vault.status()
        }
    }

    pub(crate) fn ensure_workspace_ui_access(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.workspace_ui_locked() {
            return true;
        }
        if self.vault.status() == VaultStatus::Uninitialized {
            self.open_vault_modal(window, cx);
        } else {
            self.focus_vault_unlock_entry(window, cx);
        }
        false
    }

    pub(crate) fn is_local_terminal_session(&self, id: SessionId) -> bool {
        self.registry.get(id).is_some_and(|handle| {
            handle.kind() == SessionKind::Terminal && handle.metadata().destination.is_none()
        })
    }

    pub(crate) fn set_terminal_snippet_access(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let index = if enabled {
            Arc::clone(&self.snippet_index)
        } else {
            Arc::new(RwLock::new(pipit_core::SnippetTriggerIndex::build(0, &[])))
        };
        for panel in self.panels.values() {
            panel.update(cx, |panel, cx| {
                panel.set_snippet_index(index.clone(), cx);
            });
        }
    }

    pub(crate) fn focus_hosts_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            self.focus_vault_unlock_entry(window, cx);
            return;
        }
        self.active_context_menu = None;
        self.command_bar.snippet_popover = None;
        self.files.close();
        self.active_view = ActiveWorkspaceView::HostsHome;
        if self.home_group_filter == HomeGroupFilter::Recent {
            self.home_group_filter = HomeGroupFilter::All;
        }
        self.notes.library = false;
        self.snippets.library = false;
        if self
            .active_right_tool
            .is_some_and(RightRailTool::available_on_hosts)
        {
            self.active_right_tool = None;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn show_recent_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        self.command_bar.snippet_popover = None;
        self.files.close();
        self.notes.library = false;
        self.snippets.library = false;
        self.active_view = ActiveWorkspaceView::HostsHome;
        self.home_group_filter = HomeGroupFilter::Recent;
        self.recent_page.reading = None;
        self.active_right_tool = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn open_settings_tab(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        self.command_bar.snippet_popover = None;
        self.files.close();
        self.notes.library = false;
        self.snippets.library = false;
        if self.active_view != ActiveWorkspaceView::Settings {
            self.view_before_settings = Some(self.active_view);
        }
        let tab = if let Some(existing) = self.settings_tab.clone() {
            existing.update(cx, |win, cx| {
                win.select_section(section, cx);
            });
            existing
        } else {
            self.collapse_right_tool();
            let settings_store = Arc::clone(&self.settings_store);
            let vault = Arc::clone(&self.vault);
            let themes = Arc::clone(&self.themes);
            let tokio_handle = self.tokio_handle.clone();
            let created = cx.new(|cx| {
                SettingsWindow::new_embedded(
                    section,
                    settings_store,
                    vault,
                    themes,
                    tokio_handle,
                    window,
                    cx,
                )
            });
            self.settings_tab = Some(created.clone());
            let active_tab_index = match self.active_view {
                ActiveWorkspaceView::Session(id) => self.tab_index_for_session(id),
                _ => None,
            };
            self.settings_tab_position = session_tabs::settings_tab_open_position(
                self.session_tabs.len(),
                active_tab_index,
                self.active_view == ActiveWorkspaceView::HostsHome,
            );
            created
        };
        self.active_view = ActiveWorkspaceView::Settings;
        let focus = tab.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(crate) fn close_settings_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_tab = None;
        self.settings_tab_position = 0;
        if self.active_view == ActiveWorkspaceView::Settings {
            let fallback = match self.view_before_settings.take() {
                Some(ActiveWorkspaceView::Session(id)) if self.panels.contains_key(&id) => Some(id),
                _ => None,
            };
            if let Some(id) = fallback {
                self.select_session_tab(id, window, cx);
            } else {
                self.active_view = ActiveWorkspaceView::HostsHome;
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
        } else {
            cx.notify();
        }
    }

    pub(super) fn focus_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self
            .active_session
            .filter(|id| self.panels.contains_key(id))
        {
            self.select_session_tab(id, window, cx);
        } else {
            self.focus_hosts_home(window, cx);
        }
    }

    pub(crate) fn restore_workspace_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            if let ActiveWorkspaceView::Session(id) = self.active_view
                && self.is_local_terminal_session(id)
                && let Some(panel) = self.active_panel()
            {
                let focus = panel.focus_handle(cx);
                window.focus(&focus, cx);
            } else {
                let focus = self.home_vault_password_input.focus_handle(cx);
                window.focus(&focus, cx);
            }
            return;
        }
        if !self.notes.library
            && !self.snippets.library
            && self
                .contextual_session()
                .is_some_and(|id| !self.session_is_locked(id))
            && let Some(panel) = self.active_panel()
        {
            let fh = panel.focus_handle(cx);
            window.focus(&fh, cx);
        } else if self.active_view == ActiveWorkspaceView::Settings
            && let Some(tab) = self.settings_tab.as_ref()
        {
            let fh = tab.read(cx).focus_handle.clone();
            window.focus(&fh, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn handle_global_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vault.touch_activity();
        if self.workspace_ui_locked() {
            return;
        }
        let modifiers = ev.keystroke.modifiers;
        let primary = !modifiers.shift
            && !modifiers.alt
            && (if cfg!(target_os = "macos") {
                modifiers.platform
            } else {
                modifiers.control
            });
        if self.active_modal.is_none()
            && ((self.snippets.library && self.snippet_dialog_active())
                || (self.notes.library && self.note_dialog_active()))
        {
            if ev.keystroke.key == "escape" {
                self.close_library_dialog(window, cx);
                cx.stop_propagation();
            } else if self.notes.library
                && self.note_dialog_active()
                && primary
                && ev.keystroke.key == "enter"
            {
                self.submit_note_dialog_shortcut(window, cx);
                cx.stop_propagation();
                window.prevent_default();
            }
            return;
        }
        if (self.notes.library || self.snippets.library)
            && self.active_modal.is_none()
            && self.active_context_menu.is_none()
            && self.vault.status() == VaultStatus::Unlocked
        {
            let plain =
                !modifiers.shift && !modifiers.alt && !modifiers.control && !modifiers.platform;
            if plain && ev.keystroke.key == "escape" {
                let handled = (self.snippets.library && self.handle_snippet_escape(window, cx))
                    || (self.notes.library && self.handle_note_escape(window, cx));
                if handled {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
            }
            if primary {
                match ev.keystroke.key.as_str() {
                    "enter" if self.snippets.library => {
                        if self.snippets.has_draft() {
                            self.save_snippet_draft(window, cx);
                        } else {
                            self.copy_selected_snippet(cx);
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                    "k" | "f" => {
                        let search = if self.notes.library {
                            &self.notes.search
                        } else {
                            &self.snippets.search
                        };
                        window.focus(&search.focus_handle(cx), cx);
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                    "n" => {
                        if self.notes.library {
                            self.open_note(None, window, cx);
                        } else {
                            self.edit_snippet(None, window, cx);
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                    "s" if self.notes.library => {
                        self.save_current_note_shortcut(window, cx);
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                    "e" => {
                        if self.notes.library {
                            self.toggle_note_edit_mode(window, cx);
                        } else {
                            self.edit_selected_snippet(window, cx);
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                    _ => {}
                }
            }
        }
        if self.handle_tab_rename_key(ev, window, cx) {
            return;
        }
        if self.handle_snippet_popover_key(ev, window, cx) {
            return;
        }
        if self.handle_sftp_path_edit_key(ev, window, cx) {
            return;
        }
        if let Some(modal) = &self.active_modal {
            if matches!(modal, ActiveModal::ConfirmPrompt { .. }) {
                match ev.keystroke.key.as_str() {
                    "enter" => {
                        self.resolve_confirmation(true, window, cx);
                        window.prevent_default();
                    }
                    "escape" => self.dismiss_modal(window, cx),
                    _ => {}
                }
                cx.stop_propagation();
                return;
            }
            if matches!(modal, ActiveModal::QuickConnect { .. }) {
                self.handle_quick_connect_key(ev, window, cx);
                return;
            }
            if matches!(modal, ActiveModal::CredentialFill { .. }) {
                match ev.keystroke.key.as_str() {
                    "up" => self.move_credential_selection(-1, cx),
                    "down" => self.move_credential_selection(1, cx),
                    "enter" => self.confirm_credential_fill(window, cx),
                    "escape" => self.dismiss_modal(window, cx),
                    _ => return,
                }
                cx.stop_propagation();
                return;
            }
            match ev.keystroke.key.as_str() {
                "enter" if matches!(modal, ActiveModal::VaultSetup { .. }) => {
                    let entry = VaultPasswordEntry::Setup;
                    if !self.vault_password_is_composing(entry, cx) {
                        self.submit_vault_password(entry, window, cx);
                        cx.stop_propagation();
                    }
                }
                "enter" if matches!(modal, ActiveModal::GroupEditor { .. }) => {
                    let composing = matches!(
                        modal,
                        ActiveModal::GroupEditor { name_input, .. } if name_input.read(cx).is_composing()
                    );
                    if !composing {
                        self.submit_group_editor(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
                "enter" if matches!(modal, ActiveModal::AuthPrompt { .. }) => {
                    let composing = matches!(
                        modal,
                        ActiveModal::AuthPrompt { secret_input, .. } if secret_input.read(cx).is_composing()
                    );
                    if !composing {
                        self.submit_auth_prompt(window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
                "enter" if matches!(modal, ActiveModal::CommandPalette { .. }) => {
                    let query = match modal {
                        ActiveModal::CommandPalette { query_input, .. } => {
                            if query_input.read(cx).is_composing() {
                                return;
                            }
                            query_input.read(cx).value().trim().to_lowercase()
                        }
                        _ => return,
                    };
                    if let Some((cmd, _, _, _)) =
                        vault_views::PaletteCommand::ALL
                            .into_iter()
                            .find(|(cmd, en, zh, _)| {
                                (*cmd != vault_views::PaletteCommand::ToggleVaultLock
                                    || self.workspace_lock_enabled())
                                    && (query.is_empty()
                                        || en.to_lowercase().contains(&query)
                                        || zh.to_lowercase().contains(&query))
                            })
                    {
                        self.dismiss_modal(window, cx);
                        self.execute_palette_command(cmd, window, cx);
                    } else if let Some(snippet) = self
                        .vault
                        .list_snippets()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|s| {
                            query.is_empty()
                                || s.name.to_lowercase().contains(&query)
                                || s.trigger
                                    .as_deref()
                                    .is_some_and(|t| t.to_lowercase().contains(&query))
                        })
                    {
                        self.dismiss_modal(window, cx);
                        self.show_snippets_library(cx);
                        self.select_snippet(snippet.meta.id, window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
                "escape" => {
                    self.dismiss_modal(window, cx);
                    cx.stop_propagation();
                }
                "enter"
                    if matches!(modal, ActiveModal::HostEditor(_))
                        && if cfg!(target_os = "macos") {
                            ev.keystroke.modifiers.platform
                        } else {
                            ev.keystroke.modifiers.control
                        } =>
                {
                    self.submit_host_editor(true, window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }
        if self.active_context_menu.is_some() {
            match ev.keystroke.key.as_str() {
                "escape" => {
                    self.active_context_menu = None;
                    self.context_menu_selected = 0;
                    self.restore_workspace_focus(window, cx);
                    cx.notify();
                    cx.stop_propagation();
                }
                "down" => {
                    let count = self.context_menu_item_count(cx);
                    if count > 0 {
                        self.context_menu_selected = (self.context_menu_selected + 1) % count;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
                "up" => {
                    let count = self.context_menu_item_count(cx);
                    if count > 0 {
                        self.context_menu_selected =
                            (self.context_menu_selected + count - 1) % count;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
                "enter" => {
                    self.activate_selected_context_menu_item(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        } else if ev.keystroke.key == "escape" && self.handle_ai_escape(window, cx) {
            window.prevent_default();
            cx.stop_propagation();
        } else if ev.keystroke.key == "enter"
            && self
                .host_filter_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            && !self.host_filter_input.read(cx).is_composing()
            && self.submit_home_omnibox(window, cx)
        {
            window.prevent_default();
            cx.stop_propagation();
        } else if !self.handle_tab_number(ev, window, cx) {
            self.handle_home_selection_key(ev, window, cx);
        }
    }

    /// Resolves the session that owns the Left SFTP panel for `sid`'s tab so
    /// splitting or focusing sibling panes within the same tab keeps the
    /// existing SFTP panel open without reloading or flickering.
    pub(crate) fn sftp_drawer_session(&self, sid: SessionId) -> SessionId {
        let Some(tab) = self.tab_for_session(sid) else {
            return sid;
        };
        if self.session_supports_sftp(tab.id) {
            return tab.id;
        }
        if self.session_supports_sftp(sid) {
            return sid;
        }
        tab.sessions
            .iter()
            .copied()
            .find(|candidate| self.session_supports_sftp(*candidate))
            .unwrap_or(tab.id)
    }

    /// Whether the Left SFTP File Browser should be visible for `sid`.
    pub(crate) fn is_left_sftp_visible(&self, sid: SessionId) -> bool {
        let drawer_sid = self.sftp_drawer_session(sid);
        self.session_drawers
            .get(&drawer_sid)
            .is_some_and(|st| st.sftp_visible)
            && self.session_supports_sftp(drawer_sid)
    }

    /// Horizontal tab bar mode is always used; vertical docked session sidebar is disabled.
    fn docked_session_sidebar_visible(&self) -> bool {
        false
    }

    pub(crate) fn session_supports_sftp(&self, sid: SessionId) -> bool {
        self.session_drawers
            .get(&sid)
            .is_some_and(|st| st.ssh_conn.is_some())
            && self.registry.get(sid).is_some_and(|handle| {
                matches!(handle.metadata().state, pipit_core::SessionState::Running)
            })
    }

    pub(crate) fn toggle_contextual_left_panel(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        match self.active_view {
            ActiveWorkspaceView::HostsHome if self.vault.status() != VaultStatus::Locked => {
                self.home_left_sidebar_open = !self.home_left_sidebar_open;
                cx.notify();
            }
            ActiveWorkspaceView::HostsHome | ActiveWorkspaceView::Settings => {}
            ActiveWorkspaceView::Session(_) => {
                self.toggle_left_sftp(cx);
            }
        }
    }

    pub(crate) fn toggle_left_sftp(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        if let ActiveWorkspaceView::Session(sid) = self.active_view
            && self.is_left_sftp_visible(sid)
        {
            let drawer_sid = self.sftp_drawer_session(sid);
            if let Some(state) = self.session_drawers.get_mut(&drawer_sid) {
                state.sftp_visible = false;
            }
            cx.notify();
            return;
        }
        self.open_active_sftp(cx);
    }

    pub(crate) fn open_active_sftp(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        if let ActiveWorkspaceView::Session(sid) = self.active_view {
            let drawer_sid = self.sftp_drawer_session(sid);
            if self.session_supports_sftp(drawer_sid) {
                if let Some(state) = self.session_drawers.get_mut(&drawer_sid) {
                    state.sftp_visible = true;
                }
                self.ensure_active_drawer_ready(cx);
                cx.notify();
                return;
            }
        }
        self.toast_message = Some(
            tr(
                self.lang(),
                "Left SFTP is available for SSH sessions.",
                "左侧 SFTP 面板仅在 SSH 会话中可用。",
            )
            .to_string(),
        );
        cx.notify();
    }

    pub(crate) fn lang(&self) -> pipit_core::ResolvedLanguage {
        self.settings.language.resolve()
    }

    pub(super) fn show_toast(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_message = Some(message.into());
        cx.notify();
    }

    pub(super) fn begin_sftp_resize(&mut self, start_x: f32, cx: &mut Context<Self>) {
        let start_w = self.settings.clamped_sftp_width();
        self.sftp_resizing = Some((start_x, start_w));
        for panel in self.panels.values() {
            panel.update(cx, |p, cx| p.set_defer_resize(true, cx));
        }
        cx.notify();
    }

    pub(super) fn update_sftp_resize(
        &mut self,
        current_x: f32,
        viewport_width: f32,
        cx: &mut Context<Self>,
    ) {
        let Some((start_x, start_w)) = self.sftp_resizing else {
            return;
        };
        let min_w = pipit_core::AppSettings::MIN_SFTP_WIDTH;
        let max_w =
            pipit_core::AppSettings::MAX_SFTP_WIDTH.min((viewport_width - 240.0).max(min_w));
        let next = (start_w + (current_x - start_x)).clamp(min_w, max_w);
        if (self.settings.sftp_width_px - next).abs() >= 1.0 {
            self.settings.sftp_width_px = next;
            self.left_sftp_layout_width = px(next);
            cx.notify();
        }
    }

    pub(super) fn finish_sftp_resize(&mut self, cx: &mut Context<Self>) {
        let Some((_, start_w)) = self.sftp_resizing.take() else {
            return;
        };
        let width = self.settings.clamped_sftp_width();
        self.left_sftp_layout_width = px(width);
        for panel in self.panels.values() {
            panel.update(cx, |p, cx| p.set_defer_resize(false, cx));
        }
        if (width - start_w).abs() >= 0.5 {
            let _ = self
                .settings_store
                .update(|settings| settings.sftp_width_px = width);
        }
        cx.notify();
    }

    pub(super) fn clamped_right_inspector_width(&self) -> f32 {
        self.right_inspector_width_px
            .clamp(RIGHT_INSPECTOR_MIN_WIDTH_PX, RIGHT_INSPECTOR_MAX_WIDTH_PX)
    }

    pub(super) fn begin_right_inspector_resize(&mut self, start_x: f32, cx: &mut Context<Self>) {
        let start_w = self.clamped_right_inspector_width();
        self.right_inspector_resizing = Some((start_x, start_w));
        for panel in self.panels.values() {
            panel.update(cx, |p, cx| p.set_defer_resize(true, cx));
        }
        cx.notify();
    }

    pub(super) fn update_right_inspector_resize(
        &mut self,
        current_x: f32,
        viewport_width: f32,
        cx: &mut Context<Self>,
    ) {
        let Some((start_x, start_w)) = self.right_inspector_resizing else {
            return;
        };
        let min_w = RIGHT_INSPECTOR_MIN_WIDTH_PX;
        let max_w = RIGHT_INSPECTOR_MAX_WIDTH_PX.min((viewport_width - 280.0).max(min_w));
        let next = (start_w + (start_x - current_x)).clamp(min_w, max_w);
        if (self.right_inspector_width_px - next).abs() >= 1.0 {
            self.right_inspector_width_px = next;
            self.right_inspector_layout_width = px(next);
            cx.notify();
        }
    }

    pub(super) fn finish_right_inspector_resize(&mut self, cx: &mut Context<Self>) {
        let Some((_, start_w)) = self.right_inspector_resizing.take() else {
            return;
        };
        let width = self.clamped_right_inspector_width();
        self.right_inspector_layout_width = px(width);
        self.settings.right_inspector_width_px = width;
        for panel in self.panels.values() {
            panel.update(cx, |p, cx| p.set_defer_resize(false, cx));
        }
        if (width - start_w).abs() >= 0.5 {
            let _ = self
                .settings_store
                .update(|settings| settings.right_inspector_width_px = width);
        }
        cx.notify();
    }

    /// Apply updated `AppSettings` from `SettingsStore` live across UI chrome and all open sessions.
    pub(crate) fn apply_live_settings(
        &mut self,
        next: &AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev = self.settings.clone();
        if prev.adb != next.adb {
            self.pause_adb_attempts("Connection canceled");
            if let Some(ActiveModal::HostEditor(editor)) = self.active_modal.as_mut() {
                editor.clear_test();
            }
        }
        let prev_lang = prev.language.resolve();
        self.settings = next.clone();
        if prev.ssh_defaults.sftp_max_concurrent_uploads
            != next.ssh_defaults.sftp_max_concurrent_uploads
        {
            self.transfer_manager.set_max_concurrent_uploads(
                next.ssh_defaults.clamped_max_concurrent_uploads() as usize,
            );
        }
        if prev.ssh_defaults.sftp_directory_archive_mode
            != next.ssh_defaults.sftp_directory_archive_mode
        {
            self.transfer_manager
                .set_directory_archive_mode(next.ssh_defaults.sftp_directory_archive_mode);
        }
        if prev.vault_security.workspace_lock_enabled != next.vault_security.workspace_lock_enabled
        {
            if !next.vault_security.workspace_lock_enabled {
                self.cancel_vault_password_attempt();
                self.clear_vault_password_inputs(window, cx);
                self.home_vault_error = None;
                self.vault_lock_screen = false;
            }
            cx.set_menus(build_app_menus(
                next.language.resolve(),
                next.vault_security.workspace_lock_enabled,
            ));
            self.refresh_command_control(window, cx);
            cx.notify();
        }
        if prev.session_history != next.session_history {
            self.local_history.configure(
                next.session_history.save_commands,
                next.session_history.retention(),
            );
            self.refresh_history_sessions(cx);
        }
        if prev.ai != next.ai || prev.mcp != next.mcp {
            self.refresh_command_control(window, cx);
        }
        let next_lang = next.language.resolve();
        if prev_lang != next_lang {
            gpui_kit::component::set_locale(next_lang.gpui_locale());
            cx.set_menus(build_app_menus(
                next_lang,
                next.vault_security.workspace_lock_enabled,
            ));
            self.host_filter_input.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(next_lang, "Search hosts, IP or tags", "搜索主机、IP 或标签"),
                    window,
                    cx,
                );
            });
            self.recent_page.search.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(
                        next_lang,
                        "Search hosts, addresses, or saved commands",
                        "搜索主机、地址或已保存命令",
                    ),
                    window,
                    cx,
                );
            });
            self.ai_panel.refresh_placeholders(next_lang, window, cx);
            self.files.refresh_placeholder(next_lang, window, cx);
            for drawer in self.session_drawers.values() {
                drawer.browser.refresh_placeholder(next_lang, window, cx);
            }
            self.home_vault_password_input.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(next_lang, "Enter Master Password", "输入主密码"),
                    window,
                    cx,
                );
            });
            self.tunnel_name_input.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(
                        next_lang,
                        "Tunnel name (e.g. Postgres)",
                        "隧道名称（如 Postgres）",
                    ),
                    window,
                    cx,
                );
            });
            self.remote_views.filter.update(cx, |s, cx| {
                s.set_placeholder(tr(next_lang, "Filter…", "筛选…"), window, cx);
            });
            self.cred_name_input.update(cx, |s, cx| {
                s.set_placeholder(tr(next_lang, "Credential name", "凭据名称"), window, cx);
            });
            self.notes.search.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(
                        next_lang,
                        "Search title, content, or tags…",
                        "搜索标题、正文或标签…",
                    ),
                    window,
                    cx,
                );
            });
            self.notes.folder_name.update(cx, |s, cx| {
                s.set_placeholder(tr(next_lang, "Folder name", "文件夹名称"), window, cx);
            });
            self.notes.host_search.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(next_lang, "Search host name…", "搜索主机名称…"),
                    window,
                    cx,
                );
            });
            self.snippets.search.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(
                        next_lang,
                        "Search name, command, or tags…",
                        "搜索名称、命令或标签…",
                    ),
                    window,
                    cx,
                );
            });
            self.snippets.folder_name.update(cx, |s, cx| {
                s.set_placeholder(tr(next_lang, "Folder name", "文件夹名称"), window, cx);
            });
            self.cred_user_input.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(
                        next_lang,
                        "Default username (optional)",
                        "默认用户名（可选）",
                    ),
                    window,
                    cx,
                );
            });
            self.cred_secret_input.update(cx, |s, cx| {
                s.set_placeholder(
                    tr(
                        next_lang,
                        "Password or ~/.ssh/id_ed25519",
                        "密码或私钥路径 ~/.ssh/id_ed25519",
                    ),
                    window,
                    cx,
                );
            });
        }
        self.sidebar_mode = next.sidebar_mode;

        let theme_changed = prev.appearance_mode != next.appearance_mode
            || prev.dark_theme_id != next.dark_theme_id
            || prev.light_theme_id != next.light_theme_id
            || prev.accent_color != next.accent_color
            || prev.corner_style != next.corner_style
            || prev.ui_font_family != next.ui_font_family
            || prev.ui_font_size != next.ui_font_size
            || prev.ui_density != next.ui_density
            || prev.palette != next.palette;
        let resolved_palette = if theme_changed {
            // Re-resolve paired Dark/Light theme and update gpui-kit Theme.
            let system_is_dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            let resolved = {
                let mut reg = self.themes.write();
                reg.resolve_active_theme(
                    next.appearance_mode,
                    &next.dark_theme_id,
                    &next.light_theme_id,
                    system_is_dark,
                )
                .clone()
            };
            crate::ui_theme::apply_ui_theme_from_settings(
                if resolved.is_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                &resolved,
                next,
                cx,
            );
            Some(resolved.palette)
        } else {
            None
        };

        let hl_changed = prev.highlighting != next.highlighting;
        if hl_changed {
            // Recompile highlighter.
            self.highlighter = if next.highlighting.enabled {
                HighlightMatcher::compile(next.highlighting.rules.clone())
                    .ok()
                    .map(Arc::new)
            } else {
                None
            };
        }

        let prev_any_enabled = prev.cloud_destinations.iter().any(|d| d.enabled);
        let next_any_enabled = next.cloud_destinations.iter().any(|d| d.enabled);
        if prev_any_enabled != next_any_enabled && !next_any_enabled {
            self.sync_status = SyncStatus::Disabled;
        }

        let osc52_changed = prev.allow_osc52_clipboard != next.allow_osc52_clipboard;
        if resolved_palette.is_some() || hl_changed || osc52_changed {
            for meta in self.registry.list() {
                if let Some(h) = self.registry.get(meta.id)
                    && let Some(ts) = h.runtime_as::<TerminalSession>()
                {
                    if let Some(ref pal) = resolved_palette {
                        ts.engine().set_palette(pal.clone());
                    }
                    if hl_changed {
                        ts.engine().set_highlighter(self.highlighter.clone());
                    }
                    if osc52_changed {
                        ts.engine().set_allow_osc52(next.allow_osc52_clipboard);
                    }
                    ts.mark_dirty();
                }
            }
        }

        let panel_settings_changed = prev_lang != next_lang
            || prev.font_family != next.font_family
            || (prev.font_size - next.font_size).abs() > f32::EPSILON
            || (prev.line_height_multiplier - next.line_height_multiplier).abs() > f32::EPSILON
            || (prev.cell_width_multiplier - next.cell_width_multiplier).abs() > f32::EPSILON
            || (prev.terminal_padding_px - next.terminal_padding_px).abs() > f32::EPSILON
            || prev.font_ligatures != next.font_ligatures
            || prev.terminal_timestamps != next.terminal_timestamps
            || prev.terminal_zebra_stripes != next.terminal_zebra_stripes
            || prev.reduce_motion != next.reduce_motion
            || prev.paste_local_images_as_paths != next.paste_local_images_as_paths
            || prev.local_history_suggestions != next.local_history_suggestions
            || prev.session_history.show_suggestions != next.session_history.show_suggestions
            || prev.shell_command_blocks != next.shell_command_blocks
            || prev.bell_mode != next.bell_mode
            || prev.cursor_blink != next.cursor_blink
            || prev.cursor_style != next.cursor_style
            || prev.copy_on_select != next.copy_on_select
            || prev.middle_click_action != next.middle_click_action
            || prev.right_click_action != next.right_click_action
            || prev.multiline_paste_guard != next.multiline_paste_guard
            || prev.paste_line_delay_ms != next.paste_line_delay_ms
            || prev.cmd_click_urls != next.cmd_click_urls
            || prev.option_as_meta != next.option_as_meta
            || osc52_changed;
        if panel_settings_changed {
            for panel in self.panels.values() {
                panel.update(cx, |p, cx| p.apply_settings(next, cx));
            }
        }
        if theme_changed || panel_settings_changed {
            self.dock_area.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn handle_async_message(
        &mut self,
        msg: ShellAsyncMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match msg {
            ShellAsyncMessage::HostTelemetryChanged => {
                if self.host_inventory_available() && window.is_visible() {
                    cx.notify();
                }
            }
            ShellAsyncMessage::VaultPasswordChecked {
                attempt,
                entry,
                result,
            } => {
                self.finish_vault_password(attempt, entry, result, window, cx);
            }
            ShellAsyncMessage::HostKeyChallenge {
                source,
                challenge,
                reply,
            } => {
                if reply.is_closed() {
                    return;
                }
                if self.workspace_ui_locked() {
                    let _ = reply.send(HostKeyDecision::Reject);
                    return;
                }
                let Ok(resume_editor) = self.editor_for_connection_prompt(source) else {
                    let _ = reply.send(HostKeyDecision::Reject);
                    return;
                };
                let resume_editor =
                    self.replace_pending_connection_modal(resume_editor, window, cx);
                self.active_modal = Some(ActiveModal::HostKeyChallenge {
                    source,
                    challenge,
                    reply: Some(reply),
                    resume_editor,
                    error: None,
                });
                cx.notify();
            }
            ShellAsyncMessage::AuthPrompt {
                source,
                request,
                reply,
            } => {
                if reply.is_closed() {
                    return;
                }
                if self.workspace_ui_locked() {
                    let _ = reply.send(None);
                    return;
                }
                let Ok(resume_editor) = self.editor_for_connection_prompt(source) else {
                    let _ = reply.send(None);
                    return;
                };
                let resume_editor =
                    self.replace_pending_connection_modal(resume_editor, window, cx);
                let lang = self.lang();
                let placeholder = match request.kind {
                    AuthPromptKind::Password => tr(lang, "Enter SSH password…", "输入 SSH 密码…"),
                    AuthPromptKind::KeyPassphrase => {
                        tr(lang, "Enter key passphrase…", "输入密钥口令…")
                    }
                    AuthPromptKind::KeyboardInteractive => {
                        tr(lang, "Enter authentication response…", "输入认证响应…")
                    }
                };
                let secret_input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(true)
                });
                let focus = secret_input.focus_handle(cx);
                window.focus(&focus, cx);
                self.active_modal = Some(ActiveModal::AuthPrompt {
                    source,
                    request,
                    secret_input,
                    reply: Some(reply),
                    resume_editor,
                });
                cx.notify();
            }
            ShellAsyncMessage::SshTestProgress(progress) => {
                self.update_ssh_test_progress(progress, cx)
            }
            ShellAsyncMessage::SshTestFinished { test_id, result } => {
                self.finish_ssh_test(test_id, result, window, cx)
            }
            ShellAsyncMessage::HostOsDetected {
                profile_id,
                address,
                system,
            } => {
                self.host_probes.remove(&profile_id);
                if let Some(system) = system
                    && let Ok(host) = self.vault.get_host(profile_id)
                    && let Some(config) = host.try_ssh_config()
                    && let Ok(config) = self.resolve_ssh_auth(config.clone())
                    && pipit_core::connection_address(
                        &config.username,
                        &config.hostname,
                        config.port,
                    ) == address
                {
                    let _ = self.settings_store.update(|settings| {
                        settings.detected_host_os.insert(profile_id, system);
                        settings
                            .detected_host_os_versions
                            .insert(profile_id, host_os_icon::HOST_OS_PROBE_VERSION);
                    });
                }
            }
            ShellAsyncMessage::SshLive(event) => self.handle_ssh_event(event, window, cx),
            ShellAsyncMessage::AiReply(frame) => self.receive_ai_frame(frame, cx),
            ShellAsyncMessage::AiTitle(frame) => self.receive_ai_title(frame, cx),
            ShellAsyncMessage::AiToolReviewed(frame) => {
                self.receive_ai_tool_review(frame, window, cx)
            }
            ShellAsyncMessage::AiToolFinished(frame) => {
                self.receive_ai_tool_result(frame, window, cx)
            }
            ShellAsyncMessage::TelnetConnected {
                title,
                group,
                destination,
                transport,
                initial_size,
                workspace_slot,
            } => {
                if workspace_slot.is_some_and(|slot| !self.workspace_panes.contains_key(&slot)) {
                    let _ = transport.close();
                    return;
                }
                self.toast_message = None;
                if let Some(id) = self.mount_terminal_in_state(
                    title,
                    group,
                    Some(destination),
                    transport,
                    SessionState::Running,
                    initial_size,
                    None,
                    window,
                    cx,
                ) && let Some(slot) = workspace_slot
                {
                    self.place_restored_session(slot, id, window, cx);
                }
            }
            ShellAsyncMessage::TelnetFailed {
                workspace_slot,
                error,
            } => {
                if let Some(slot) = workspace_slot {
                    let _ = self
                        .registry
                        .set_state(slot, SessionState::Disconnected { reason: None });
                }
                self.toast_message = Some(error);
                cx.notify();
            }
            ShellAsyncMessage::OpenWorkspacePane(id) => self.connect_workspace_pane(id, window, cx),
            ShellAsyncMessage::LocalDirectoryLoaded {
                request_id,
                path,
                result,
            } => {
                self.complete_local_directory(request_id, path, result, window, cx);
            }
            ShellAsyncMessage::LegacyRecordingsLoaded {
                generation,
                entries,
            } => {
                if generation != self.legacy_recordings_generation {
                    return;
                }
                self.legacy_recordings = entries;
                self.legacy_recordings_loaded = true;
                self.legacy_recordings_loading = false;
                cx.notify();
            }
            ShellAsyncMessage::SftpDirLoaded {
                session_id,
                request_id,
                sftp,
                entries,
                remote_home,
                resolved_path,
            } => {
                let mut should_sync_cwd = false;
                let mut path_editing_ended = false;
                let mut remote_directory_changed = false;
                let mut resolved_protocol = None;
                if let Some(st) = self.session_drawers.get_mut(&session_id) {
                    let previous_cwd = st.sftp_navigation.cwd.clone();
                    if st.sftp_navigation.complete(request_id, resolved_path) {
                        let protocol = sftp.protocol();
                        resolved_protocol = Some(protocol);
                        remote_directory_changed = st.sftp_navigation.cwd != previous_cwd;
                        path_editing_ended =
                            st.browser
                                .complete_path_sync(&st.sftp_navigation.cwd, window, cx);
                        st.browser
                            .auto_refresh
                            .reset(cx.background_executor().now());
                        st.file_transfer_protocol = Some(protocol);
                        if let Some(conn) = st.ssh_conn.as_ref() {
                            conn.set_file_transfer_protocol(Some(protocol));
                        }
                        st.sftp = Some(sftp);
                        st.sftp_entries = entries;
                        st.sftp_error = None;
                        if let Some(home) = remote_home
                            && st.remote_home.is_none()
                        {
                            st.remote_home = Some(home);
                            should_sync_cwd = st.follow_terminal_cwd;
                        }
                        cx.notify();
                    }
                }
                if let Some(protocol) = resolved_protocol {
                    self.persist_host_file_transfer_protocol(session_id, protocol);
                }
                if remote_directory_changed && self.files.session() == Some(session_id) {
                    self.files.reset_remote_scroll();
                }
                if path_editing_ended {
                    self.restore_workspace_focus(window, cx);
                }
                if should_sync_cwd
                    && let Some(path) = self.detect_session_terminal_cwd(session_id, true)
                    && self
                        .session_drawers
                        .get(&session_id)
                        .is_some_and(|st| st.sftp_navigation.cwd != path)
                {
                    self.load_sftp_dir(session_id, Some(path), cx);
                }
            }
            ShellAsyncMessage::SftpError {
                session_id,
                request_id,
                error,
            } => {
                if let Some(st) = self.session_drawers.get_mut(&session_id)
                    && st.sftp_navigation.fail(request_id)
                {
                    st.browser.cancel_path_sync();
                    st.sftp_error = Some(error);
                    cx.notify();
                }
            }
            ShellAsyncMessage::SftpAutoRefreshLoaded {
                session_id,
                request_id,
                result,
            } => self.complete_sftp_auto_refresh(session_id, request_id, result, window, cx),
            ShellAsyncMessage::SftpSilentRefreshLoaded {
                session_id,
                request_id,
                directory,
                result,
            } => self.complete_silent_sftp_refresh(session_id, request_id, directory, result, cx),
            ShellAsyncMessage::TmuxLayout(session, snapshot) => {
                self.apply_tmux(session, snapshot, window, cx)
            }
            ShellAsyncMessage::TerminalTransferOffer(session, offer) => {
                self.offer_terminal_transfer(session, offer, cx)
            }
            ShellAsyncMessage::RemoteEditor(event) => self.handle_remote_editor(event, window, cx),
            ShellAsyncMessage::SyncStatusChanged(status) => {
                self.sync_status = status;
                cx.notify();
            }
            #[cfg(any(windows, target_os = "macos"))]
            ShellAsyncMessage::ExternalTool(event) => {
                self.handle_external_tool_event(event, window, cx)
            }
        }
    }

    /// Mount any `TerminalTransport` (Local PTY or SSH) into `SessionRegistry` + `DockArea`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mount_terminal_transport(
        &mut self,
        title: String,
        group: Option<String>,
        destination: Option<SessionDestination>,
        transport: Arc<dyn TerminalTransport>,
        initial_size: TerminalSize,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mount_terminal_in_state(
            title,
            group,
            destination,
            transport,
            SessionState::Running,
            initial_size,
            split,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn mount_terminal_in_state(
        &mut self,
        title: String,
        group: Option<String>,
        destination: Option<SessionDestination>,
        transport: Arc<dyn TerminalTransport>,
        state: SessionState,
        initial_size: TerminalSize,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        self.mount_terminal_with_lifetime(
            title,
            group,
            destination,
            transport,
            state,
            false,
            initial_size,
            split,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn mount_terminal_with_lifetime(
        &mut self,
        title: String,
        group: Option<String>,
        destination: Option<SessionDestination>,
        transport: Arc<dyn TerminalTransport>,
        state: SessionState,
        ephemeral: bool,
        initial_size: TerminalSize,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        let id = SessionId::new();
        let mut meta = SessionMetadata::new_terminal(id, title, transport.protocol_label());
        meta.destination_identity = transport.connection_identity();
        meta.group = group;
        meta.destination = destination;
        meta.terminal_size = Some(initial_size);
        meta.state = state;
        meta.ephemeral = ephemeral;

        let active_palette = self.themes.read().active().palette.clone();
        let terminal_session = TerminalSession::spawn(
            id,
            Arc::clone(&transport),
            initial_size,
            self.settings.scrollback_lines,
            active_palette,
            Arc::clone(&self.registry),
            &self.tokio_handle,
        );
        terminal_session
            .engine()
            .set_highlighter(self.highlighter.clone());
        terminal_session
            .engine()
            .set_allow_osc52(self.settings.allow_osc52_clipboard);
        terminal_session
            .engine()
            .set_timestamp_rows(self.settings.terminal_timestamps);
        if let Some(mut offers) = terminal_session.take_zmodem_offers() {
            let tx = self.async_tx.clone();
            self.tokio_handle.spawn(async move {
                while let Some(offer) = offers.recv().await {
                    if tx
                        .send(ShellAsyncMessage::TerminalTransferOffer(id, offer))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }

        if let Err(err) =
            self.registry
                .register_terminal(meta.clone(), transport, Some(terminal_session))
        {
            error!("failed to register terminal session: {err}");
            return None;
        }

        let browser = sftp_browser::SftpBrowser::new(id, self.lang(), window, cx);
        self.session_drawers.insert(
            id,
            SessionDrawerState::new(None, self.settings.auto_open_sftp_on_ssh, browser),
        );

        let reg = Arc::clone(&self.registry);
        let cfg_clone = self.settings.clone();
        let bt = Arc::clone(&self.broadcast_targets);
        let panel = cx.new(|cx| SessionPanel::new(id, reg, &cfg_clone, bt, window, cx));
        let snippet_index = if self.workspace_ui_unlocked() {
            Arc::clone(&self.snippet_index)
        } else {
            Arc::new(RwLock::new(pipit_core::SnippetTriggerIndex::build(0, &[])))
        };
        panel.update(cx, |panel, cx| panel.set_snippet_index(snippet_index, cx));
        let panel_id = PanelId::from(panel.entity_id());

        let sub = cx.subscribe_in(
            &panel,
            window,
            |this, _, ev: &SessionPanelEvent, window, cx| match ev {
                SessionPanelEvent::SuggestionFailed(message) => {
                    this.toast_message = Some(message.clone());
                    cx.notify();
                }
                SessionPanelEvent::ConfirmSnippetLines(request) => {
                    this.request_snippet_lines_confirmation(request.clone(), window, cx)
                }
                SessionPanelEvent::ToggleRecording(session) => this.request_recording(*session, cx),
                SessionPanelEvent::SplitRight(session_id) => {
                    this.split_session(*session_id, Placement::Right, window, cx);
                }
                SessionPanelEvent::SplitDown(session_id) => {
                    this.split_session(*session_id, Placement::Bottom, window, cx);
                }
                SessionPanelEvent::ClosePane(session_id) => {
                    this.close_session_tab(*session_id, window, cx);
                }
                SessionPanelEvent::SnippetUsed {
                    vault_id,
                    snippet_id,
                } => this.local_history.use_snippet(
                    *vault_id,
                    *snippet_id,
                    pipit_core::now_ms().max(0) as u64,
                ),
                SessionPanelEvent::StageSnippet(request) => {
                    this.stage_terminal_snippet(request.clone(), window, cx);
                }
                SessionPanelEvent::UserActivity(id) => {
                    this.vault.touch_activity();
                    this.cancel_snippet_lines(*id);
                }
                SessionPanelEvent::Focused(sid) => {
                    if !this.panels.contains_key(sid) {
                        return;
                    }
                    let entering_session = this.contextual_session() != Some(*sid);
                    if this.active_session != Some(*sid) {
                        this.tmux_focus(*sid);
                    }
                    if let Some(tab_ix) = this.tab_index_for_session(*sid) {
                        this.session_tabs[tab_ix].active_session = *sid;
                        this.dock_area = this.session_tabs[tab_ix].dock_area.clone();
                    }
                    this.active_session = Some(*sid);
                    if matches!(this.active_view, ActiveWorkspaceView::Session(_)) {
                        if this.active_view != ActiveWorkspaceView::Session(*sid) {
                            this.command_bar.snippet_popover = None;
                            this.files.close();
                        }
                        this.active_view = ActiveWorkspaceView::Session(*sid);
                    }
                    if entering_session {
                        let lang = this.lang();
                        this.ai_panel.follow_session(*sid, lang, window, cx);
                    }
                    this.active_context_menu = None;
                    this.ensure_active_drawer_ready(cx);
                    this.sync_pane_focus_states(cx);
                    cx.notify();
                }
                SessionPanelEvent::ConfirmMultilinePaste {
                    session_id,
                    text,
                    line_count,
                } => {
                    this.active_modal = Some(ActiveModal::MultilinePasteConfirm {
                        session_id: *session_id,
                        text: text.clone(),
                        line_count: *line_count,
                    });
                    cx.notify();
                }
                SessionPanelEvent::ContextMenuRequested {
                    session_id,
                    position,
                    block_id,
                } => {
                    this.context_menu_selected = 0;
                    this.active_context_menu = Some(ActiveContextMenu::Terminal {
                        session_id: *session_id,
                        position: *position,
                        block_id: *block_id,
                    });
                    cx.notify();
                }
                SessionPanelEvent::ActionLinkRequested {
                    session_id,
                    position,
                    target,
                } => {
                    this.context_menu_selected = 0;
                    this.active_context_menu = Some(ActiveContextMenu::ActionLink {
                        session_id: *session_id,
                        position: *position,
                        target: target.clone(),
                    });
                    cx.notify();
                }
                SessionPanelEvent::TabMenuRequested {
                    session_id,
                    position,
                } => {
                    this.active_context_menu = Some(ActiveContextMenu::SessionTab {
                        session_id: *session_id,
                        position: *position,
                    });
                    this.context_menu_selected = 0;
                    cx.notify();
                }
                SessionPanelEvent::ToggleSyncPause => this.toggle_sync_pause(cx),
                SessionPanelEvent::LeaveSyncGroup(session_id) => {
                    this.remove_sync_member(*session_id, cx)
                }
                SessionPanelEvent::OpenWorkspacePane(session_id) => {
                    let _ = this
                        .async_tx
                        .try_send(ShellAsyncMessage::OpenWorkspacePane(*session_id));
                }
                SessionPanelEvent::ClipboardImageFailed(error) => {
                    this.toast_message = Some(format!(
                        "{} {error}",
                        tr(
                            this.lang(),
                            "Could not save clipboard image.",
                            "无法保存剪贴板图片。"
                        )
                    ));
                    cx.notify();
                }
            },
        );
        self.panel_subscriptions.insert(id, sub);

        let anchor_session_id = self.active_session;
        let anchor_panel_id = anchor_session_id
            .and_then(|sid| self.panels.get(&sid))
            .map(|p| PanelId::from(p.entity_id()));

        self.panels.insert(id, panel.clone());
        // Bind the attempt before the first focused frame; the queued registry
        // notification is idempotent and may otherwise arrive after typing starts.
        let registered = SessionEvent::Registered(meta);
        self.activity.handle(&registered);
        self.handle_history_session_event(&registered, cx);
        self.command_bar.snippet_popover = None;
        self.files.close();
        self.notes.library = false;
        self.snippets.library = false;
        self.active_session = Some(id);
        self.leave_workspace_password_entry(window, cx);
        self.active_view = ActiveWorkspaceView::Session(id);

        let panel_focus = panel.focus_handle(cx);
        let handle = Arc::new(PanelHandle::new(panel));

        let split_tab_ix =
            split.and_then(|_| anchor_session_id.and_then(|sid| self.tab_index_for_session(sid)));

        if let (Some(placement), Some(tab_ix)) = (split, split_tab_ix) {
            let target_dock = self.session_tabs[tab_ix].dock_area.clone();
            target_dock.update(cx, |dock, cx| {
                let first_group_active = dock
                    .layout(DockPlacement::Center)
                    .and_then(|tree| first_tab_group_active_panel(tree.root()));
                dock.add_panel_view(handle, DockPlacement::Center, None, window, cx);
                if dock.is_zoomed() {
                    dock.set_zoomed_out(window, cx);
                }
                if let Some(anchor_id) = anchor_panel_id
                    && let Some(anchor_node) = dock
                        .layout(DockPlacement::Center)
                        .and_then(|tree| tree.find_panel_node(anchor_id))
                {
                    dock.move_panel(
                        panel_id,
                        InsertTarget::Split {
                            node: anchor_node,
                            placement,
                            size: None,
                        },
                        window,
                        cx,
                    );
                    if let Some(prev_active) = first_group_active
                        && prev_active != panel_id
                    {
                        dock.select_panel(prev_active, window, cx);
                    }
                }
                dock.select_panel(panel_id, window, cx);
            });
            self.session_tabs[tab_ix].sessions.push(id);
            self.session_tabs[tab_ix].active_session = id;
            self.dock_area = target_dock;
        } else {
            self.collapse_right_tool();
            let tab_dock = self.create_dock_area(window, cx);
            tab_dock.update(cx, |dock, cx| {
                dock.add_panel_view(handle, DockPlacement::Center, None, window, cx);
                dock.select_panel(panel_id, window, cx);
            });
            self.push_session_tab(SessionTab {
                id,
                dock_area: tab_dock.clone(),
                sessions: vec![id],
                active_session: id,
            });
            self.dock_area = tab_dock;
        }

        window.focus(&panel_focus, cx);
        self.ensure_active_drawer_ready(cx);
        self.sync_pane_focus_states(cx);
        let lang = self.lang();
        self.ai_panel.follow_session(id, lang, window, cx);
        cx.notify();
        Some(id)
    }

    pub(crate) fn mount_desktop_session(
        &mut self,
        title: String,
        group: Option<String>,
        destination: SessionDestination,
        transport: Arc<dyn DesktopTransport>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        let id = SessionId::new();
        let mut meta = SessionMetadata::new_desktop(id, title, transport.protocol_label());
        meta.group = group;
        meta.destination = Some(destination);
        if let Err(err) = self
            .registry
            .register_desktop(meta, DesktopSessionHandle::new(transport))
        {
            error!("failed to register desktop session: {err}");
            return None;
        }
        let reg = Arc::clone(&self.registry);
        let cfg_clone = self.settings.clone();
        let bt = Arc::clone(&self.broadcast_targets);
        let panel = cx.new(|cx| SessionPanel::new(id, reg, &cfg_clone, bt, window, cx));
        let panel_id = PanelId::from(panel.entity_id());
        let sub = cx.subscribe_in(
            &panel,
            window,
            |this, _, ev: &SessionPanelEvent, window, cx| match ev {
                SessionPanelEvent::ToggleRecording(session) => this.request_recording(*session, cx),
                SessionPanelEvent::SplitRight(session_id) => {
                    this.split_session(*session_id, Placement::Right, window, cx);
                }
                SessionPanelEvent::SplitDown(session_id) => {
                    this.split_session(*session_id, Placement::Bottom, window, cx);
                }
                SessionPanelEvent::ClosePane(session_id) => {
                    this.close_session_tab(*session_id, window, cx);
                }
                SessionPanelEvent::SnippetUsed {
                    vault_id,
                    snippet_id,
                } => this.local_history.use_snippet(
                    *vault_id,
                    *snippet_id,
                    pipit_core::now_ms().max(0) as u64,
                ),
                SessionPanelEvent::UserActivity(_) => this.vault.touch_activity(),
                SessionPanelEvent::Focused(sid) => {
                    if !this.panels.contains_key(sid) {
                        return;
                    }
                    let entering_session = this.contextual_session() != Some(*sid);
                    if let Some(tab_ix) = this.tab_index_for_session(*sid) {
                        this.session_tabs[tab_ix].active_session = *sid;
                        this.dock_area = this.session_tabs[tab_ix].dock_area.clone();
                    }
                    this.active_session = Some(*sid);
                    if matches!(this.active_view, ActiveWorkspaceView::Session(_)) {
                        if this.active_view != ActiveWorkspaceView::Session(*sid) {
                            this.command_bar.snippet_popover = None;
                            this.files.close();
                        }
                        this.active_view = ActiveWorkspaceView::Session(*sid);
                    }
                    if entering_session {
                        let lang = this.lang();
                        this.ai_panel.follow_session(*sid, lang, window, cx);
                    }
                    this.active_context_menu = None;
                    this.ensure_active_drawer_ready(cx);
                    this.sync_pane_focus_states(cx);
                    cx.notify();
                }
                SessionPanelEvent::TabMenuRequested {
                    session_id,
                    position,
                } => {
                    this.active_context_menu = Some(ActiveContextMenu::SessionTab {
                        session_id: *session_id,
                        position: *position,
                    });
                    this.context_menu_selected = 0;
                    cx.notify();
                }
                _ => {}
            },
        );
        self.panel_subscriptions.insert(id, sub);
        self.panels.insert(id, panel.clone());
        self.command_bar.snippet_popover = None;
        self.files.close();
        self.notes.library = false;
        self.snippets.library = false;
        self.active_session = Some(id);
        self.leave_workspace_password_entry(window, cx);
        self.active_view = ActiveWorkspaceView::Session(id);

        let panel_focus = panel.focus_handle(cx);
        let handle = Arc::new(PanelHandle::new(panel));
        self.collapse_right_tool();
        let tab_dock = self.create_dock_area(window, cx);
        tab_dock.update(cx, |dock, cx| {
            dock.add_panel_view(handle, DockPlacement::Center, None, window, cx);
            dock.select_panel(panel_id, window, cx);
        });
        self.push_session_tab(SessionTab {
            id,
            dock_area: tab_dock.clone(),
            sessions: vec![id],
            active_session: id,
        });
        self.dock_area = tab_dock;
        window.focus(&panel_focus, cx);
        self.sync_pane_focus_states(cx);
        let lang = self.lang();
        self.ai_panel.follow_session(id, lang, window, cx);
        cx.notify();
        Some(id)
    }

    pub fn spawn_local_pty_tab(
        &mut self,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let program = self.settings.default_shell.trim().to_owned();
        self.spawn_local_program_tab(&program, split, window, cx);
    }

    // Snippet expansion needs the editable prompt even when the user does not
    // want command block decorations. The shell receives no Vault content.
    fn needs_shell_integration(&self) -> bool {
        self.settings.shell_command_blocks
            || self.snippet_index.read().has_active_triggers()
            || self.settings.session_history.save_commands
            || (self.settings.session_history.show_suggestions
                && self
                    .local_history
                    .snapshot()
                    .is_some_and(|snapshot| !snapshot.events().is_empty()))
    }

    fn spawn_local_program_tab(
        &mut self,
        program: &str,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_counter += 1;
        let mut cfg = LocalPtyConfig::default_for_os();
        if !program.is_empty() {
            cfg.program = program.to_owned();
        }
        let shell_label = std::path::Path::new(&cfg.program)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("shell")
            .to_string();
        let initial_size = cfg.size;
        if self.needs_shell_integration() {
            cfg = cfg.with_shell_integration();
        }
        let transport = match LocalPtyTransport::spawn(cfg) {
            Ok(t) => Arc::new(t),
            Err(err) => {
                error!("failed to spawn local PTY: {err}");
                self.show_toast(
                    format!(
                        "{}: {err}",
                        tr(self.lang(), "Local terminal error", "本地终端错误")
                    ),
                    cx,
                );
                return;
            }
        };

        self.mount_terminal_transport(
            format!("{shell_label} {}", self.tab_counter),
            Some("Local".to_string()),
            None,
            transport,
            initial_size,
            split,
            window,
            cx,
        );
    }

    fn ssh_connect_options(
        &self,
        config: SshHostConfig,
        initial_size: TerminalSize,
        source: ssh_sessions::PromptSource,
    ) -> SshConnectOptions {
        let host_key_store = Arc::new(VaultHostKeyStore::new(Arc::clone(&self.vault)));
        let tx_hk = self.async_tx.clone();
        let host_key_cb: HostKeyChallengeCallback = Arc::new(move |challenge| {
            let tx = tx_hk.clone();
            Box::pin(async move {
                let (reply_tx, reply_rx) = oneshot::channel();
                if tx
                    .send(ShellAsyncMessage::HostKeyChallenge {
                        source,
                        challenge,
                        reply: reply_tx,
                    })
                    .await
                    .is_err()
                {
                    return HostKeyDecision::Reject;
                }
                reply_rx.await.unwrap_or(HostKeyDecision::Reject)
            })
        });

        let tx_auth = self.async_tx.clone();
        let auth_prompt_cb: AuthPromptCallback = Arc::new(move |request| {
            let tx = tx_auth.clone();
            Box::pin(async move {
                let (reply_tx, reply_rx) = oneshot::channel();
                if tx
                    .send(ShellAsyncMessage::AuthPrompt {
                        source,
                        request,
                        reply: reply_tx,
                    })
                    .await
                    .is_err()
                {
                    return None;
                }
                reply_rx.await.ok().flatten()
            })
        });

        SshConnectOptions {
            config,
            initial_size,
            host_key_store,
            host_key_cb,
            auth_prompt_cb: Some(auth_prompt_cb),
            check_openssh_known_hosts: true,
            shell_integration: self.needs_shell_integration(),
        }
    }

    pub(crate) fn resolve_ssh_route(
        &self,
        target: SshHostConfig,
    ) -> CoreResult<(SshHostConfig, SshRoute)> {
        let target = self.resolve_ssh_auth(target)?;
        let route = SshRoute::resolve(target.clone(), |jump| {
            let host = match jump {
                ProxyJumpSpec::Inline { .. } => return inline_jump(jump),
                ProxyJumpSpec::HostId(id) => self
                    .vault
                    .list_hosts()
                    .map_err(|_| {
                        CoreError::Transport(
                            tr(
                                self.lang(),
                                "Unlock the workspace to use saved jump hosts",
                                "请先解锁工作台以使用已保存的跳板机",
                            )
                            .into(),
                        )
                    })?
                    .into_iter()
                    .find(|host| &host.meta.id == id)
                    .ok_or_else(|| {
                        CoreError::Transport(if self.lang().is_zh() {
                            format!("未找到已保存的 SSH 跳板机 {id}")
                        } else {
                            format!("Saved SSH jump host {id} was not found")
                        })
                    })?,
                ProxyJumpSpec::OpenSshAlias { alias, .. } => {
                    let message = tr(
                        self.lang(),
                        "Replace the OpenSSH jump alias with a saved SSH host in the jump route",
                        "请在跳板路由中将 OpenSSH 别名换成已保存的 SSH 主机",
                    );
                    return Err(CoreError::Transport(format!("{message} ({alias})")));
                }
            };
            let ProtocolConfig::Ssh(ssh) = host.protocol else {
                return Err(CoreError::Transport(
                    tr(
                        self.lang(),
                        "A jump host requires an SSH profile",
                        "跳板机必须使用 SSH 主机配置",
                    )
                    .into(),
                ));
            };
            self.resolve_ssh_auth(ssh)
        })?;
        Ok((target, route))
    }

    fn resolve_ssh_auth(&self, mut ssh: SshHostConfig) -> CoreResult<SshHostConfig> {
        if matches!(ssh.auth, AuthMethod::CredentialRef { .. }) {
            let (username, auth) = self.vault.resolve_auth(&ssh.auth).map_err(|error| {
                CoreError::Transport(format!(
                    "{}: {error}",
                    tr(self.lang(), "Credential lookup failed", "读取凭据失败")
                ))
            })?;
            if ssh.username.is_empty()
                && let Some(username) = username
            {
                ssh.username = username;
            }
            ssh.auth = auth;
        }
        Ok(ssh)
    }

    pub(crate) fn launch_saved_host(
        &mut self,
        host: &HostProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launch_saved_host_with_files(host, false, window, cx);
    }

    pub(super) fn launch_saved_host_with_files(
        &mut self,
        host: &HostProfile,
        open_files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launch_saved_host_at(host, open_files, None, window, cx);
    }

    fn launch_saved_host_at(
        &mut self,
        host: &HostProfile,
        open_files: bool,
        workspace_slot: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        let prior_session = self.active_session;
        let profile_id = (!host.meta.id.is_nil()).then_some(host.meta.id);
        let destination = SessionDestination {
            host_profile_id: profile_id,
            address: host.connection_address(),
            temporary_ssh: false,
        };
        let group_name = host.group_id.and_then(|gid| {
            self.vault
                .list_groups()
                .ok()?
                .into_iter()
                .find(|g| g.meta.id == gid)
                .map(|g| g.name)
        });
        match &host.protocol {
            ProtocolConfig::Adb(config) => {
                if open_files {
                    self.open_adb_host_files(config.clone(), window, cx);
                } else {
                    self.launch_adb_session(
                        host.name.clone(),
                        group_name,
                        config.clone(),
                        destination,
                        workspace_slot,
                        window,
                        cx,
                    );
                }
                return;
            }
            ProtocolConfig::Ssh(ssh) => {
                self.launch_ssh_session(
                    host.name.clone(),
                    group_name.or_else(|| Some(host.name.clone())),
                    ssh.clone(),
                    profile_id,
                    false,
                    open_files,
                    window,
                    cx,
                );
            }
            ProtocolConfig::Mosh(_) => {
                self.active_context_menu = None;
                self.active_modal = Some(ActiveModal::LegacyMosh(Box::new(host.clone())));
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            ProtocolConfig::Serial(serial) => match SerialTransport::open(serial) {
                Ok(t) => {
                    self.mount_terminal_transport(
                        host.name.clone(),
                        group_name.or_else(|| Some("Serial".to_string())),
                        Some(destination),
                        Arc::new(t),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                }
                Err(e) => {
                    self.show_toast(
                        format!(
                            "{}: {e}",
                            tr(self.lang(), "Serial open failed", "串口打开失败")
                        ),
                        cx,
                    );
                }
            },
            ProtocolConfig::Telnet(telnet) => {
                if let Some(slot) = workspace_slot {
                    let _ = self.registry.set_state(slot, SessionState::Connecting);
                }
                let cfg = telnet.clone();
                let title = host.name.clone();
                let grp = group_name.or_else(|| Some("Telnet".to_string()));
                let tx = self.async_tx.clone();
                let rt = self.tokio_handle.clone();
                let telnet_failed_prefix = tr(self.lang(), "Telnet failed", "Telnet 连接失败");
                self.show_toast(
                    if self.lang().is_zh() {
                        format!("正在连接 Telnet {}:{}…", cfg.hostname, cfg.port)
                    } else {
                        format!("Connecting telnet {}:{}…", cfg.hostname, cfg.port)
                    },
                    cx,
                );
                self.tokio_handle.spawn(async move {
                    let initial_size = TerminalSize::default();
                    match TelnetTransport::connect(&cfg, initial_size, &rt).await {
                        Ok(t) => {
                            let _ = tx
                                .send(ShellAsyncMessage::TelnetConnected {
                                    title,
                                    group: grp,
                                    destination,
                                    transport: Arc::new(t),
                                    initial_size,
                                    workspace_slot,
                                })
                                .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(ShellAsyncMessage::TelnetFailed {
                                    workspace_slot,
                                    error: format!("{telnet_failed_prefix}: {e}"),
                                })
                                .await;
                        }
                    }
                });
            }
            ProtocolConfig::Rdp(rdp) => {
                let policy =
                    rdp.resolve_clipboard_policy(&self.settings_store.snapshot().rdp_defaults);
                let sess = RdpSession::new_with_policy(rdp.clone(), 1280, 720, policy);
                if let Some(sid) = self.mount_desktop_session(
                    host.name.clone(),
                    group_name.or_else(|| Some("RDP".to_string())),
                    destination,
                    Arc::clone(&sess) as Arc<dyn DesktopTransport>,
                    window,
                    cx,
                ) {
                    let host_key_store = Arc::new(VaultHostKeyStore::new(Arc::clone(&self.vault)));
                    let tx_hk = self.async_tx.clone();
                    let verifier: RdpCertVerifier = Arc::new(move |cert: RdpServerCert| {
                        let store = Arc::clone(&host_key_store);
                        let tx = tx_hk.clone();
                        Box::pin(async move {
                            let challenge = match store.lookup(&cert.host, cert.port) {
                                Some(stored)
                                    if stored.key_type == cert.key_type
                                        && stored.fingerprint_sha256 == cert.fingerprint_sha256 =>
                                {
                                    return Ok(());
                                }
                                Some(stored) => HostKeyChallenge::Mismatch {
                                    host: cert.host.clone(),
                                    port: cert.port,
                                    key_type: cert.key_type.clone(),
                                    expected_vault_pin: true,
                                    expected_fingerprint: stored.fingerprint_sha256,
                                    received_fingerprint: cert.fingerprint_sha256.clone(),
                                    public_key_base64: cert.cert_base64.clone(),
                                },
                                None => HostKeyChallenge::Unknown {
                                    host: cert.host.clone(),
                                    port: cert.port,
                                    key_type: cert.key_type.clone(),
                                    fingerprint_sha256: cert.fingerprint_sha256.clone(),
                                    public_key_base64: cert.cert_base64.clone(),
                                },
                            };
                            let (reply_tx, reply_rx) = oneshot::channel();
                            if tx
                                .send(ShellAsyncMessage::HostKeyChallenge {
                                    source: ssh_sessions::PromptSource::Rdp(sid),
                                    challenge,
                                    reply: reply_tx,
                                })
                                .await
                                .is_err()
                            {
                                return Err(
                                    "RDP certificate verification prompt cancelled".to_string()
                                );
                            }
                            match reply_rx.await.unwrap_or(HostKeyDecision::Reject) {
                                HostKeyDecision::TrustAndSave => {
                                    store
                                        .save(
                                            &cert.host,
                                            cert.port,
                                            StoredHostKey {
                                                key_type: cert.key_type,
                                                public_key_base64: cert.cert_base64,
                                                fingerprint_sha256: cert.fingerprint_sha256,
                                            },
                                        )
                                        .map_err(|error| {
                                            format!(
                                                "Failed to save RDP server certificate for {}:{}: {error}",
                                                cert.host, cert.port
                                            )
                                        })
                                }
                                HostKeyDecision::TrustOnce => Ok(()),
                                HostKeyDecision::Reject => Err(format!(
                                    "RDP server certificate for {}:{} was rejected by user",
                                    cert.host, cert.port
                                )),
                            }
                        })
                    });
                    sess.set_cert_verifier(verifier);
                    let reg = Arc::clone(&self.registry);
                    sess.start(
                        &self.tokio_handle,
                        Arc::new(move |state| {
                            let _ = reg.set_state(sid, state);
                        }),
                    );
                }
            }
            ProtocolConfig::Vnc(vnc) => {
                let sess = VncSession::new(vnc.clone(), 1280, 720);
                if let Some(sid) = self.mount_desktop_session(
                    host.name.clone(),
                    group_name.or_else(|| Some("VNC".to_string())),
                    destination,
                    Arc::clone(&sess) as Arc<dyn DesktopTransport>,
                    window,
                    cx,
                ) {
                    let reg = Arc::clone(&self.registry);
                    sess.start(
                        &self.tokio_handle,
                        Arc::new(move |state| {
                            let _ = reg.set_state(sid, state);
                        }),
                    );
                }
            }
        }
        if let Some(slot) = workspace_slot
            && self.active_session != prior_session
            && let Some(explicit) = self.active_session
        {
            self.place_restored_session(slot, explicit, window, cx);
        }
    }

    fn record_recent_connection(&mut self, metadata: &SessionMetadata) {
        let Some(profile_id) = metadata
            .destination
            .as_ref()
            .and_then(|target| target.host_profile_id)
        else {
            return;
        };
        self.recent_host_ids.retain(|id| *id != profile_id);
        self.recent_host_ids.insert(0, profile_id);
        self.recent_host_ids.truncate(12);
        self.recent_host_times_ms
            .insert(profile_id, session_activity::timestamp_ms());
        self.recent_host_times_ms
            .retain(|id, _| self.recent_host_ids.contains(id));
    }

    pub(super) fn persist_host_file_transfer_protocol(
        &mut self,
        session_id: SessionId,
        protocol: pipit_core::SshFileTransferProtocol,
    ) {
        self.set_ssh_fallback_file_transfer_protocol(session_id, protocol);
        let Some(destination) = self
            .registry
            .get(session_id)
            .and_then(|handle| handle.metadata().destination)
        else {
            return;
        };
        let Some(profile_id) = destination.host_profile_id else {
            return;
        };
        if self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        let Ok(mut host) = self.vault.get_host(profile_id) else {
            return;
        };
        let matches_destination = host
            .try_ssh_config()
            .and_then(|config| self.resolve_ssh_auth(config.clone()).ok())
            .is_some_and(|config| {
                pipit_core::connection_address(&config.username, &config.hostname, config.port)
                    == destination.address
            });
        if !matches_destination {
            return;
        }
        let Some(ssh) = host.try_ssh_config_mut() else {
            return;
        };
        if ssh.file_transfer_protocol == Some(protocol) {
            return;
        }
        ssh.file_transfer_protocol = Some(protocol);
        let revision = host.meta.revision;
        let _ = self.vault.save_host_if_current(host, Some(revision));
    }

    fn detect_host_os(
        &mut self,
        profile_id: Uuid,
        address: String,
        connection: SshConnectionHandle,
    ) {
        if (self.settings.detected_host_os.contains_key(&profile_id)
            && self.settings.detected_host_os_versions.get(&profile_id)
                == Some(&host_os_icon::HOST_OS_PROBE_VERSION))
            || !self.host_probes.insert(profile_id)
        {
            return;
        }
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let system = tokio::time::timeout(Duration::from_secs(6), async {
                let output = connection
                    .exec_stdout_capped(host_os_icon::HOST_OS_PROBE, 8192)
                    .await
                    .unwrap_or_default();
                if let Some(system) = HostOs::from_ssh_probe(&output) {
                    return Some(system);
                }
                let output = connection
                    .exec_stdout_capped("cmd.exe /c ver", 512)
                    .await
                    .ok()?;
                HostOs::from_ssh_probe(&output)
            })
            .await
            .ok()
            .flatten();
            let _ = tx
                .send(ShellAsyncMessage::HostOsDetected {
                    profile_id,
                    address,
                    system,
                })
                .await;
        });
    }

    pub(crate) fn close_session_tab(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.confirm_close_active_session
            && let Some(meta) = self.registry.get(id).map(|h| h.metadata())
            && matches!(meta.state, SessionState::Running | SessionState::Connecting)
        {
            let lang = self.lang();
            let title = if lang.is_zh() {
                format!("关闭正在运行的会话「{}」？", meta.title)
            } else {
                format!("Close active session \"{}\"?", meta.title)
            };
            let detail = tr(
                lang,
                "Closing this tab will terminate the active terminal or SSH session.",
                "关闭此标签将终止当前正在运行的终端或 SSH 会话。",
            );
            let answer = self.request_confirmation(
                ConfirmAction::new(title, tr(lang, "Close", "关闭"), ConfirmTone::Danger)
                    .message(detail)
                    .allow_disable_close_confirmation(),
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if answer.await.ok() == Some(true) {
                    let _ = this.update_in(cx, |shell, window, cx| {
                        shell.force_close_session_tab(id, window, cx);
                    });
                }
            })
            .detach();
            return;
        }
        self.force_close_session_tab(id, window, cx);
    }

    pub(crate) fn close_workspace_tab(
        &mut self,
        tab_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sessions) = self.tab_for_session(tab_id).map(|tab| tab.sessions.clone()) else {
            self.close_session_tab(tab_id, window, cx);
            return;
        };
        if sessions.len() <= 1 {
            self.close_session_tab(sessions.first().copied().unwrap_or(tab_id), window, cx);
            return;
        }
        if self.settings.confirm_close_active_session {
            let active_count = sessions
                .iter()
                .filter(|sid| {
                    self.registry.get(**sid).is_some_and(|h| {
                        matches!(
                            h.metadata().state,
                            SessionState::Running | SessionState::Connecting
                        )
                    })
                })
                .count();
            if active_count > 0 {
                let lang = self.lang();
                let title = if lang.is_zh() {
                    format!(
                        "关闭此标签页及其 {} 个分屏（含 {} 个活跃会话）？",
                        sessions.len(),
                        active_count
                    )
                } else {
                    let pane_word = if sessions.len() == 1 { "pane" } else { "panes" };
                    format!(
                        "Close this tab and its {} {pane_word} ({} active)?",
                        sessions.len(),
                        active_count
                    )
                };
                let detail = tr(
                    lang,
                    "Closing this tab will terminate all active terminal or SSH sessions inside it.",
                    "关闭此标签页将终止其中所有正在运行的终端或 SSH 会话。",
                );
                let answer = self.request_confirmation(
                    ConfirmAction::new(title, tr(lang, "Close", "关闭"), ConfirmTone::Danger)
                        .message(detail)
                        .allow_disable_close_confirmation(),
                    cx,
                );
                cx.spawn_in(window, async move |this, cx| {
                    if answer.await.ok() == Some(true) {
                        let _ = this.update_in(cx, |shell, window, cx| {
                            for sid in sessions {
                                shell.force_close_session_tab(sid, window, cx);
                            }
                        });
                    }
                })
                .detach();
                return;
            }
        }
        for sid in sessions {
            self.force_close_session_tab(sid, window, cx);
        }
    }

    fn force_close_session_tab(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.files.session() == Some(id) {
            self.files.close();
        }
        self.close_tmux_panes(id, window, cx);
        self.workspace_panes.remove(&id);
        self.cancel_session_jobs(id, window, cx);
        self.ai_panel.remove_session(id);
        self.remote_views.remove_session(id);
        self.cancel_ssh_attempt(id, window, cx);
        self.ssh_sessions.remove(&id);
        self.adb_sessions.remove(&id);
        self.close_remote_editors(id, window, cx);
        if self
            .rename_tab
            .as_ref()
            .is_some_and(|rename| rename.session_id == id)
        {
            self.rename_tab = None;
        }
        if let Some(mut st) = self.session_drawers.remove(&id) {
            st.teardown();
        }
        let tab_ix = self.tab_index_for_session(id);
        let owner_dock = tab_ix
            .map(|ix| self.session_tabs[ix].dock_area.clone())
            .unwrap_or_else(|| self.dock_area.clone());
        self.panel_subscriptions.remove(&id);
        if let Some(panel) = self.panels.remove(&id) {
            owner_dock.update(cx, |dock, cx| {
                dock.remove_panel(panel, window, cx);
            });
        }
        let mut sibling_fallback = None;
        if let Some(ix) = tab_ix {
            let tab = &mut self.session_tabs[ix];
            tab.sessions.retain(|sid| *sid != id);
            if tab.sessions.is_empty() {
                self.remove_session_tab_at(ix);
            } else {
                if tab.id == id {
                    tab.id = tab.sessions[0];
                }
                if tab.active_session == id {
                    tab.active_session = tab.sessions[0];
                }
                sibling_fallback = Some(tab.active_session);
            }
        }
        let _ = self.registry.close_session(id);
        self.invalidate_library_drafts(window, cx);
        self.remove_sync_member(id, cx);

        if self.active_session == Some(id) {
            self.active_session = sibling_fallback
                .or_else(|| self.session_tabs.first().map(|tab| tab.active_session))
                .or_else(|| self.registry.list().first().map(|m| m.id));
        }
        if self.active_view == ActiveWorkspaceView::Session(id) {
            self.select_after_session_close(window, cx);
        }
        self.ensure_active_drawer_ready(cx);
        self.sync_pane_focus_states(cx);
        cx.notify();
    }

    fn select_after_session_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self
            .active_session
            .filter(|id| self.panels.contains_key(id))
        {
            self.select_session_tab(id, window, cx);
        } else {
            self.focus_hosts_home(window, cx);
        }
    }

    pub(crate) fn close_other_tabs(
        &mut self,
        keep_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep_sessions: HashSet<SessionId> = self
            .tab_for_session(keep_id)
            .map(|tab| tab.sessions.iter().copied().collect())
            .unwrap_or_else(|| HashSet::from([keep_id]));
        let others: Vec<SessionId> = self
            .registry
            .list()
            .into_iter()
            .map(|m| m.id)
            .filter(|id| !keep_sessions.contains(id))
            .collect();
        if others.is_empty() {
            return;
        }
        if self.settings.confirm_close_active_session {
            let active_count = others
                .iter()
                .filter(|sid| {
                    self.registry.get(**sid).is_some_and(|h| {
                        matches!(
                            h.metadata().state,
                            SessionState::Running | SessionState::Connecting
                        )
                    })
                })
                .count();
            if active_count > 0 {
                let lang = self.lang();
                let title = if lang.is_zh() {
                    format!(
                        "关闭其余 {} 个标签页（含 {} 个活跃会话）？",
                        others.len(),
                        active_count
                    )
                } else {
                    let tab_word = if others.len() == 1 { "tab" } else { "tabs" };
                    format!(
                        "Close {} other {tab_word} ({} active)?",
                        others.len(),
                        active_count
                    )
                };
                let detail = tr(
                    lang,
                    "Closing these tabs will terminate all active terminal or SSH sessions in them.",
                    "关闭这些标签页将终止其中所有正在运行的终端或 SSH 会话。",
                );
                let answer = self.request_confirmation(
                    ConfirmAction::new(title, tr(lang, "Close", "关闭"), ConfirmTone::Danger)
                        .message(detail)
                        .allow_disable_close_confirmation(),
                    cx,
                );
                cx.spawn_in(window, async move |this, cx| {
                    if answer.await.ok() == Some(true) {
                        let _ = this.update_in(cx, |shell, window, cx| {
                            for sid in others {
                                shell.force_close_session_tab(sid, window, cx);
                            }
                        });
                    }
                })
                .detach();
                return;
            }
        }
        for sid in others {
            self.force_close_session_tab(sid, window, cx);
        }
    }

    pub(crate) fn select_session_tab(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() && !self.is_local_terminal_session(id) {
            self.focus_vault_unlock_entry(window, cx);
            return;
        }
        let entering_session = self.contextual_session() != Some(id);
        if let Some(panel) = self.panels.get(&id).cloned() {
            self.files.close();
            if self.active_session != Some(id) {
                self.tmux_focus(id);
            }
            if self
                .command_bar
                .snippet_popover
                .as_ref()
                .is_some_and(|popover| popover.request.session_id != id)
            {
                self.command_bar.snippet_popover = None;
            }
            self.notes.library = false;
            self.snippets.library = false;
            if let Some(tab_ix) = self.tab_index_for_session(id) {
                self.session_tabs[tab_ix].active_session = id;
                self.dock_area = self.session_tabs[tab_ix].dock_area.clone();
            }
            let panel_id = PanelId::from(panel.entity_id());
            self.dock_area.update(cx, |dock, cx| {
                dock.select_panel(panel_id, window, cx);
            });
            self.active_session = Some(id);
            self.leave_workspace_password_entry(window, cx);
            self.active_view = ActiveWorkspaceView::Session(id);
            if entering_session {
                let lang = self.lang();
                self.ai_panel.follow_session(id, lang, window, cx);
            }
            if !self.session_supports_sftp(self.sftp_drawer_session(id))
                && matches!(
                    self.active_right_tool,
                    Some(
                        drawers::RightRailTool::Monitor
                            | drawers::RightRailTool::Containers
                            | drawers::RightRailTool::Processes
                            | drawers::RightRailTool::Tunnels
                    )
                )
            {
                self.active_right_tool = None;
            }
            self.host_telemetry_probes.cancel();
            self.ensure_active_drawer_ready(cx);
            self.sync_pane_focus_states(cx);
            window.focus(&panel.focus_handle(cx), cx);
            cx.notify();
        }
    }

    pub(crate) fn cycle_sidebar_mode(&mut self, _cx: &mut Context<Self>) {
        let next = self.sidebar_mode.cycle_next();
        let _ = self.settings_store.update(|s| {
            s.sidebar_mode = next;
        });
    }

    pub(crate) fn toggle_appearance_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_mode = self.settings.appearance_mode.toggle_dark_light();
        let system_is_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let resolved = {
            let mut reg = self.themes.write();
            reg.resolve_active_theme(
                next_mode,
                &self.settings.dark_theme_id,
                &self.settings.light_theme_id,
                system_is_dark,
            )
            .clone()
        };
        let _ = self.settings_store.update(|s| {
            s.appearance_mode = next_mode;
            s.palette = resolved.palette.clone();
        });
        cx.refresh_windows();
    }

    pub(crate) fn active_panel(&self) -> Option<Entity<SessionPanel>> {
        self.active_session
            .and_then(|id| self.panels.get(&id))
            .cloned()
    }

    pub(crate) fn sync_broadcast_borders(&self, cx: &mut Context<Self>) {
        let bt = self.broadcast_targets.read().clone();
        for (sid, panel) in &self.panels {
            let is_target = bt.contains(sid);
            let paused = self.paused_sync_group.contains(sid);
            panel.update(cx, |p, cx| p.set_broadcast_target(is_target, paused, cx));
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Action handlers
    // -----------------------------------------------------------------------

    fn on_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.spawn_local_pty_tab(None, window, cx);
    }

    fn on_split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active_session(Placement::Right, window, cx);
    }

    fn on_split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active_session(Placement::Bottom, window, cx);
    }

    fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            if let ActiveWorkspaceView::Session(id) = self.active_view
                && self.is_local_terminal_session(id)
            {
                self.close_session_tab(id, window, cx);
            }
            return;
        }
        if self.active_view == ActiveWorkspaceView::Settings {
            self.close_settings_tab(window, cx);
            return;
        }
        if self.file_workspace_visible() {
            self.files.close();
            self.restore_workspace_focus(window, cx);
            cx.notify();
            return;
        }
        if self.notes.library || self.snippets.library {
            self.notes.library = false;
            self.snippets.library = false;
            self.restore_workspace_focus(window, cx);
            cx.notify();
            return;
        }
        if let ActiveWorkspaceView::Session(id) = self.active_view {
            self.close_session_tab(id, window, cx);
        }
    }

    fn on_focus_hosts_home(
        &mut self,
        _: &FocusHostsHome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_hosts_home(window, cx);
    }

    fn on_toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_contextual_left_panel(cx);
        if let ActiveWorkspaceView::Session(id) = self.active_view
            && !self.is_left_sftp_visible(id)
        {
            self.restore_workspace_focus(window, cx);
        }
    }

    fn on_cycle_sidebar_mode(
        &mut self,
        _: &CycleSidebarMode,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        self.cycle_sidebar_mode(cx);
    }

    fn on_toggle_appearance(
        &mut self,
        _: &ToggleAppearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        self.toggle_appearance_mode(window, cx);
    }

    fn on_toggle_search(&mut self, _: &ToggleSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked()
            && !matches!(
                self.active_view,
                ActiveWorkspaceView::Session(id) if self.is_local_terminal_session(id)
            )
        {
            return;
        }
        if let Some(panel) = self.active_panel() {
            panel.update(cx, |p, cx| p.toggle_search(window, cx));
        }
    }

    fn on_quick_connect(&mut self, _: &QuickConnect, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick_connect(window, cx);
    }

    fn on_toggle_command_palette(
        &mut self,
        _: &ToggleCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_command_palette(window, cx);
    }

    fn on_toggle_sftp_drawer(
        &mut self,
        _: &ToggleSftpDrawer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_remote_files(window, cx);
    }

    fn on_toggle_assistant(
        &mut self,
        _: &ToggleAssistant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            self.focus_vault_unlock_entry(window, cx);
            return;
        }
        let closing = self.is_right_tool_selected(RightRailTool::Assistant);
        self.toggle_right_tool(Some(RightRailTool::Assistant), cx);
        if closing {
            self.restore_workspace_focus(window, cx);
        } else {
            self.focus_ai_prompt(window, cx);
        }
    }

    fn on_toggle_recording(
        &mut self,
        _: &ToggleRecording,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked()
            && !matches!(
                self.active_view,
                ActiveWorkspaceView::Session(id) if self.is_local_terminal_session(id)
            )
        {
            return;
        }
        self.toggle_active_recording(cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_tab(SettingsSection::General, window, cx);
    }

    fn on_toggle_vault_lock(
        &mut self,
        _: &ToggleVaultLock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_vault_modal(window, cx);
    }

    fn on_new_host(&mut self, _: &NewHost, window: &mut Window, cx: &mut Context<Self>) {
        self.open_host_editor(None, window, cx);
    }

    fn on_new_group(&mut self, _: &NewGroup, window: &mut Window, cx: &mut Context<Self>) {
        self.open_group_editor(window, cx);
    }

    fn on_cycle_theme(&mut self, _: &CycleTheme, _window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        let next = {
            let mut reg = self.themes.write();
            reg.cycle_next().clone()
        };
        let _ = self.settings_store.update(|s| {
            if next.is_dark {
                s.appearance_mode = pipit_core::AppearanceMode::Dark;
                s.dark_theme_id = next.id.clone();
            } else {
                s.appearance_mode = pipit_core::AppearanceMode::Light;
                s.light_theme_id = next.id.clone();
            }
            s.palette = next.palette.clone();
        });
        self.toast_message = Some(format!(
            "{}: {}",
            tr(self.lang(), "Theme", "主题"),
            next.name
        ));
        cx.refresh_windows();
        cx.notify();
    }

    fn on_open_sync_settings(
        &mut self,
        _: &OpenSyncSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_tab(SettingsSection::Cloud, window, cx);
    }

    pub(crate) fn toggle_broadcast_default(&mut self, cx: &mut Context<Self>) {
        self.show_sync_group(cx);
    }

    fn on_toggle_broadcast(
        &mut self,
        _: &ToggleBroadcast,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        self.toggle_broadcast_default(cx);
    }

    fn on_zoom_in(&mut self, _: &ZoomIn, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_panel() {
            panel.update(cx, |p, cx| p.zoom_in(cx));
        }
        cx.notify();
    }

    fn on_zoom_out(&mut self, _: &ZoomOut, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_panel() {
            panel.update(cx, |p, cx| p.zoom_out(cx));
        }
        cx.notify();
    }

    fn on_zoom_reset(&mut self, _: &ZoomReset, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_panel() {
            panel.update(cx, |p, cx| p.reset_zoom(cx));
        }
        cx.notify();
    }

    fn on_quit(&mut self, _: &Quit, _window: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }
}

impl Focusable for AppShell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Vault events are asynchronous; overlays must honor the gate in this frame.
        if self.workspace_ui_locked() {
            self.home_selected_hosts.clear();
            self.home_focused_host = None;
            self.home_focused_group = None;
            self.home_search_collapsed_groups.clear();
            self.active_context_menu = None;
            self.last_context_menu = None;
            if let Some(ActiveModal::HostImport(import_modal)) = self.active_modal.as_mut() {
                import_modal.clear_secrets(window, cx);
            }
            self.active_modal = None;
            self.closing_modal = None;
        } else if self.is_hosts_inventory() && self.vault.status() != VaultStatus::Unlocked {
            self.home_selected_hosts.clear();
            self.home_focused_host = None;
            self.home_focused_group = None;
            self.home_search_collapsed_groups.clear();
            self.active_context_menu = None;
            self.last_context_menu = None;
            self.toast_message = None;
            self.last_toast = None;
            if !matches!(
                self.active_modal,
                Some(ActiveModal::VaultSetup { .. } | ActiveModal::ExternalLink(_))
            ) {
                if let Some(ActiveModal::HostImport(import_modal)) = self.active_modal.as_mut() {
                    import_modal.clear_secrets(window, cx);
                }
                self.active_modal = None;
            }
            self.closing_modal = None;
        }
        self.remote_views.sync_filter(window, cx);
        self.sync_remote_ops(window.is_visible(), cx);
        self.sync_file_conflict(window, cx);
        let palette = crate::ui_theme::UiSemanticPalette::current(cx);
        let bg = palette.canvas;
        let fg = palette.text_primary;
        let popover_bg = palette.popover;
        let border_color = palette.border_strong;
        let viewport = window.viewport_size();
        crate::smooth_scroll::set_reduced_motion(self.settings.reduce_motion, cx);
        let reduced = motion::reduced_motion(self.settings.reduce_motion, cx);

        // Contextual Apple Full-Height Split View Body:
        // Left Contextual Panel (Home Group Source List | Auto-Left SFTP on SSH | Hidden on non-SSH)
        // | Center Column (Hosts Home Gallery OR Broadcast Banner + DockArea + Optional Terminal Status Strip)
        // | Collapsible Right Inspector (when active)
        // | Far-Right 38px Utility Icon Rail
        let mut body = h_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .h_full()
            .overflow_hidden();
        let workspace_locked = self.workspace_ui_locked();
        let local_terminal_active = workspace_locked
            && matches!(
                self.active_view,
                ActiveWorkspaceView::Session(id) if self.is_local_terminal_session(id)
            );
        let locked_gate_visible = workspace_locked && !local_terminal_active;
        let notes_page = !workspace_locked && self.notes.library;
        let snippets_page = !workspace_locked && self.snippets.library;
        let vault_status = self.displayed_vault_status();
        let has_protected_sessions = workspace_locked
            && self
                .registry
                .list()
                .iter()
                .any(|session| session.destination.as_ref().is_some());
        let protected_session = self
            .contextual_session()
            .is_some_and(|id| self.session_is_locked(id));
        let files_page = !workspace_locked && self.file_workspace_visible();
        let settings_page = !workspace_locked
            && self.active_view == ActiveWorkspaceView::Settings
            && self.settings_tab.is_some();
        let recent_page = !workspace_locked
            && self.active_view == ActiveWorkspaceView::HostsHome
            && !notes_page
            && !snippets_page
            && !files_page
            && self.home_group_filter == HomeGroupFilter::Recent;
        let is_home = !workspace_locked
            && self.active_view == ActiveWorkspaceView::HostsHome
            && !notes_page
            && !snippets_page
            && !files_page
            && !recent_page;
        let vault_gate_visible = locked_gate_visible
            || (vault_status != VaultStatus::Unlocked && (notes_page || snippets_page));
        let home_inventory_visible = is_home;
        let source_open =
            home_inventory_visible && !workspace_locked && self.home_left_sidebar_open;
        let sftp_open = !workspace_locked
            && !protected_session
            && !notes_page
            && !snippets_page
            && !files_page
            && !settings_page
            && match self.active_view {
                ActiveWorkspaceView::Session(id) => self.is_left_sftp_visible(id),
                ActiveWorkspaceView::HostsHome | ActiveWorkspaceView::Settings => false,
            };
        let show_session_rail = !workspace_locked
            && !protected_session
            && self.contextual_session().is_some()
            && !self.right_rail_session_tools().is_empty();
        let show_utility_rail = show_session_rail;
        let show_command_jobs_inspector =
            self.active_right_tool == Some(RightRailTool::CommandJobs);
        let show_assistant_inspector =
            !workspace_locked && self.active_right_tool == Some(RightRailTool::Assistant);
        let show_global_inspector = show_command_jobs_inspector
            || show_assistant_inspector
            || ((home_inventory_visible || files_page)
                && self
                    .active_right_tool
                    .is_some_and(RightRailTool::available_on_hosts));
        let right_open = (show_session_rail || show_global_inspector)
            && self.active_right_tool.is_some()
            && !notes_page
            && !snippets_page;
        if right_open {
            self.last_right_tool = self.active_right_tool;
        }
        let source = motion::presence(
            "home-source-list-motion",
            source_open,
            PresenceKind::Panel,
            reduced,
            window,
            cx,
        );
        let sftp = motion::presence(
            "left-sftp-motion",
            sftp_open,
            PresenceKind::Panel,
            reduced,
            window,
            cx,
        );
        let right = motion::presence(
            "right-inspector-motion",
            right_open,
            PresenceKind::Panel,
            reduced,
            window,
            cx,
        );
        let reserve_right_inspector =
            show_session_rail || ((home_inventory_visible || files_page) && right.should_render());
        let sftp_width = px(self.settings.clamped_sftp_width());
        let inspector_width = px(self.clamped_right_inspector_width());
        if self.sftp_resizing.is_some() && sftp_open {
            self.left_sftp_layout_width = sftp_width;
        } else {
            motion::settle_panel_width(&mut self.left_sftp_layout_width, sftp_width, sftp.phase);
        }
        if self.right_inspector_resizing.is_some() && right_open {
            self.right_inspector_layout_width = inspector_width;
        } else {
            motion::settle_panel_width(
                &mut self.right_inspector_layout_width,
                inspector_width,
                right.phase,
            );
        }

        let left_rail_width_px = match self.sidebar_mode {
            SidebarMode::Expanded => crate::design_tokens::EXPANDED_NAV_RAIL_WIDTH_PX,
            SidebarMode::IconRail => crate::design_tokens::ICON_RAIL_WIDTH_PX,
            SidebarMode::Hidden => 0.0,
        };

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum WorkspacePageKey {
            VaultGate,
            Settings,
            Snippets,
            Notes,
            Files,
            Hosts,
            Recent,
            Session(SessionId),
        }
        let page_key = if vault_gate_visible {
            WorkspacePageKey::VaultGate
        } else if settings_page {
            WorkspacePageKey::Settings
        } else if snippets_page {
            WorkspacePageKey::Snippets
        } else if notes_page {
            WorkspacePageKey::Notes
        } else if files_page {
            WorkspacePageKey::Files
        } else if recent_page {
            WorkspacePageKey::Recent
        } else {
            match self.active_view {
                ActiveWorkspaceView::HostsHome => WorkspacePageKey::Hosts,
                ActiveWorkspaceView::Session(session_id) => WorkspacePageKey::Session(session_id),
                ActiveWorkspaceView::Settings => WorkspacePageKey::Settings,
            }
        };
        let page_progress =
            motion::enter_progress("workspace-page-motion", page_key, reduced, window, cx);

        let mut page_content = h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .top(motion::surface_offset(page_progress))
            .opacity(page_progress);

        if vault_gate_visible {
            page_content = page_content.child(self.render_workspace_vault_gate(vault_status, cx));
        } else if let Some(settings_view) = self.settings_tab.clone().filter(|_| settings_page) {
            page_content = page_content.child(settings_view);
        } else if snippets_page {
            page_content = page_content.child(self.render_snippets_library(window, cx));
        } else if notes_page {
            page_content = page_content.child(self.render_notes_library(window, cx));
        } else if files_page {
            let width = f32::from(viewport.width)
                - left_rail_width_px
                - if show_utility_rail {
                    RIGHT_UTILITY_RAIL_WIDTH_PX
                } else {
                    0.0
                }
                - if viewport.width >= px(820.0) && reserve_right_inspector {
                    f32::from(self.right_inspector_layout_width)
                } else {
                    0.0
                };
            page_content = page_content.child(self.render_file_workspace(width, cx));
        } else if recent_page {
            let width = viewport.width - px(left_rail_width_px);
            let center = v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .child(self.render_recent_page(width, cx));
            page_content = page_content.child(center);
        } else {
            match self.active_view {
                ActiveWorkspaceView::HostsHome | ActiveWorkspaceView::Settings => {
                    if source.should_render() {
                        body =
                            body.child(drawer_spacer(px(HOSTS_HUB_NAV_WIDTH_PX) * source.progress));
                    }
                    let width = viewport.width
                        - px(left_rail_width_px)
                        - px(HOSTS_HUB_NAV_WIDTH_PX) * source.progress
                        - if show_utility_rail {
                            px(RIGHT_UTILITY_RAIL_WIDTH_PX)
                        } else {
                            px(0.0)
                        }
                        - if viewport.width >= px(820.0) && reserve_right_inspector {
                            self.right_inspector_layout_width
                        } else {
                            px(0.0)
                        };
                    let center = v_flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(self.render_home_gallery(width, window, cx));
                    page_content = page_content.child(center);
                }
                ActiveWorkspaceView::Session(session_id) => {
                    if protected_session {
                        page_content = page_content.child(
                            self.render_workspace_vault_gate(self.displayed_vault_status(), cx),
                        );
                    } else {
                        if self.session_supports_sftp(self.sftp_drawer_session(session_id)) {
                            if sftp.should_render() {
                                body = body.child(drawer_spacer(
                                    self.left_sftp_layout_width
                                        .max(drawers::left_sftp_collapsed_width(&palette)),
                                ));
                            } else {
                                body = body.child(self.render_left_sftp_collapsed(cx));
                            }
                        }
                        let mut center_col = v_flex()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .h_full()
                            .overflow_hidden();
                        if let Some(connection_status) = self.render_ssh_status(session_id, cx) {
                            center_col = center_col.child(connection_status);
                        }
                        if let Some(connection_status) = self.render_adb_status(session_id, cx) {
                            center_col = center_col.child(connection_status);
                        }
                        if let Some(restore_status) = self.render_workspaces_status(session_id, cx)
                        {
                            center_col = center_col.child(restore_status);
                        }

                        // While the Vault is locked, only the selected local or public
                        // pane is mounted. The saved split stays intact for unlock.
                        let panes = if has_protected_sessions {
                            self.panels.get(&session_id).map_or_else(
                                || div().into_any_element(),
                                |panel| panel.clone().into_any_element(),
                            )
                        } else {
                            self.dock_area.clone().into_any_element()
                        };
                        center_col = center_col.child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .size_full()
                                .overflow_hidden()
                                .child(panes),
                        );

                        if self.settings.show_terminal_status_bar
                            && let Some(handle) = self.registry.get(session_id)
                            && handle.kind() == SessionKind::Terminal
                        {
                            center_col =
                                center_col.child(self.render_status_bar(&handle.metadata(), cx));
                        }

                        page_content = page_content.child(center_col);
                    }
                }
            }
        }
        body = body.child(page_content);

        let reserved_inspector_width = if viewport.width < px(820.0) || !reserve_right_inspector {
            px(0.0)
        } else {
            self.right_inspector_layout_width
        };
        if reserved_inspector_width > px(0.0) {
            body = body.child(drawer_spacer(reserved_inspector_width));
        }
        if show_utility_rail {
            body = body.child(self.render_right_utility_rail(cx));
        }
        if home_inventory_visible && source.should_render() {
            body = body.child(drawer_layer(
                px(HOSTS_HUB_NAV_WIDTH_PX),
                source.progress,
                None,
                source_open,
                self.render_home_source_list(cx),
            ));
        } else if !protected_session
            && !notes_page
            && !snippets_page
            && !files_page
            && sftp.should_render()
            && self
                .contextual_session()
                .is_some_and(|id| self.session_supports_sftp(self.sftp_drawer_session(id)))
        {
            body = body.child(drawer_layer(
                sftp_width,
                sftp.progress,
                None,
                sftp_open,
                self.render_left_sftp_panel(cx),
            ));
        }
        if right.should_render() {
            if let Some(tool) = self.last_right_tool {
                body = body.child(drawer_layer(
                    inspector_width,
                    right.progress,
                    Some(px(if show_utility_rail {
                        RIGHT_UTILITY_RAIL_WIDTH_PX
                    } else {
                        0.0
                    })),
                    right_open,
                    self.render_right_inspector(tool, cx),
                ));
            }
        } else {
            self.last_right_tool = None;
        }

        let workspace = h_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .when(self.sidebar_mode == SidebarMode::Expanded, |row| {
                row.child(self.render_sidebar_expanded(window, cx))
            })
            .when(self.sidebar_mode == SidebarMode::IconRail, |row| {
                row.child(self.render_icon_rail(window, cx))
            })
            .child(body);

        let mut root = v_flex()
            .id("pipit-app-shell")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(bg)
            .text_color(fg)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::handle_global_key_down))
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.vault.touch_activity()))
            .on_scroll(cx.listener(|this, _, _, _| this.vault.touch_activity()))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.last_user_pointer != Some(event.position) {
                    this.last_user_pointer = Some(event.position);
                    this.vault.touch_activity();
                }
                if this.sftp_resizing.is_some() {
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.finish_sftp_resize(cx);
                    } else {
                        this.update_sftp_resize(
                            f32::from(event.position.x),
                            f32::from(window.viewport_size().width),
                            cx,
                        );
                    }
                }
                if this.right_inspector_resizing.is_some() {
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.finish_right_inspector_resize(cx);
                    } else {
                        this.update_right_inspector_resize(
                            f32::from(event.position.x),
                            f32::from(window.viewport_size().width),
                            cx,
                        );
                    }
                }
                if this.ai_composer_is_resizing() {
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.finish_ai_composer_resize(cx);
                    } else {
                        this.update_ai_composer_resize(
                            f32::from(event.position.y),
                            f32::from(window.viewport_size().height),
                            cx,
                        );
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_sftp_resize(cx);
                    this.finish_right_inspector_resize(cx);
                    this.finish_ai_composer_resize(cx);
                }),
            )
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_focus_hosts_home))
            .on_action(cx.listener(Self::on_split_right))
            .on_action(cx.listener(Self::on_split_down))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_cycle_sidebar_mode))
            .on_action(cx.listener(Self::on_toggle_appearance))
            .on_action(cx.listener(Self::on_toggle_search))
            .on_action(cx.listener(Self::on_quick_connect))
            .on_action(cx.listener(Self::on_toggle_command_palette))
            .on_action(cx.listener(|this, _: &crate::OpenSnippets, window, cx| {
                this.run_workspace_tool(titlebar::WorkspaceTool::Snippets, window, cx);
            }))
            .on_action(cx.listener(Self::on_toggle_sftp_drawer))
            .on_action(cx.listener(Self::on_toggle_assistant))
            .on_action(cx.listener(Self::on_toggle_recording))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_toggle_vault_lock))
            .on_action(cx.listener(|this, _: &FillCredential, window, cx| {
                if this.workspace_ui_locked() {
                    return;
                }
                if let Some(session_id) = this.active_session {
                    this.open_credential_fill(session_id, window, cx);
                }
            }))
            .on_action(cx.listener(Self::on_new_host))
            .on_action(cx.listener(Self::on_new_group))
            .on_action(cx.listener(Self::on_cycle_theme))
            .on_action(cx.listener(Self::on_open_sync_settings))
            .on_action(cx.listener(Self::on_toggle_broadcast))
            .on_action(cx.listener(Self::on_zoom_in))
            .on_action(cx.listener(Self::on_zoom_out))
            .on_action(cx.listener(Self::on_zoom_reset))
            .on_action(cx.listener(Self::on_quit))
            .child(self.render_titlebar(viewport.width < px(800.0), window, cx))
            .child(workspace);

        let toast_active = self.toast_message.is_some();
        if toast_active {
            if self.toast_message != self.last_toast {
                self.last_toast.clone_from(&self.toast_message);
                let expected = self.toast_message.clone();
                self.toast_dismiss_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(4)).await;
                    let _ = this.update(cx, |shell, cx| {
                        if shell.toast_message == expected {
                            shell.toast_message = None;
                            shell.toast_dismiss_task = None;
                            cx.notify();
                        }
                    });
                }));
            }
        } else {
            self.toast_dismiss_task = None;
        }
        let toast_sample = motion::presence(
            "shell-toast-motion",
            toast_active,
            PresenceKind::Overlay,
            reduced,
            window,
            cx,
        );
        if !toast_sample.should_render() {
            self.last_toast = None;
        }
        let toast_right_base = if show_utility_rail {
            RIGHT_UTILITY_RAIL_WIDTH_PX + 12.0
        } else {
            12.0
        };
        let toast_max_w =
            px((f32::from(viewport.width) - toast_right_base - 16.0).clamp(240.0, 420.0));
        if let Some(ref toast) = self.last_toast {
            let lang = self.lang();
            root = root.child(
                h_flex()
                    .id("pipit-toast")
                    .absolute()
                    .bottom(px(36.0))
                    .right(px(toast_right_base - 16.0 * (1.0 - toast_sample.progress)))
                    .opacity(toast_sample.progress)
                    .max_w(toast_max_w)
                    .overflow_hidden()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(palette.radius_control())
                    .bg(popover_bg)
                    .border_1()
                    .border_color(border_color)
                    .shadow_md()
                    .items_center()
                    .text_size(palette.font_item())
                    .text_color(fg)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .text_color(palette.info_fg)
                            .child(Icon::new(IconName::Info).small()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .child(toast.clone()),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Button::new("pipit-toast-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(tr(lang, "Dismiss", "关闭"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toast_message = None;
                                    this.toast_dismiss_task = None;
                                    cx.notify();
                                })),
                        ),
                    )
                    .when(!toast_active, |el| el.child(motion::exiting_shield()))
                    .test_support(),
            );
        }

        let menu_active = self.active_context_menu.is_some();
        if let Some(menu) = self.active_context_menu.as_ref() {
            self.last_context_menu = Some((menu.clone(), self.context_menu_selected));
        }
        let menu_sample = motion::presence(
            "shell-menu-motion",
            menu_active,
            PresenceKind::Menu,
            reduced,
            window,
            cx,
        );
        if !menu_sample.should_render() {
            self.last_context_menu = None;
        }
        if let Some(menu) = self.last_context_menu.clone() {
            root = root.child(self.render_context_menu(
                viewport,
                menu,
                menu_active,
                menu_sample.progress,
                cx,
            ));
        }

        if snippets_page && vault_status == VaultStatus::Unlocked {
            root = root.children(self.snippet_dialog(window, cx));
        }
        if notes_page && vault_status == VaultStatus::Unlocked {
            root = root.children(self.note_dialog(window, cx));
        }
        if let Some(popover) = self.render_terminal_snippet_popover(viewport, window, cx) {
            root = root.child(popover);
        }
        self.present_external_link(window, cx);
        #[cfg(any(windows, target_os = "macos"))]
        self.present_external_tool(window, cx);
        let modal_active = self.active_modal.is_some();
        let modal_sample = motion::presence(
            "shell-modal-motion",
            modal_active,
            PresenceKind::Overlay,
            reduced,
            window,
            cx,
        );
        if modal_active || !modal_sample.should_render() {
            self.closing_modal = None;
        }
        if let Some(modal) = self.active_modal.as_ref().or(self.closing_modal.as_ref()) {
            root = root.child(self.render_modal(
                modal,
                modal_active,
                modal_sample.progress,
                viewport,
                window,
                cx,
            ));
        }

        if self.sftp_resizing.is_some()
            || self.right_inspector_resizing.is_some()
            || self.ai_composer_is_resizing()
        {
            let mut overlay = div()
                .id("panel-resize-overlay")
                .absolute()
                .inset_0()
                .occlude();
            if self.ai_composer_is_resizing() {
                overlay = overlay.cursor_row_resize();
            } else {
                overlay = overlay.cursor_col_resize();
            }
            root = root.child(
                overlay
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                        cx.stop_propagation();
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.finish_sftp_resize(cx);
                            this.finish_right_inspector_resize(cx);
                            this.finish_ai_composer_resize(cx);
                        } else {
                            let x = f32::from(event.position.x);
                            let vw = f32::from(window.viewport_size().width);
                            if this.sftp_resizing.is_some() {
                                this.update_sftp_resize(x, vw, cx);
                            }
                            if this.right_inspector_resizing.is_some() {
                                this.update_right_inspector_resize(x, vw, cx);
                            }
                            if this.ai_composer_is_resizing() {
                                this.update_ai_composer_resize(
                                    f32::from(event.position.y),
                                    f32::from(window.viewport_size().height),
                                    cx,
                                );
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.finish_sftp_resize(cx);
                            this.finish_right_inspector_resize(cx);
                            this.finish_ai_composer_resize(cx);
                        }),
                    ),
            );
        }

        let vault_for_scroll = Arc::clone(&self.vault);
        CaptureScrollActivity::new(root, move |_, _| vault_for_scroll.touch_activity())
    }
}

fn drawer_spacer(width: Pixels) -> Div {
    div().w(width).h_full().flex_shrink_0()
}

fn drawer_layer(
    width: Pixels,
    progress: f32,
    right_offset: Option<Pixels>,
    interactive: bool,
    child: impl IntoElement,
) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(width * progress)
        .overflow_hidden()
        .opacity(progress)
        .when(progress > 0.0, |el| el.shadow_lg())
        .map(|el| match right_offset {
            Some(offset) => el.right(offset),
            None => el.left_0(),
        })
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .w(width)
                .map(|el| {
                    if right_offset.is_some() {
                        el.right_0()
                    } else {
                        el.left_0()
                    }
                })
                .occlude()
                .child(child),
        )
        .when(!interactive, |el| el.child(motion::exiting_shield()))
}

fn first_tab_group_active_panel(node: &PaneNode) -> Option<PanelId> {
    match node.kind() {
        PaneRef::Tabs { panels, active_ix } => panels.get(active_ix).copied(),
        PaneRef::Split { children, .. } => children.iter().find_map(first_tab_group_active_panel),
    }
}
