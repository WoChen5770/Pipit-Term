use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, px, size};
use parking_lot::RwLock;
use pipit_core::{AppLanguage, SessionRegistry, SettingsStore};
use pipit_ui::{AppShell, ThemeRegistry};
use pipit_vault::VaultService;

#[gpui_kit::test]
fn titlebar_command_jobs_button_opens_the_inspector(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = AppLanguage::En;
            settings.reduce_motion = true;
            settings.mcp.enabled = false;
        })
        .unwrap();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("fixture master password").unwrap();
    let registry = Arc::new(SessionRegistry::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (window_handle, shell) = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
        let mut options = TitleBar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| {
                AppShell::new(
                    registry.clone(),
                    vault.clone(),
                    settings.clone(),
                    Arc::new(RwLock::new(ThemeRegistry::new())),
                    runtime.handle().clone(),
                    window,
                    cx,
                )
            })
        })
        .unwrap()
    });

    cx.update_window(window_handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("tab-pinned-home").label(),
            Some("Hosts")
        );
        assert_eq!(
            window.find("tab-pinned-home").description(),
            Some("Hosts")
        );
        assert_eq!(
            window.find("tab-pinned-home").bounds().size,
            size(px(30.0), px(30.0))
        );
        let mcp = window.find("titlebar-command-jobs");
        assert_eq!(mcp.label(), Some("MCP Tasks"));
        assert_eq!(mcp.description(), Some("MCP Tasks"));
        let assistant = window.find("titlebar-ai-assistant");
        assert!(
            assistant.visible(),
            "the AI assistant button must be visible on the hosts home"
        );
        assert!(
            assistant.bounds().left() >= mcp.bounds().right(),
            "the AI assistant button must sit to the right of MCP Tasks: mcp={:?}, assistant={:?}",
            mcp.bounds(),
            assistant.bounds()
        );
        window.click("titlebar-ai-assistant", cx);
        window.render_frame(cx);
        assert!(
            window.find("ai-transcript").visible(),
            "the AI assistant must open from the hosts home without a terminal"
        );
        assert!(window.try_find("right-rail-assistant").is_none());
        window.click("titlebar-ai-assistant", cx);
        window.render_frame(cx);
        assert!(window.try_find("ai-transcript").is_none());
        assert!(window.try_find("mcp-panel-open-settings").is_none());
        window.click("titlebar-command-jobs", cx);
        window.render_frame(cx);
        assert!(
            window.find("mcp-panel-open-settings").visible(),
            "clicking the title-bar MCP button must open the approvals and tasks drawer"
        );
        assert!(window.find("right-inspector-close").visible());
        window.click("titlebar-command-jobs", cx);
        window.render_frame(cx);
        assert!(window.try_find("mcp-panel-open-settings").is_none());
        shell.update(cx, |shell, cx| {
            shell.spawn_local_pty_tab(None, window, cx);
        });
        window.render_frame(cx);
        assert!(window.find("titlebar-ai-assistant").visible());
        assert!(window.try_find("right-rail-assistant").is_none());
        window.click("titlebar-ai-assistant", cx);
        window.render_frame(cx);
        assert!(window.find("ai-transcript").visible());
        window.click("titlebar-ai-assistant", cx);
        window.render_frame(cx);
        assert!(window.try_find("ai-transcript").is_none());
        window.click("titlebar-command-jobs", cx);
        window.render_frame(cx);
        assert!(
            window.find("mcp-panel-open-settings").visible(),
            "the title-bar MCP button must also open the drawer from a session"
        );
        shell.update(cx, |shell, _| shell.close_workspace_sessions());
        window.render_frame(cx);
        window.click("titlebar-command-jobs", cx);
        window.render_frame(cx);
        assert!(window.try_find("mcp-panel-open-settings").is_none());
        window.click("rail-settings", cx);
        window.render_frame(cx);
        window.click("titlebar-command-jobs", cx);
        window.render_frame(cx);
        assert!(
            window.find("mcp-panel-open-settings").visible(),
            "the title-bar MCP button must open the drawer from settings"
        );
        window.click("tab-pinned-home", cx);
        window.render_frame(cx);
        assert!(
            window.find("hosts-hub-navigation").visible(),
            "the Pipit Term title-bar button must return to the host inventory"
        );
        window.click("titlebar-command-jobs", cx);
        window.render_frame(cx);
        assert!(window.try_find("mcp-panel-open-settings").is_none());
        window.remove_window();
    })
    .unwrap();
}
