use std::sync::Arc;

use gpui_kit::component::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::command_history::{CommandEvent, HistoryScope};
use pipit_core::session_history::{HistorySessionSummary, destination_fingerprint};
use pipit_core::{ProtocolConfig, SessionEvent, SessionId, SessionState, VaultStatus};
use pipit_terminal::{CapturedCommand, SessionRecordingIndex, TerminalSession};
use pipit_ui_controls::Button;
use pipit_vault::HistoryDelete;

use super::{ActiveModal, AppShell};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{
    modal_header_title, modal_shell, segmented_option, segmented_shell, small_switch,
};
use crate::ui_theme::UiSemanticPalette;
use pipit_core::ResolvedLanguage;

pub(super) fn localize_history_error(lang: ResolvedLanguage, error: &str) -> String {
    match error {
        "History worker stopped" => tr(lang, "History worker stopped", "历史后台线程已停止").into(),
        other => other.to_owned(),
    }
}

pub(super) async fn wait_worker<T>(
    mut reply: tokio::sync::oneshot::Receiver<T>,
    executor: BackgroundExecutor,
) -> Result<T, String> {
    loop {
        match reply.try_recv() {
            Ok(value) => return Ok(value),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                executor.timer(std::time::Duration::from_millis(10)).await
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                return Err("History worker stopped".into());
            }
        }
    }
}

impl AppShell {
    /// Disposable native acceptance harness; never compiled into a release build.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn prepare_history_acceptance(
        &mut self,
        scene: &str,
        host: Option<pipit_core::HostProfile>,
        attempt: uuid::Uuid,
        transport: Option<Arc<dyn pipit_core::TerminalTransport>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_workspace_sessions();
        self.recent_page.request_generation += 1;
        self.recent_page.seek_task = None;
        self.recent_page.reading = None;
        self.recent_page.recordings =
            pipit_terminal::load_recording_indexes(&self.recordings_directory.clone())
                .unwrap_or_default();
        self.active_view = super::ActiveWorkspaceView::HostsHome;
        self.home_group_filter = super::home_page::HomeGroupFilter::Recent;
        if scene == "read" || scene == "replay" {
            if let Some(row) = self
                .recent_timeline()
                .into_iter()
                .flat_map(|group| group.entries)
                .find(|row| row.attempt.id == attempt)
            {
                self.open_timeline_entry(row, window, cx);
                if scene == "replay" {
                    if let Some(reading) = self.recent_page.reading.as_mut() {
                        reading.playback_mode = true;
                    }
                }
            }
        }
        if scene.starts_with("suggestions") {
            if let (Some(host), Some(transport)) = (host, transport) {
                self.mount_terminal_transport(
                    host.name.clone(),
                    None,
                    Some(pipit_core::SessionDestination {
                        host_profile_id: Some(host.meta.id),
                        address: host.connection_address(),
                        temporary_ssh: false,
                    }),
                    transport,
                    pipit_core::TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                if let Some(id) = self.active_session {
                    if let Some(metadata) = self.registry.get(id).map(|handle| handle.metadata()) {
                        self.activity.handle(&SessionEvent::Registered(metadata));
                        self.configure_history_session(id, cx);
                    }
                    if let Some(terminal) = self
                        .registry
                        .get(id)
                        .and_then(|handle| handle.runtime_as::<TerminalSession>())
                    {
                        terminal
                            .engine()
                            .feed_bytes(b"\x1b]133;A\x07root@prod-web-01:~# \x1b]133;B\x07");
                        let prefix = match scene {
                            "suggestions-partial" => "do",
                            "suggestions-ghost" => "docker compose logs --f x",
                            _ => "doc",
                        };
                        let _ = terminal.write_input(prefix.as_bytes());
                        terminal.engine().feed_bytes(prefix.as_bytes());
                    }
                    if let Some(view) = self
                        .panels
                        .get(&id)
                        .and_then(|panel| panel.read(cx).terminal_view().cloned())
                    {
                        window.focus(&view.focus_handle(cx), cx);
                    }
                }
            }
        }
        cx.notify();
    }
    pub(super) fn history_scope(&self, session: SessionId) -> Option<HistoryScope> {
        let destination = self.registry.get(session)?.metadata().destination?;
        if destination.temporary_ssh {
            return None;
        }
        let host = self.vault.get_host(destination.host_profile_id?).ok()?;
        let ProtocolConfig::Ssh(config) = &host.protocol else {
            return None;
        };
        if destination_fingerprint("SSH", &destination.address)
            != destination_fingerprint("SSH", &host.connection_address())
        {
            return None;
        }
        HistoryScope::ssh(
            self.vault.local_history_vault_id().ok()?,
            Some(host.meta.id),
            &config.hostname,
            config.port,
            &config.username,
        )
    }

    pub(super) fn handle_history_session_event(
        &mut self,
        event: &SessionEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::Registered(metadata) if metadata.state.is_active() => {
                self.configure_history_session(metadata.id, cx)
            }
            SessionEvent::StateChanged { id, state } if state.is_active() => {
                self.configure_history_session(*id, cx)
            }
            SessionEvent::StateChanged { id, .. } | SessionEvent::Closed { id } => {
                if let Some(terminal) = self
                    .registry
                    .get(*id)
                    .and_then(|handle| handle.runtime_as::<TerminalSession>())
                {
                    let finished = terminal.finish_recording(!matches!(
                        event,
                        SessionEvent::StateChanged {
                            state: SessionState::Exited { .. },
                            ..
                        }
                    ));
                    terminal.invalidate_shell_input();
                    if finished.is_some() {
                        self.refresh_legacy_recordings(cx);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn refresh_history_sessions(&mut self, cx: &mut Context<Self>) {
        for metadata in self.registry.list() {
            if metadata.state.is_active() {
                self.configure_history_session(metadata.id, cx);
            }
        }
    }

    fn configure_history_session(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let Some(attempt) = self.activity.current_attempt(session) else {
            return;
        };
        let Some(terminal) = self
            .registry
            .get(session)
            .and_then(|handle| handle.runtime_as::<TerminalSession>())
        else {
            return;
        };
        if self.vault.status() != VaultStatus::Unlocked {
            terminal.stop_recording();
            terminal.set_command_capture(attempt, None);
            return;
        }
        let scope = self.history_scope(session);
        if let Some(panel) = self.panels.get(&session)
            && self.workspace_ui_unlocked()
        {
            let vault_id = self.vault.local_history_vault_id().unwrap_or_default();
            panel.update(cx, |panel, cx| {
                panel.set_command_history(
                    self.shared_history.clone(),
                    scope.clone(),
                    attempt,
                    vault_id,
                    cx,
                )
            });
        } else if let Some(panel) = self.panels.get(&session) {
            panel.update(cx, |panel, cx| panel.clear_vault_suggestions(cx));
        }
        let Some(row) = self
            .activity
            .timeline_entries()
            .into_iter()
            .find(|row| row.attempt == attempt)
        else {
            return;
        };
        let fingerprint = self.activity.destination_fingerprint(attempt.id);
        let summary = HistorySessionSummary {
            attempt,
            session,
            title: row.title.clone(),
            protocol: row.protocol.clone(),
            start_ms: row.start_ms,
            destination_fingerprint: fingerprint.clone(),
        };
        terminal.configure_recording(
            SessionRecordingIndex {
                version: 1,
                attempt,
                session,
                host_id: row.host_id,
                title: row.title,
                protocol: row.protocol,
                start_ms: row.start_ms,
                destination_fingerprint: fingerprint,
                segments: Vec::new(),
            },
            row.elapsed_ms.unwrap_or(0),
        );
        terminal.set_recording_capacity(
            u64::from(self.settings.session_history.recording_max_mib) * 1024 * 1024,
        );
        if self.settings.session_history.save_commands {
            if let Some(scope) = scope {
                let store = self.local_history.clone();
                terminal.set_command_capture(
                    attempt,
                    Some(Arc::new(move |event| match event {
                        CapturedCommand::Submitted {
                            id,
                            command,
                            submitted_ms,
                            recording,
                        } => {
                            let _ = store.append(CommandEvent {
                                id,
                                scope: scope.clone(),
                                command,
                                submitted_ms,
                                exit_code: None,
                                recording,
                                session_summary: Some(summary.clone()),
                            });
                        }
                        CapturedCommand::Finished { id, exit_code } => {
                            store.finish_command(id, exit_code)
                        }
                    })),
                );
            } else {
                terminal.set_command_capture(attempt, None);
            }
        } else {
            terminal.set_command_capture(attempt, None);
        }
        let running = self
            .registry
            .get(session)
            .is_some_and(|handle| handle.metadata().state.is_active());
        if running && !self.recent_page.automatic_attempts.contains(&attempt.id) {
            self.recent_page.automatic_attempts.insert(attempt.id);
            if self.settings.session_history.auto_record_host(row.host_id) {
                self.start_history_recording(session, cx);
            }
        }
    }

    pub(super) fn start_history_recording(&mut self, session: SessionId, cx: &mut Context<Self>) {
        if self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        let Some(terminal) = self
            .registry
            .get(session)
            .filter(|handle| handle.metadata().state.is_active())
            .and_then(|handle| handle.runtime_as::<TerminalSession>())
        else {
            return;
        };
        let file = self
            .recordings_directory
            .clone()
            .join(format!("{}.cast", uuid::Uuid::new_v4()));
        match terminal.start_recording(file, None) {
            Ok(()) => self.refresh_legacy_recordings(cx),
            Err(error) => self.toast_message = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(super) fn request_recording(&mut self, session: SessionId, cx: &mut Context<Self>) {
        if self
            .registry
            .get(session)
            .is_some_and(|handle| handle.metadata().ephemeral)
        {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "External tool sessions cannot be recorded or saved.",
                    "外部工具的临时会话不能录制或保存。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let Some(terminal) = self
            .registry
            .get(session)
            .and_then(|handle| handle.runtime_as::<TerminalSession>())
        else {
            return;
        };
        if terminal.is_recording() {
            terminal.stop_recording();
            self.refresh_legacy_recordings(cx);
            cx.notify();
            return;
        }
        if !self.workspace_ui_unlocked() {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Unlock the workspace before starting a session recording.",
                    "请先解锁工作台再开始录制会话。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if !self.settings.session_history.recording_notice_accepted {
            self.active_modal = Some(ActiveModal::RecordingConsent {
                session: Some(session),
                host: None,
            });
            cx.notify();
            return;
        }
        self.start_history_recording(session, cx);
    }

    pub(super) fn render_recording_consent(
        &self,
        session: Option<SessionId>,
        host: Option<uuid::Uuid>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let body = div()
            .text_size(palette.font_body())
            .text_color(palette.text_secondary)
            .child(tr(lang,
            "Recordings save terminal output and sizes locally as standard .cast files. Output may include passwords, tokens or other secrets. These files are not encrypted by Vault locking. Recording is visible and can be stopped at any time.",
            "录像只在本机保存终端输出和尺寸，使用标准 .cast 文件。输出可能包含密码、令牌或其他秘密；Vault 锁定不会加密这些文件。录制状态始终可见，可随时停止。"));
        let footer = h_flex()
            .gap(px(SPACE_2))
            .justify_end()
            .child(
                Button::new("recording-consent-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("recording-consent-accept")
                    .primary()
                    .small()
                    .label(tr(lang, "Enable Recording", "同意录制"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        let result = shell.settings_store.update(|settings| {
                            settings.session_history.recording_notice_accepted = true;
                            if let Some(host) = host {
                                settings.session_history.host_recording.insert(
                                    host,
                                    pipit_core::settings::AutoRecordingPreference::On,
                                );
                            } else if session.is_none() {
                                settings.session_history.auto_record = true;
                            }
                        });
                        if let Err(error) = result {
                            shell.toast_message = Some(error.to_string());
                            return;
                        }
                        shell.settings = (*shell.settings_store.snapshot()).clone();
                        shell.dismiss_modal(window, cx);
                        if let Some(session) = session {
                            shell.start_history_recording(session, cx);
                        } else {
                            shell.active_modal = Some(ActiveModal::SessionHistoryPreferences);
                        }
                    })),
            );
        modal_shell(
            "recording-consent",
            px(520.),
            viewport,
            &palette,
            modal_header_title(tr(lang, "Recording Privacy", "录制告知"), &palette),
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    pub(super) fn render_history_preferences(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let settings = &self.settings.session_history;
        let mut body = v_flex()
            .gap(px(SPACE_3))
            .text_size(palette.font_body())
            .child(
                div()
                    .text_size(palette.font_item())
                    .text_color(palette.text_muted)
                    .child(tr(lang,
                    "Only verified single-line SSH commands are saved in a separate encrypted local store. Sensitive or uncertain inputs are skipped. History is excluded from sync and diagnostics. Changes apply to new submissions; reconnect if shell integration was unavailable.",
                    "仅保存可核实的 SSH 单行命令，使用独立本机加密存储。敏感或无法核对的输入会跳过，不进入同步或诊断。设置影响后续提交；缺少 Shell 集成时请重新连接。")),
            );
        for (key, label, value) in [
            (
                0,
                tr(lang, "Save command history locally", "在本机保存命令历史"),
                settings.save_commands,
            ),
            (
                1,
                tr(lang, "Command history suggestions", "历史命令候选提示"),
                settings.show_suggestions,
            ),
            (
                2,
                tr(lang, "Auto-record new sessions", "自动录制新会话"),
                settings.auto_record,
            ),
        ] {
            body = body.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(palette.font_item())
                            .text_color(palette.text_primary)
                            .child(label),
                    )
                    .child(
                        small_switch(SharedString::from(format!("history-pref-{key}")))
                            .checked(value)
                            .on_click(cx.listener(move |shell, checked: &bool, _, cx| {
                                if key == 2
                                    && *checked
                                    && !shell.settings.session_history.recording_notice_accepted
                                {
                                    shell.active_modal = Some(ActiveModal::RecordingConsent {
                                        session: None,
                                        host: None,
                                    });
                                    cx.notify();
                                    return;
                                }
                                if let Err(error) =
                                    shell.settings_store.update(|settings| match key {
                                        0 => settings.session_history.save_commands = *checked,
                                        1 => settings.session_history.show_suggestions = *checked,
                                        _ => settings.session_history.auto_record = *checked,
                                    })
                                {
                                    shell.toast_message = Some(error.to_string());
                                }
                                shell.settings = (*shell.settings_store.snapshot()).clone();
                                shell.local_history.configure(
                                    shell.settings.session_history.save_commands,
                                    shell.settings.session_history.retention(),
                                );
                                shell.refresh_history_sessions(cx);
                                cx.notify();
                            })),
                    ),
            );
        }
        body = body.child(
            div()
                .pt(px(SPACE_1))
                .border_t_1()
                .border_color(palette.border_hairline)
                .font_family(ui_mono_font())
                .text_size(palette.font_caption())
                .text_color(palette.text_muted)
                .child(format!(
                    "{} {} · {} {}d · {} {}d · {} {} MiB",
                    tr(lang, "Commands:", "命令上限："),
                    settings.command_max_count,
                    tr(lang, "Retention:", "命令留存："),
                    settings.command_retention_days,
                    tr(lang, "Recordings:", "录像留存："),
                    settings.recording_retention_days,
                    tr(lang, "Cap:", "容量："),
                    settings.recording_max_mib
                )),
        );
        for (key, label, current, values) in [
            (
                0,
                tr(lang, "Command Limit", "命令上限"),
                settings.command_max_count as u32,
                vec![1000u32, 5000, 10000],
            ),
            (
                1,
                tr(lang, "Command Retention (days)", "命令留存（天）"),
                settings.command_retention_days,
                vec![30, 90, 180, 365],
            ),
            (
                2,
                tr(lang, "Recording Retention (days)", "录像留存（天）"),
                settings.recording_retention_days,
                vec![7, 30, 90],
            ),
            (
                3,
                tr(lang, "Recording Capacity (MiB)", "录像容量（MiB）"),
                settings.recording_max_mib,
                vec![512, 2048, 8192],
            ),
        ] {
            let mut seg = segmented_shell(&palette);
            for value in values {
                seg = seg.child(
                    segmented_option(
                        SharedString::from(format!("history-limit-{key}-{value}")),
                        value.to_string(),
                        current == value,
                        &palette,
                    )
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        let _ = shell.settings_store.update(|settings| match key {
                            0 => settings.session_history.command_max_count = value as usize,
                            1 => settings.session_history.command_retention_days = value,
                            2 => settings.session_history.recording_retention_days = value,
                            _ => settings.session_history.recording_max_mib = value,
                        });
                        shell.settings = (*shell.settings_store.snapshot()).clone();
                        shell.local_history.configure(
                            shell.settings.session_history.save_commands,
                            shell.settings.session_history.retention(),
                        );
                        cx.notify();
                    })),
                );
            }
            body = body.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .flex_wrap()
                    .child(
                        div()
                            .text_size(palette.font_item())
                            .text_color(palette.text_primary)
                            .child(label),
                    )
                    .child(seg),
            );
        }
        if let Some(host_id) = self.recent_page.filter.host_id {
            let preference = settings
                .host_recording
                .get(&host_id)
                .copied()
                .unwrap_or_default();
            let mut seg = segmented_shell(&palette);
            for (value, id_slug, label) in [
                (
                    pipit_core::settings::AutoRecordingPreference::Inherit,
                    "inherit",
                    tr(lang, "Inherit", "继承"),
                ),
                (
                    pipit_core::settings::AutoRecordingPreference::On,
                    "on",
                    tr(lang, "On", "开启"),
                ),
                (
                    pipit_core::settings::AutoRecordingPreference::Off,
                    "off",
                    tr(lang, "Off", "关闭"),
                ),
            ] {
                seg = seg.child(
                    segmented_option(
                        SharedString::from(format!("history-host-{id_slug}")),
                        label,
                        preference == value,
                        &palette,
                    )
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        if value == pipit_core::settings::AutoRecordingPreference::On
                            && !shell.settings.session_history.recording_notice_accepted
                        {
                            shell.active_modal = Some(ActiveModal::RecordingConsent {
                                session: None,
                                host: Some(host_id),
                            });
                            cx.notify();
                            return;
                        }
                        let _ = shell.settings_store.update(|settings| {
                            settings
                                .session_history
                                .host_recording
                                .insert(host_id, value);
                        });
                        shell.settings = (*shell.settings_store.snapshot()).clone();
                        cx.notify();
                    })),
                );
            }
            body = body.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .flex_wrap()
                    .child(
                        div()
                            .text_size(palette.font_item())
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Selected Host Recording", "选中主机录制")),
                    )
                    .child(seg),
            );
        }
        let footer = h_flex()
            .w_full()
            .gap(px(SPACE_2))
            .flex_wrap()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap(px(SPACE_2))
                    .flex_wrap()
                    .items_center()
                    .child(
                        Button::new("history-clear-host")
                            .outline()
                            .small()
                            .label(tr(lang, "Clear Selected Host", "清理所选"))
                            .disabled(self.recent_page.filter.host_id.is_none())
                            .on_click(cx.listener(|shell, _, _, cx| {
                                if let Some(id) = shell.recent_page.filter.host_id {
                                    shell.request_history_cleanup(HistoryDelete::Host(id), cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("history-clear-all")
                            .outline()
                            .small()
                            .label(tr(lang, "Clear All Commands", "清理全部"))
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.request_history_cleanup(HistoryDelete::All, cx)
                            })),
                    ),
            )
            .child(
                Button::new("history-pref-close")
                    .primary()
                    .small()
                    .label(tr(lang, "Done", "完成"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            );
        modal_shell(
            "session-history-preferences",
            px(620.),
            viewport,
            &palette,
            modal_header_title(tr(lang, "History and Recording", "历史与录制"), &palette),
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    pub(super) fn request_history_cleanup(
        &mut self,
        selector: HistoryDelete,
        cx: &mut Context<Self>,
    ) {
        let include_recordings = matches!(selector, HistoryDelete::Session(_));
        self.active_modal = Some(ActiveModal::HistoryCleanup {
            selector,
            include_recordings,
        });
        cx.notify();
    }

    pub(super) fn render_history_cleanup(
        &self,
        selector: &HistoryDelete,
        include_recordings: bool,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let whole_session = matches!(selector, HistoryDelete::Session(_));
        let selected = selector.clone();
        let body = v_flex()
            .gap(px(SPACE_3))
            .text_size(palette.font_body())
            .child(
                div()
                    .text_size(palette.font_item())
                    .text_color(palette.text_secondary)
                    .child(tr(
                        lang,
                        "Clearing commands updates search, suggestions and usage counts. Recordings may retain echoed commands unless you remove them too.",
                        "清理命令会更新搜索、候选和使用次数。录像可能保留命令回显，可同时删除关联录像。",
                    )),
            )
            .child(
                v_flex()
                    .gap(px(SPACE_1))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                small_switch("history-cleanup-recordings")
                                    .checked(include_recordings)
                                    .disabled(whole_session)
                                    .on_click(cx.listener(|shell, checked: &bool, _, cx| {
                                        if let Some(ActiveModal::HistoryCleanup {
                                            include_recordings,
                                            ..
                                        }) = shell.active_modal.as_mut()
                                        {
                                            *include_recordings = *checked;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .text_color(palette.text_primary)
                                    .child(tr(
                                        lang,
                                        "Remove related managed recordings",
                                        "同时删除关联受管录像",
                                    )),
                            ),
                    )
                    .when(whole_session, |col| {
                        col.child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "Whole-session cleanup always removes related recordings.",
                                    "清理整个会话时将同时移除关联录像。",
                                )),
                        )
                    }),
            );
        let footer = h_flex()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("history-cleanup-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("history-cleanup-confirm")
                    .danger()
                    .small()
                    .label(tr(lang, "Clear Selected History", "清理所选"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.dismiss_modal(window, cx);
                        shell.execute_history_cleanup(selected.clone(), include_recordings, cx);
                    })),
            );
        modal_shell(
            "history-cleanup",
            px(500.),
            viewport,
            &palette,
            modal_header_title(tr(lang, "Clear History", "清理历史"), &palette),
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    fn execute_history_cleanup(
        &mut self,
        selector: HistoryDelete,
        include_recordings: bool,
        cx: &mut Context<Self>,
    ) {
        let session = match selector {
            HistoryDelete::Session(id) => Some(id),
            _ => None,
        };
        let history = self.local_history.snapshot();
        let mut all_indexes: std::collections::HashMap<_, _> = self
            .recent_page
            .recordings
            .iter()
            .map(|index| (index.attempt.id, index.clone()))
            .collect();
        for terminal in self
            .registry
            .list()
            .into_iter()
            .filter_map(|metadata| self.registry.get(metadata.id))
            .filter_map(|handle| handle.runtime_as::<TerminalSession>())
        {
            if let Some(index) = terminal.recording_index() {
                all_indexes.insert(index.attempt.id, index);
            }
        }
        let selected_indexes: Vec<_> = if include_recordings {
            all_indexes
                .values()
                .filter(|index| match &selector {
                    HistoryDelete::All => true,
                    HistoryDelete::Host(id) => index.host_id == Some(*id),
                    HistoryDelete::Attempt(id) | HistoryDelete::Session(id) => {
                        index.attempt.id == *id
                    }
                    HistoryDelete::Command { scope, command } => {
                        history.as_ref().is_some_and(|history| {
                            history.events().iter().any(|event| {
                                event.scope == *scope
                                    && event.command == *command
                                    && event.id.attempt_id == index.attempt.id
                            })
                        })
                    }
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        for metadata in self.registry.list() {
            let affected = match &selector {
                HistoryDelete::All => true,
                HistoryDelete::Host(id) => metadata
                    .destination
                    .as_ref()
                    .is_some_and(|target| target.host_profile_id == Some(*id)),
                HistoryDelete::Attempt(id) | HistoryDelete::Session(id) => self
                    .activity
                    .current_attempt(metadata.id)
                    .is_some_and(|attempt| attempt.id == *id),
                HistoryDelete::Command { scope, .. } => metadata
                    .destination
                    .as_ref()
                    .is_some_and(|target| target.host_profile_id == Some(scope.host_id)),
            };
            if affected {
                if let Some(terminal) = self
                    .registry
                    .get(metadata.id)
                    .and_then(|handle| handle.runtime_as::<TerminalSession>())
                {
                    terminal.invalidate_shell_input();
                }
            }
        }
        let mut flushes = Vec::new();
        for index in &selected_indexes {
            if let Some(terminal) = self
                .registry
                .get(index.session)
                .and_then(|handle| handle.runtime_as::<TerminalSession>())
            {
                if terminal
                    .recording_index()
                    .is_some_and(|current| current.attempt == index.attempt)
                {
                    terminal.stop_recording();
                    match terminal.recording_flush() {
                        Ok(flush) => flushes.push(flush),
                        Err(error) => {
                            self.toast_message = Some(error.to_string());
                            cx.notify();
                            return;
                        }
                    }
                }
            }
        }
        let initial_selector = if let Some(id) = session {
            HistoryDelete::Attempt(id)
        } else {
            selector.clone()
        };
        let receiver = match self.local_history.delete(initial_selector) {
            Ok(receiver) => receiver,
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        *self.shared_history.write() = None;
        self.recent_page.request_generation += 1;
        self.recent_page.seek_task = None;
        if let Some(reading) = self.recent_page.reading.as_mut() {
            reading.commands.retain(|event| !match &selector {
                HistoryDelete::All => true,
                HistoryDelete::Host(id) => event.scope.host_id == *id,
                HistoryDelete::Attempt(id) | HistoryDelete::Session(id) => {
                    event.id.attempt_id == *id
                }
                HistoryDelete::Command { scope, command } => {
                    event.scope == *scope && event.command == *command
                }
            });
            if selected_indexes
                .iter()
                .any(|index| index.attempt == reading.row.attempt)
            {
                reading.playing = false;
                reading.view = None;
                reading.player = None;
                reading.loading = false;
            }
        }
        let store = self.local_history.clone();
        let indexes = selected_indexes.clone();
        let recordings_directory = self.recordings_directory.clone();
        cx.spawn(async move |shell, cx| {
            let command_result = wait_worker(receiver, cx.background_executor().clone()).await;
            let mut flush_error = None;
            for flush in flushes {
                if let Err(error) = wait_worker(flush, cx.background_executor().clone()).await {
                    flush_error = Some(error);
                }
            }
            let recording_result = if let Some(error) = flush_error {
                Err(std::io::Error::other(error))
            } else {
                cx.background_executor()
                    .spawn(async move {
                        for index in &indexes {
                            pipit_terminal::delete_recording_index(&recordings_directory, index)?;
                        }
                        Ok::<_, std::io::Error>(())
                    })
                    .await
            };
            let mut error = match command_result {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(error.to_string()),
                Err(error) => Some(error.to_string()),
            };
            if let Err(failure) = &recording_result {
                error = Some(failure.to_string());
            }
            if error.is_none() {
                if let Some(id) = session {
                    match store.delete(HistoryDelete::Session(id)) {
                        Ok(result) => {
                            match wait_worker(result, cx.background_executor().clone()).await {
                                Ok(Ok(_)) => {}
                                Ok(Err(failure)) => error = Some(failure.to_string()),
                                Err(failure) => error = Some(failure),
                            }
                        }
                        Err(failure) => error = Some(failure.to_string()),
                    }
                }
                let segments = selected_indexes
                    .iter()
                    .flat_map(|index| index.segments.iter().map(|segment| segment.id))
                    .collect();
                if let Err(failure) = store.remove_recording_anchors(segments) {
                    error = Some(failure.to_string());
                }
            }
            let _ = shell.update(cx, |shell, cx| {
                if include_recordings {
                    shell.recent_page.request_generation += 1;
                    shell.recent_page.seek_task = None;
                }
                if let Some(error) = error {
                    let lang = shell.lang();
                    let localized = localize_history_error(lang, &error);
                    shell.toast_message = Some(format!(
                        "{localized} · {}",
                        tr(lang, "Retry cleanup from this page", "可在当前页面重试清理")
                    ));
                } else {
                    for index in &selected_indexes {
                        shell
                            .recent_page
                            .recordings
                            .retain(|saved| saved.attempt != index.attempt);
                        if let Some(terminal) = shell
                            .registry
                            .get(index.session)
                            .and_then(|handle| handle.runtime_as::<TerminalSession>())
                        {
                            terminal.forget_recording(index.attempt);
                        }
                    }
                    if let Some(id) = session {
                        if let Err(error) = shell.activity.remove_attempt(id) {
                            let lang = shell.lang();
                            shell.toast_message =
                                Some(super::session_activity::localize_activity_error(
                                    lang,
                                    &error.to_string(),
                                ));
                            cx.notify();
                            return;
                        } else {
                            shell.recent_page.removed_attempts.insert(id);
                            if shell
                                .recent_page
                                .reading
                                .as_ref()
                                .is_some_and(|reading| reading.row.attempt.id == id)
                            {
                                shell.recent_page.reading = None;
                            }
                        }
                    } else if include_recordings {
                        if let Some(reading) =
                            shell.recent_page.reading.as_mut().filter(|reading| {
                                selected_indexes
                                    .iter()
                                    .any(|index| index.attempt == reading.row.attempt)
                            })
                        {
                            reading.index = None;
                            reading.selected_segment = None;
                        }
                    }
                    shell.toast_message =
                        Some(tr(shell.lang(), "History cleared", "历史已清理").into());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
