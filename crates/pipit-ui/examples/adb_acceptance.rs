use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AdbConfig, AppLanguage, AppearanceMode, HostProfile, HostsViewMode, ProtocolConfig,
    SessionRegistry, SettingsStore, VaultRecordMeta,
};
use pipit_ui::{AppShell, ThemeRegistry, apply_ui_theme};
use pipit_vault::{VaultService, VaultStore};

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}

fn main() {
    let capture = std::env::args()
        .skip(1)
        .find_map(|argument| argument.strip_prefix("--capture=").map(PathBuf::from))
        .expect("--capture=<directory>");
    std::fs::create_dir_all(&capture).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let vault = Arc::new(
        VaultService::open_with_options(
            VaultStore::open(&directory.path().join("vault.db")).unwrap(),
            pipit_vault::KdfParams::fast_for_test(),
            None,
        )
        .unwrap(),
    );
    vault.initialize("fixture master password").unwrap();
    let mut hosts = Vec::new();
    for (name, target) in [
        (
            "Pixel 8 · USB",
            "adb usb:R58M1234ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
        ),
        ("Pixel 8 · 同型号设备", "adb usb:R58M5678DEF"),
        ("无线调试设备", "adb tcp:192.0.2.10:44643"),
        ("IPv6 测试设备", "adb tcp:[2001:db8::7]:37123"),
    ] {
        hosts.push(
            vault
                .save_host(HostProfile {
                    meta: VaultRecordMeta::new(uuid::Uuid::nil()),
                    name: name.into(),
                    group_id: None,
                    tags: vec!["Android".into()],
                    notes: Some("ADB 验收配置".into()),
                    appearance: Default::default(),
                    protocol: ProtocolConfig::Adb(AdbConfig::parse(target).unwrap()),
                })
                .unwrap(),
        );
    }
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = AppLanguage::ZhCn;
            settings.reduce_motion = true;
            settings.vault_security.workspace_lock_enabled = false;
            settings.hosts_view_mode = HostsViewMode::CompactList;
        })
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            pipit_ui::register_terminal_fonts(cx);
            let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
            let theme = themes
                .write()
                .resolve_active_theme(AppearanceMode::Light, "graphite", "cloud", false)
                .clone();
            apply_ui_theme(ThemeMode::Light, &theme, cx);
            cx.set_global(Resources {
                _runtime: runtime,
                _directory: directory,
            });
            let mut options = TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1000.0), px(820.0)),
                cx,
            )));
            let (window_handle, _shell) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings.clone(),
                        themes,
                        handle,
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
            cx.activate(true);
            cx.spawn(async move |cx| {
                for theme in ["cloud", "stone", "graphite", "abyss"] {
                    settings
                        .update(|settings| {
                            let light = matches!(theme, "cloud" | "stone" | "linen");
                            settings.appearance_mode = if light {
                                AppearanceMode::Light
                            } else {
                                AppearanceMode::Dark
                            };
                            if light {
                                settings.light_theme_id = theme.into();
                            } else {
                                settings.dark_theme_id = theme.into();
                            }
                        })
                        .unwrap();
                    cx.background_executor()
                        .timer(Duration::from_millis(160))
                        .await;
                    cx.update(|cx| {
                        cx.update_window(window_handle.into(), |_, window, cx| {
                            window.click("tab-pinned-home", cx);
                            window.render_frame(cx);
                            for host in &hosts {
                                assert!(
                                    window
                                        .find(SharedString::from(format!(
                                            "host-adb-mode-{}",
                                            host.meta.id
                                        )))
                                        .visible()
                                );
                            }
                            window
                                .render_to_image()
                                .unwrap()
                                .save(capture.join(format!("{theme}-hosts.png")))
                                .unwrap();
                        })
                        .unwrap()
                    });
                    cx.update(|cx| {
                        cx.update_window(window_handle.into(), |_, window, cx| {
                            window.click("home-new-host", cx);
                            window.render_frame(cx);
                            window
                                .render_to_image()
                                .unwrap()
                                .save(capture.join(format!("{theme}-ssh.png")))
                                .unwrap();
                            window.scroll(
                                "host-editor-workspace",
                                ScrollDelta::Pixels(point(px(0.0), px(-1200.0))),
                                cx,
                            );
                            window.render_frame(cx);
                            window
                                .render_to_image()
                                .unwrap()
                                .save(capture.join(format!("{theme}-ssh-advanced.png")))
                                .unwrap();
                            window.click("host-editor-close", cx);
                            window.render_frame(cx);
                        })
                        .unwrap()
                    });
                    for (mode, host) in [("usb", &hosts[0]), ("wireless", &hosts[3])] {
                        cx.update(|cx| {
                            cx.update_window(window_handle.into(), |_, window, cx| {
                                window.click(
                                    SharedString::from(format!("host-more-{}", host.meta.id)),
                                    cx,
                                );
                                window.render_frame(cx);
                                window.click("ctx-host-edit", cx);
                                window.render_frame(cx);
                                if mode == "wireless" {
                                    window.click("host-editor-adb-pair-toggle", cx);
                                    window.render_frame(cx);
                                }
                                window
                                    .render_to_image()
                                    .unwrap()
                                    .save(capture.join(format!("{theme}-{mode}.png")))
                                    .unwrap();
                                window.click("host-editor-close", cx);
                                window.render_frame(cx);
                            })
                            .unwrap()
                        });
                    }
                }
                cx.update(|cx| {
                    cx.update_window(window_handle.into(), |_, window, _| {
                        window.resize(size(px(720.0), px(520.0)));
                    })
                    .unwrap()
                });
                cx.background_executor()
                    .timer(Duration::from_millis(160))
                    .await;
                for (mode, host) in [("usb", &hosts[0]), ("wireless", &hosts[3])] {
                    cx.update(|cx| {
                        cx.update_window(window_handle.into(), |_, window, cx| {
                            window.click(
                                SharedString::from(format!("host-more-{}", host.meta.id)),
                                cx,
                            );
                            window.render_frame(cx);
                            window.click("ctx-host-edit", cx);
                            window.render_frame(cx);
                            if mode == "wireless" {
                                window.click("host-editor-adb-pair-toggle", cx);
                                window.render_frame(cx);
                            }
                            assert!(window.find("host-editor-connect").visible());
                            window
                                .render_to_image()
                                .unwrap()
                                .save(capture.join(format!("narrow-{mode}.png")))
                                .unwrap();
                            window.click("host-editor-close", cx);
                            window.render_frame(cx);
                        })
                        .unwrap()
                    });
                }
                cx.update(|cx| {
                    cx.update_window(window_handle.into(), |_, window, _| {
                        window.resize(size(px(480.0), px(520.0)));
                    })
                    .unwrap()
                });
                cx.background_executor()
                    .timer(Duration::from_millis(160))
                    .await;
                cx.update(|cx| {
                    cx.update_window(window_handle.into(), |_, window, cx| {
                        window.click("home-new-host", cx);
                        window.render_frame(cx);
                        assert!(window.find("host-editor-connect").visible());
                        window
                            .render_to_image()
                            .unwrap()
                            .save(capture.join("narrow-ssh.png"))
                            .unwrap();
                        window.click("host-editor-protocol-ADB", cx);
                        window.render_frame(cx);
                        window.click("host-editor-adb-wireless", cx);
                        window.render_frame(cx);
                        window
                            .render_to_image()
                            .unwrap()
                            .save(capture.join("narrow-adb-wireless.png"))
                            .unwrap();
                        window.click("host-editor-close", cx);
                        window.render_frame(cx);
                    })
                    .unwrap()
                });
                eprintln!("ADB_NATIVE_CAPTURE_COMPLETE {}", capture.display());
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
