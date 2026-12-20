use std::sync::Arc;

use gpui_kit::base::Placement;
use gpui_kit::component::{Sizable, h_flex};
use gpui_kit::*;
use pipit_android::{Adb, AdbShell};
use pipit_core::{
    AdbConfig, CoreResult, SessionDestination, SessionId, SessionState, TerminalSize,
    TerminalTransport,
};
use pipit_transport::LocalPtyTransport;
use pipit_ui_controls::Button;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::AppShell;
use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

pub(super) fn adb_error_message(lang: pipit_core::ResolvedLanguage, error: &str) -> String {
    if !lang.is_zh() {
        return error.to_owned();
    }
    if error.contains("tool not found") {
        "未找到 ADB，请选择 Platform-Tools 中的 adb".into()
    } else if error.contains("not executable") {
        "ADB 工具不可执行，请检查路径和权限".into()
    } else if error.contains("unauthorized") {
        "设备未授权，请在设备上确认调试权限".into()
    } else if error.contains("offline") {
        "设备离线，请重新连接".into()
    } else if error.contains("device not found") {
        "未找到指定设备，请重新连接".into()
    } else if error.contains("pairing failed") {
        "配对失败，请检查配对地址和六位码".into()
    } else if error.contains("could not connect") {
        "ADB 连接失败，请检查连接端口与配对状态".into()
    } else if error.contains("timed out") {
        "ADB 操作超时，请重试".into()
    } else if error.contains("canceled") || error.contains("Connection canceled") {
        "连接已取消".into()
    } else if error.contains("Workspace locked") {
        "工作台已锁定".into()
    } else if error.contains("disconnected") {
        "ADB 设备已断开".into()
    } else if error.contains("not ready") {
        "设备当前不支持交互终端".into()
    } else {
        error.to_owned()
    }
}

pub(super) fn adb_device_state(lang: pipit_core::ResolvedLanguage, state: &str) -> &'static str {
    match state {
        "device" => tr(lang, "Ready", "已就绪"),
        "unauthorized" => tr(
            lang,
            "Unauthorized; confirm on device",
            "未授权，请在设备上确认",
        ),
        "offline" => tr(lang, "Offline", "离线"),
        "recovery" => tr(lang, "Recovery mode", "恢复模式"),
        "sideload" => tr(lang, "Sideload mode", "刷入模式"),
        "no" | "no permissions" => tr(lang, "No device permission", "无设备权限"),
        _ => tr(lang, "Unavailable", "不可用"),
    }
}

pub(super) struct LiveAdbSession {
    shell: Arc<AdbShell>,
    config: AdbConfig,
    generation: u64,
    cancel: Option<CancellationToken>,
}

impl Drop for LiveAdbSession {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        let _ = self.shell.close();
    }
}

impl AppShell {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_adb_session(
        &mut self,
        title: String,
        group: Option<String>,
        config: AdbConfig,
        destination: SessionDestination,
        workspace_slot: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launch_adb_session_at(
            title,
            group,
            config,
            destination,
            workspace_slot,
            None,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_adb_session_at(
        &mut self,
        title: String,
        group: Option<String>,
        config: AdbConfig,
        destination: SessionDestination,
        workspace_slot: Option<SessionId>,
        split: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        let shell = Arc::new(AdbShell::new(TerminalSize::default()));
        shell.set_identity(config.target.identity());
        let Some(session) = self.mount_terminal_in_state(
            title,
            group,
            Some(destination),
            shell.clone(),
            SessionState::Connecting,
            TerminalSize::default(),
            split,
            window,
            cx,
        ) else {
            return;
        };
        self.adb_sessions.insert(
            session,
            LiveAdbSession {
                shell,
                config,
                generation: 0,
                cancel: None,
            },
        );
        if let Some(slot) = workspace_slot {
            self.place_restored_session(slot, session, window, cx);
        }
        self.retry_adb_session(session, window, cx);
    }

    pub(super) fn duplicate_adb_session(
        &mut self,
        session: SessionId,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self.adb_sessions.get(&session) else {
            return false;
        };
        let config = live.config.clone();
        let Some(metadata) = self.registry.get(session).map(|handle| handle.metadata()) else {
            return false;
        };
        let Some(destination) = metadata.destination else {
            return false;
        };
        self.launch_adb_session_at(
            metadata.title,
            metadata.group,
            config,
            destination,
            None,
            Some(placement),
            window,
            cx,
        );
        true
    }

    fn retry_adb_session(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        if let Some(profile) = self
            .registry
            .get(session)
            .and_then(|handle| handle.metadata().destination)
            .and_then(|destination| destination.host_profile_id)
        {
            match self.vault.get_host(profile).map(|host| host.protocol) {
                Ok(pipit_core::ProtocolConfig::Adb(config)) => {
                    if let Some(live) = self.adb_sessions.get_mut(&session) {
                        live.config = config;
                    }
                }
                _ => {
                    self.show_toast(
                        tr(
                            self.lang(),
                            "The saved ADB host is unavailable",
                            "已保存 ADB 主机不可用",
                        ),
                        cx,
                    );
                    return;
                }
            }
        }
        let Some(live) = self.adb_sessions.get_mut(&session) else {
            return;
        };
        if let Some(cancel) = live.cancel.take() {
            cancel.cancel();
        }
        let cancel = CancellationToken::new();
        live.generation = live.shell.begin();
        let generation = live.generation;
        live.cancel = Some(cancel.clone());
        let config = live.config.clone();
        let identity = config.target.identity();
        live.shell.set_identity(identity.clone());
        let address = config.target.address();
        if let Ok(metadata) = self.registry.update_metadata(session, |metadata| {
            metadata.destination_identity = Some(identity);
            if let Some(destination) = metadata.destination.as_mut() {
                destination.address = address;
            }
        }) {
            self.activity
                .handle(&pipit_core::SessionEvent::MetadataUpdated(metadata));
        }
        let adb = Adb::new(&self.settings.adb).with_cancellation(cancel.clone());
        let _ = self.registry.set_state(session, SessionState::Connecting);
        self.activity
            .handle(&pipit_core::SessionEvent::StateChanged {
                id: session,
                state: SessionState::Connecting,
            });
        let runtime = self.tokio_handle.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result: CoreResult<Arc<LocalPtyTransport>> = match runtime
                .spawn(async move {
                    let device = adb.prepare(&config).await?;
                    tokio::task::spawn_blocking(move || adb.shell(&device.serial))
                        .await
                        .map_err(|error| pipit_core::CoreError::Transport(error.to_string()))?
                        .map(Arc::new)
                })
                .await
            {
                Ok(result) => result,
                Err(error) => Err(pipit_core::CoreError::Transport(error.to_string())),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if cancel.is_cancelled()
                    || !view.workspace_ui_unlocked()
                    || !view
                        .adb_sessions
                        .get(&session)
                        .is_some_and(|live| live.generation == generation)
                {
                    if let Ok(transport) = result {
                        let _ = transport.close();
                    }
                    return;
                }
                view.finish_adb_attempt(session, generation, result, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_adb_attempt(
        &mut self,
        session: SessionId,
        generation: u64,
        result: CoreResult<Arc<LocalPtyTransport>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.adb_sessions.get_mut(&session) else {
            return;
        };
        live.cancel = None;
        let result = result.and_then(|transport| {
            let (sender, receiver) = oneshot::channel();
            live.shell
                .attach(generation, transport, &self.tokio_handle, move |code| {
                    let _ = sender.send(code);
                })?;
            let registry = self.registry.clone();
            let config = live.config.clone();
            let adb = Adb::new(&self.settings.adb);
            let runtime = self.tokio_handle.clone();
            cx.spawn_in(window, async move |view, cx| {
                if let Ok(code) = receiver.await {
                    let state = if code == Some(0) {
                        SessionState::Exited { code }
                    } else {
                        let available = runtime
                            .spawn(async move {
                                let target = config.target.address();
                                adb.device_state(&target)
                                    .await
                                    .is_ok_and(|state| state == "device")
                            })
                            .await
                            .unwrap_or(false);
                        if available {
                            SessionState::Exited { code }
                        } else {
                            SessionState::Disconnected {
                                reason: Some("ADB device disconnected".into()),
                            }
                        }
                    };
                    let _ = view.update_in(cx, |view, _, cx| {
                        if view
                            .adb_sessions
                            .get(&session)
                            .is_some_and(|live| live.generation == generation)
                        {
                            let _ = registry.set_state(session, state);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
            Ok(())
        });
        let state = match result {
            Ok(()) => SessionState::Running,
            Err(error) => {
                self.activity.adb_failure(session, &error.to_string());
                SessionState::Disconnected {
                    reason: Some(error.to_string()),
                }
            }
        };
        let _ = self.registry.set_state(session, state);
        cx.notify();
    }

    pub(super) fn open_adb_session_files(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self.adb_sessions.get(&session) else {
            return false;
        };
        let config = live.config.clone();
        self.open_adb_host_files(config, window, cx);
        true
    }

    pub(super) fn pause_adb_attempts(&mut self, reason: &'static str) {
        for (&session, live) in &mut self.adb_sessions {
            if let Some(cancel) = live.cancel.take() {
                cancel.cancel();
                live.generation = live.shell.begin();
                let _ = self.registry.set_state(
                    session,
                    SessionState::Disconnected {
                        reason: Some(reason.into()),
                    },
                );
            }
        }
    }

    pub(super) fn render_adb_status(
        &self,
        session: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let live = self.adb_sessions.get(&session)?;
        let metadata = self.registry.get(session)?.metadata();
        if metadata.state == SessionState::Running {
            return None;
        }
        let palette = UiSemanticPalette::current(cx);
        let busy = live.cancel.is_some();
        let message = match metadata.state {
            SessionState::Connecting => {
                tr(self.lang(), "Connecting ADB…", "正在连接 ADB…").to_owned()
            }
            SessionState::Disconnected { reason } => adb_error_message(
                self.lang(),
                &reason.unwrap_or_else(|| tr(self.lang(), "ADB disconnected", "ADB 已断开").into()),
            ),
            _ => tr(self.lang(), "ADB shell ended", "ADB 终端已结束").into(),
        };
        Some(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(6.0))
                .bg(palette.bg_2)
                .border_b_1()
                .border_color(palette.border_hairline)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(palette.font_caption())
                        .child(message),
                )
                .child(
                    Button::new("adb-session-retry")
                        .xsmall()
                        .outline()
                        .label(if busy {
                            tr(self.lang(), "Cancel", "取消")
                        } else {
                            tr(self.lang(), "Retry", "重试")
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if busy {
                                if let Some(live) = view.adb_sessions.get_mut(&session) {
                                    if let Some(cancel) = live.cancel.take() {
                                        cancel.cancel();
                                    }
                                    live.generation = live.shell.begin();
                                    let _ = view.registry.set_state(
                                        session,
                                        SessionState::Disconnected {
                                            reason: Some("Connection canceled".into()),
                                        },
                                    );
                                }
                                cx.notify();
                            } else {
                                view.retry_adb_session(session, window, cx);
                            }
                        })),
                )
                .into_any_element(),
        )
    }
}
