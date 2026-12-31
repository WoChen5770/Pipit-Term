//! PipitTerm desktop application entrypoint.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod main_window;
#[cfg(windows)]
mod system_tray;

#[cfg(windows)]
gpui_kit::actions!(pipit_app, [CloseWindow]);

use std::sync::Arc;

use gpui_kit::component::ThemeMode;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{SessionRegistry, SettingsStore};
use pipit_ui::ui_theme::apply_ui_theme_from_settings;
use pipit_ui::{
    CloseTab, CrispIconAssets, EditorWindowManager, FillCredential, FocusHostsHome, NewTab,
    OpenSettings, QuickConnect, Quit, SaveFile, SettingsWindowManager, SplitDown, SplitRight,
    ThemeRegistry, ToggleBroadcast, ToggleCommandPalette, ToggleRecording, ToggleSearch,
    ToggleSftpDrawer, ToggleSidebar, ToggleVaultLock, ZoomIn, ZoomOut, ZoomReset,
};
use pipit_vault::{VaultService, default_vault_path};
use tracing::info;

use main_window::MainWindow;
#[cfg(any(windows, target_os = "macos"))]
use pipit_app::external_handoff::{self, ServiceConfig, StartOutcome, WorkbenchControl};
use pipit_app::external_plugins::PluginManager;
use pipit_app::online_plugins::ReqwestOnlinePluginService;

fn main() {
    let mut raw_args = std::env::args_os();
    if let Some(program) = raw_args.next() {
        let invoked_as_mcp = std::path::Path::new(&program)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("pipit-mcp"));
        if invoked_as_mcp {
            std::process::exit(pipit_mcp::run_cli(raw_args));
        }
        let rest: Vec<std::ffi::OsString> = raw_args.collect();
        if rest.first().is_some_and(|arg| arg == "mcp") {
            std::process::exit(pipit_mcp::run_cli(rest.into_iter().skip(1)));
        }
    }
    if let Some(result) = pipit_updater::apply_update_helper() {
        if let Err(error) = result {
            eprintln!("Update could not be applied: {error}");
            std::process::exit(1);
        }
        return;
    }
    let updated_startup = std::env::args_os().any(|arg| arg == "--pipit-updated");
    if !updated_startup {
        if let Err(error) = pipit_updater::hold_application_lock() {
            eprintln!("Could not acquire application maintenance lock: {error}");
            std::process::exit(1);
        }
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
    let mut args = std::env::args_os().skip(1);
    let startup_url = (args.next().as_deref() == Some(std::ffi::OsStr::new("--open-url")))
        .then(|| args.next().and_then(|value| value.into_string().ok()))
        .flatten();

    #[cfg(any(windows, target_os = "macos"))]
    let (tool_tx, mut tool_rx) = tokio::sync::mpsc::channel(8);
    #[cfg(any(windows, target_os = "macos"))]
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(8);
    let plugins = Arc::new(PluginManager::configured().unwrap_or_else(|error| {
        eprintln!("Could not initialize plugin management: {error}");
        std::process::exit(1);
    }));
    #[cfg(any(windows, target_os = "macos"))]
    let workbench_instance = {
        let main_path = std::env::current_exe().expect("could not locate the application");
        let verifier_manager = Arc::clone(&plugins);
        let config = ServiceConfig {
            main_path,
            control_tx,
            verify_plugin: Arc::new(move |tool| {
                use pipit_app::external_plugins::PluginError;
                use pipit_core::external_tools::ToolResultCode;
                verifier_manager
                    .begin_use(tool)
                    .map(|lease| Box::new(lease) as Box<dyn Send>)
                    .map_err(|error| match error {
                        PluginError::Disabled | PluginError::Missing => {
                            ToolResultCode::PluginUnavailable
                        }
                        _ => ToolResultCode::Rejected,
                    })
            }),
        };
        match external_handoff::start(&tokio_handle, config.clone(), tool_tx) {
            Ok(StartOutcome::Primary(instance)) => Some(instance),
            Ok(StartOutcome::Existing) => {
                let control = startup_url
                    .clone()
                    .map_or(WorkbenchControl::Activate, WorkbenchControl::OpenUrl);
                if let Err(error) =
                    tokio_rt.block_on(external_handoff::forward_control(&config, control))
                {
                    eprintln!("Could not activate the existing workspace: {error}");
                    std::process::exit(1);
                }
                return;
            }
            Err(error) => {
                eprintln!("External tool handoff is unavailable: {error}");
                std::process::exit(1);
            }
        }
    };

    match pipit_updater::install_on_startup() {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, "Pending update was not applied"),
    }
    let registry = Arc::new(SessionRegistry::new());
    let vault_path = default_vault_path();
    let vault = Arc::new(VaultService::open(&vault_path).expect("failed to open PipitTerm vault"));
    let settings_store = Arc::new(SettingsStore::load_or_default());
    let themes = Arc::new(RwLock::new(ThemeRegistry::load_with_custom_dir()));

    info!(
        vault = %vault_path.display(),
        settings = %settings_store.path().display(),
        "Launching PipitTerm"
    );

    let (url_tx, mut url_rx) = tokio::sync::mpsc::channel::<String>(8);
    if let Some(url) = startup_url {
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
        let local_plugins = Arc::clone(&plugins)
            as Arc<dyn pipit_core::external_plugin_service::ExternalPluginService>;
        pipit_ui::register_external_plugin_service(local_plugins, cx);
        match ReqwestOnlinePluginService::new(plugins) {
            Ok(online_plugins) => {
                pipit_ui::register_online_plugin_service(Arc::new(online_plugins), cx);
            }
            Err(error) => {
                tracing::warn!(%error, "Could not initialize online plugin registry service");
            }
        }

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
        apply_ui_theme_from_settings(
            if initial_theme.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            &initial_theme,
            &initial_settings,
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
        #[cfg(windows)]
        cx.on_action(|_: &CloseWindow, cx| {
            if let Some(handle) = cx.active_window()
                && let Err(error) = handle
                    .update(cx, |_, window, _| system_tray::request_close_window(window))
                    .and_then(|result| result)
            {
                tracing::warn!(%error, "Could not request closing the active window");
            }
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
            KeyBinding::new("cmd-shift-a", pipit_ui::ToggleAssistant, None),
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
            KeyBinding::new("ctrl-shift-a", pipit_ui::ToggleAssistant, None),
            KeyBinding::new("ctrl-shift-r", ToggleRecording, None),
            KeyBinding::new("ctrl-shift-l", ToggleVaultLock, None),
            KeyBinding::new("ctrl-shift-i", ToggleBroadcast, None),
            KeyBinding::new("ctrl-shift-j", pipit_ui::OpenSnippets, None),
            KeyBinding::new("ctrl-=", ZoomIn, None),
            KeyBinding::new("ctrl--", ZoomOut, None),
            KeyBinding::new("ctrl-0", ZoomReset, None),
            #[cfg(windows)]
            KeyBinding::new("alt-f4", CloseWindow, None),
            #[cfg(not(windows))]
            KeyBinding::new("alt-f4", Quit, None),
        ]);

        cx.set_menus(pipit_ui::shell::build_app_menus(
            initial_lang,
            initial_settings.vault_security.workspace_lock_enabled,
        ));

        MainWindow::init(registry, vault, settings_store, themes, tokio_handle, cx);
        MainWindow::open(cx).expect("failed to open PipitTerm main window");
        if let Err(error) = pipit_updater::acknowledge_startup() {
            tracing::error!(%error, "Could not acknowledge the updated application startup");
        }
        if updated_startup {
            if let Err(error) = pipit_updater::hold_application_lock() {
                tracing::error!(%error, "Could not acquire application maintenance lock after update");
                cx.quit();
            }
        }

        cx.spawn(async move |cx| {
            while let Some(url) = url_rx.recv().await {
                if let Err(error) = cx.update(|cx| MainWindow::open_url(&url, cx)) {
                    tracing::warn!(%error, "Could not open a connection link in the main window");
                }
            }
        })
        .detach();
        #[cfg(any(windows, target_os = "macos"))]
        cx.spawn(async move |cx| {
            while let Some(request) = tool_rx.recv().await {
                let reply = request.reply.clone();
                if cx.update(|cx| MainWindow::open_tool(request, cx)).is_err() {
                    reply.finish(pipit_core::external_tools::ToolResultCode::DeliveryFailed, None);
                }
            }
        }).detach();
        #[cfg(any(windows, target_os = "macos"))]
        cx.spawn(async move |cx| {
            while let Some(control) = control_rx.recv().await {
                let _ = cx.update(|cx| match control {
                    WorkbenchControl::Activate => MainWindow::activate(cx),
                    WorkbenchControl::OpenUrl(url) => MainWindow::open_url(&url, cx),
                });
            }
        }).detach();
        cx.activate(true);
    });

    #[cfg(any(windows, target_os = "macos"))]
    drop(workbench_instance);
    drop(tokio_rt);
}
