//! Consent and transient lifetimes for authenticated local tool callers.

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dock::{DockPlacement, PanelHandle, PanelId};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pipit_core::external_tools::{
    ExternalToolRequest, TemporaryCredential, ToolProtocol, ToolResultCode,
};
use pipit_core::{
    AuthMethod, CoreResult, FileSessionControl, HostProfile, ProtocolConfig, ResolvedLanguage,
    SessionDestination, SessionEvent, SessionId, SessionMetadata, SessionState, SshHostConfig,
    TerminalSize, VaultRecordMeta,
};
use pipit_plugin_ipc::{HandoffRequest, ToolReply, now_ms};
use pipit_transport::{
    SftpService, SshAttempt, SshConnectionHandle, SshStage, SshTransport, inline_jump,
};
use pipit_ui_controls::Button;
use uuid::Uuid;

use super::drawers::SessionDrawerState;
use super::ssh_sessions::PromptSource;
use super::{ActiveModal, ActiveWorkspaceView, AppShell, SessionTab, ShellAsyncMessage};
use crate::actions::ui_mono_font;
use crate::design_tokens::{MODAL_WIDTH_MD_PX, SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{inset_group_card, modal_header_title, modal_shell, protocol_badge};
use crate::ui_theme::UiSemanticPalette;
use crate::{SessionPanel, SessionPanelEvent};

fn localized_tool_result(lang: ResolvedLanguage, code: ToolResultCode) -> &'static str {
    match code {
        ToolResultCode::Completed => tr(
            lang,
            "The tool session ended normally.",
            "外部工具会话已正常结束。",
        ),
        ToolResultCode::Cancelled => tr(
            lang,
            "The tool request was cancelled.",
            "外部工具请求已取消。",
        ),
        ToolResultCode::Rejected => tr(
            lang,
            "The tool request was rejected.",
            "外部工具请求已被拒绝。",
        ),
        ToolResultCode::PluginUnavailable => tr(
            lang,
            "The tool plugin is disabled or unavailable. Enable or reimport it in Plugin Management.",
            "外部工具插件已停用或不可用，请在插件管理中启用或重新导入。",
        ),
        ToolResultCode::InvalidRequest => {
            tr(lang, "The tool request is invalid.", "外部工具请求无效。")
        }
        ToolResultCode::DeliveryFailed => tr(
            lang,
            "The tool request could not be delivered securely.",
            "外部工具请求未能安全传递。",
        ),
        ToolResultCode::Expired => tr(lang, "The tool request expired.", "外部工具请求已过期。"),
        ToolResultCode::QueueFull => tr(
            lang,
            "The workspace request queue is full.",
            "工作台请求队列已满。",
        ),
        ToolResultCode::AuthenticationFailed => tr(
            lang,
            "Tool session authentication failed.",
            "外部工具会话认证失败。",
        ),
        ToolResultCode::ConnectionFailed => tr(
            lang,
            "The tool session connection failed.",
            "外部工具会话连接失败。",
        ),
        ToolResultCode::CallerDisconnected => tr(
            lang,
            "The tool caller disconnected.",
            "外部工具调用方已断开连接。",
        ),
        ToolResultCode::WorkspaceExited => tr(
            lang,
            "The workspace exited before the tool session completed.",
            "工作台在外部工具会话完成前已退出。",
        ),
        ToolResultCode::ProtocolMismatch => tr(
            lang,
            "The tool communication version is not supported.",
            "不支持的外部工具通信协议版本。",
        ),
    }
}

const MAX_PENDING_TOOLS: usize = 8;

pub(crate) enum ExternalToolEvent {
    Cancelled(Uuid),
    SftpReady(SessionId, Uuid, Result<Arc<SftpService>, ToolResultCode>),
}

struct ActiveTool {
    reply: ToolReply,
    connected: bool,
    file: Option<Arc<ExternalFileControl>>,
    keep_on_caller_exit: bool,
}

#[derive(Default)]
pub(super) struct ExternalToolsState {
    pending: VecDeque<HandoffRequest>,
    active: HashMap<SessionId, ActiveTool>,
    save_prompt_for: Option<Uuid>,
    save_prompt_checked: bool,
    password_visible_for: Option<Uuid>,
    save_password_checked: bool,
}

impl ExternalToolsState {
    pub(super) fn set_save_prompt(&mut self, request_id: Uuid, checked: bool) {
        self.save_prompt_for = Some(request_id);
        self.save_prompt_checked = checked;
        if !checked {
            self.save_password_checked = false;
        }
    }

    fn save_prompt_for(&self, request_id: Uuid) -> Option<bool> {
        (self.save_prompt_for == Some(request_id)).then_some(self.save_prompt_checked)
    }

    pub(super) fn set_save_password(&mut self, request_id: Uuid, checked: bool) {
        self.save_password_checked = checked;
        if checked {
            self.save_prompt_for = Some(request_id);
            self.save_prompt_checked = true;
        }
    }

    pub(super) fn save_password_for(&self, request_id: Uuid) -> bool {
        self.save_prompt_for == Some(request_id) && self.save_password_checked
    }

    pub(super) fn toggle_password_visibility(&mut self, request_id: Uuid) {
        self.password_visible_for = if self.password_visible_for == Some(request_id) {
            None
        } else {
            Some(request_id)
        };
    }

    pub(super) fn password_visible_for(&self, request_id: Uuid) -> bool {
        self.password_visible_for == Some(request_id)
    }

    fn clear_save_prompt(&mut self, request_id: Uuid) {
        if self.save_prompt_for == Some(request_id) {
            self.save_prompt_for = None;
            self.save_prompt_checked = false;
            self.save_password_checked = false;
        }
        if self.password_visible_for == Some(request_id) {
            self.password_visible_for = None;
        }
    }
}

impl Drop for ExternalToolsState {
    fn drop(&mut self) {
        for request in self.pending.drain(..) {
            request.reply.finish(ToolResultCode::WorkspaceExited, None);
        }
        for (id, active) in self.active.drain() {
            if let Some(file) = active.file {
                let _ = file.close();
            }
            active
                .reply
                .finish(ToolResultCode::WorkspaceExited, Some(id.0));
        }
    }
}

struct FileConnection {
    closed: bool,
    connection: Option<SshConnectionHandle>,
}

struct ExternalFileControl {
    attempt: SshAttempt,
    reply: Mutex<Option<ToolReply>>,
    runtime: tokio::runtime::Handle,
    state: Mutex<FileConnection>,
}

impl ExternalFileControl {
    fn new(attempt: SshAttempt, reply: ToolReply, runtime: tokio::runtime::Handle) -> Self {
        Self {
            attempt,
            reply: Mutex::new(Some(reply)),
            runtime,
            state: Mutex::new(FileConnection {
                closed: false,
                connection: None,
            }),
        }
    }

    fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .closed
    }

    fn bind(&self, connection: SshConnectionHandle) -> bool {
        let reply = self
            .reply
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closed || reply.as_ref().is_none_or(ToolReply::is_abandoned) {
            self.attempt.cancel();
            self.runtime.spawn(async move {
                let _use_lease = reply;
                let _ = tokio::time::timeout(Duration::from_secs(2), connection.disconnect_route())
                    .await;
            });
            return false;
        }
        state.connection = Some(connection);
        true
    }

    fn connection(&self) -> Option<SshConnectionHandle> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .connection
            .clone()
    }
}

impl FileSessionControl for ExternalFileControl {
    fn close(&self) -> CoreResult<()> {
        self.attempt.cancel();
        let connection = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.closed = true;
            state.connection.take()
        };
        let reply = self
            .reply
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(connection) = connection {
            self.runtime.spawn(async move {
                let _use_lease = reply;
                let _ = tokio::time::timeout(Duration::from_secs(2), connection.disconnect_route())
                    .await;
            });
        }
        Ok(())
    }
}

impl Drop for ExternalFileControl {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl AppShell {
    /// Only the authenticated application listener can supply this independent entry point.
    pub fn queue_external_tool(
        &mut self,
        request: HandoffRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = request.request.request_id;
        if request.request.validate(now_ms()).is_err() || request.reply.is_cancelled() {
            request.reply.finish(ToolResultCode::Expired, None);
            return;
        }
        if self
            .external_tools
            .pending
            .iter()
            .any(|entry| entry.request.request_id == id)
            || self
                .external_tools
                .active
                .values()
                .any(|active| active.reply.request_id() == id)
        {
            request.reply.finish(ToolResultCode::InvalidRequest, None);
            return;
        }
        if self.external_tools.pending.len() >= MAX_PENDING_TOOLS {
            request.reply.finish(ToolResultCode::QueueFull, None);
            return;
        }
        let reply = request.reply.clone();
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let mut changes = reply.subscribe();
            loop {
                let state = changes.borrow_and_update().clone();
                if state.cancelled {
                    let _ = tx
                        .send(ShellAsyncMessage::ExternalTool(
                            ExternalToolEvent::Cancelled(id),
                        ))
                        .await;
                    break;
                }
                if state.result.is_some() {
                    break;
                }
                if !state.confirmed && now_ms() >= reply.expires_at_ms() {
                    reply.cancel(ToolResultCode::Expired);
                    continue;
                }
                let wait = Duration::from_millis((reply.expires_at_ms() - now_ms()).max(1) as u64);
                tokio::select! {
                    changed = changes.changed() => { if changed.is_err() { break; } },
                    _ = tokio::time::sleep(wait) => {},
                }
            }
        });
        self.external_tools.pending.push_back(request);
        if !self.workspace_ui_unlocked() {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Unlock the workspace to confirm the external tool request.",
                    "请先解锁工作台，再确认外部工具的连接请求。",
                )
                .into(),
            );
        } else {
            self.present_external_tool(window, cx);
        }
        window.activate_window();
        cx.notify();
    }

    pub(super) fn present_external_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while self
            .external_tools
            .pending
            .front()
            .is_some_and(|entry| entry.reply.is_cancelled())
        {
            if let Some(entry) = self.external_tools.pending.pop_front() {
                entry.reply.finish(ToolResultCode::Expired, None);
            }
        }
        if self.workspace_ui_unlocked()
            && self.active_modal.is_none()
            && let Some(entry) = self.external_tools.pending.front()
        {
            self.active_modal = Some(ActiveModal::ExternalTool(entry.request.request_id));
            self.active_context_menu = None;
            window.focus(&self.focus_handle, cx);
        }
    }

    pub(super) fn cancel_external_tool(&mut self, id: Uuid) {
        if let Some(index) = self
            .external_tools
            .pending
            .iter()
            .position(|entry| entry.request.request_id == id)
            && let Some(entry) = self.external_tools.pending.remove(index)
        {
            entry.reply.finish(ToolResultCode::Cancelled, None);
        }
    }

    #[cfg(test)]
    fn confirm_external_tool(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_external_tool_with_save(id, None, window, cx);
    }

    fn confirm_external_tool_with_save(
        &mut self,
        id: Uuid,
        save_to_hosts: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_ui_unlocked() {
            if self.vault.status() == pipit_core::VaultStatus::Uninitialized {
                self.open_vault_modal(window, cx);
            } else {
                self.focus_vault_unlock_entry(window, cx);
            }
            return;
        }
        let Some(index) = self
            .external_tools
            .pending
            .iter()
            .position(|entry| entry.request.request_id == id)
        else {
            return;
        };
        let Some(HandoffRequest { mut request, reply }) = self.external_tools.pending.remove(index)
        else {
            return;
        };
        let save_to_hosts = (save_to_hosts.unwrap_or_else(|| {
            self.external_tools
                .save_prompt_for(request.request_id)
                .unwrap_or(false)
        })) && request.protocol == ToolProtocol::Ssh;
        let save_password =
            save_to_hosts && self.external_tools.save_password_for(request.request_id);
        self.external_tools.clear_save_prompt(request.request_id);
        if request.validate(now_ms()).is_err() || !reply.mark_confirmed() {
            reply.finish(ToolResultCode::Expired, None);
            self.active_modal = None;
            self.present_external_tool(window, cx);
            cx.notify();
            return;
        }
        self.active_modal = None;
        self.closing_modal = None;
        let mut config = SshHostConfig::new(&request.hostname, request.port, &request.username);
        config.keepalive_secs = 0;
        config.auto_reconnect = false;
        let saved_auth = match request.credential.take() {
            Some(TemporaryCredential::Password(password)) => {
                let saved = save_password.then(|| AuthMethod::Password {
                    password: password.clone(),
                });
                config.auth = AuthMethod::Password { password };
                saved
            }
            None => None,
        };
        let saved_profile = if save_to_hosts {
            self.save_external_tool_host(&request, saved_auth.as_ref())
        } else {
            None
        };
        if save_to_hosts && saved_profile.is_none() {
            reply.finish(ToolResultCode::Rejected, None);
            cx.notify();
            return;
        }
        let saved_profile_id = saved_profile.as_ref().map(|host| host.meta.id);
        let keep_on_caller_exit = saved_profile.is_some();
        let title = format!(
            "{} · {}",
            request.tool_id.display_name(),
            pipit_core::connection_address(&request.username, &request.hostname, request.port)
        );
        let session = match request.protocol {
            ToolProtocol::Ssh => self.launch_external_ssh_session(
                title,
                config,
                reply.clone(),
                saved_profile_id,
                !keep_on_caller_exit,
                window,
                cx,
            ),
            ToolProtocol::Sftp => {
                self.launch_external_sftp(title, config, reply.clone(), window, cx)
            }
        };
        if let Some(session) = session {
            self.external_tools
                .active
                .entry(session)
                .or_insert(ActiveTool {
                    reply,
                    connected: false,
                    file: None,
                    keep_on_caller_exit,
                });
        } else {
            reply.finish(ToolResultCode::ConnectionFailed, None);
        }
        cx.notify();
    }

    fn save_external_tool_host(
        &mut self,
        request: &ExternalToolRequest,
        auth: Option<&AuthMethod>,
    ) -> Option<HostProfile> {
        let address =
            pipit_core::connection_address(&request.username, &request.hostname, request.port);
        let mut config = SshHostConfig::new(&request.hostname, request.port, &request.username);
        config.auth = auth.cloned().unwrap_or(AuthMethod::Prompt);
        let name = if request.display_name.trim().is_empty() {
            address
        } else {
            request.display_name.clone()
        };
        let profile = HostProfile {
            meta: VaultRecordMeta::new(uuid::Uuid::nil()),
            name,
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(config),
            appearance: Default::default(),
            notes: None,
        };
        match self.vault.save_host(profile) {
            Ok(profile) => Some(profile),
            Err(error) => {
                self.toast_message = Some(error.to_string());
                None
            }
        }
    }

    pub(super) fn is_external_sftp_attempt(&self, session: SessionId, attempt: Uuid) -> bool {
        self.external_tools
            .active
            .get(&session)
            .and_then(|active| active.file.as_ref())
            .is_some_and(|file| file.attempt.id() == attempt)
    }

    fn launch_external_sftp(
        &mut self,
        title: String,
        config: SshHostConfig,
        reply: ToolReply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        let session = SessionId::new();
        let attempt = SshAttempt::new(|_| {});
        let attempt_id = attempt.id();
        let task_reply = reply.clone();
        let control = Arc::new(ExternalFileControl::new(
            attempt.clone(),
            reply.clone(),
            self.tokio_handle.clone(),
        ));
        let mut metadata = SessionMetadata::new_files(session, title);
        metadata.ephemeral = true;
        metadata.destination = Some(SessionDestination {
            host_profile_id: None,
            address: pipit_core::connection_address(
                &config.username,
                &config.hostname,
                config.port,
            ),
            temporary_ssh: true,
        });
        self.registry
            .register_files(metadata, control.clone())
            .ok()?;
        self.external_tools.active.insert(
            session,
            ActiveTool {
                reply,
                connected: false,
                file: Some(control.clone()),
                keep_on_caller_exit: false,
            },
        );
        let browser = super::sftp_browser::SftpBrowser::new(session, self.lang(), window, cx);
        let mut drawer = SessionDrawerState::new(None, false, browser);
        drawer.file_transfer_protocol = config.file_transfer_protocol;
        drawer.follow_terminal_cwd = false;
        self.session_drawers.insert(session, drawer);
        self.mount_external_file_panel(session, window, cx);
        let route = pipit_transport::SshRoute::resolve(config.clone(), inline_jump);
        let mut options = self.ssh_connect_options(
            config,
            TerminalSize::default(),
            PromptSource::Live {
                session,
                attempt: attempt_id,
                interactive: true,
            },
        );
        options.shell_integration = false;
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let cancellation = attempt.clone();
            let result = {
            let operation = async move {
                let route = route.map_err(|_| ToolResultCode::InvalidRequest)?;
                let connection = SshTransport::connect_handle(options, route, &attempt).await
                    .map_err(|error| if error.progress.stage == SshStage::Authenticate {
                        ToolResultCode::AuthenticationFailed
                    } else { ToolResultCode::ConnectionFailed })?;
                if !control.bind(connection.clone()) { return Err(ToolResultCode::Cancelled); }
                SftpService::from_ssh(&connection).await.map(Arc::new).map_err(|_| ToolResultCode::ConnectionFailed)
            };
            tokio::pin!(operation);
            if task_reply.is_abandoned() {
                cancellation.cancel();
                Err(ToolResultCode::CallerDisconnected)
            } else {
                tokio::select! {
                    biased;
                    _ = task_reply.abandoned() => { cancellation.cancel(); Err(ToolResultCode::CallerDisconnected) },
                    result = &mut operation => result,
                }
            }
            };
            let _ = tx.send(ShellAsyncMessage::ExternalTool(ExternalToolEvent::SftpReady(session, attempt_id, result))).await;
        });
        Some(session)
    }

    fn mount_external_file_panel(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let registry = self.registry.clone();
        let settings = self.settings.clone();
        let targets = self.broadcast_targets.clone();
        let panel = cx.new(|cx| SessionPanel::new(id, registry, &settings, targets, window, cx));
        let sub = cx.subscribe_in(
            &panel,
            window,
            |shell, _, event: &SessionPanelEvent, window, cx| match event {
                SessionPanelEvent::ClosePane(id) => shell.close_session_tab(*id, window, cx),
                SessionPanelEvent::Focused(id) if shell.panels.contains_key(id) => {
                    if let Some(index) = shell.tab_index_for_session(*id) {
                        shell.session_tabs[index].active_session = *id;
                        shell.dock_area = shell.session_tabs[index].dock_area.clone();
                    }
                    shell.active_session = Some(*id);
                    shell.active_view = ActiveWorkspaceView::Session(*id);
                    let lang = shell.lang();
                    shell.ai_panel.follow_session(*id, lang, window, cx);
                    shell.show_remote_files_workspace(*id, cx);
                    shell.sync_pane_focus_states(cx);
                }
                _ => {}
            },
        );
        self._subscriptions.push(sub);
        let focus = panel.focus_handle(cx);
        let panel_id = PanelId::from(panel.entity_id());
        self.panels.insert(id, panel.clone());
        let handle = Arc::new(PanelHandle::new(panel));
        let dock = self.create_dock_area(window, cx);
        dock.update(cx, |dock, cx| {
            dock.add_panel_view(handle, DockPlacement::Center, None, window, cx);
            dock.select_panel(panel_id, window, cx);
        });
        self.push_session_tab(SessionTab {
            id,
            dock_area: dock.clone(),
            sessions: vec![id],
            active_session: id,
        });
        self.dock_area = dock;
        self.active_session = Some(id);
        self.active_view = ActiveWorkspaceView::Session(id);
        let lang = self.lang();
        self.ai_panel.follow_session(id, lang, window, cx);
        self.collapse_right_tool();
        self.show_remote_files_workspace(id, cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn handle_external_tool_event(
        &mut self,
        event: ExternalToolEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ExternalToolEvent::Cancelled(id) => {
                self.cancel_external_tool(id);
                if matches!(self.active_modal, Some(ActiveModal::ExternalTool(active)) if active == id)
                {
                    self.dismiss_modal(window, cx);
                }
                let session = self
                    .external_tools
                    .active
                    .iter()
                    .find(|(_, active)| active.reply.request_id() == id)
                    .map(|(id, active)| (*id, active.keep_on_caller_exit));
                if let Some(session) = session {
                    if !session.1 {
                        self.dismiss_external_auth_modal(session.0, window, cx);
                        self.force_close_session_tab(session.0, window, cx);
                    }
                }
            }
            ExternalToolEvent::SftpReady(session, attempt, result) => {
                if !self.is_external_sftp_attempt(session, attempt) {
                    return;
                }
                let usable = self.workspace_ui_unlocked()
                    && self
                        .registry
                        .get(session)
                        .is_some_and(|handle| handle.metadata().state.is_active())
                    && self
                        .external_tools
                        .active
                        .get(&session)
                        .is_some_and(|active| {
                            !active.reply.is_cancelled()
                                && active.file.as_ref().is_some_and(|file| !file.is_closed())
                        });
                if !usable {
                    if let Some(active) = self.external_tools.active.remove(&session) {
                        if let Some(file) = active.file {
                            let _ = file.close();
                        }
                        active
                            .reply
                            .finish(ToolResultCode::Cancelled, Some(session.0));
                    }
                    self.dismiss_external_auth_modal(session, window, cx);
                    self.force_close_session_tab(session, window, cx);
                    self.present_external_tool(window, cx);
                    cx.notify();
                    return;
                }
                match result {
                    Ok(service) => {
                        let protocol = service.protocol();
                        let connection = self
                            .external_tools
                            .active
                            .get(&session)
                            .and_then(|active| active.file.as_ref())
                            .and_then(|file| file.connection());
                        if let Some(drawer) = self.session_drawers.get_mut(&session) {
                            drawer.ssh_conn = connection;
                            drawer.file_transfer_protocol = Some(protocol);
                            drawer.sftp = Some(service);
                            drawer.follow_terminal_cwd = false;
                        }
                        self.persist_host_file_transfer_protocol(session, protocol);
                        let _ = self.registry.set_state(session, SessionState::Running);
                        self.load_sftp_dir(session, None, cx);
                    }
                    Err(code) => {
                        if let Some(active) = self.external_tools.active.remove(&session) {
                            if let Some(file) = active.file {
                                let _ = file.close();
                            }
                            active.reply.finish(code, Some(session.0));
                        }
                        let message = localized_tool_result(self.lang(), code);
                        let _ = self.registry.set_state(
                            session,
                            SessionState::Disconnected {
                                reason: Some(message.into()),
                            },
                        );
                        if let Some(drawer) = self.session_drawers.get_mut(&session) {
                            drawer.sftp_error = Some(message.into());
                        }
                    }
                }
            }
        }
        self.present_external_tool(window, cx);
        cx.notify();
    }

    pub(super) fn handle_external_tool_session_event(
        &mut self,
        event: &SessionEvent,
        _cx: &mut Context<Self>,
    ) {
        let (id, result) = match event {
            SessionEvent::StateChanged {
                id,
                state: SessionState::Running,
            } => {
                if let Some(active) = self.external_tools.active.get_mut(id) {
                    active.connected = true;
                }
                return;
            }
            SessionEvent::StateChanged {
                id,
                state: SessionState::Exited { code },
            } => (
                *id,
                Some(if code.is_none_or(|code| code == 0) {
                    ToolResultCode::Completed
                } else {
                    ToolResultCode::ConnectionFailed
                }),
            ),
            SessionEvent::StateChanged {
                id,
                state: SessionState::Disconnected { reason },
            } => (
                *id,
                Some(
                    if reason.as_deref().is_some_and(|text| {
                        text == ToolResultCode::AuthenticationFailed.message()
                            || text
                                == localized_tool_result(
                                    ResolvedLanguage::En,
                                    ToolResultCode::AuthenticationFailed,
                                )
                            || text
                                == localized_tool_result(
                                    ResolvedLanguage::ZhCn,
                                    ToolResultCode::AuthenticationFailed,
                                )
                    }) {
                        ToolResultCode::AuthenticationFailed
                    } else {
                        ToolResultCode::ConnectionFailed
                    },
                ),
            ),
            SessionEvent::Closed { id } => (*id, None),
            _ => return,
        };
        if let Some(active) = self.external_tools.active.remove(&id) {
            if let Some(file) = active.file {
                let _ = file.close();
            }
            active.reply.finish(
                result.unwrap_or(if active.connected {
                    ToolResultCode::Completed
                } else {
                    ToolResultCode::Cancelled
                }),
                Some(id.0),
            );
        }
    }

    fn dismiss_external_auth_modal(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.active_modal.as_ref(), Some(ActiveModal::HostKeyChallenge {
            source:PromptSource::Live {session:id, ..}, ..
        } | ActiveModal::AuthPrompt {source:PromptSource::Live {session:id, ..}, ..}) if *id == session)
        {
            self.dismiss_modal(window, cx);
        }
    }

    pub(super) fn render_external_tool(
        &self,
        id: Uuid,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self
            .external_tools
            .pending
            .iter()
            .find(|entry| entry.request.request_id == id)
        else {
            return gpui_kit::Empty.into_any_element();
        };
        let request: &ExternalToolRequest = &entry.request;
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let username = if request.username.is_empty() {
            tr(lang, "Unspecified", "未指定")
        } else {
            &request.username
        };
        let protocol_label = match request.protocol {
            ToolProtocol::Ssh => "SSH",
            ToolProtocol::Sftp => "SFTP",
        };
        let can_save_host = request.protocol == ToolProtocol::Ssh;
        let save_to_hosts = can_save_host
            && self
                .external_tools
                .save_prompt_for(request.request_id)
                .unwrap_or(false);
        let save_password =
            can_save_host && self.external_tools.save_password_for(request.request_id);
        let password_visible = self.external_tools.password_visible_for(request.request_id);
        let password = request.credential.as_ref().map(TemporaryCredential::expose);
        let host_name = if request.display_name.trim().is_empty() {
            tr(lang, "Unspecified", "未指定").to_owned()
        } else {
            request.display_name.clone()
        };
        let field = |label: &str, value: AnyElement| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(SPACE_1))
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(label.to_owned()),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .px(px(SPACE_2))
                        .py(px(SPACE_1))
                        .rounded(palette.radius_control())
                        .bg(palette.bg_4)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(value),
                )
        };
        let mono_value = |text: String| {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .truncate()
                .font_family(ui_mono_font())
                .text_size(palette.font_item())
                .text_color(palette.text_primary)
                .child(text)
                .into_any_element()
        };
        let text_value = |text: String| {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .truncate()
                .text_size(palette.font_item())
                .text_color(palette.text_primary)
                .child(text)
                .into_any_element()
        };
        let password_value = if let Some(password) = password {
            let masked = "********";
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(SPACE_1))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .font_family(ui_mono_font())
                        .text_size(palette.font_item())
                        .text_color(palette.text_primary)
                        .child(if password_visible {
                            password.to_owned()
                        } else {
                            masked.to_owned()
                        }),
                )
                .child(
                    Button::new("external-tool-password-visibility")
                        .ghost()
                        .xsmall()
                        .flex_shrink_0()
                        .icon(if password_visible {
                            IconName::EyeOff
                        } else {
                            IconName::Eye
                        })
                        .tooltip(if password_visible {
                            tr(lang, "Hide password", "隐藏密码")
                        } else {
                            tr(lang, "Show password", "显示密码")
                        })
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.external_tools.toggle_password_visibility(id);
                            cx.notify();
                        })),
                )
                .into_any_element()
        } else {
            text_value(tr(lang, "No password supplied", "未提供密码").to_owned())
        };
        let header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_2))
            .child(
                Icon::new(IconName::ExternalLink)
                    .small()
                    .flex_shrink_0()
                    .text_color(palette.text_secondary),
            )
            .child(modal_header_title(
                tr(
                    lang,
                    "Connect from an external tool?",
                    "从外部工具发起连接？",
                ),
                &palette,
            ));
        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(
                div()
                    .text_size(palette.font_body())
                    .line_height(palette.style.line_height(19.0))
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Verify this gateway and identity.",
                        "请核对网关和身份",
                    )),
            )
            .child(
                inset_group_card(&palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_3))
                        .px(px(SPACE_3))
                        .py(px(SPACE_3))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .gap(px(SPACE_3))
                                .child(field(
                                    tr(lang, "Host Name", "主机名称"),
                                    text_value(host_name),
                                ))
                                .child(field(
                                    tr(lang, "Tool", "工具"),
                                    text_value(request.tool_id.display_name().to_owned()),
                                )),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .gap(px(SPACE_3))
                                .child(field(
                                    tr(lang, "Protocol", "协议"),
                                    protocol_badge(protocol_label, &palette).into_any_element(),
                                ))
                                .child(field(
                                    tr(lang, "Port", "端口"),
                                    mono_value(request.port.to_string()),
                                )),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_start()
                                .gap(px(SPACE_3))
                                .child(field(
                                    tr(lang, "Gateway", "网关"),
                                    mono_value(request.hostname.clone()),
                                ))
                                .child(field(
                                    tr(lang, "User", "用户"),
                                    mono_value(username.to_owned()),
                                )),
                        )
                        .child(field(tr(lang, "Password", "密码"), password_value)),
                ),
            )
            .when(can_save_host, |body| {
                body.child(
                    Checkbox::new("external-tool-save-host")
                        .small()
                        .label(tr(lang, "Save to Hosts", "保存到主机列表"))
                        .checked(save_to_hosts)
                        .on_change(cx.listener(move |shell, checked: &bool, _, cx| {
                            shell.external_tools.set_save_prompt(id, *checked);
                            cx.notify();
                        })),
                )
            })
            .when(can_save_host && save_to_hosts, |body| {
                body.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_1))
                        .child(
                            Checkbox::new("external-tool-save-password")
                                .small()
                                .label(tr(lang, "Save Password", "保存密码"))
                                .checked(save_password)
                                .on_change(cx.listener(move |shell, checked: &bool, _, cx| {
                                    shell.external_tools.set_save_password(id, *checked);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_size(palette.font_caption())
                                .line_height(palette.style.line_height(17.0))
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "External connection passwords may be temporary.",
                                    "外部连接的主机密码可能是动态的",
                                )),
                        ),
                )
            });
        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("external-tool-cancel")
                    .small()
                    .ghost()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("external-tool-connect")
                    .small()
                    .primary()
                    .label(if save_to_hosts {
                        tr(lang, "Save & Connect", "保存并连接")
                    } else {
                        tr(lang, "Connect", "连接")
                    })
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.confirm_external_tool_with_save(id, None, window, cx)
                    })),
            );
        modal_shell(
            "external-tool-scroll",
            px(MODAL_WIDTH_MD_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .id("external-tool-confirmation")
        .text_color(palette.text_primary)
        .into_any_element()
    }
}
