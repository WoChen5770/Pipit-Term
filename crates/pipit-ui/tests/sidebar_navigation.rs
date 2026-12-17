#![cfg(unix)]

use std::sync::Arc;

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext, Bounds, SharedString, TestAppContext, WindowBounds, WindowOptions, px, size,
};
use parking_lot::RwLock;
use pipit_core::{SessionRegistry, SettingsStore, SidebarMode};
use pipit_ui::{AppShell, ThemeRegistry};
use pipit_vault::VaultService;

#[gpui_kit::test]
fn rail_hover_has_no_popup_and_session_tabs_remain_accessible(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.sidebar_mode = SidebarMode::IconRail;
            settings.reduce_motion = true;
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

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.hover("rail-files", cx);
        assert!(window.try_find("motty-icon-rail-overlay").is_none());
        assert!(window.find("hosts-hub-navigation").visible());
        shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
        window.render_frame(cx);
        let tab = SharedString::from(format!("top-tab-{}", registry.list()[0].id));
        assert!(window.find(tab).visible());
    })
    .unwrap();

    settings
        .update(|settings| settings.sidebar_mode = SidebarMode::Expanded)
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let tab = SharedString::from(format!("top-tab-{}", registry.list()[0].id));
        assert!(window.find("motty-sidebar-expanded").visible());
        assert!(window.find(tab.clone()).visible());
        window.hover("rail-files", cx);
        assert!(window.try_find("motty-icon-rail-overlay").is_none());
        window.click("rail-snippets", cx);
        window.render_frame(cx);
        assert!(window.find("motty-sidebar-expanded").visible());
        assert!(window.find(tab).visible());
        assert!(window.try_find("motty-icon-rail-overlay").is_none());
        window.click("tab-pinned-home", cx);
        window.render_frame(cx);
        let tab = SharedString::from(format!("top-tab-{}", registry.list()[0].id));
        assert!(window.find(tab).visible());
        shell.update(cx, |shell, _| shell.close_workspace_sessions());
        window.remove_window();
    })
    .unwrap();
}
