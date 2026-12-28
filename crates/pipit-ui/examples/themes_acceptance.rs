//! Production windows with disposable fixtures for the four-theme visual review.
//! Theme shortcuts: Cmd+Option+1..4. Size: Cmd+Option+6. Language: Cmd+Option+7.
//! Startup options: --narrow, --en, --preferences, --theme=cloud|stone|graphite|abyss.
//! Bundles can pass these options through PIPIT_THEMES_ACCEPTANCE_OPTIONS.
use std::sync::Arc;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, AppearanceMode, AuthMethod, DesktopScalingMode, HostProfile, NoteRecord,
    ProtocolConfig, RdpConfig, SecretText, SessionRegistry, SettingsStore, SnippetRecord,
    SshHostConfig, TelnetConfig, VaultRecordMeta,
};
use pipit_ui::{
    AppShell, CloseTab, NewTab, Quit, SettingsSection, SettingsWindowManager, ThemeRegistry,
    ToggleSearch, apply_ui_theme,
};
use pipit_vault::VaultService;
use uuid::Uuid;

actions!(
    themes_acceptance,
    [
        Cloud,
        Stone,
        Graphite,
        Abyss,
        WindowSize,
        Language,
        Preferences
    ]
);

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}

#[derive(serde::Deserialize)]
struct AcceptanceTarget {
    protocol: String,
    hostname: String,
    port: u16,
    username: String,
    password: SecretText,
}

fn load_remote_targets() -> Vec<AcceptanceTarget> {
    let Some(path) = std::env::var_os("PIPIT_THEMES_ACCEPTANCE_TARGETS") else {
        return Vec::new();
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => zeroize::Zeroizing::new(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("read acceptance targets: {error}"),
    };
    let targets = serde_json::from_slice(&bytes).expect("parse acceptance targets");
    std::fs::remove_file(path).expect("remove consumed acceptance credentials");
    targets
}

fn main() {
    let mut arguments: Vec<_> = std::env::args().skip(1).collect();
    if let Ok(options) = std::env::var("PIPIT_THEMES_ACCEPTANCE_OPTIONS") {
        arguments.extend(options.split_whitespace().map(str::to_owned));
    }
    let narrow = arguments.iter().any(|arg| arg == "--narrow");
    let english = arguments.iter().any(|arg| arg == "--en");
    let preferences = arguments.iter().any(|arg| arg == "--preferences");
    let startup_theme = arguments
        .iter()
        .find_map(|arg| match arg.as_str() {
            "--theme=cloud" => Some("cloud"),
            "--theme=stone" | "--theme=linen" => Some("stone"),
            "--theme=graphite" => Some("graphite"),
            "--theme=abyss" => Some("abyss"),
            _ => None,
        })
        .unwrap_or("graphite");
    let light = matches!(startup_theme, "cloud" | "stone");
    let (width, height) = if narrow { (720., 480.) } else { (1280., 800.) };
    let previous_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let evidence =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../测试/四主题验收/remote");
        let _ = std::fs::create_dir_all(&evidence);
        let _ = std::fs::write(evidence.join("native-panic.txt"), info.to_string());
        previous_panic_hook(info);
    }));
    let directory = tempfile::Builder::new()
        .prefix("pipit-themes-acceptance-")
        .tempdir()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime_handle = runtime.handle().clone();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("disposable acceptance fixture").unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|s| {
            s.language = if english {
                AppLanguage::En
            } else {
                AppLanguage::ZhCn
            };
            s.appearance_mode = if light {
                AppearanceMode::Light
            } else {
                AppearanceMode::Dark
            };
            if light {
                s.light_theme_id = startup_theme.into();
            } else {
                s.dark_theme_id = startup_theme.into();
            }
            s.reduce_motion = true;
        })
        .unwrap();
    let group = vault.create_group_in("验收示例", None).unwrap().meta.id;
    for (name, protocol) in [
        (
            "demo-web-01",
            ProtocolConfig::Ssh(SshHostConfig::new("web.example.invalid", 22, "demo")),
        ),
        (
            "demo-db-01",
            ProtocolConfig::Ssh(SshHostConfig::new("db.example.invalid", 22, "demo")),
        ),
        (
            "demo-console",
            ProtocolConfig::Telnet(TelnetConfig::new("console.example.invalid", 23)),
        ),
    ] {
        vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                group_id: Some(group),
                tags: vec!["lab".into()],
                protocol,
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
    }
    let targets = load_remote_targets();
    let real_target_count = targets.len();
    if !targets.is_empty() {
        let remote_group = vault.create_group_in("真实验收主机", None).unwrap().meta.id;
        for target in targets {
            let protocol = match target.protocol.as_str() {
                "SSH" => {
                    let mut config =
                        SshHostConfig::new(&target.hostname, target.port, target.username);
                    config.auth = AuthMethod::Password {
                        password: target.password,
                    };
                    ProtocolConfig::Ssh(config)
                }
                "RDP" => ProtocolConfig::Rdp(RdpConfig {
                    hostname: target.hostname.clone(),
                    port: target.port,
                    domain: None,
                    username: target.username,
                    password: Some(target.password),
                    enable_nla: true,
                    scaling_mode: DesktopScalingMode::FitToPane,
                    via_ssh_jump: None,
                    clipboard_mode: None,
                    clipboard_file_transfer: None,
                    map_cmd_clipboard_shortcuts: None,
                }),
                _ => panic!("unsupported acceptance protocol"),
            };
            vault
                .save_host(HostProfile {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: target.hostname,
                    group_id: Some(remote_group),
                    tags: vec!["验收".into()],
                    protocol,
                    notes: None,
                    appearance: Default::default(),
                })
                .unwrap();
        }
    }
    let folder = vault.save_snippet_folder("终端示例", None).unwrap().meta.id;
    let mut snippet = SnippetRecord::new("查看日志", "printf 'ready\\n'\nprintf 'done\\n'");
    snippet.folder_id = Some(folder);
    snippet.trigger = Some("logs".into());
    snippet.send_line_by_line = true;
    vault.save_snippet(snippet).unwrap();
    vault.save_note(NoteRecord {
        meta: VaultRecordMeta::new(Uuid::nil()), title: "配色验收记录".into(), folder_id: None,
        tags: vec!["示例".into()], linked_host_ids: Vec::new(),
        body_markdown: SecretText::new("## 日常检查\n\n- 检查终端颜色与选中状态\n- 检查设置图标与滚动条\n\n```shell\nprintf 'ready\\n'\n# 示例注释\n```"),
    }, None).unwrap();
    let fixture = directory.path().to_owned();
    let mut custom = ThemeRegistry::new().active().clone();
    custom.id = "acceptance-custom".into();
    custom.name = "Custom acceptance".into();
    std::fs::write(
        "/private/tmp/pipit-four-theme-custom.json",
        serde_json::to_vec_pretty(&custom).unwrap(),
    )
    .unwrap();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
            let registry = Arc::new(SessionRegistry::new());
            let snapshot = settings.snapshot();
            let theme = themes
                .write()
                .resolve_active_theme(
                    snapshot.appearance_mode,
                    &snapshot.dark_theme_id,
                    &snapshot.light_theme_id,
                    !light,
                )
                .clone();
            apply_ui_theme(
                if light { ThemeMode::Light } else { ThemeMode::Dark },
                &theme,
                cx,
            );
            SettingsWindowManager::init(
                settings.clone(),
                vault.clone(),
                themes.clone(),
                runtime_handle.clone(),
                registry.clone(),
                cx,
            );
            cx.set_global(Resources {
                _runtime: runtime,
                _directory: directory,
            });
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.bind_keys([
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("cmd-w", CloseTab, None),
                KeyBinding::new("cmd-t", NewTab, None),
                KeyBinding::new("cmd-f", ToggleSearch, None),
                KeyBinding::new("ctrl-shift-f", ToggleSearch, None),
                KeyBinding::new("cmd-alt-1", Cloud, None),
                KeyBinding::new("cmd-alt-2", Stone, None),
                KeyBinding::new("cmd-alt-3", Graphite, None),
                KeyBinding::new("cmd-alt-4", Abyss, None),
                KeyBinding::new("cmd-alt-6", WindowSize, None),
                KeyBinding::new("cmd-alt-7", Language, None),
                KeyBinding::new("cmd-,", Preferences, None),
            ]);
            macro_rules! theme_action {
                ($action:ty, $id:literal, $dark:literal) => {{
                    let settings = settings.clone();
                    cx.on_action(move |_: &$action, _| {
                        settings
                            .update(|s| {
                                s.appearance_mode = if $dark {
                                    AppearanceMode::Dark
                                } else {
                                    AppearanceMode::Light
                                };
                                if $dark {
                                    s.dark_theme_id = $id.into();
                                } else {
                                    s.light_theme_id = $id.into();
                                }
                            })
                            .unwrap();
                    });
                }};
            }
            theme_action!(Cloud, "cloud", false);
            theme_action!(Stone, "stone", false);
            theme_action!(Graphite, "graphite", true);
            theme_action!(Abyss, "abyss", true);
            let language_settings = settings.clone();
            cx.on_action(move |_: &Language, _| {
                language_settings
                    .update(|s| {
                        s.language = if s.language == AppLanguage::En {
                            AppLanguage::ZhCn
                        } else {
                            AppLanguage::En
                        };
                    })
                    .unwrap();
            });
            cx.on_action(|_: &WindowSize, cx| {
                for handle in cx.windows() {
                    let _ = handle.update(cx, |_, window, _| {
                        let narrow = window.bounds().size.width < px(800.);
                        window.resize(if narrow {
                            size(px(1280.), px(800.))
                        } else {
                            size(px(720.), px(480.))
                        });
                    });
                }
            });
            cx.on_action(|_: &Preferences, cx| {
                SettingsWindowManager::open_section(SettingsSection::General, cx)
            });
            cx.set_menus(vec![Menu {
                name: "四主题验收".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("云白 Cloud", Cloud),
                    MenuItem::action("素石 Stone", Stone),
                    MenuItem::action("石墨 Graphite", Graphite),
                    MenuItem::action("深海 Abyss", Abyss),
                    MenuItem::action("窗口尺寸", WindowSize),
                    MenuItem::action("中英文", Language),
                    MenuItem::action("偏好设置", Preferences),
                    MenuItem::action("退出验收", Quit),
                ],
            }]);
            let mut options = TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(width), px(height)),
                cx,
            )));
            options.window_min_size = Some(size(px(720.), px(480.)));
            if let Some(titlebar) = &mut options.titlebar {
                titlebar.title = Some("Pipit Term · Four Themes Acceptance".into());
            }
            gpui_kit::open_window(options, cx, |window, cx| {
                eprintln!(
                    "THEMES_ACCEPTANCE_READY scale={} fixture={}",
                    window.scale_factor(),
                    fixture.display()
                );
            let evidence = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../测试/四主题验收/native");
            std::fs::create_dir_all(&evidence).unwrap();
            std::fs::write(evidence.join("window-info.json"), serde_json::to_vec_pretty(&serde_json::json!({
                "scale_factor": window.scale_factor(), "fixture": fixture,
                "requested_width": width, "requested_height": height,
                "width": f32::from(window.bounds().size.width), "height": f32::from(window.bounds().size.height),
                "startup_theme": startup_theme, "language": if english { "en" } else { "zh-CN" },
                "view": "pipit_ui::AppShell", "preferences": "pipit_ui::SettingsWindow",
                "real_target_count": real_target_count, "remote_hosts": if real_target_count > 0 { "user-provided acceptance hosts and disposable .invalid fixtures" } else { "disposable .invalid fixtures" }
            })).unwrap()).unwrap();
                cx.new(|cx| {
                    AppShell::new(
                        registry,
                        vault,
                        settings,
                        themes,
                        runtime_handle,
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
            if preferences {
                SettingsWindowManager::open_section(SettingsSection::General, cx);
                if narrow {
                    for handle in cx.windows() {
                        let _ = handle.update(cx, |_, window, _| {
                            window.resize(size(px(width), px(height)));
                        });
                    }
                }
            }
            cx.activate(true);
        });
}
