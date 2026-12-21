use std::sync::Arc;

#[cfg(windows)]
use crate::system_tray::{SystemTray, TrayAction, hide_window, restore_window};
use gpui_kit::component::TitleBar;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Global, Result, WeakEntity, WindowBounds,
    WindowId, px, size,
};
use parking_lot::RwLock;
use pipit_core::{SessionRegistry, SettingsStore};
use pipit_ui::{AppShell, EditorWindowManager, ThemeRegistry};
use pipit_vault::VaultService;
use tokio::runtime::Handle;

pub(crate) struct MainWindow {
    registry: Arc<SessionRegistry>,
    vault: Arc<VaultService>,
    settings: Arc<SettingsStore>,
    themes: Arc<RwLock<ThemeRegistry>>,
    runtime: Handle,
    window: Option<(AnyWindowHandle, WeakEntity<AppShell>)>,
    #[cfg(windows)]
    tray: Option<SystemTray>,
    #[cfg(windows)]
    hidden_to_tray: bool,
}

impl Global for MainWindow {}

impl MainWindow {
    pub(crate) fn init(
        registry: Arc<SessionRegistry>,
        vault: Arc<VaultService>,
        settings: Arc<SettingsStore>,
        themes: Arc<RwLock<ThemeRegistry>>,
        runtime: Handle,
        cx: &mut App,
    ) {
        cx.set_global(Self {
            registry,
            vault,
            settings,
            themes,
            runtime,
            window: None,
            #[cfg(windows)]
            tray: None,
            #[cfg(windows)]
            hidden_to_tray: false,
        });
        cx.on_window_closed(Self::window_closed).detach();
        #[cfg(windows)]
        Self::init_tray(cx);
    }

    #[cfg(windows)]
    fn init_tray(cx: &mut App) {
        let settings = Arc::clone(&cx.global::<Self>().settings);
        let mut settings_events = settings.subscribe();
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        match SystemTray::new(settings, sender) {
            Ok(tray) => cx.global_mut::<Self>().tray = Some(tray),
            Err(error) => {
                tracing::warn!(%error, "Could not initialize the Windows system tray");
                return;
            }
        }
        Self::sync_tray(cx);
        cx.on_app_quit(|cx| {
            if cx.has_global::<Self>() {
                cx.global_mut::<Self>().tray.take();
            }
            async {}
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Some(action) = events.recv().await {
                cx.update(|cx| match action {
                    TrayAction::Restore => {
                        if let Err(error) = Self::activate(cx) {
                            tracing::warn!(%error, "Could not restore the main window from the system tray");
                        }
                    }
                    TrayAction::Quit => cx.quit(),
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            loop {
                match settings_events.recv().await {
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {
                        cx.update(Self::sync_tray);
                    }
                }
            }
        })
        .detach();
    }

    #[cfg(windows)]
    fn sync_tray(cx: &mut App) {
        let main = cx.global::<Self>();
        let enabled = main.settings.snapshot().minimize_to_tray_on_close;
        let hidden = main.hidden_to_tray;
        let handle = main.window.as_ref().map(|(handle, _)| *handle);
        if !enabled
            && hidden
            && let Some(handle) = handle
        {
            if let Err(error) = handle
                .update(cx, |_, window, _| restore_window(window))
                .and_then(|result| result)
            {
                tracing::warn!(%error, "Could not show the main window when disabling the system tray");
                return;
            }
            cx.global_mut::<Self>().hidden_to_tray = false;
        }
        if let Some(tray) = &cx.global::<Self>().tray {
            if enabled {
                if let Err(error) = tray.show() {
                    tracing::warn!(%error, "Could not show the system tray icon");
                }
            } else {
                tray.remove();
            }
        }
    }

    #[cfg(windows)]
    fn should_close(window: &mut gpui_kit::Window, cx: &mut App) -> bool {
        let main = cx.global::<Self>();
        if !main.settings.snapshot().minimize_to_tray_on_close {
            return true;
        }
        let Some(tray) = &main.tray else {
            return true;
        };
        if let Err(error) = tray.show() {
            tracing::warn!(%error, "Could not minimize to the system tray; closing the window");
            return true;
        }
        match hide_window(window) {
            Ok(()) => {
                cx.global_mut::<Self>().hidden_to_tray = true;
                false
            }
            Err(error) => {
                tracing::warn!(%error, "Could not hide the main window; closing the window");
                true
            }
        }
    }

    pub(crate) fn open(cx: &mut App) -> Result<(AnyWindowHandle, Entity<AppShell>)> {
        let main = cx.global::<Self>();
        if let Some((handle, shell)) = &main.window
            && let Some(shell) = shell.upgrade()
        {
            return Ok((*handle, shell));
        }

        let registry = Arc::clone(&main.registry);
        let vault = Arc::clone(&main.vault);
        let settings = Arc::clone(&main.settings);
        let themes = Arc::clone(&main.themes);
        let runtime = main.runtime.clone();

        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        let mut options = TitleBar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
        options.window_min_size = Some(size(px(1024.0), px(680.0)));
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some("Pipit Term".into());
        }

        let (handle, shell) = gpui_kit::open_window(options, cx, |window, cx| {
            #[cfg(windows)]
            window.on_window_should_close(cx, Self::should_close);
            cx.new(|cx| AppShell::new(registry, vault, settings, themes, runtime, window, cx))
        })?;
        cx.global_mut::<Self>().window = Some((handle, shell.downgrade()));
        Ok((handle, shell))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn reopen(cx: &mut App) {
        // Let GPUI finish removing any window just closed by AppKit.
        cx.spawn(async |cx| {
            cx.update(|cx| {
                if !cx.has_global::<Self>() {
                    return;
                }
                let result = Self::open(cx).and_then(|(handle, _)| {
                    handle.update(cx, |_, window, _| window.activate_window())
                });
                if let Err(error) = result {
                    tracing::warn!(%error, "Could not reopen the Pipit Term main window");
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_url(url: &str, cx: &mut App) -> Result<()> {
        let (handle, shell) = Self::open(cx)?;
        handle.update(cx, |_, window, cx| -> Result<()> {
            #[cfg(windows)]
            restore_window(window)?;
            shell.update(cx, |shell, cx| shell.queue_external_link(url, window, cx));
            Ok(())
        })??;
        #[cfg(windows)]
        {
            cx.global_mut::<Self>().hidden_to_tray = false;
        }
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn activate(cx: &mut App) -> Result<()> {
        let (handle, _) = Self::open(cx)?;
        handle.update(cx, |_, window, _| -> Result<()> {
            #[cfg(windows)]
            restore_window(window)?;
            window.activate_window();
            Ok(())
        })??;
        #[cfg(windows)]
        {
            cx.global_mut::<Self>().hidden_to_tray = false;
        }
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn open_tool(request: pipit_plugin_ipc::HandoffRequest, cx: &mut App) -> Result<()> {
        let (handle, shell) = Self::open(cx)?;
        handle.update(cx, |_, window, cx| -> Result<()> {
            #[cfg(windows)]
            restore_window(window)?;
            shell.update(cx, |shell, cx| {
                shell.queue_external_tool(request, window, cx)
            });
            Ok(())
        })??;
        #[cfg(windows)]
        {
            cx.global_mut::<Self>().hidden_to_tray = false;
        }
        Ok(())
    }

    fn window_closed(cx: &mut App, id: WindowId) {
        let main = cx.global_mut::<Self>();
        let Some((handle, shell)) = &main.window else {
            return;
        };
        if handle.window_id() == id {
            let shell = shell.upgrade();
            main.window = None;
            #[cfg(windows)]
            {
                main.hidden_to_tray = false;
            }
            if let Some(shell) = shell {
                shell.update(cx, |shell, _| shell.close_workspace_sessions());
            }
            EditorWindowManager::close_all(cx);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::Arc;

    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt;
    use parking_lot::RwLock;
    use pipit_core::{SessionRegistry, SettingsStore};
    use pipit_ui::ThemeRegistry;
    use pipit_vault::VaultService;

    use super::MainWindow;

    #[gpui_kit::test]
    fn closing_and_reopening_the_main_window_keeps_one_workspace(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let (first, first_shell) = cx.update(|cx| {
            gpui_kit::init(cx);
            MainWindow::init(
                Arc::new(SessionRegistry::new()),
                vault,
                settings,
                Arc::new(RwLock::new(ThemeRegistry::new())),
                runtime.handle().clone(),
                cx,
            );
            let (handle, shell) = MainWindow::open(cx).unwrap();
            (handle, shell.downgrade())
        });

        cx.update(|cx| {
            first
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            assert!(cx.windows().is_empty());
            MainWindow::reopen(cx);
            MainWindow::reopen(cx);
        });
        cx.run_until_parked();
        let reopened = cx.update(|cx| {
            assert!(first_shell.upgrade().is_none());
            let windows = cx.windows();
            assert_eq!(windows.len(), 1);
            assert_ne!(windows[0], first);
            assert_eq!(MainWindow::open(cx).unwrap().0, windows[0]);
            windows[0]
        });

        cx.update(|cx| {
            reopened
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            MainWindow::open_url("ssh://test@example.test", cx).unwrap();
            let windows = cx.windows();
            assert_eq!(windows.len(), 1);
            assert_ne!(windows[0], reopened);
            windows[0]
                .update(cx, |_, window, cx| {
                    window.render_frame(cx);
                    assert!(window.find("external-link-connect").visible());
                })
                .unwrap();
        });
    }
}
