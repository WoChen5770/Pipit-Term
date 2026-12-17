//! Production Preferences and a local terminal with disposable settings.
//! --narrow --en --theme=cloud|linen|graphite|abyss --font=<family> --large --missing
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{AppLanguage, AppearanceMode, SessionRegistry, SettingsStore};
use pipit_terminal_gpui::TerminalView;
use pipit_ui::{
    AppShell, Quit, SettingsSection, SettingsWindow, SettingsWindowManager, ThemeRegistry,
    apply_ui_theme,
};
use pipit_vault::VaultService;

struct FontSpecimen {
    terminal: Entity<TerminalView>,
    family: String,
}

impl Render for FontSpecimen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x111316))
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_color(rgb(0xDDE2EB))
                    .child(self.family.clone()),
            )
            .child(div().flex_1().min_h_0().child(self.terminal.clone()))
    }
}

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let narrow = args.iter().any(|arg| arg == "--narrow");
    let english = args.iter().any(|arg| arg == "--en");
    let capture = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--capture="))
        .map(std::path::PathBuf::from);
    let theme_name = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--theme="))
        .unwrap_or("graphite");
    let (theme_id, light) = match theme_name {
        "cloud" => ("pipit-light", true),
        "linen" => ("pipit-linen", true),
        "abyss" => ("pipit-abyss", false),
        _ => ("pipit-obsidian", false),
    };
    let directory = tempfile::Builder::new()
        .prefix("pipit-typography-acceptance-")
        .tempdir()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = if english {
                AppLanguage::En
            } else {
                AppLanguage::ZhCn
            };
            settings.reduce_motion = true;
            settings.appearance_mode = if light {
                AppearanceMode::Light
            } else {
                AppearanceMode::Dark
            };
            if light {
                settings.light_theme_id = theme_id.into();
            } else {
                settings.dark_theme_id = theme_id.into();
            }
            if let Some(family) = args.iter().find_map(|arg| arg.strip_prefix("--font=")) {
                settings.font_family = family.into();
            }
            if args.iter().any(|arg| arg == "--missing") {
                settings.font_family = "Missing Typography Font".into();
            }
            if args.iter().any(|arg| arg == "--large") {
                settings.font_size = 32.0;
            }
        })
        .unwrap();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("disposable typography fixture").unwrap();
    eprintln!("Typography fixture: {}", directory.path().display());
    let prefs_size = if narrow {
        size(px(720.0), px(480.0))
    } else {
        size(px(1020.0), px(780.0))
    };
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        pipit_ui::register_terminal_fonts(cx);
        let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
        let snapshot = settings.snapshot();
        let theme = themes.write().resolve_active_theme(snapshot.appearance_mode, &snapshot.dark_theme_id, &snapshot.light_theme_id, !light).clone();
        settings.update(|settings| settings.palette = theme.palette.clone()).unwrap();
        apply_ui_theme(if light { ThemeMode::Light } else { ThemeMode::Dark }, &theme, cx);
        let registry = Arc::new(SessionRegistry::new());
        SettingsWindowManager::init(settings.clone(), vault.clone(), themes.clone(), handle.clone(), registry.clone(), cx);
        cx.set_global(Resources { _runtime: runtime, _directory: directory });
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        let mut shell_options = TitleBar::window_options();
        shell_options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1040.0), px(720.0)), cx)));
        let (shell_window, shell) = gpui_kit::open_window(shell_options, cx, |window, cx| cx.new(|cx| AppShell::new(registry.clone(), vault.clone(), settings.clone(), themes.clone(), handle.clone(), window, cx))).unwrap();
        cx.update_window(shell_window.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
            pipit_terminal_gpui::fonts::refresh_font_names(window, cx);
            let catalog = pipit_terminal_gpui::fonts::terminal_font_catalog(window, cx);
            eprintln!("Font catalog: {catalog:?}");
            for family in pipit_terminal_gpui::fonts::BUNDLED_FONT_FAMILIES {
                assert!(catalog.iter().any(|font| font.family == family && font.bundled), "missing bundled font: {family}");
            }
            eprintln!("Native scale factor: {}", window.scale_factor());
        }).unwrap();
        let mut options = TitleBar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(None, prefs_size, cx)));
        options.window_min_size = Some(size(px(720.0), px(480.0)));
        if let Some(titlebar) = options.titlebar.as_mut() { titlebar.title = Some("Pipit Typography Acceptance".into()); }
        let (preferences_window, preferences) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| SettingsWindow::new(SettingsSection::Terminal, settings.clone(), vault, themes, handle, window, cx))).unwrap();
        cx.activate(true);
        if let Some(capture) = capture {
            std::fs::create_dir_all(&capture).unwrap();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_millis(160)).await;
                if !narrow {
                    cx.update(|cx| cx.update_window(preferences_window.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.click("typography-font-picker", cx);
                    }).unwrap());
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    cx.update(|cx| cx.update_window(preferences_window.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.render_to_image().unwrap().save(capture.join("font-picker.png")).unwrap();
                        window.input("hack", cx);
                    }).unwrap());
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    cx.update(|cx| cx.update_window(preferences_window.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.render_to_image().unwrap().save(capture.join("font-search.png")).unwrap();
                        window.press("down", cx);
                        window.press("enter", cx);
                    }).unwrap());
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    assert_eq!(settings.snapshot().font_family, "Hack");
                    cx.update(|cx| cx.update_window(preferences_window.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.click("typography-number-0", cx);
                        window.press("cmd-a", cx);
                        window.input("17.5", cx);
                        window.press("enter", cx);
                    }).unwrap());
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    assert_eq!(settings.snapshot().font_size, 17.5);
                    cx.update(|cx| cx.update_window(preferences_window.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.scroll("pref-content-scroll", ScrollDelta::Pixels(point(px(0.0), px(-260.0))), cx);
                        window.render_frame(cx);
                        window.click("typography-reset", cx);
                        window.scroll("pref-content-scroll", ScrollDelta::Pixels(point(px(0.0), px(260.0))), cx);
                        window.render_frame(cx);
                        window.click("typography-refresh-fonts", cx);
                    }).unwrap());
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    assert_eq!(settings.snapshot().font_size, 13.5);
                    assert_eq!(settings.snapshot().font_family, "JetBrains Mono");
                    eprintln!("Native font picker, keyboard search, numeric input, scoped reset and refresh passed");
                }
                let session_id = registry.list().first().expect("live local session").id;
                let mut specimens = Vec::new();
                for (index, (family, font_size, width)) in [
                    ("JetBrains Mono", 13.5, 1.0),
                    ("Fira Code", 13.5, 1.0),
                    ("Hack", 13.5, 1.0),
                    ("IBM Plex Mono", 13.5, 1.0),
                    ("Source Code Pro", 13.5, 1.0),
                    ("Inconsolata", 13.5, 1.0),
                    ("JetBrains Mono", 32.0, 1.2),
                    ("Missing Typography Font", 13.5, 1.0),
                ].into_iter().enumerate() {
                    settings.update(|settings| {
                        settings.font_family = family.to_owned();
                        settings.font_size = font_size;
                        settings.cell_width_multiplier = width;
                    }).unwrap();
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    cx.update(|cx| {
                        cx.update_window(preferences_window.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert!(window.find("typography-font-picker").visible());
                            let image = window.render_to_image().expect("native Preferences Metal capture");
                            image.save(capture.join(format!("preferences-{index}.png"))).unwrap();
                            if narrow && index == 0 {
                                window.scroll("pref-content-scroll", ScrollDelta::Pixels(point(px(0.0), px(-650.0))), cx);
                                window.render_frame(cx);
                                assert!(window.find("typography-number-2").visible());
                                window.render_to_image().unwrap().save(capture.join("preferences-controls.png")).unwrap();
                                window.scroll("pref-content-scroll", ScrollDelta::Pixels(point(px(0.0), px(650.0))), cx);
                                window.render_frame(cx);
                            }
                        }).unwrap();
                        cx.update_window(shell_window.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(registry.list().len(), 1);
                            assert_eq!(registry.list()[0].id, session_id);
                            window.render_to_image().expect("native terminal Metal capture").save(capture.join(format!("terminal-{index}.png"))).unwrap();
                        }).unwrap();
                        if index < 6 {
                            let mut specimen_settings = (*settings.snapshot()).clone();
                            specimen_settings.font_size = 18.0;
                            specimen_settings.cell_width_multiplier = 1.2;
                            let engine = Arc::new(pipit_terminal::TerminalEngine::new_offline(pipit_core::TerminalSize::new(52, 8), 0, specimen_settings.palette.clone()));
                            engine.feed_bytes("0O 1lI 0123456789  -> != ===\r\n中文终端 · 日本語 · 한국어  😀\r\n\x1b[1mBold\x1b[0m · \x1b[3mItalic\x1b[0m ·     \r\n┌──────────┬──────────┐\r\n│ pipit    │ online   │\r\n└──────────┴──────────┘".as_bytes());
                            let (handle, _) = gpui_kit::open_window(WindowOptions {
                                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(900.0), px(320.0)), cx))),
                                ..Default::default()
                            }, cx, |_, cx| cx.new(|cx| FontSpecimen {
                                terminal: cx.new(|cx| TerminalView::new_typography_preview(engine, &specimen_settings, cx)),
                                family: family.to_owned(),
                            })).unwrap();
                            specimens.push(handle);
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                window.render_to_image().expect("native CJK / symbols / ligatures capture").save(capture.join(format!("specimen-{index}.png"))).unwrap();
                            }).unwrap();
                        }
                    });
                }
                cx.update(|cx| {
                    cx.update_window(preferences_window.into(), |_, window, cx| {
                        preferences.update(cx, |preferences, cx| preferences.select_section(SettingsSection::Terminal, cx));
                        window.render_frame(cx);
                    }).unwrap();
                    eprintln!("Native typography captures completed: {}", capture.display());
                    cx.quit();
                });
            }).detach();
        }
    });
}
