#![cfg(unix)]

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, AppContext, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions,
    px, size,
};
use parking_lot::RwLock;
use pipit_core::{
    CoreResult, DesktopFrameUpdate, DesktopGeometry, DesktopSessionHandle, DesktopTransport,
    SessionId, SessionMetadata, SessionRegistry, SettingsStore, SshHostConfig,
};
use pipit_terminal_gpui::BroadcastTargets;
use pipit_ui::{AppShell, SessionPanel, ThemeRegistry};
use pipit_vault::VaultService;

fn open_shell(
    cx: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    tokio::runtime::Runtime,
    Arc<SessionRegistry>,
    AnyWindowHandle,
    gpui_kit::Entity<AppShell>,
) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.reduce_motion = true;
            settings.confirm_close_active_session = false;
        })
        .unwrap();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("test password").unwrap();
    let registry = Arc::new(SessionRegistry::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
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
                        registry.clone(),
                        vault,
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
    (directory, runtime, registry, handle, shell)
}

#[gpui_kit::test]
fn split_does_not_add_top_tabs_and_supports_right_down_and_pane_close(cx: &mut TestAppContext) {
    let (_dir, _rt, registry, handle, shell) = open_shell(cx);

    let id1 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
            window.render_frame(cx);
            assert_eq!(registry.list().len(), 1);
            let id1 = registry.list()[0].id;
            assert!(
                window
                    .find(SharedString::from(format!("top-tab-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-split-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("pane-header-close-{id1}")))
                    .is_none(),
                "single pane must not show the close-pane button"
            );

            // Verify removed top-right titlebar buttons & bottom right-rail vault buttons are absent
            assert!(window.try_find("btn-split-session").is_none());
            assert!(window.try_find("btn-toggle-session-inspector").is_none());
            assert!(window.try_find("btn-workspace-assistant").is_none());
            assert!(window.try_find("right-rail-notes").is_none());
            assert!(window.try_find("right-rail-snippets").is_none());

            // Split right via pane header button: no new top tab, both panes visible
            window.click(SharedString::from(format!("pane-header-split-{id1}")), cx);
            id1
        })
        .unwrap();

    cx.run_until_parked();

    let id2 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(registry.list().len(), 2);
            let id2 = registry
                .list()
                .into_iter()
                .find(|m| m.id != id1)
                .unwrap()
                .id;
            assert!(
                window
                    .find(SharedString::from(format!("top-tab-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-{id2}")))
                    .is_none(),
                "splitting must not create a second top tab"
            );
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-split-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-split-{id2}")))
                    .visible()
            );
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-close-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-close-{id2}")))
                    .visible()
            );

            // Split down via pane 2's header button
            window.click(
                SharedString::from(format!("pane-header-split-down-{id2}")),
                cx,
            );
            id2
        })
        .unwrap();

    cx.run_until_parked();

    let id3 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(registry.list().len(), 3);
            let id3 = registry
                .list()
                .into_iter()
                .find(|m| m.id != id1 && m.id != id2)
                .unwrap()
                .id;
            assert!(
                window
                    .find(SharedString::from(format!("top-tab-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-{id3}")))
                    .is_none()
            );
            for sid in [id1, id2, id3] {
                assert!(
                    window
                        .find(SharedString::from(format!("pane-header-split-{sid}")))
                        .visible()
                );
            }

            // Close only pane 3 via its header close button -> tab and panes 1 & 2 remain
            window.click(SharedString::from(format!("pane-header-close-{id3}")), cx);
            id3
        })
        .unwrap();

    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(registry.list().len(), 2);
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-split-{id3}")))
                .is_none()
        );
        assert!(
            window
                .find(SharedString::from(format!("pane-header-split-{id1}")))
                .visible()
        );
        assert!(
            window
                .find(SharedString::from(format!("pane-header-split-{id2}")))
                .visible()
        );

        // Close the entire top tab via top-tab-close -> closes all remaining panes in the tab
        window.click(SharedString::from(format!("top-tab-close-{id1}")), cx);
        window.render_frame(cx);
        assert_eq!(registry.list().len(), 0);

        shell.update(cx, |shell, _| shell.close_workspace_sessions());
        window.remove_window();
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_tabs_have_isolated_split_layouts(cx: &mut TestAppContext) {
    let (_dir, _rt, registry, handle, shell) = open_shell(cx);

    let id1 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
            window.render_frame(cx);
            let id1 = registry.list()[0].id;

            // Split tab 1 -> id1 | id2
            window.click(SharedString::from(format!("pane-header-split-{id1}")), cx);
            id1
        })
        .unwrap();

    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let id2 = registry
            .list()
            .into_iter()
            .find(|m| m.id != id1)
            .unwrap()
            .id;

        // Open a second top-level tab -> id3 must have its own unsplit layout
        shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
        window.render_frame(cx);
        let id3 = registry
            .list()
            .into_iter()
            .find(|m| m.id != id1 && m.id != id2)
            .unwrap()
            .id;

        assert!(
            window
                .find(SharedString::from(format!("top-tab-{id1}")))
                .visible()
        );
        assert!(
            window
                .find(SharedString::from(format!("top-tab-{id3}")))
                .visible()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("top-tab-{id2}")))
                .is_none()
        );
        assert!(
            window
                .find(SharedString::from(format!("pane-header-split-{id3}")))
                .visible()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-split-{id1}")))
                .is_none()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-split-{id2}")))
                .is_none()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-close-{id3}")))
                .is_none()
        );

        // Switch back to tab 1 -> both split panes return together
        window.click(SharedString::from(format!("top-tab-{id1}")), cx);
        window.render_frame(cx);
        assert!(
            window
                .find(SharedString::from(format!("pane-header-split-{id1}")))
                .visible()
        );
        assert!(
            window
                .find(SharedString::from(format!("pane-header-split-{id2}")))
                .visible()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-split-{id3}")))
                .is_none()
        );
        assert!(
            window
                .find(SharedString::from(format!("pane-header-close-{id1}")))
                .visible()
        );
        assert!(
            window
                .find(SharedString::from(format!("pane-header-close-{id2}")))
                .visible()
        );

        shell.update(cx, |shell, _| shell.close_workspace_sessions());
        window.remove_window();
    })
    .unwrap();
}

#[gpui_kit::test]
fn ssh_split_opens_same_ssh_host_instead_of_local_pty(cx: &mut TestAppContext) {
    let (_dir, _rt, registry, handle, shell) = open_shell(cx);

    let id1 = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let cfg = SshHostConfig::new("192.0.2.10", 22, "root");
            shell.update(cx, |shell, cx| {
                shell.launch_ssh_session(
                    "192.0.2.10".into(),
                    None,
                    cfg,
                    None,
                    true,
                    false,
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
            assert_eq!(registry.list().len(), 1);
            let id1 = registry.list()[0].id;
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-split-{id1}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("pane-header-close-{id1}")))
                    .is_none(),
                "single SSH pane must not show the close-pane button"
            );

            // Split right on SSH session -> new pane must also be SSH to the same host,
            // and must not push the DockArea down with a global Connecting banner.
            window.click(SharedString::from(format!("pane-header-split-{id1}")), cx);
            id1
        })
        .unwrap();

    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let sessions = registry.list();
        assert_eq!(sessions.len(), 2);
        let second = sessions.into_iter().find(|m| m.id != id1).unwrap();
        assert_eq!(second.protocol_label, "SSH");
        assert_eq!(
            second.destination.as_ref().map(|d| d.address.as_str()),
            Some("root@192.0.2.10:22")
        );
        assert!(
            window
                .find(SharedString::from(format!("top-tab-{id1}")))
                .visible()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("top-tab-{}", second.id)))
                .is_none()
        );
        assert!(
            window.try_find("ssh-status-cancel").is_none(),
            "connecting split pane must not insert a global top banner that shifts sibling panes"
        );
        for sid in [id1, second.id] {
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-split-{sid}")))
                    .visible()
            );
            assert!(
                window
                    .find(SharedString::from(format!("pane-header-close-{sid}")))
                    .visible(),
                "split SSH panes must show the close-pane button"
            );
        }

        shell.update(cx, |shell, _| shell.close_workspace_sessions());
        window.remove_window();
    })
    .unwrap();
}

struct StubRdpTransport;

impl DesktopTransport for StubRdpTransport {
    fn geometry(&self) -> DesktopGeometry {
        DesktopGeometry {
            width: 1280,
            height: 720,
            scale_factor: 1,
        }
    }

    fn resize(&self, _geometry: DesktopGeometry) -> CoreResult<()> {
        Ok(())
    }

    fn send_input(&self, _event: pipit_core::DesktopInputEvent) -> CoreResult<()> {
        Ok(())
    }

    fn take_frame_rx(&self) -> Option<tokio::sync::mpsc::Receiver<DesktopFrameUpdate>> {
        None
    }

    fn close(&self) -> CoreResult<()> {
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "RDP"
    }
}

#[gpui_kit::test]
fn desktop_pane_has_only_one_protocol_toolbar_without_a_shared_header(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    let registry = Arc::new(SessionRegistry::new());
    let id = SessionId::new();
    registry
        .register_desktop(
            SessionMetadata::new_desktop(id, "192.168.123.3", "RDP"),
            DesktopSessionHandle::new(Arc::new(StubRdpTransport)),
        )
        .unwrap();
    let settings = settings.snapshot();
    let broadcast: BroadcastTargets = Arc::new(RwLock::new(HashSet::new()));
    let (handle, _panel) = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(900.), px(600.)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| SessionPanel::new(id, registry, &settings, broadcast, window, cx))
            },
        )
        .unwrap()
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(SharedString::from(format!("session-pane-header-{id}")))
                .is_none(),
            "desktop panes must not duplicate the protocol toolbar with a shared header"
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-split-{id}")))
                .is_none()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-close-{id}")))
                .is_none()
        );
        assert!(
            window
                .try_find(SharedString::from(format!("pane-header-record-{id}")))
                .is_none(),
            "terminal recording controls must not appear on desktop panes"
        );
        assert_eq!(
            window.find_all("rdp-toolbar").len(),
            1,
            "desktop panes must render exactly one toolbar row"
        );
        assert!(
            window.try_find("rdp-scale-toggle").is_some(),
            "the RDP toolbar must remain visible"
        );
        window.remove_window();
    })
    .unwrap();
}
