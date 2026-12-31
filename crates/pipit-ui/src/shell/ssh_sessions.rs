use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Placement;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::*;
use pipit_core::{
    CoreError, ProtocolConfig, SessionDestination, SessionId, SessionState,
    SshFileTransferProtocol, SshHostConfig, TerminalSize, TerminalTransport, connection_address,
};
use pipit_terminal::TerminalSession;
use pipit_transport::{
    SshAttempt, SshFailure, SshFailureKind, SshProgress, SshShell, SshStage, SshTransport,
};
use pipit_ui_controls::Button;
use uuid::Uuid;

use super::{ActiveModal, AppShell, ShellAsyncMessage, host_editor::HostEditor};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::{session_state_label, tr};
use crate::ui_kit::truncate_text;
use crate::ui_theme::UiSemanticPalette;
use pipit_core::ResolvedLanguage;

pub(super) fn ssh_stage_label(lang: ResolvedLanguage, stage: SshStage) -> &'static str {
    match stage {
        SshStage::Dial => tr(lang, "Connecting", "正在建立连接"),
        SshStage::Forward => tr(lang, "Jump-host forwarding", "跳板转发"),
        SshStage::VerifyHost => tr(lang, "Verifying host key", "验证主机密钥"),
        SshStage::Authenticate => tr(lang, "Authenticating", "正在认证"),
        SshStage::OpenChannel => tr(lang, "Opening shell channel", "打开终端通道"),
        SshStage::ProbeSftp => tr(lang, "Probing SFTP", "探测 SFTP"),
    }
}

pub(super) fn format_ssh_failure(lang: ResolvedLanguage, failure: &SshFailure) -> String {
    let stage = ssh_stage_label(lang, failure.progress.stage);
    let kind = match failure.kind {
        SshFailureKind::Cancelled => tr(lang, "Cancelled", "已取消"),
        SshFailureKind::TimedOut => tr(lang, "Timed out", "超时"),
        SshFailureKind::Failed => tr(lang, "Failed", "失败"),
    };
    let hop = if lang.is_zh() {
        format!(
            "第 {}/{} 跳",
            failure.progress.hop, failure.progress.total_hops
        )
    } else {
        format!(
            "hop {}/{}",
            failure.progress.hop, failure.progress.total_hops
        )
    };
    let mut message = if lang.is_zh() {
        format!("{stage} · {kind}（{hop}）")
    } else {
        format!("{stage} · {kind} ({hop})")
    };
    if let Some(detail) = failure
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|detail| !detail.is_empty())
    {
        message.push_str(" — ");
        message.push_str(detail);
    }
    message
}

fn localize_ssh_reason(lang: ResolvedLanguage, reason: &str) -> String {
    match reason {
        "Connection canceled" => tr(lang, "Connection canceled", "连接已取消").into(),
        "Workspace locked" => tr(lang, "Workspace locked", "工作台已锁定").into(),
        "SSH route unavailable" => tr(lang, "SSH route unavailable", "SSH 路由不可用").into(),
        "SSH connection lost" => tr(lang, "SSH connection lost", "SSH 连接已断开").into(),
        other => other.to_owned(),
    }
}

const BACKOFF_SECONDS: [u64; 4] = [1, 2, 4, 8];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptSource {
    Test(Uuid),
    Live {
        session: SessionId,
        attempt: Uuid,
        interactive: bool,
    },
    Rdp(SessionId),
}

pub(crate) enum SshEvent {
    Progress(SessionId, SshProgress),
    Finished(SessionId, Uuid, Result<Arc<SshTransport>, SshFailure>),
    Detached(SessionId, Uuid, Option<i32>),
    RetryDue(SessionId, Uuid),
}

pub(super) struct LiveSshSession {
    shell: Arc<SshShell>,
    fallback: Option<SshHostConfig>,
    profile: Option<Uuid>,
    current: Option<SshAttempt>,
    attached: Option<Uuid>,
    progress: Option<SshProgress>,
    route: Vec<String>,
    failure: Option<String>,
    auto_reconnect: bool,
    backoff: usize,
    scheduled: Option<Uuid>,
    connected_before: bool,
}

impl Drop for LiveSshSession {
    fn drop(&mut self) {
        if let Some(attempt) = self.current.take() {
            attempt.cancel();
        }
    }
}

impl AppShell {
    #[allow(clippy::too_many_arguments)]
    pub fn launch_ssh_session(
        &mut self,
        title: String,
        group: Option<String>,
        config: SshHostConfig,
        profile: Option<Uuid>,
        temporary: bool,
        open_files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launch_ssh_session_with_split(
            title, group, config, profile, temporary, open_files, None, window, cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch_ssh_session_with_split(
        &mut self,
        title: String,
        group: Option<String>,
        config: SshHostConfig,
        profile: Option<Uuid>,
        temporary: bool,
        open_files: bool,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        let destination = SessionDestination {
            host_profile_id: profile,
            address: connection_address(&config.username, &config.hostname, config.port),
            temporary_ssh: temporary,
        };
        let size = TerminalSize::default();
        let shell = Arc::new(SshShell::new(size));
        let Some(id) = self.mount_terminal_in_state(
            title,
            group,
            Some(destination),
            shell.clone(),
            SessionState::Connecting,
            size,
            split,
            window,
            cx,
        ) else {
            return;
        };
        self.watch_tmux(id, shell.tmux().clone());
        if let Some(drawer) = self.session_drawers.get_mut(&id) {
            drawer.file_transfer_protocol = config.file_transfer_protocol;
        }
        self.ssh_sessions.insert(
            id,
            LiveSshSession {
                shell,
                fallback: profile.is_none().then(|| config.clone()),
                profile,
                current: None,
                attached: None,
                progress: None,
                route: Vec::new(),
                failure: None,
                auto_reconnect: config.auto_reconnect,
                backoff: 0,
                scheduled: None,
                connected_before: false,
            },
        );
        if open_files {
            self.show_remote_files_workspace(id, cx);
        }
        self.start_live_ssh(id, config, true, cx);
    }

    pub(super) fn is_live_ssh(&self, session: SessionId) -> bool {
        self.ssh_sessions.contains_key(&session)
    }

    pub(super) fn set_ssh_fallback_file_transfer_protocol(
        &mut self,
        session: SessionId,
        protocol: SshFileTransferProtocol,
    ) {
        if let Some(live) = self.ssh_sessions.get_mut(&session)
            && let Some(fallback) = live.fallback.as_mut()
        {
            fallback.file_transfer_protocol = Some(protocol);
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn launch_external_ssh_session(
        &mut self,
        title: String,
        config: SshHostConfig,
        reply: pipit_plugin_ipc::ToolReply,
        profile: Option<Uuid>,
        ephemeral: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SessionId> {
        if reply.is_cancelled() || !self.workspace_ui_unlocked() {
            return None;
        }
        let size = TerminalSize::default();
        let shell = Arc::new(SshShell::new(size));
        let destination = SessionDestination {
            host_profile_id: profile,
            address: connection_address(&config.username, &config.hostname, config.port),
            temporary_ssh: profile.is_none(),
        };
        let id = self.mount_terminal_with_lifetime(
            title,
            None,
            Some(destination),
            shell.clone(),
            SessionState::Connecting,
            ephemeral,
            size,
            None,
            window,
            cx,
        )?;
        if let Some(drawer) = self.session_drawers.get_mut(&id) {
            drawer.file_transfer_protocol = config.file_transfer_protocol;
        }
        self.ssh_sessions.insert(
            id,
            LiveSshSession {
                shell,
                fallback: None,
                profile,
                current: None,
                attached: None,
                progress: None,
                route: Vec::new(),
                failure: None,
                auto_reconnect: false,
                backoff: 0,
                scheduled: None,
                connected_before: false,
            },
        );
        self.start_live_ssh_with_reply(id, config, true, Some(reply), cx);
        Some(id)
    }

    pub(super) fn duplicate_live_ssh(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.duplicate_live_ssh_with_split(id, None, window, cx);
    }

    pub(super) fn duplicate_live_ssh_with_split(
        &mut self,
        id: SessionId,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(metadata) = self.registry.get(id).map(|session| session.metadata()) else {
            return;
        };
        let Some(target) = &metadata.destination else {
            return;
        };
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        match self.ssh_retry_config(id) {
            Ok(config) => self.launch_ssh_session_with_split(
                metadata.display_title().to_owned(),
                metadata.group.clone(),
                config,
                target.host_profile_id,
                target.temporary_ssh,
                false,
                split,
                window,
                cx,
            ),
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(super) fn editor_for_connection_prompt(
        &mut self,
        source: PromptSource,
    ) -> Result<Option<Box<HostEditor>>, ()> {
        if self.workspace_ui_locked() {
            return Err(());
        }
        match source {
            PromptSource::Test(id) => self.take_editor_for_ssh_prompt(Some(id)),
            PromptSource::Live {
                session,
                attempt,
                interactive: true,
            } if self.is_current_ssh_attempt(session, attempt) => {
                self.take_editor_for_ssh_prompt(None)
            }
            PromptSource::Rdp(session) if self.registry.get(session).is_some() => {
                self.take_editor_for_ssh_prompt(None)
            }
            _ => Err(()),
        }
    }

    fn is_current_ssh_attempt(&self, session: SessionId, attempt: Uuid) -> bool {
        let current = self
            .ssh_sessions
            .get(&session)
            .and_then(|live| live.current.as_ref())
            .is_some_and(|current| current.id() == attempt);
        if current {
            return true;
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            return self.is_external_sftp_attempt(session, attempt);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        false
    }

    fn start_live_ssh(
        &mut self,
        session: SessionId,
        config: SshHostConfig,
        interactive: bool,
        cx: &mut Context<Self>,
    ) {
        self.start_live_ssh_with_reply(session, config, interactive, None, cx);
    }

    fn start_live_ssh_with_reply(
        &mut self,
        session: SessionId,
        config: SshHostConfig,
        interactive: bool,
        external_reply: Option<pipit_plugin_ipc::ToolReply>,
        cx: &mut Context<Self>,
    ) {
        let plan = self.resolve_ssh_route(config);
        let Some(live) = self.ssh_sessions.get_mut(&session) else {
            return;
        };
        let (resolved, route) = match plan {
            Ok(plan) => plan,
            Err(error) => {
                if live.attached.is_none() {
                    live.failure = Some(error.to_string());
                    let _ = self.registry.set_state(
                        session,
                        SessionState::Disconnected {
                            reason: Some("SSH route unavailable".into()),
                        },
                    );
                } else {
                    self.toast_message = Some(error.to_string());
                }
                cx.notify();
                return;
            }
        };
        if let Some(attempt) = live.current.take() {
            attempt.cancel();
        }
        live.scheduled = None;
        if interactive {
            live.backoff = 0;
        }
        if live.attached.take().is_some() {
            live.shell.detach();
            self.drop_ssh_drawer_connection(session);
        }
        let live = self
            .ssh_sessions
            .get_mut(&session)
            .expect("mounted live SSH pane");
        live.failure = None;
        live.progress = None;
        live.route = route.display_route();
        live.auto_reconnect = resolved.auto_reconnect;
        let size = live.shell.size();
        let address = connection_address(&resolved.username, &resolved.hostname, resolved.port);
        let _ = self.registry.update_metadata(session, |meta| {
            if let Some(destination) = meta.destination.as_mut() {
                destination.address = address;
            }
        });
        let _ = self.registry.set_state(session, SessionState::Connecting);
        let tx = self.async_tx.clone();
        let update = tx.clone();
        let attempt = SshAttempt::new(move |stage| {
            let _ = update.try_send(ShellAsyncMessage::SshLive(SshEvent::Progress(
                session, stage,
            )));
        });
        let id = attempt.id();
        live.current = Some(attempt.clone());
        let mut opts = self.ssh_connect_options(
            resolved,
            size,
            PromptSource::Live {
                session,
                attempt: id,
                interactive,
            },
        );
        // External-tool sessions are ephemeral only for credentials, saving, history and
        // reconnect. The terminal itself is a regular Pipit SSH session, so keep shell
        // integration enabled and fall back to an interactive shell if the server rejects
        // the integration exec request.
        let external_session = external_reply.is_some();
        let ephemeral = self
            .registry
            .get(session)
            .is_some_and(|handle| handle.metadata().ephemeral);
        if ephemeral || external_session {
            opts.shell_integration = true;
        }
        let runtime = self.tokio_handle.clone();
        self.tokio_handle.spawn(async move {
            let result = {
                let operation = SshTransport::connect_on_route(opts, route, &attempt, &runtime);
                tokio::pin!(operation);
                if let Some(reply) = external_reply {
                    if reply.is_cancelled() {
                        attempt.cancel();
                        None
                    } else {
                        tokio::select! {
                            biased;
                            _ = reply.abandoned() => { attempt.cancel(); None },
                            result = &mut operation => Some(result),
                        }
                    }
                } else {
                    Some(operation.await)
                }
            };
            if let Some(result) = result {
                let _ = tx
                    .send(ShellAsyncMessage::SshLive(SshEvent::Finished(
                        session,
                        id,
                        result.map(Arc::new),
                    )))
                    .await;
            }
        });
        cx.notify();
    }

    pub(super) fn reconnect_ssh_session(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        match self.ssh_retry_config(session) {
            Ok(config) => self.start_live_ssh(session, config, true, cx),
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn ssh_retry_config(&self, session: SessionId) -> Result<SshHostConfig, CoreError> {
        let lang = self.lang();
        if self
            .registry
            .get(session)
            .is_some_and(|handle| handle.metadata().ephemeral)
        {
            return Err(CoreError::Transport(
                tr(
                    lang,
                    "Request a new external-tool authorization to reconnect this session",
                    "请重新发起外部工具授权以重新连接此会话",
                )
                .into(),
            ));
        }
        let live = self
            .ssh_sessions
            .get(&session)
            .ok_or_else(|| CoreError::SessionNotFound(session.to_string()))?;
        let profile = live.profile.or_else(|| {
            self.registry
                .get(session)?
                .metadata()
                .destination?
                .host_profile_id
        });
        if let Some(id) = profile {
            let host = self.vault.get_host(id).map_err(|_| {
                CoreError::Transport(
                    tr(
                        lang,
                        "Unlock the workspace and check that the saved SSH profile still exists",
                        "请解锁工作台并确认已保存的 SSH 配置仍然存在",
                    )
                    .into(),
                )
            })?;
            if let ProtocolConfig::Ssh(config) = host.protocol {
                return Ok(config);
            }
            return Err(CoreError::Transport(
                tr(
                    lang,
                    "The saved profile no longer uses SSH",
                    "已保存的配置不再使用 SSH",
                )
                .into(),
            ));
        }
        live.fallback.clone().ok_or_else(|| {
            CoreError::Transport(
                tr(
                    lang,
                    "SSH connection details are unavailable",
                    "SSH 连接信息不可用",
                )
                .into(),
            )
        })
    }

    pub(super) fn cancel_ssh_attempt(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.ssh_sessions.get_mut(&session) else {
            return;
        };
        let current = live.current.take();
        let scheduled = live.scheduled.take();
        if current.is_none() && scheduled.is_none() {
            return;
        }
        if let Some(attempt) = current {
            attempt.cancel();
            self.dismiss_connection_prompt(session, attempt.id(), window, cx);
        }
        let _ = self.registry.set_state(
            session,
            SessionState::Disconnected {
                reason: Some("Connection canceled".into()),
            },
        );
        cx.notify();
    }

    pub(super) fn pause_saved_ssh_attempts(&mut self, cx: &mut Context<Self>) {
        for (&session, live) in &mut self.ssh_sessions {
            let waiting = live.scheduled.take().is_some();
            if let Some(attempt) = live.current.take() {
                attempt.cancel();
                let _ = self.registry.set_state(
                    session,
                    SessionState::Disconnected {
                        reason: Some("Workspace locked".into()),
                    },
                );
            } else if waiting {
                let _ = self.registry.set_state(
                    session,
                    SessionState::Disconnected {
                        reason: Some("Workspace locked".into()),
                    },
                );
            }
        }
        cx.notify();
    }

    fn dismiss_connection_prompt(
        &mut self,
        session: SessionId,
        attempt: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = match self.active_modal.as_ref() {
            Some(
                ActiveModal::HostKeyChallenge { source, .. }
                | ActiveModal::AuthPrompt { source, .. },
            ) => *source,
            _ => return,
        };
        if matches!(source, PromptSource::Live { session: id, attempt: active, .. } if id == session && active == attempt)
        {
            self.dismiss_modal(window, cx);
        }
    }

    fn drop_ssh_drawer_connection(&mut self, session: SessionId) {
        if let Some(drawer) = self.session_drawers.get_mut(&session) {
            drawer.teardown();
            drawer.ssh_conn = None;
            drawer.sftp_navigation.pending = None;
            drawer.sftp_error = None;
        }
    }

    fn schedule_ssh_retry(&mut self, session: SessionId) {
        if self.workspace_ui_locked() {
            return;
        }
        let Some(live) = self.ssh_sessions.get_mut(&session) else {
            return;
        };
        if !live.auto_reconnect {
            return;
        }
        let Some(seconds) = BACKOFF_SECONDS.get(live.backoff).copied() else {
            return;
        };
        let token = Uuid::new_v4();
        live.backoff += 1;
        live.scheduled = Some(token);
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            let _ = tx
                .send(ShellAsyncMessage::SshLive(SshEvent::RetryDue(
                    session, token,
                )))
                .await;
        });
    }

    pub(super) fn handle_ssh_event(
        &mut self,
        event: SshEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SshEvent::Progress(session, progress) => {
                if self.is_current_ssh_attempt(session, progress.attempt_id)
                    && let Some(live) = self.ssh_sessions.get_mut(&session)
                {
                    live.progress = Some(progress);
                    self.activity.stage(session, progress.stage);
                }
            }
            SshEvent::Finished(session, attempt, result) => {
                if !self.is_current_ssh_attempt(session, attempt) {
                    if let Ok(transport) = result {
                        let _ = transport.close();
                    }
                    return;
                }
                self.dismiss_connection_prompt(session, attempt, window, cx);
                let ui_locked = self.workspace_ui_locked();
                let lang = self.lang();
                let live = self
                    .ssh_sessions
                    .get_mut(&session)
                    .expect("current SSH session");
                live.current = None;
                if ui_locked {
                    if let Ok(transport) = result {
                        let _ = transport.close();
                    }
                    let _ = self.registry.set_state(
                        session,
                        SessionState::Disconnected {
                            reason: Some("Workspace locked".into()),
                        },
                    );
                    cx.notify();
                    return;
                }
                match result {
                    Ok(transport) => self.attach_live_ssh(session, attempt, transport, cx),
                    Err(error) => {
                        self.activity.stage(session, error.progress.stage);
                        live.progress = Some(error.progress);
                        let message = if self
                            .registry
                            .get(session)
                            .is_some_and(|handle| handle.metadata().ephemeral)
                        {
                            use pipit_core::external_tools::ToolResultCode;
                            if error.progress.stage == SshStage::Authenticate {
                                ToolResultCode::AuthenticationFailed.message()
                            } else {
                                ToolResultCode::ConnectionFailed.message()
                            }
                            .to_owned()
                        } else {
                            format_ssh_failure(lang, &error)
                        };
                        live.failure = Some(message.clone());
                        let _ = self.registry.set_state(
                            session,
                            SessionState::Disconnected {
                                reason: Some(message),
                            },
                        );
                        if live.backoff > 0
                            && matches!(
                                error.progress.stage,
                                SshStage::Dial | SshStage::Forward | SshStage::OpenChannel
                            )
                        {
                            self.schedule_ssh_retry(session);
                        }
                    }
                }
            }
            SshEvent::Detached(session, attempt, exit) => {
                let Some(live) = self
                    .ssh_sessions
                    .get_mut(&session)
                    .filter(|live| live.attached == Some(attempt))
                else {
                    return;
                };
                live.attached = None;
                live.progress = None;
                self.close_remote_editors(session, window, cx);
                self.drop_ssh_drawer_connection(session);
                let next = match exit {
                    Some(code) => SessionState::Exited { code: Some(code) },
                    None => SessionState::Disconnected {
                        reason: Some("SSH connection lost".into()),
                    },
                };
                let _ = self.registry.set_state(session, next);
                if exit.is_none() {
                    self.schedule_ssh_retry(session);
                }
            }
            SshEvent::RetryDue(session, token) => {
                let ui_locked = self.workspace_ui_locked();
                let Some(live) = self
                    .ssh_sessions
                    .get_mut(&session)
                    .filter(|live| live.scheduled == Some(token))
                else {
                    return;
                };
                live.scheduled = None;
                if ui_locked {
                    let _ = self.registry.set_state(
                        session,
                        SessionState::Disconnected {
                            reason: Some("Workspace locked".into()),
                        },
                    );
                    cx.notify();
                    return;
                }
                match self.ssh_retry_config(session) {
                    Ok(config) => self.start_live_ssh(session, config, false, cx),
                    Err(error) => {
                        if let Some(live) = self.ssh_sessions.get_mut(&session) {
                            live.failure = Some(error.to_string());
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    fn attach_live_ssh(
        &mut self,
        session: SessionId,
        attempt: Uuid,
        transport: Arc<SshTransport>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(live) = self.ssh_sessions.get_mut(&session) else {
            return;
        };
        let tx = self.async_tx.clone();
        let runtime = self.tokio_handle.clone();
        let connection = transport.connection_handle();
        let had_connected = live.connected_before;
        if had_connected
            && let Some(terminal) = self
                .registry
                .get(session)
                .and_then(|session| session.runtime_as::<TerminalSession>())
        {
            let banner = tr(
                lang,
                "\r\n[SSH reconnected]\r\n",
                "\r\n[SSH 已重新连接]\r\n",
            );
            terminal.engine().feed_bytes(banner.as_bytes());
            terminal.mark_dirty();
        }
        if let Err(error) = live
            .shell
            .attach(attempt, transport, &runtime.clone(), move |exit| {
                runtime.spawn(async move {
                    let _ = tx
                        .send(ShellAsyncMessage::SshLive(SshEvent::Detached(
                            session, attempt, exit,
                        )))
                        .await;
                });
            })
        {
            live.failure = Some(error.to_string());
            let _ = self.registry.set_state(
                session,
                SessionState::Disconnected {
                    reason: Some(error.to_string()),
                },
            );
            return;
        }
        live.attached = Some(attempt);
        live.connected_before = true;
        live.backoff = 0;
        if let Some(drawer) = self.session_drawers.get_mut(&session) {
            if let Some(protocol) = drawer.file_transfer_protocol {
                connection.set_file_transfer_protocol(Some(protocol));
            } else {
                drawer.file_transfer_protocol = connection.file_transfer_protocol();
            }
            drawer.ssh_conn = Some(connection.clone());
            if !had_connected {
                drawer.sftp_visible = self.settings.auto_open_sftp_on_ssh;
            }
        }
        let _ = self.registry.set_state(session, SessionState::Running);
        if let Some(profile) = live.profile
            && let Some(address) = self
                .registry
                .get(session)
                .and_then(|session| session.metadata().destination)
                .map(|destination| destination.address)
        {
            self.detect_host_os(profile, address, connection);
        }
        self.ensure_active_drawer_ready(cx);
    }

    pub(super) fn render_ssh_status(
        &self,
        id: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let live = self.ssh_sessions.get(&id)?;
        let session = self.registry.get(id)?.metadata();
        if session.state == SessionState::Running {
            return None;
        }
        // In a split tab, a newly split pane in its normal `Connecting` phase must not
        // insert a global top banner above the entire DockArea, which would shift and
        // resize every unrelated sibling pane.
        if session.state == SessionState::Connecting
            && live.failure.is_none()
            && live.scheduled.is_none()
            && self
                .tab_for_session(id)
                .is_some_and(|tab| tab.sessions.len() > 1)
        {
            return None;
        }
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let compact_action_h = palette.style.row_height(24.0, 24.0);
        let busy = live.current.is_some() || live.scheduled.is_some();
        let status = if live.scheduled.is_some() {
            format!(
                "{} ({}/{})",
                tr(lang, "Waiting to reconnect", "等待重新连接"),
                live.backoff,
                BACKOFF_SECONDS.len()
            )
        } else if let Some(failure) = live.failure.as_ref() {
            failure.clone()
        } else if busy {
            live.progress.map_or_else(
                || tr(lang, "Connecting…", "正在连接…").into(),
                |progress| {
                    format!(
                        "{} ({}/{})",
                        ssh_stage_label(lang, progress.stage),
                        progress.hop,
                        progress.total_hops
                    )
                },
            )
        } else if let SessionState::Disconnected {
            reason: Some(reason),
        } = &session.state
        {
            localize_ssh_reason(lang, reason)
        } else {
            tr(lang, "SSH shell ended", "SSH 终端已结束").into()
        };
        let address = session
            .destination
            .map(|target| target.address)
            .unwrap_or_default();
        let address_tooltip = address.clone();
        let status_text = if live.route.is_empty() {
            status
        } else {
            format!("{} → {status}", live.route.join(" → "))
        };
        let status_tooltip = status_text.clone();
        let diagnostic = live.progress.map_or_else(
            || {
                tr(
                    lang,
                    "SSH · No handshake stage recorded",
                    "SSH · 未记录握手阶段",
                )
                .to_string()
            },
            |progress| match live.failure.as_deref() {
                Some(failure) => format!(
                    "SSH · {} · {} {}/{} · {} · {}",
                    ssh_stage_label(lang, progress.stage),
                    tr(lang, "hop", "跳"),
                    progress.hop,
                    progress.total_hops,
                    session_state_label(lang, &session.state),
                    failure
                ),
                None => format!(
                    "SSH · {} · {} {}/{} · {}",
                    ssh_stage_label(lang, progress.stage),
                    tr(lang, "hop", "跳"),
                    progress.hop,
                    progress.total_hops,
                    session_state_label(lang, &session.state)
                ),
            },
        );
        let (banner_bg, banner_fg, status_icon) = if live.failure.is_some() {
            (
                palette.danger_bg,
                palette.danger_fg,
                LucideIcon::CircleAlert,
            )
        } else if busy {
            (palette.info_bg, palette.info_fg, LucideIcon::LoaderCircle)
        } else {
            (
                palette.warning_bg,
                palette.warning_fg,
                LucideIcon::TriangleAlert,
            )
        };
        let mut actions = h_flex().flex_wrap().items_center().gap(px(SPACE_1));
        if busy {
            actions = actions.child(
                Button::new("ssh-status-cancel")
                    .outline()
                    .xsmall()
                    .h(compact_action_h)
                    .px(px(SPACE_2))
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.cancel_ssh_attempt(id, window, cx)
                    })),
            );
        } else if !session.ephemeral {
            actions = actions
                .child(
                    Button::new("ssh-status-retry")
                        .primary()
                        .xsmall()
                        .h(compact_action_h)
                        .px(px(SPACE_2))
                        .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                        .label(tr(lang, "Reconnect", "重新连接"))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.reconnect_ssh_session(id, window, cx)
                        })),
                )
                .child(
                    Button::new("ssh-status-edit")
                        .ghost()
                        .xsmall()
                        .h(compact_action_h)
                        .px(px(SPACE_2))
                        .label(tr(lang, "Edit Connection", "编辑连接"))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            let profile_id = shell.registry.get(id).and_then(|session| {
                                session.metadata().destination?.host_profile_id
                            });
                            if let Some(profile_id) = profile_id {
                                match shell.vault.get_host(profile_id) {
                                    Ok(profile) => {
                                        shell.open_host_editor(Some(&profile), window, cx)
                                    }
                                    Err(_) => shell.open_vault_modal(window, cx),
                                }
                            } else if shell.temporary_ssh_profile(id).is_some() {
                                shell.save_temporary_ssh(id, window, cx);
                            } else {
                                shell.open_quick_connect(window, cx);
                            }
                        })),
                );
        }
        actions = actions.child(
            Button::new("ssh-status-diagnostics")
                .ghost()
                .xsmall()
                .h(compact_action_h)
                .px(px(SPACE_2))
                .icon(Icon::new(LucideIcon::Copy).xsmall())
                .label(tr(lang, "Copy Diagnostics", "复制诊断"))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(diagnostic.clone()));
                    shell.toast_message =
                        Some(tr(lang, "Diagnostics copied", "已复制诊断信息").into());
                    cx.notify();
                })),
        );
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .px(px(SPACE_3))
                .py(px(SPACE_2))
                .gap(px(SPACE_1))
                .bg(banner_bg)
                .border_b_1()
                .border_color(banner_fg.opacity(0.24))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .child(Icon::new(status_icon).xsmall().text_color(banner_fg))
                        .child(
                            truncate_text(address)
                                .id(SharedString::from(format!("ssh-status-address-{id}")))
                                .font_family(ui_mono_font())
                                .text_size(palette.font_item())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(address_tooltip.clone()).build(window, cx)
                                }),
                        ),
                )
                .child(
                    truncate_text(status_text)
                        .id(SharedString::from(format!("ssh-status-summary-{id}")))
                        .text_size(palette.font_caption())
                        .text_color(banner_fg)
                        .tooltip(move |window, cx| {
                            Tooltip::new(status_tooltip.clone()).build(window, cx)
                        }),
                )
                .child(actions)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::{
        HostAppearance, HostProfile, ProtocolConfig, ResolvedLanguage, SessionRegistry,
        SessionState, SettingsStore, SshHostConfig, VaultRecordMeta,
    };
    use pipit_transport::{SshFailure, SshFailureKind, SshProgress, SshStage};
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{AppShell, SshEvent, format_ssh_failure};
    use crate::themes::ThemeRegistry;

    #[test]
    fn ssh_failure_copy_is_localized_with_stage_hop_and_detail() {
        let failure = SshFailure {
            progress: SshProgress {
                attempt_id: Uuid::new_v4(),
                hop: 1,
                total_hops: 2,
                stage: SshStage::Authenticate,
            },
            kind: SshFailureKind::TimedOut,
            detail: Some("Permission denied".into()),
        };
        let zh = format_ssh_failure(ResolvedLanguage::ZhCn, &failure);
        assert!(zh.contains("正在认证"));
        assert!(zh.contains("超时"));
        assert!(zh.contains("第 1/2 跳"));
        assert!(zh.ends_with("Permission denied"));

        let en = format_ssh_failure(ResolvedLanguage::En, &failure);
        assert!(en.contains("Authenticating"));
        assert!(en.contains("Timed out"));
        assert!(en.contains("hop 1/2"));
        assert!(en.ends_with("Permission denied"));
    }

    #[gpui_kit::test]
    fn saved_host_failure_retry_lock_and_late_result_keep_one_pane(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture-ssh-connection-password").unwrap();
        let saved = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Fixture host".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("127.0.0.1", 9, "fixture")),
                notes: None,
                appearance: HostAppearance::default(),
            })
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let (window, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault.clone(),
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        cx.update_window(window, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.launch_saved_host(&saved, window, cx);
                let id = shell.active_session.unwrap();
                let first = shell.ssh_sessions[&id].current.as_ref().unwrap().id();
                let entity = shell.panels[&id].entity_id();
                let result = |attempt| {
                    Err(SshFailure {
                        progress: SshProgress {
                            attempt_id: attempt,
                            hop: 1,
                            total_hops: 1,
                            stage: SshStage::Authenticate,
                        },
                        kind: SshFailureKind::Failed,
                        detail: None,
                    })
                };
                assert_eq!(
                    registry.get(id).unwrap().metadata().state,
                    SessionState::Connecting
                );
                shell.handle_ssh_event(SshEvent::Finished(id, first, result(first)), window, cx);
                assert!(matches!(
                    registry.get(id).unwrap().metadata().state,
                    SessionState::Disconnected { .. }
                ));
                assert_eq!(vault.get_host(saved.meta.id).unwrap().name, saved.name);

                shell.reconnect_ssh_session(id, window, cx);
                let second = shell.ssh_sessions[&id].current.as_ref().unwrap().id();
                assert_ne!(first, second);
                shell.handle_ssh_event(SshEvent::Finished(id, first, result(first)), window, cx);
                assert_eq!(
                    registry.get(id).unwrap().metadata().state,
                    SessionState::Connecting
                );
                assert_eq!(shell.panels[&id].entity_id(), entity);
                assert_eq!(registry.list().len(), 1);

                vault.lock();
                shell.pause_saved_ssh_attempts(cx);
                shell.handle_ssh_event(SshEvent::Finished(id, second, result(second)), window, cx);
                assert!(matches!(
                    registry.get(id).unwrap().metadata().state,
                    SessionState::Disconnected { .. }
                ));
                shell.close_session_tab(id, window, cx);
                shell.handle_ssh_event(SshEvent::Finished(id, second, result(second)), window, cx);
                assert!(registry.list().is_empty());
            });
        })
        .unwrap();
    }
}
