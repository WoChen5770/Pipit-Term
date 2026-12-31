//! Workbench consent and lifetime regressions. Network fixtures bind localhost
//! only; they do not claim compatibility with an actual bastion installation.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::TitleBar;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, AppContext, Bounds, Entity, Focusable, TestAppContext, WindowBounds, px, size,
};
use parking_lot::RwLock;
use pipit_core::external_tools::{
    ExternalToolRequest, TemporaryCredential, ToolId, ToolResultCode,
};
use pipit_core::{
    AppLanguage, AuthMethod, CoreResult, HostProfile, ProtocolConfig, SessionEvent, SessionId,
    SessionKind, SessionMetadata, SessionRegistry, SessionState, SettingsStore, SshHostConfig,
    TerminalSize, VaultRecordMeta, VaultStatus,
};
use pipit_plugin_ipc::{HandoffRequest, ToolReply, now_ms};
use pipit_terminal::TerminalSession;
use pipit_transport::{
    HostKeyStore, SftpService, SshAttempt, SshConnectOptions, SshConnectionHandle, SshRoute,
    SshTransport, StoredHostKey, inline_jump,
};
use pipit_vault::VaultService;
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{self, Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

use super::{
    ActiveModal, ActiveTool, AppShell, ExternalFileControl, ExternalToolEvent, ExternalToolsState,
    MAX_PENDING_TOOLS,
};
use crate::themes::ThemeRegistry;
use uuid::Uuid;

const MASTER_PASSWORD: &str = "fixture master password";
const TEMPORARY_USER: &str = "fixture-once-identity";
const TEMPORARY_PASSWORD: &str = "fixture-once-password";

#[derive(Clone, Copy)]
enum VaultMode {
    Uninitialized,
    Locked,
    Unlocked,
}

struct Fixture {
    window: AnyWindowHandle,
    shell: Entity<AppShell>,
    registry: Arc<SessionRegistry>,
    vault: Arc<VaultService>,
    runtime: tokio::runtime::Runtime,
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new(cx: &mut TestAppContext, mode: VaultMode) -> Self {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::En;
                settings.reduce_motion = true;
                settings.mcp.enabled = false;
                settings.confirm_close_active_session = true;
                settings.session_history.save_commands = true;
                settings.session_history.recording_notice_accepted = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        if !matches!(mode, VaultMode::Uninitialized) {
            vault.initialize(MASTER_PASSWORD).unwrap();
        }
        if matches!(mode, VaultMode::Locked) {
            vault.lock();
        }
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (window, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1100.0), px(720.0)), cx);
            let mut options = TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(bounds));
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    let mut shell = AppShell::new(
                        registry.clone(),
                        vault.clone(),
                        settings.clone(),
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    );
                    shell.vault_lock_screen = matches!(mode, VaultMode::Locked);
                    shell
                })
            })
            .unwrap()
        });
        Self {
            window,
            shell,
            registry,
            vault,
            runtime,
            directory,
        }
    }

    fn close(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            self.shell.update(cx, |shell, _| {
                shell.external_tools = ExternalToolsState::default();
                shell.close_workspace_sessions();
            });
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
    }
}

fn tripwire() -> StdTcpListener {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn assert_zero_dials(listener: &StdTcpListener) {
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock),
        "No TCP connection may precede explicit consent in an unlocked initialized workspace"
    );
}

fn handoff(tool: ToolId, port: u16) -> (HandoffRequest, ToolReply) {
    let request = ExternalToolRequest::new(
        tool,
        "127.0.0.1".into(),
        port,
        TEMPORARY_USER.into(),
        "Fixture connection".into(),
        Some(TemporaryCredential::password(TEMPORARY_PASSWORD)),
        now_ms(),
    )
    .unwrap();
    let reply = ToolReply::new(request.request_id, request.expires_at_ms);
    (
        HandoffRequest {
            request,
            reply: reply.clone(),
        },
        reply,
    )
}

fn synthetic_file(
    fixture: &Fixture,
    cx: &mut TestAppContext,
    reply: &ToolReply,
    state: SessionState,
) -> (SessionId, Arc<ExternalFileControl>) {
    let id = SessionId::new();
    let control = Arc::new(ExternalFileControl::new(
        SshAttempt::new(|_| {}),
        reply.clone(),
        fixture.runtime.handle().clone(),
    ));
    let mut metadata = SessionMetadata::new_files(id, "Fixture SFTP");
    metadata.ephemeral = true;
    metadata.state = state.clone();
    fixture
        .registry
        .register_files(metadata, control.clone())
        .unwrap();
    cx.update_window(fixture.window, |_, _, cx| {
        fixture.shell.update(cx, |shell, _| {
            shell.external_tools.active.insert(
                id,
                ActiveTool {
                    reply: reply.clone(),
                    connected: state == SessionState::Running,
                    file: Some(control.clone()),
                    keep_on_caller_exit: false,
                },
            );
        });
    })
    .unwrap();
    (id, control)
}

#[gpui_kit::test]
fn locked_requests_require_unlock_and_separate_consent_without_dialing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Locked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let (first, first_reply) = handoff(ToolId::Putty, port);
    let (second, second_reply) = handoff(ToolId::Xshell, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(first, window, cx);
            shell.queue_external_tool(second, window, cx);
            assert_eq!(shell.external_tools.pending.len(), 2);
            assert!(!matches!(shell.active_modal, Some(ActiveModal::ExternalTool(_))));
            shell.confirm_external_tool(first_reply.request_id(), window, cx);
            assert!(fixture.registry.is_empty());
            assert!(!first_reply.snapshot().confirmed);
            assert!(!second_reply.snapshot().confirmed);
            fixture.vault.unlock_with_password(MASTER_PASSWORD).unwrap();
            shell.vault_lock_screen = false;
            shell.active_modal = None;
            shell.present_external_tool(window, cx);
            assert!(matches!(shell.active_modal, Some(ActiveModal::ExternalTool(id)) if id == first_reply.request_id()));
            assert!(fixture.registry.is_empty());
            assert!(!first_reply.snapshot().confirmed);
            assert!(!second_reply.snapshot().confirmed);
        });
        window.render_frame(cx);
        assert!(window.find("external-tool-connect").visible());
    }).unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[gpui_kit::test]
fn uninitialized_workspace_cannot_confirm_or_dial_a_tool_request(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Uninitialized);
    let listener = tripwire();
    let (request, reply) = handoff(ToolId::Putty, listener.local_addr().unwrap().port());
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            assert_eq!(fixture.vault.status(), VaultStatus::Uninitialized);
            shell.queue_external_tool(request, window, cx);
            shell.present_external_tool(window, cx);
            assert!(!matches!(shell.active_modal, Some(ActiveModal::ExternalTool(_))));
            shell.confirm_external_tool(reply.request_id(), window, cx);
            assert!(!reply.snapshot().confirmed);
            assert!(fixture.registry.is_empty());
            fixture.vault.initialize(MASTER_PASSWORD).unwrap();
            shell.vault_lock_screen = false;
            shell.active_modal = None;
            shell.present_external_tool(window, cx);
            assert!(matches!(shell.active_modal, Some(ActiveModal::ExternalTool(id)) if id == reply.request_id()));
            assert!(!reply.snapshot().confirmed);
            assert!(fixture.registry.is_empty());
        });
    }).unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[gpui_kit::test]
fn cancelling_one_pending_request_keeps_the_other_unconfirmed(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let (first, first_reply) = handoff(ToolId::Putty, port);
    let (second, second_reply) = handoff(ToolId::Xshell, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(first, window, cx);
            shell.queue_external_tool(second, window, cx);
        });
        window.render_frame(cx);
        window.click("external-tool-cancel", cx);
        window.render_frame(cx);
        fixture.shell.update(cx, |shell, cx| {
            assert_eq!(first_reply.snapshot().result.unwrap().code, ToolResultCode::Cancelled);
            assert_eq!(shell.external_tools.pending.len(), 1);
            assert_eq!(shell.external_tools.pending[0].request.request_id, second_reply.request_id());
            assert!(!second_reply.snapshot().confirmed);
            assert!(second_reply.snapshot().result.is_none());
            assert!(fixture.registry.is_empty());
            shell.present_external_tool(window, cx);
            assert!(matches!(shell.active_modal, Some(ActiveModal::ExternalTool(id)) if id == second_reply.request_id()));
        });
    }).unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[gpui_kit::test]
fn full_and_expired_queues_reject_requests_without_creating_sessions(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let mut replies = Vec::new();
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            for _ in 0..=MAX_PENDING_TOOLS {
                let (request, reply) = handoff(ToolId::Putty, port);
                replies.push(reply);
                shell.queue_external_tool(request, window, cx);
            }
            assert_eq!(shell.external_tools.pending.len(), MAX_PENDING_TOOLS);
            assert_eq!(
                replies.last().unwrap().snapshot().result.unwrap().code,
                ToolResultCode::QueueFull
            );
            assert!(fixture.registry.is_empty());
            let (mut expired, reply) = handoff(ToolId::Putty, port);
            expired.request.created_at_ms = now_ms() - 1_000;
            expired.request.expires_at_ms = now_ms() - 1;
            shell.queue_external_tool(expired, window, cx);
            assert_eq!(
                reply.snapshot().result.unwrap().code,
                ToolResultCode::Expired
            );
            assert_eq!(shell.external_tools.pending.len(), MAX_PENDING_TOOLS);
            assert!(fixture.registry.is_empty());
            assert!(
                replies[..MAX_PENDING_TOOLS]
                    .iter()
                    .all(|reply| !reply.snapshot().confirmed)
            );
        });
    })
    .unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[gpui_kit::test]
fn pending_request_timeout_releases_only_its_request_and_advances_consent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let (mut first, _) = handoff(ToolId::Putty, port);
    first.request.expires_at_ms = now_ms() + 500;
    let first_reply = ToolReply::new(first.request.request_id, first.request.expires_at_ms);
    first.reply = first_reply.clone();
    let (second, second_reply) = handoff(ToolId::Xshell, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(first, window, cx);
            shell.queue_external_tool(second, window, cx);
            assert_eq!(shell.external_tools.pending.len(), 2);
        });
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        cx.run_until_parked();
        let done = cx.update(|cx| {
            fixture.shell.read(cx).external_tools.pending.len() == 1
                && first_reply.snapshot().result.is_some()
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "The pending tool request must time out and leave the consent queue"
        );
        fixture.runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
        });
    }
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        fixture.shell.update(cx, |shell, _| {
            assert_eq!(first_reply.snapshot().result.unwrap().code, ToolResultCode::Expired);
            assert!(matches!(shell.active_modal, Some(ActiveModal::ExternalTool(id)) if id == second_reply.request_id()));
            assert!(!second_reply.snapshot().confirmed);
            assert!(second_reply.snapshot().result.is_none());
            assert!(fixture.registry.is_empty());
        });
    }).unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[gpui_kit::test]
fn caller_disconnect_before_confirmation_cannot_revive_or_block_the_next_request(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let (first, first_reply) = handoff(ToolId::Putty, port);
    let (second, second_reply) = handoff(ToolId::Xshell, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(first, window, cx);
            shell.queue_external_tool(second, window, cx);
            first_reply.cancel(ToolResultCode::CallerDisconnected);
            // Exercise the stale confirmation callback before the async Cancelled
            // event has been consumed on the GPUI thread.
            shell.confirm_external_tool(first_reply.request_id(), window, cx);
            assert_eq!(first_reply.snapshot().result.unwrap().code, ToolResultCode::CallerDisconnected);
            assert!(!first_reply.snapshot().confirmed);
            assert_eq!(shell.external_tools.pending.len(), 1);
            assert!(matches!(shell.active_modal, Some(ActiveModal::ExternalTool(id)) if id == second_reply.request_id()));
            assert!(!second_reply.snapshot().confirmed);
            assert!(fixture.registry.is_empty());
        });
    }).unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[gpui_kit::test]
fn confirmed_then_cancelled_ssh_request_never_starts_a_dial(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let (_, reply) = handoff(ToolId::Putty, port);
    assert!(reply.mark_confirmed());
    reply.cancel(ToolResultCode::CallerDisconnected);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            let mut config = SshHostConfig::new("127.0.0.1", port, TEMPORARY_USER);
            config.auth = AuthMethod::Password {
                password: pipit_core::SecretText::new(TEMPORARY_PASSWORD),
            };
            assert!(
                shell
                    .launch_external_ssh_session(
                        "Fixture SSH".into(),
                        config,
                        reply.clone(),
                        None,
                        true,
                        window,
                        cx
                    )
                    .is_none()
            );
            assert!(fixture.registry.is_empty());
        });
    })
    .unwrap();
    assert_zero_dials(&listener);
    assert_eq!(
        reply.snapshot().result.unwrap().code,
        ToolResultCode::CallerDisconnected
    );
    fixture.close(cx);
}

#[gpui_kit::test]
fn disconnecting_an_active_caller_bypasses_close_prompts_and_keeps_other_sessions(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let first = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    let second = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    assert!(first.mark_confirmed());
    assert!(second.mark_confirmed());
    let (first_id, first_control) = synthetic_file(&fixture, cx, &first, SessionState::Running);
    let (second_id, second_control) = synthetic_file(&fixture, cx, &second, SessionState::Running);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            assert!(shell.settings.confirm_close_active_session);
            first.cancel(ToolResultCode::CallerDisconnected);
            shell.handle_external_tool_event(
                ExternalToolEvent::Cancelled(first.request_id()),
                window,
                cx,
            );
            assert!(
                fixture.registry.get(first_id).is_none(),
                "Caller cleanup must not wait for a close confirmation"
            );
            assert!(first_control.is_closed());
            assert_eq!(
                fixture.registry.get(second_id).unwrap().metadata().state,
                SessionState::Running
            );
            assert!(!second_control.is_closed());
            assert!(second.snapshot().result.is_none());
            shell.handle_external_tool_session_event(&SessionEvent::Closed { id: first_id }, cx);
            assert!(!shell.external_tools.active.contains_key(&first_id));
            assert!(shell.external_tools.active.contains_key(&second_id));
            assert_eq!(
                first.snapshot().result.unwrap().code,
                ToolResultCode::CallerDisconnected
            );
        });
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn late_sftp_success_cannot_revive_a_locked_workspace(cx: &mut TestAppContext) {
    late_sftp_success(cx, false);
}

#[gpui_kit::test]
fn late_sftp_success_cannot_revive_a_disconnected_caller(cx: &mut TestAppContext) {
    late_sftp_success(cx, true);
}

fn late_sftp_success(cx: &mut TestAppContext, caller_disconnected: bool) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let (connection, service) = sftp_resource(&fixture.runtime);
    let reply = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    assert!(reply.mark_confirmed());
    let (session, control) = synthetic_file(&fixture, cx, &reply, SessionState::Connecting);
    assert!(control.bind(connection));
    let attempt = control.attempt.id();
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            if caller_disconnected {
                reply.cancel(ToolResultCode::CallerDisconnected);
            } else {
                shell.vault_lock_screen = true;
            }
            shell.handle_external_tool_event(
                ExternalToolEvent::SftpReady(session, attempt, Ok(service)),
                window,
                cx,
            );
            assert!(
                !fixture
                    .registry
                    .get(session)
                    .is_some_and(|handle| handle.metadata().state == SessionState::Running),
                "A late successful SFTP callback must not revive an invalid session"
            );
            assert!(control.is_closed());
            assert!(control.connection().is_none());
            assert!(fixture.registry.get(session).is_none());
            shell.handle_external_tool_session_event(&SessionEvent::Closed { id: session }, cx);
            assert!(!shell.external_tools.active.contains_key(&session));
            let code = reply.snapshot().result.unwrap().code;
            assert_ne!(code.exit_code(), 0);
            if caller_disconnected {
                assert_eq!(code, ToolResultCode::CallerDisconnected);
            }
            shell.vault_lock_screen = false;
        });
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn ssh_files_panel_reopens_without_resetting_browsing_state(cx: &mut TestAppContext) {
    struct IdleTerminal;
    impl pipit_core::TerminalTransport for IdleTerminal {
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
        fn write(&self, _: &[u8]) -> CoreResult<()> {
            Ok(())
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(
            &self,
        ) -> Option<tokio::sync::mpsc::Receiver<pipit_core::TransportOutput>> {
            None
        }
        fn close(&self) -> CoreResult<()> {
            Ok(())
        }
    }

    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let (connection, service) = sftp_resource(&fixture.runtime);
    gpui_kit::VisualTestContext::from_window(fixture.window, cx)
        .simulate_resize(size(px(640.0), px(480.0)));
    cx.update_window(fixture.window, |_, window, cx| {
        let session = fixture.shell.update(cx, |shell, cx| {
            shell.settings.auto_open_sftp_on_ssh = false;
            shell.settings.sftp_width_px = 320.0;
            shell.mount_terminal_transport(
                "Files panel fixture".into(),
                None,
                None,
                Arc::new(IdleTerminal),
                TerminalSize::default(),
                None,
                window,
                cx,
            );
            let session = shell.active_session.unwrap();
            let state = shell.session_drawers.get_mut(&session).unwrap();
            state.ssh_conn = Some(connection);
            state.sftp = Some(service.clone());
            state.sftp_navigation.cwd = "/etc/fixture".into();
            state.follow_terminal_cwd = false;
            state
                .browser
                .checked
                .insert("/etc/fixture/config.txt".into());
            cx.notify();
            session
        });

        // Auto-open may be disabled, but the panel must still be discoverable.
        window.render_frame(cx);
        assert!(window.find("left-sftp-expand").visible());
        assert_eq!(
            window.find("left-sftp-expand").label(),
            Some("Expand Files")
        );
        assert!(window.try_find("left-sftp-panel").is_none());
        assert_eq!(
            window.find("left-sftp-collapsed").bounds().size.width,
            px(crate::design_tokens::LEFT_SFTP_COLLAPSED_WIDTH_PX)
        );

        for (language, mode, font_size, expand_label, collapse_label) in [
            (
                AppLanguage::En,
                gpui_kit::component::ThemeMode::Dark,
                pipit_core::AppSettings::DEFAULT_UI_FONT_SIZE,
                "Expand Files",
                "Collapse Files",
            ),
            (
                AppLanguage::ZhCn,
                gpui_kit::component::ThemeMode::Light,
                pipit_core::AppSettings::MAX_UI_FONT_SIZE,
                "展开文件",
                "收起文件",
            ),
        ] {
            fixture.shell.update(cx, |shell, cx| {
                shell.settings.language = language;
                shell.settings.ui_font_size = font_size;
                let theme = shell.themes.read().active().clone();
                crate::ui_theme::apply_ui_theme_from_settings(mode, &theme, &shell.settings, cx);
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("left-sftp-expand").label(), Some(expand_label));
            let rail = window.find("left-sftp-collapsed").bounds();
            let button = window.find("left-sftp-expand").bounds();
            assert!(button.left() >= rail.left() && button.right() <= rail.right());
            window.click("left-sftp-expand", cx);
            window.render_frame(cx);
            assert!(window.find("left-sftp-panel").visible());
            assert_eq!(
                window.find("left-sftp-panel").bounds().size.width,
                px(320.0)
            );
            assert_eq!(window.find("left-sftp-close").label(), Some(collapse_label));
            let focus = fixture.shell.read(cx).panels[&session].focus_handle(cx);
            assert!(focus.is_focused(window));
            assert!(window.try_find("left-sftp-expand").is_none());
            window.click("left-sftp-close", cx);
            window.render_frame(cx);
            assert!(focus.is_focused(window));
            assert!(window.find("left-sftp-expand").visible());
            assert!(window.try_find("left-sftp-panel").is_none());
            let shell = fixture.shell.read(cx);
            let state = &shell.session_drawers[&session];
            assert_eq!(state.sftp_navigation.cwd, "/etc/fixture");
            assert!(state.browser.checked.contains("/etc/fixture/config.txt"));
            assert!(Arc::ptr_eq(state.sftp.as_ref().unwrap(), &service));
        }

        fixture
            .shell
            .update(cx, |shell, cx| shell.focus_hosts_home(window, cx));
        window.render_frame(cx);
        assert!(window.try_find("left-sftp-expand").is_none());
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn successful_sftp_request_runs_as_files_and_closes_only_its_caller(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let (connection, service) = sftp_resource(&fixture.runtime);
    let reply = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    let other = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    assert!(reply.mark_confirmed());
    assert!(other.mark_confirmed());
    let (session, control) = synthetic_file(&fixture, cx, &reply, SessionState::Connecting);
    let (other_session, other_control) =
        synthetic_file(&fixture, cx, &other, SessionState::Running);
    assert!(control.bind(connection));
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            let browser =
                super::super::sftp_browser::SftpBrowser::new(session, shell.lang(), window, cx);
            let mut drawer = super::super::drawers::SessionDrawerState::new(None, false, browser);
            drawer.follow_terminal_cwd = false;
            shell.session_drawers.insert(session, drawer);
            shell.handle_external_tool_event(
                ExternalToolEvent::SftpReady(session, control.attempt.id(), Ok(service)),
                window,
                cx,
            );
            let handle = fixture.registry.get(session).unwrap();
            assert_eq!(handle.kind(), SessionKind::Files);
            assert!(handle.transport().is_none());
            assert!(handle.runtime_as::<TerminalSession>().is_none());
            assert_eq!(handle.metadata().state, SessionState::Running);
            assert!(shell.session_drawers[&session].sftp.is_some());
            assert!(!shell.session_drawers[&session].follow_terminal_cwd);
            shell.handle_external_tool_session_event(
                &SessionEvent::StateChanged {
                    id: session,
                    state: SessionState::Running,
                },
                cx,
            );
            shell.force_close_session_tab(session, window, cx);
            shell.handle_external_tool_session_event(&SessionEvent::Closed { id: session }, cx);
            assert_eq!(
                reply.snapshot().result.unwrap().code,
                ToolResultCode::Completed
            );
            assert!(control.is_closed());
            assert!(fixture.registry.get(session).is_none());
            assert_eq!(
                fixture
                    .registry
                    .get(other_session)
                    .unwrap()
                    .metadata()
                    .state,
                SessionState::Running
            );
            assert!(other.snapshot().result.is_none());
            assert!(!other_control.is_closed());
        });
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn files_mcp_reuses_bastion_sftp_without_a_terminal(cx: &mut TestAppContext) {
    use pipit_core::ai_settings::{McpAccessLevel, McpAuthorizationScope, McpTransportMode};
    use serde_json::json;

    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let (connection, service) = sftp_resource(&fixture.runtime);
    let reply = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    assert!(reply.mark_confirmed());
    let (session, control) = synthetic_file(&fixture, cx, &reply, SessionState::Connecting);
    assert!(control.bind(connection));
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            let browser =
                super::super::sftp_browser::SftpBrowser::new(session, shell.lang(), window, cx);
            shell.session_drawers.insert(
                session,
                super::super::drawers::SessionDrawerState::new(None, false, browser),
            );
            shell.handle_external_tool_event(
                ExternalToolEvent::SftpReady(session, control.attempt.id(), Ok(service)),
                window,
                cx,
            );
            shell
                .settings_store
                .update(|settings| {
                    settings.mcp.enabled = true;
                    settings.mcp.transport_mode = McpTransportMode::StdioOnly;
                    settings.mcp.access_level = McpAccessLevel::AllowAll;
                    settings
                        .mcp
                        .set_authorization_scope(McpAuthorizationScope::SelectedHosts);
                    settings.mcp.allowed_sessions.insert(session.0);
                })
                .unwrap();
        });
    })
    .unwrap();

    let listed = file_mcp_request(&fixture, cx, "list_sessions", json!({"kind": "files"})).unwrap();
    let listed = file_mcp_payload(listed);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["session_id"], json!(session));
    assert_eq!(listed[0]["kind"], "files");
    assert!(
        listed[0]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("sftp_list"))
    );
    assert!(
        !listed[0]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("terminal_exec"))
    );

    for _ in 0..2 {
        let listing = file_mcp_request(
            &fixture,
            cx,
            "sftp_list",
            json!({"session_id": session, "path": "/"}),
        )
        .unwrap();
        assert_eq!(file_mcp_payload(listing)["count"], 0);
    }
    for tool in ["terminal_exec", "terminal_start", "remote_metrics"] {
        let result = file_mcp_request(
            &fixture,
            cx,
            tool,
            json!({"session_id": session, "command": "printf must-not-run"}),
        );
        if tool == "terminal_start" {
            let job = file_mcp_payload(result.unwrap());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = file_mcp_request(
                    &fixture,
                    cx,
                    "terminal_poll",
                    json!({"job_id": job["job_id"]}),
                )
                .unwrap();
                let status = file_mcp_payload(status);
                if status["state"] != "running" {
                    assert_eq!(status["state"], "failed");
                    assert!(
                        status["output"]
                            .as_str()
                            .unwrap()
                            .contains("SFTP-only sessions")
                    );
                    break;
                }
                assert!(Instant::now() < deadline);
                fixture.runtime.block_on(async {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                });
                cx.run_until_parked();
            }
        } else {
            assert!(result.unwrap_err().contains("SFTP-only sessions"));
        }
    }

    cx.update(|cx| {
        fixture
            .shell
            .read(cx)
            .settings_store
            .update(|settings| {
                settings.mcp.allowed_sessions.clear();
            })
            .unwrap();
    });
    let hidden = file_mcp_request(&fixture, cx, "list_sessions", json!({})).unwrap();
    assert!(file_mcp_payload(hidden).as_array().unwrap().is_empty());
    assert!(
        file_mcp_request(
            &fixture,
            cx,
            "sftp_list",
            json!({"session_id": session, "path": "/"}),
        )
        .is_err()
    );
    cx.update(|cx| {
        fixture
            .shell
            .read(cx)
            .settings_store
            .update(|settings| {
                settings.mcp.allowed_sessions.insert(session.0);
            })
            .unwrap();
    });
    fixture
        .registry
        .set_state(session, SessionState::Disconnected { reason: None })
        .unwrap();
    assert!(
        file_mcp_request(
            &fixture,
            cx,
            "sftp_list",
            json!({"session_id": session, "path": "/"}),
        )
        .is_err()
    );
    fixture.close(cx);
}

#[gpui_kit::test]
fn failed_sftp_tab_releases_the_plugin_lease_without_waiting_for_user_close(
    cx: &mut TestAppContext,
) {
    struct Lease(Arc<AtomicBool>);
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let released = Arc::new(AtomicBool::new(false));
    let reply = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    reply.hold_use_lease(Box::new(Lease(released.clone())));
    assert!(reply.mark_confirmed());
    let (session, control) = synthetic_file(&fixture, cx, &reply, SessionState::Connecting);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.handle_external_tool_event(
                ExternalToolEvent::SftpReady(
                    session,
                    control.attempt.id(),
                    Err(ToolResultCode::ConnectionFailed),
                ),
                window,
                cx,
            );
            assert!(matches!(
                fixture.registry.get(session).unwrap().metadata().state,
                SessionState::Disconnected { .. }
            ));
            assert!(control.is_closed());
            assert!(!shell.external_tools.active.contains_key(&session));
            assert_eq!(
                reply.snapshot().result.unwrap().code,
                ToolResultCode::ConnectionFailed
            );
        });
    })
    .unwrap();
    drop(reply);
    assert!(
        released.load(Ordering::SeqCst),
        "A retained failed Files tab must not retain the plugin use lease"
    );
    assert!(fixture.registry.get(session).is_some());
    fixture.close(cx);
}

#[gpui_kit::test]
fn ephemeral_ssh_identity_is_excluded_from_history_recordings_vault_and_restore(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let (request, reply) = handoff(ToolId::Putty, listener.local_addr().unwrap().port());
    let session = cx
        .update_window(fixture.window, |_, window, cx| {
            fixture.shell.update(cx, |shell, cx| {
                shell.queue_external_tool(request, window, cx);
                assert!(fixture.registry.is_empty());
                shell.confirm_external_tool(reply.request_id(), window, cx);
                assert!(reply.snapshot().confirmed);
                let metadata = fixture.registry.list().into_iter().next().unwrap();
                assert!(metadata.ephemeral);
                assert_eq!(metadata.kind, SessionKind::Terminal);
                assert_eq!(metadata.destination.as_ref().unwrap().host_profile_id, None);
                assert!(metadata.destination.as_ref().unwrap().temporary_ssh);
                // Drive the same registry/history callbacks that follow a successful
                // authentication, without depending on a real bastion endpoint.
                fixture
                    .registry
                    .set_state(metadata.id, SessionState::Running)
                    .unwrap();
                shell
                    .activity
                    .handle(&SessionEvent::Registered(metadata.clone()));
                shell.activity.handle(&SessionEvent::StateChanged {
                    id: metadata.id,
                    state: SessionState::Running,
                });
                shell.handle_history_session_event(
                    &SessionEvent::StateChanged {
                        id: metadata.id,
                        state: SessionState::Running,
                    },
                    cx,
                );
                shell.request_recording(metadata.id, cx);
                let terminal = fixture
                    .registry
                    .get(metadata.id)
                    .unwrap()
                    .runtime_as::<TerminalSession>()
                    .unwrap();
                assert!(!terminal.is_recording());
                assert!(terminal.recording_index().is_none());
                assert!(shell.activity.timeline_entries().is_empty());
                assert!(shell.activity.current_attempt(metadata.id).is_none());
                shell.reconnect_ssh_session(metadata.id, window, cx);
                assert_eq!(fixture.registry.len(), 1);
                assert!(
                    shell
                        .toast_message
                        .as_deref()
                        .is_some_and(|message| message.contains("new external-tool authorization"))
                );
                shell.toggle_right_tool(Some(super::super::drawers::RightRailTool::Workspaces), cx);
                metadata.id
            })
        })
        .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("workspace-save", cx);
        fixture.shell.update(cx, |shell, cx| {
            let Some(ActiveModal::WorkspaceName { input, .. }) = shell.active_modal.as_ref() else {
                panic!("Saving a layout must request a name");
            };
            input.update(cx, |input, cx| {
                input.set_value("Safe fixture layout", window, cx)
            });
        });
        window.render_frame(cx);
        window.click("workspace-name-save", cx);
        window.render_frame(cx);
        fixture.shell.update(cx, |shell, cx| {
            shell.activity.handle(&SessionEvent::StateChanged {
                id: session,
                state: SessionState::Exited { code: Some(0) },
            });
            assert!(shell.activity.timeline_entries().is_empty());
            if let Some(snapshot) = shell.local_history.snapshot() {
                assert!(snapshot.events().is_empty());
            }
            assert!(fixture.vault.list_hosts().unwrap().is_empty());
            assert!(fixture.vault.list_credentials().unwrap().is_empty());
            reply.cancel(ToolResultCode::CallerDisconnected);
            shell.handle_external_tool_event(
                ExternalToolEvent::Cancelled(reply.request_id()),
                window,
                cx,
            );
        });
    })
    .unwrap();
    let saved = std::fs::read_to_string(fixture.directory.path().join("workspaces.json")).unwrap();
    assert!(
        saved.contains("Empty"),
        "Temporary endpoints must be restored only as unbound empty panes"
    );
    assert!(!saved.contains(TEMPORARY_USER));
    assert!(!saved.contains(TEMPORARY_PASSWORD));
    assert!(
        std::fs::read_dir(fixture.directory.path().join("recordings"))
            .map_or(true, |mut entries| entries.next().is_none())
    );
    assert_files_exclude(
        fixture.directory.path(),
        &[TEMPORARY_USER, TEMPORARY_PASSWORD],
    );
    fixture.close(cx);
}

#[gpui_kit::test]
fn saving_an_external_ssh_host_stores_the_password_in_the_vault(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let (request, reply) = handoff(ToolId::Xshell, listener.local_addr().unwrap().port());
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(request, window, cx);
            shell.present_external_tool(window, cx);
        });
        window.render_frame(cx);
        window.click("external-tool-save-host", cx);
        window.render_frame(cx);
        fixture.shell.read_with(cx, |shell, _| {
            assert_eq!(
                shell.external_tools.save_prompt_for(reply.request_id()),
                Some(true)
            );
        });
        assert_eq!(
            window.find("external-tool-connect").label(),
            Some("Save & Connect")
        );
        window.click("external-tool-save-password", cx);
        window.render_frame(cx);
        fixture.shell.read_with(cx, |shell, _| {
            assert!(shell.external_tools.save_password_for(reply.request_id()));
        });
        window.click("external-tool-connect", cx);
        fixture.shell.update(cx, |_shell, _| {
            assert!(reply.snapshot().confirmed);
            let hosts = fixture.vault.list_hosts().unwrap();
            assert_eq!(hosts.len(), 1);
            let host = &hosts[0];
            assert_eq!(host.name, "Fixture connection");
            let ProtocolConfig::Ssh(config) = &host.protocol else {
                panic!("the saved host must be SSH");
            };
            assert_eq!(config.username, TEMPORARY_USER);
            let AuthMethod::Password { password } = &config.auth else {
                panic!("the saved host should keep the connection password");
            };
            assert_eq!(password.expose(), TEMPORARY_PASSWORD);
            assert_eq!(config.keepalive_secs, 30);
            let metadata = fixture.registry.list().into_iter().next().unwrap();
            assert!(!metadata.ephemeral);
            assert_eq!(
                metadata.destination.as_ref().unwrap().host_profile_id,
                Some(host.meta.id)
            );
        });
    })
    .unwrap();
    assert_files_exclude(fixture.directory.path(), &[TEMPORARY_PASSWORD]);
    fixture.close(cx);
}

#[gpui_kit::test]
fn saving_an_external_ssh_host_without_password_keeps_prompt_auth(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let (request, reply) = handoff(ToolId::Xshell, listener.local_addr().unwrap().port());
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(request, window, cx);
            shell.present_external_tool(window, cx);
        });
        window.render_frame(cx);
        window.click("external-tool-save-host", cx);
        window.render_frame(cx);
        window.click("external-tool-connect", cx);
        fixture.shell.update(cx, |_shell, _| {
            assert!(reply.snapshot().confirmed);
            let hosts = fixture.vault.list_hosts().unwrap();
            assert_eq!(hosts.len(), 1);
            let host = &hosts[0];
            let ProtocolConfig::Ssh(config) = &host.protocol else {
                panic!("the saved host must be SSH");
            };
            assert!(
                matches!(config.auth, AuthMethod::Prompt),
                "the saved host must not persist the one-time password by default"
            );
            let metadata = fixture.registry.list().into_iter().next().unwrap();
            assert!(!metadata.ephemeral);
            assert_eq!(
                metadata.destination.as_ref().unwrap().host_profile_id,
                Some(host.meta.id)
            );
        });
    })
    .unwrap();
    assert_files_exclude(fixture.directory.path(), &[TEMPORARY_PASSWORD]);
    fixture.close(cx);
}

#[gpui_kit::test]
fn saving_an_external_ssh_host_keeps_existing_hosts_independent(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let mut existing_ssh = SshHostConfig::new("127.0.0.1", port, TEMPORARY_USER);
    existing_ssh.auth = AuthMethod::Prompt;
    let existing = fixture
        .vault
        .save_host(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Existing host".into(),
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(existing_ssh),
            appearance: Default::default(),
            notes: None,
        })
        .unwrap();
    let (request, reply) = handoff(ToolId::Xshell, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(request, window, cx);
            shell
                .external_tools
                .set_save_prompt(reply.request_id(), true);
            shell
                .external_tools
                .set_save_password(reply.request_id(), true);
            shell.confirm_external_tool_with_save(reply.request_id(), Some(true), window, cx);
        });
    })
    .unwrap();
    let hosts = fixture.vault.list_hosts().unwrap();
    assert_eq!(hosts.len(), 2);
    let saved_existing = hosts
        .iter()
        .find(|host| host.meta.id == existing.meta.id)
        .expect("the existing host must remain");
    let ProtocolConfig::Ssh(existing_config) = &saved_existing.protocol else {
        panic!("the existing host must remain SSH");
    };
    assert!(matches!(existing_config.auth, AuthMethod::Prompt));
    let new_host = hosts
        .iter()
        .find(|host| host.meta.id != existing.meta.id)
        .expect("saving should create a separate host entry");
    assert_eq!(new_host.name, "Fixture connection");
    let ProtocolConfig::Ssh(config) = &new_host.protocol else {
        panic!("the saved host must be SSH");
    };
    let AuthMethod::Password { password } = &config.auth else {
        panic!("the new host should keep the connection password");
    };
    assert_eq!(password.expose(), TEMPORARY_PASSWORD);
    assert_files_exclude(fixture.directory.path(), &[TEMPORARY_PASSWORD]);
    fixture.close(cx);
}

#[gpui_kit::test]
fn closing_a_saved_ssh_adapter_keeps_the_terminal_session(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let (request, reply) = handoff(ToolId::Xshell, listener.local_addr().unwrap().port());
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(request, window, cx);
            shell
                .external_tools
                .set_save_prompt(reply.request_id(), true);
            shell.confirm_external_tool_with_save(reply.request_id(), Some(true), window, cx);
            let session = fixture
                .registry
                .list()
                .into_iter()
                .find(|metadata| metadata.kind == SessionKind::Terminal)
                .unwrap()
                .id;
            reply.cancel(ToolResultCode::CallerDisconnected);
            shell.handle_external_tool_event(
                ExternalToolEvent::Cancelled(reply.request_id()),
                window,
                cx,
            );
            assert!(fixture.registry.get(session).is_some());
        });
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn ephemeral_sessions_cannot_be_saved_reconnected_duplicated_or_split(cx: &mut TestAppContext) {
    use gpui_kit::base::Placement;

    use crate::shell::session_tabs::SessionTabAction;

    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();

    let files_reply = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    assert!(files_reply.mark_confirmed());
    let (files_id, _files_control) =
        synthetic_file(&fixture, cx, &files_reply, SessionState::Running);

    let (request, reply) = handoff(ToolId::Putty, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_tool(request, window, cx);
            shell.confirm_external_tool(reply.request_id(), window, cx);
            let ssh_id = fixture
                .registry
                .list()
                .into_iter()
                .find(|metadata| metadata.kind == SessionKind::Terminal)
                .expect("confirmed SSH request opens an ephemeral terminal")
                .id;
            for id in [ssh_id, files_id] {
                assert!(fixture.registry.get(id).unwrap().metadata().ephemeral);
                assert!(
                    shell.temporary_ssh_profile(id).is_none(),
                    "an external session must never become a reusable SSH profile"
                );
                let actions = shell.session_tab_actions(id, cx);
                assert!(
                    !actions.iter().any(|action| matches!(
                        *action,
                        SessionTabAction::Duplicate
                            | SessionTabAction::Reconnect
                            | SessionTabAction::SaveProfile
                            | SessionTabAction::SplitRight
                            | SessionTabAction::SplitDown
                    )),
                    "an external session exposed an action that reuses its temporary identity"
                );
            }

            // Splitting via the keyboard/toolbar path must also refuse rather than
            // creating a second connection or falling back to a local shell.
            let before = fixture.registry.len();
            shell.split_session(ssh_id, Placement::Right, window, cx);
            shell.split_session(files_id, Placement::Right, window, cx);
            assert_eq!(fixture.registry.len(), before);
            assert!(
                shell
                    .toast_message
                    .as_deref()
                    .is_some_and(|message| { message.contains("external-tool authorization") })
            );

            // A cancelled/failed ephemeral SSH attempt must not offer Reconnect or
            // Edit Connection in the status banner either.
            shell.cancel_ssh_attempt(ssh_id, window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("ssh-status-retry").is_none());
        assert!(window.try_find("ssh-status-edit").is_none());
        assert!(window.find("ssh-status-diagnostics").visible());
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn abnormal_ssh_exit_returns_a_failure_only_to_its_caller(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let failed = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    let normal = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    let failed_id = SessionId::new();
    let normal_id = SessionId::new();
    cx.update_window(fixture.window, |_, _, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.external_tools.active.insert(
                failed_id,
                ActiveTool {
                    reply: failed.clone(),
                    connected: true,
                    file: None,
                    keep_on_caller_exit: false,
                },
            );
            shell.external_tools.active.insert(
                normal_id,
                ActiveTool {
                    reply: normal.clone(),
                    connected: true,
                    file: None,
                    keep_on_caller_exit: false,
                },
            );
            shell.handle_external_tool_session_event(
                &SessionEvent::StateChanged {
                    id: failed_id,
                    state: SessionState::Exited { code: Some(23) },
                },
                cx,
            );
            assert_ne!(failed.snapshot().result.unwrap().code.exit_code(), 0);
            assert!(normal.snapshot().result.is_none());
            shell.handle_external_tool_session_event(
                &SessionEvent::StateChanged {
                    id: normal_id,
                    state: SessionState::Exited { code: Some(0) },
                },
                cx,
            );
            assert_eq!(
                normal.snapshot().result.unwrap().code,
                ToolResultCode::Completed
            );
        });
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
fn ordinary_password_urls_remain_isolated_from_the_authenticated_tool_queue(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx, VaultMode::Unlocked);
    let listener = tripwire();
    let port = listener.local_addr().unwrap().port();
    let (tool, reply) = handoff(ToolId::Xshell, port);
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.queue_external_link(
                &format!("ssh://ops:{TEMPORARY_PASSWORD}@127.0.0.1:{port}"),
                window,
                cx,
            );
            assert!(shell.external_links.is_empty());
            assert!(shell.external_tools.pending.is_empty());
            assert!(fixture.registry.is_empty());
            shell.queue_external_tool(tool, window, cx);
            assert_eq!(shell.external_tools.pending.len(), 1);
            assert!(shell.external_links.is_empty());
            assert!(!reply.snapshot().confirmed);
            assert!(fixture.registry.is_empty());
        });
    })
    .unwrap();
    assert_zero_dials(&listener);
    fixture.close(cx);
}

#[test]
fn workbench_state_drop_finishes_each_pending_and_active_request_as_failed() {
    let (pending, pending_reply) = handoff(ToolId::Putty, 22);
    let active_reply = ToolReply::new(Uuid::new_v4(), now_ms() + 120_000);
    let active_id = SessionId::new();
    let mut state = ExternalToolsState::default();
    state.pending.push_back(pending);
    state.active.insert(
        active_id,
        ActiveTool {
            reply: active_reply.clone(),
            connected: true,
            file: None,
            keep_on_caller_exit: false,
        },
    );
    drop(state);
    assert_eq!(
        pending_reply.snapshot().result.unwrap().code,
        ToolResultCode::WorkspaceExited
    );
    let result = active_reply.snapshot().result.unwrap();
    assert_eq!(result.code, ToolResultCode::WorkspaceExited);
    assert_eq!(result.session_id, Some(active_id.0));
    assert_ne!(result.code.exit_code(), 0);
}

fn assert_files_exclude(directory: &std::path::Path, markers: &[&str]) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            assert_files_exclude(&entry.path(), markers);
        } else {
            let bytes = std::fs::read(entry.path()).unwrap();
            for marker in markers {
                assert!(
                    !bytes
                        .windows(marker.len())
                        .any(|window| window == marker.as_bytes()),
                    "A temporary identity or credential was written to a workbench file"
                );
            }
        }
    }
}

struct NoHostKeyStore;
impl HostKeyStore for NoHostKeyStore {
    fn lookup(&self, _: &str, _: u16) -> Option<StoredHostKey> {
        None
    }
    fn save(&self, _: &str, _: u16, _: StoredHostKey) -> CoreResult<()> {
        Ok(())
    }
}

struct LocalSftpServer;
impl server::Server for LocalSftpServer {
    type Handler = LocalSftpSsh;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
        LocalSftpSsh {
            channels: HashMap::new(),
            session_opened: false,
        }
    }
}

struct LocalSftpSsh {
    channels: HashMap<ChannelId, Channel<Msg>>,
    session_opened: bool,
}
impl server::Handler for LocalSftpSsh {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, _: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }
    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        if self.session_opened {
            return Ok(false);
        }
        self.session_opened = true;
        self.channels.insert(channel.id(), channel);
        Ok(true)
    }
    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Some(stream) = self.channels.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        russh_sftp::server::run(stream.into_stream(), LocalSftpProtocol).await;
        Ok(())
    }
}

struct LocalSftpProtocol;
impl russh_sftp::server::Handler for LocalSftpProtocol {
    type Error = russh_sftp::protocol::StatusCode;
    fn unimplemented(&self) -> Self::Error {
        russh_sftp::protocol::StatusCode::OpUnsupported
    }
    async fn realpath(
        &mut self,
        id: u32,
        _: String,
    ) -> Result<russh_sftp::protocol::Name, Self::Error> {
        Ok(russh_sftp::protocol::Name {
            id,
            files: vec![russh_sftp::protocol::File::dummy("/")],
        })
    }
    async fn opendir(
        &mut self,
        id: u32,
        path: String,
    ) -> Result<russh_sftp::protocol::Handle, Self::Error> {
        if path != "/" {
            return Err(russh_sftp::protocol::StatusCode::NoSuchFile);
        }
        Ok(russh_sftp::protocol::Handle {
            id,
            handle: "/".into(),
        })
    }
    async fn readdir(
        &mut self,
        _: u32,
        _: String,
    ) -> Result<russh_sftp::protocol::Name, Self::Error> {
        Err(russh_sftp::protocol::StatusCode::Eof)
    }
    async fn close(
        &mut self,
        id: u32,
        _: String,
    ) -> Result<russh_sftp::protocol::Status, Self::Error> {
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        })
    }
}

fn sftp_resource(runtime: &tokio::runtime::Runtime) -> (SshConnectionHandle, Arc<SftpService>) {
    runtime.block_on(async {
        let key = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519).unwrap();
        let server_config = Arc::new(server::Config {
            keys: vec![key],
            ..Default::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut server = LocalSftpServer;
            let _ = server.run_on_socket(server_config, &listener).await;
        });
        let mut config = SshHostConfig::new("127.0.0.1", port, "tester");
        config.auth = AuthMethod::Password {
            password: pipit_core::SecretText::new("fixture service password"),
        };
        config.keepalive_secs = 0;
        config.auto_reconnect = false;
        let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
        let options = SshConnectOptions {
            config,
            initial_size: TerminalSize::default(),
            host_key_store: Arc::new(NoHostKeyStore),
            host_key_cb: Arc::new(|_| Box::pin(async { pipit_core::HostKeyDecision::TrustOnce })),
            auth_prompt_cb: None,
            check_openssh_known_hosts: false,
            shell_integration: false,
        };
        let connection = tokio::time::timeout(
            Duration::from_secs(5),
            SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {})),
        )
        .await
        .expect("The localhost fixture connects")
        .expect("Fixture authentication succeeds");
        let service =
            tokio::time::timeout(Duration::from_secs(3), SftpService::from_ssh(&connection))
                .await
                .expect("The localhost SFTP subsystem initializes")
                .expect("The fixture offers SFTP");
        (connection, Arc::new(service))
    })
}

fn file_mcp_request(
    fixture: &Fixture,
    cx: &mut TestAppContext,
    tool: &str,
    args: serde_json::Value,
) -> Result<pipit_mcp::McpCallOutput, String> {
    let (reply, mut response) = tokio::sync::oneshot::channel();
    cx.update_window(fixture.window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.on_mcp_request(
                pipit_mcp::Incoming {
                    call: pipit_mcp::McpCall::CallTool {
                        name: tool.into(),
                        arguments: args,
                        client_name: Some("SFTP-only fixture".into()),
                        mcp_session_id: None,
                    },
                    reply,
                },
                window,
                cx,
            );
        });
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match response.try_recv() {
            Ok(result) => return result,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(error) => panic!("MCP response closed: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "SFTP-only MCP request timed out: {tool}"
        );
        fixture.runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(1)).await;
        });
        cx.run_until_parked();
    }
}

fn file_mcp_payload(output: pipit_mcp::McpCallOutput) -> serde_json::Value {
    assert!(!output.is_error);
    let pipit_mcp::McpContentBlock::Text { text } = &output.content[0] else {
        panic!("Expected an MCP text response")
    };
    serde_json::from_str(text).unwrap()
}
