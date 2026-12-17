//! Pipit Term desktop application entrypoint.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod main_window;

use std::sync::Arc;

use gpui_kit::component::ThemeMode;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{SessionRegistry, SettingsStore};
use pipit_ui::{
    CloseTab, CrispIconAssets, CycleTheme, EditorWindowManager, FillCredential, FocusHostsHome,
    NewGroup, NewHost, NewTab, OpenSettings, OpenSyncSettings, QuickConnect, Quit, SaveFile,
    SettingsWindowManager, SplitDown, SplitRight, ThemeRegistry, ToggleAppearance, ToggleBroadcast,
    ToggleCommandPalette, ToggleRecording, ToggleSearch, ToggleSftpDrawer, ToggleSidebar,
    ToggleVaultLock, ZoomIn, ZoomOut, ZoomReset, apply_ui_theme_with_accent, tr,
};
use pipit_vault::{VaultService, default_vault_path};
use tracing::info;

use main_window::MainWindow;

fn main() {
    if let Some(result) = pipit_updater::apply_update_helper() {
        if let Err(error) = result {
            eprintln!("Update could not be applied: {error}");
            std::process::exit(1);
        }
        return;
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Global multi-threaded Tokio runtime for PTY/SSH/network tasks.
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("pipit-tokio")
        .build()
        .expect("failed to initialize Tokio runtime");
    let tokio_handle = tokio_rt.handle().clone();

    let registry = Arc::new(SessionRegistry::new());
    let vault_path = default_vault_path();
    let vault = Arc::new(VaultService::open(&vault_path).expect("failed to open Pipit Term vault"));
    let settings_store = Arc::new(SettingsStore::load_or_default());
    let themes = Arc::new(RwLock::new(ThemeRegistry::load_with_custom_dir()));

    info!(
        vault = %vault_path.display(),
        settings = %settings_store.path().display(),
        "Launching Pipit Term"
    );

    let (url_tx, mut url_rx) = tokio::sync::mpsc::channel::<String>(8);
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--open-url"))
        && let Some(url) = args.next().and_then(|value| value.into_string().ok())
    {
        let _ = url_tx.try_send(url);
    }
    let app = gpui_kit::application().with_assets(CrispIconAssets);
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = url_tx.try_send(url);
        }
    });
    #[cfg(target_os = "macos")]
    app.on_reopen(MainWindow::reopen);
    app.run(move |cx| {
        gpui_kit::init(cx);
        pipit_ui::register_terminal_fonts(cx);

        let initial_settings = settings_store.snapshot();
        let initial_lang = initial_settings.language.resolve();
        gpui_kit::component::set_locale(initial_lang.gpui_locale());

        let system_is_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let initial_theme = {
            let mut reg = themes.write();
            reg.resolve_active_theme(
                initial_settings.appearance_mode,
                &initial_settings.dark_theme_id,
                &initial_settings.light_theme_id,
                system_is_dark,
            )
            .clone()
        };
        apply_ui_theme_with_accent(
            if initial_theme.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            &initial_theme,
            initial_settings.accent_color,
            cx,
        );

        // Register singleton standalone Preferences window manager (`Cmd+,`).
        SettingsWindowManager::init(
            Arc::clone(&settings_store),
            Arc::clone(&vault),
            Arc::clone(&themes),
            tokio_handle.clone(),
            registry.clone(),
            cx,
        );
        EditorWindowManager::init(Arc::clone(&settings_store), tokio_handle.clone(), cx);

        // Ensure Quit works globally regardless of which window currently holds focus.
        cx.on_action(|_: &Quit, cx| {
            cx.quit();
        });

        #[cfg(target_os = "macos")]
        cx.bind_keys([
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-shift-h", FocusHostsHome, None),
            KeyBinding::new("cmd-t", NewTab, None),
            KeyBinding::new("cmd-d", SplitRight, None),
            KeyBinding::new("cmd-shift-d", SplitDown, None),
            KeyBinding::new("cmd-w", CloseTab, None),
            KeyBinding::new("cmd-s", SaveFile, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-f", ToggleSearch, None),
            KeyBinding::new("cmd-k", QuickConnect, None),
            KeyBinding::new("cmd-alt-p", FillCredential, None),
            KeyBinding::new("cmd-shift-p", ToggleCommandPalette, None),
            KeyBinding::new("cmd-shift-s", ToggleSftpDrawer, None),
            KeyBinding::new("cmd-shift-r", ToggleRecording, None),
            KeyBinding::new("cmd-shift-l", ToggleVaultLock, None),
            KeyBinding::new("cmd-shift-i", ToggleBroadcast, None),
            KeyBinding::new("cmd-shift-j", pipit_ui::OpenSnippets, None),
            KeyBinding::new("cmd-=", ZoomIn, None),
            KeyBinding::new("cmd--", ZoomOut, None),
            KeyBinding::new("cmd-0", ZoomReset, None),
            KeyBinding::new("cmd-q", Quit, None),
        ]);

        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([
            KeyBinding::new("ctrl-,", OpenSettings, None),
            KeyBinding::new("ctrl-shift-h", FocusHostsHome, None),
            KeyBinding::new("ctrl-shift-t", NewTab, None),
            KeyBinding::new("ctrl-shift-d", SplitRight, None),
            KeyBinding::new("alt-shift-d", SplitDown, None),
            KeyBinding::new("ctrl-shift-w", CloseTab, None),
            KeyBinding::new("ctrl-s", SaveFile, None),
            KeyBinding::new("ctrl-shift-b", ToggleSidebar, None),
            KeyBinding::new("ctrl-shift-f", ToggleSearch, None),
            KeyBinding::new("ctrl-shift-k", QuickConnect, None),
            KeyBinding::new("ctrl-alt-p", FillCredential, None),
            KeyBinding::new("ctrl-shift-p", ToggleCommandPalette, None),
            KeyBinding::new("ctrl-shift-s", ToggleSftpDrawer, None),
            KeyBinding::new("ctrl-shift-r", ToggleRecording, None),
            KeyBinding::new("ctrl-shift-l", ToggleVaultLock, None),
            KeyBinding::new("ctrl-shift-i", ToggleBroadcast, None),
            KeyBinding::new("ctrl-shift-j", pipit_ui::OpenSnippets, None),
            KeyBinding::new("ctrl-=", ZoomIn, None),
            KeyBinding::new("ctrl--", ZoomOut, None),
            KeyBinding::new("ctrl-0", ZoomReset, None),
            KeyBinding::new("alt-f4", Quit, None),
        ]);

        cx.set_menus(vec![
            Menu {
                name: "Pipit Term".into(),
                items: vec![
                    MenuItem::action(tr(initial_lang, "Settings...", "偏好设置..."), OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action(
                        tr(
                            initial_lang,
                            "Lock Workspace / Unlock Vault",
                            "锁定工作台 / 解锁保险库",
                        ),
                        ToggleVaultLock,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Cloud Sync Settings...", "云同步设置..."),
                        OpenSyncSettings,
                    ),
                    MenuItem::action(
                        tr(
                            initial_lang,
                            "Toggle Light / Dark Appearance",
                            "切换浅色 / 深色外观",
                        ),
                        ToggleAppearance,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Cycle Theme", "切换下一个主题"),
                        CycleTheme,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(tr(initial_lang, "Quit Pipit Term", "退出 Pipit Term"), Quit),
                ],
                disabled: false,
            },
            Menu {
                name: tr(initial_lang, "Shell", "终端").into(),
                items: vec![
                    MenuItem::action(
                        tr(initial_lang, "Quick Connect...", "快速连接..."),
                        QuickConnect,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Command Palette...", "命令面板..."),
                        ToggleCommandPalette,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Fill Credential...", "填充凭据..."),
                        FillCredential,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Open Remote Files", "打开远程文件"),
                        ToggleSftpDrawer,
                    ),
                    MenuItem::action(
                        tr(
                            initial_lang,
                            "Start / Stop Session Recording",
                            "开始 / 停止会话录像",
                        ),
                        ToggleRecording,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(tr(initial_lang, "New Local Tab", "新建本地标签"), NewTab),
                    MenuItem::action(
                        tr(initial_lang, "Split Horizontally", "向右分屏"),
                        SplitRight,
                    ),
                    MenuItem::action(tr(initial_lang, "Split Vertically", "向下分屏"), SplitDown),
                    MenuItem::separator(),
                    MenuItem::action(tr(initial_lang, "New Host...", "新建主机..."), NewHost),
                    MenuItem::action(
                        tr(initial_lang, "New Host Group...", "新建主机分组..."),
                        NewGroup,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(tr(initial_lang, "Close Tab", "关闭标签"), CloseTab),
                ],
                disabled: false,
            },
            Menu {
                name: tr(initial_lang, "View", "视图").into(),
                items: vec![
                    MenuItem::action(tr(initial_lang, "Hosts Home", "主机首页"), FocusHostsHome),
                    MenuItem::action(
                        tr(initial_lang, "Toggle Left Panel", "开关左侧边栏"),
                        ToggleSidebar,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Toggle Broadcast Input", "开关多窗格广播输入"),
                        ToggleBroadcast,
                    ),
                    MenuItem::action(
                        tr(initial_lang, "Find in Terminal", "在终端中查找"),
                        ToggleSearch,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(tr(initial_lang, "Zoom In", "放大字号"), ZoomIn),
                    MenuItem::action(tr(initial_lang, "Zoom Out", "缩小字号"), ZoomOut),
                    MenuItem::action(tr(initial_lang, "Reset Zoom", "重置字号"), ZoomReset),
                ],
                disabled: false,
            },
        ]);

        MainWindow::init(registry, vault, settings_store, themes, tokio_handle, cx);
        MainWindow::open(cx).expect("failed to open Pipit Term main window");

        cx.spawn(async move |cx| {
            while let Some(url) = url_rx.recv().await {
                if let Err(error) = cx.update(|cx| MainWindow::open_url(&url, cx)) {
                    tracing::warn!(%error, "Could not open a connection link in the main window");
                }
            }
        })
        .detach();
        cx.activate(true);
    });

    drop(tokio_rt);
}
