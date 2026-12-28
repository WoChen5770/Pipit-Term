//! Native AppShell acceptance with a disposable 28-host/9-group Vault.
//! No production fixture switch, real credentials, remote login, or fake telemetry.
//! --capture=<directory> captures actual native GPU frames and exits.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::test::{TestQueryExt, TestWindowExt};
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, AppearanceMode, DesktopScalingMode, HostAppearance, HostOs, HostProfile,
    HostsViewMode, ProtocolConfig, ProxyJumpSpec, RdpConfig, SessionRegistry, SettingsStore,
    SidebarMode, SshHostConfig, VaultRecordMeta,
};
use pipit_ui::{AppShell, Quit, SettingsWindowManager, ThemeRegistry, apply_ui_theme};
use pipit_vault::VaultService;
use uuid::Uuid;

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}

fn visible_host_count(window: &Window, cards: bool) -> usize {
    let prefix = if cards { "home-card-" } else { "home-row-" };
    window
        .elements()
        .into_iter()
        .filter(|element| {
            let Some(ElementId::Name(name)) = element.path().last() else {
                return false;
            };
            name.strip_prefix(prefix)
                .is_some_and(|suffix| Uuid::parse_str(suffix).is_ok())
        })
        .count()
}

fn reveal(window: &mut Window, target: SharedString, cx: &mut App) {
    for _ in 0..40 {
        window.render_frame(cx);
        let bounds = window.find(target.clone()).bounds();
        let clip = window.find("home-gallery-scroll").bounds();
        let center = bounds.center();
        if center.y >= clip.top() && center.y < clip.bottom() {
            return;
        }
        let delta = (f32::from(clip.center().y) - f32::from(center.y))
            .clamp(-f32::from(clip.size.height), f32::from(clip.size.height));
        window.scroll(
            "home-gallery-scroll",
            ScrollDelta::Pixels(point(px(0.0), px(delta))),
            cx,
        );
    }
    panic!("cannot reveal native acceptance target {target}");
}

fn click_content(window: &mut Window, target: SharedString, cx: &mut App) {
    reveal(window, target.clone(), cx);
    window.click(target, cx);
    window.render_frame(cx);
}

fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let english = arguments.iter().any(|argument| argument == "--en");
    let icon_rail = arguments.iter().any(|argument| argument == "--icon-rail");
    let short_addresses = arguments
        .iter()
        .any(|argument| argument == "--short-addresses");
    let extended = arguments.iter().any(|argument| argument == "--extended");
    let capture = arguments
        .iter()
        .find_map(|argument| argument.strip_prefix("--capture="))
        .map(PathBuf::from);
    let directory = tempfile::Builder::new()
        .prefix("pipit-host-inventory-acceptance-")
        .tempdir()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime_handle = runtime.handle().clone();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault
        .initialize("disposable native acceptance fixture")
        .unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = if english {
                AppLanguage::En
            } else {
                AppLanguage::ZhCn
            };
            settings.reduce_motion = true;
            settings.appearance_mode = AppearanceMode::Light;
            settings.light_theme_id = "cloud".into();
            settings.hosts_view_mode = HostsViewMode::CompactList;
            settings.default_shell = "/bin/sh".into();
            if icon_rail {
                settings.sidebar_mode = SidebarMode::IconRail;
            }
        })
        .unwrap();
    let mut groups = HashMap::new();
    for (key, name, parent) in [
        ("prod", "生产环境", None),
        ("web", "应用服务", Some("prod")),
        ("data", "数据服务", Some("prod")),
        ("replicas", "只读副本", Some("data")),
        ("dev", "开发测试", None),
        ("build", "构建节点", Some("dev")),
        ("lab", "家庭实验室", None),
        ("edge", "海外节点", None),
        ("desk", "远程桌面", None),
    ] {
        let parent = parent.map(|parent| groups[parent]);
        groups.insert(key, vault.create_group_in(name, parent).unwrap().meta.id);
    }
    let mut host_ids = Vec::new();
    for (index, (group, name, system, tag)) in [
        ("", "未分组 · 本地测试", HostOs::Debian, "内网"),
        ("", "Mac mini · 工作室", HostOs::MacOs, "内网"),
        ("", "Windows 11 Pro", HostOs::Windows, "办公"),
        ("prod", "API 网关 · 上海", HostOs::Ubuntu, "网关"),
        ("web", "Web Server 01", HostOs::Debian, "Web"),
        ("web", "Web Server 02", HostOs::Debian, "Web"),
        ("data", "PostgreSQL 主库", HostOs::Ubuntu, "数据库"),
        ("data", "Redis 缓存", HostOs::Alpine, "数据库"),
        ("prod", "日志与监控", HostOs::CentOs, "监控"),
        ("prod", "运维堡垒机", HostOs::Debian, "网关"),
        ("web", "订单服务", HostOs::Ubuntu, "Web"),
        ("replicas", "PostgreSQL 只读 01", HostOs::Debian, "数据库"),
        ("replicas", "PostgreSQL 只读 02", HostOs::Debian, "数据库"),
        ("dev", "开发机 · 深圳", HostOs::Ubuntu, "开发"),
        ("build", "CI 构建节点", HostOs::Debian, "开发"),
        ("dev", "测试数据库", HostOs::CentOs, "数据库"),
        ("dev", "Staging · 预发布", HostOs::Ubuntu, "Web"),
        ("build", "Mac Studio", HostOs::MacOs, "开发"),
        ("lab", "OpenWrt 主路由", HostOs::Linux, "网关"),
        ("lab", "Proxmox VE", HostOs::Debian, "内网"),
        ("lab", "家庭 NAS", HostOs::Linux, "存储"),
        ("lab", "Home Assistant", HostOs::Alpine, "内网"),
        ("edge", "新加坡 · SG-01", HostOs::Ubuntu, "网关"),
        ("edge", "东京 · JP-01", HostOs::Debian, "Web"),
        ("edge", "法兰克福 · DE-01", HostOs::Debian, "Web"),
        ("desk", "设计工作站", HostOs::Windows, "办公"),
        ("desk", "财务专用机", HostOs::Windows, "办公"),
        ("desk", "Windows Server 2022", HostOs::Windows, "办公"),
    ]
    .into_iter()
    .enumerate()
    {
        let hostname = if short_addresses {
            format!("h{index:02}.invalid")
        } else {
            format!("host-{index:02}.acceptance.invalid")
        };
        let protocol = if system == HostOs::Windows {
            ProtocolConfig::Rdp(RdpConfig {
                hostname,
                port: 3389,
                domain: None,
                username: "fixture".into(),
                password: None,
                enable_nla: true,
                scaling_mode: DesktopScalingMode::FitToPane,
                via_ssh_jump: Some(Uuid::nil()),
                clipboard_mode: None,
                clipboard_file_transfer: None,
                map_cmd_clipboard_shortcuts: None,
            })
        } else {
            let mut ssh = SshHostConfig::new(hostname, 22, "fixture");
            // The missing test jump prevents any direct RTT or SSH network dial.
            ssh.proxy_jump.push(ProxyJumpSpec::HostId(Uuid::nil()));
            ProtocolConfig::Ssh(ssh)
        };
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                group_id: groups.get(group).copied(),
                tags: vec![tag.into()],
                protocol,
                notes: None,
                appearance: HostAppearance {
                    icon: Some(system),
                    ..Default::default()
                },
            })
            .unwrap();
        host_ids.push(host.meta.id);
        settings
            .update(|settings| {
                settings.detected_host_os.insert(host.meta.id, system);
            })
            .unwrap();
    }
    assert_eq!(vault.list_hosts().unwrap().len(), 28);
    assert_eq!(vault.list_groups().unwrap().len(), 9);
    gpui_kit::application()
        .with_assets(pipit_ui::CrispIconAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            pipit_ui::register_terminal_fonts(cx);
            let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
            let theme = themes.write().resolve_active_theme(
                AppearanceMode::Light, "graphite", "cloud", false,
            ).clone();
            apply_ui_theme(ThemeMode::Light, &theme, cx);
            let registry = Arc::new(SessionRegistry::new());
            let acceptance_registry = registry.clone();
            let acceptance_vault = vault.clone();
            SettingsWindowManager::init(
                settings.clone(), vault.clone(), themes.clone(),
                runtime_handle.clone(), registry.clone(), cx,
            );
            cx.set_global(Resources { _runtime: runtime, _directory: directory });
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
            let mut options = TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None, size(px(1280.0), px(820.0)), cx,
            )));
            options.window_min_size = Some(size(px(720.0), px(480.0)));
            if let Some(titlebar) = options.titlebar.as_mut() {
                titlebar.title = Some("Pipit Term · Host Inventory Acceptance".into());
            }
            let (handle, shell) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| AppShell::new(
                    registry, vault, settings.clone(), themes, runtime_handle, window, cx,
                ))
            }).unwrap();
            cx.activate(true);
            eprintln!("HOST_INVENTORY_ACCEPTANCE_READY");
            if let Some(capture) = capture {
                std::fs::create_dir_all(&capture).unwrap();
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    for theme in ["cloud", "stone", "graphite", "abyss"] {
                        settings.update(|settings| {
                            settings.appearance_mode = if matches!(theme, "cloud" | "stone" | "linen") {
                                AppearanceMode::Light
                            } else { AppearanceMode::Dark };
                            if matches!(theme, "cloud" | "stone" | "linen") {
                                settings.light_theme_id = theme.into();
                            } else { settings.dark_theme_id = theme.into(); }
                            settings.language = if english { AppLanguage::En } else { AppLanguage::ZhCn };
                            settings.hosts_view_mode = HostsViewMode::CompactList;
                        }).unwrap();
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click("home-src-all", cx);
                            window.render_frame(cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.render_to_image().unwrap().save(capture.join(format!("{theme}-all-list.png"))).unwrap();
                            window.click(SharedString::from(format!("home-src-group-{}", groups["prod"])), cx);
                            window.click("home-mode-grid", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.render_to_image().unwrap().save(capture.join(format!("{theme}-production-cards.png"))).unwrap();
                            window.scroll("home-gallery-scroll", ScrollDelta::Pixels(point(px(0.0), px(-650.0))), cx);
                            window.render_frame(cx);
                            window.render_to_image().unwrap().save(capture.join(format!("{theme}-third-level-cards.png"))).unwrap();
                        }).unwrap());
                    }
                    cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                        window.resize(size(px(720.0), px(480.0)));
                        window.render_frame(cx);
                        window.click("home-src-all", cx);
                        window.click("home-mode-list", cx);
                    }).unwrap());
                    settings.update(|settings| settings.language = AppLanguage::En).unwrap();
                    cx.background_executor().timer(Duration::from_millis(120)).await;
                    cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.render_to_image().unwrap().save(capture.join("abyss-narrow-en-list.png")).unwrap();
                        std::fs::write(capture.join("capture-info.json"), serde_json::to_vec_pretty(&serde_json::json!({
                            "renderer":"native gpui-kit AppShell / Metal", "scale":window.scale_factor(),
                            "normal_size":[1280,820], "narrow_size":[720,480],
                            "normal_language":if english { "en" } else { "zh-CN" },
                            "sidebar":if icon_rail { "icon-rail" } else { "expanded" },
                            "addresses":if short_addresses { "short .invalid" } else { "long .invalid" },
                            "hosts":host_ids, "groups":groups, "credentials":"none", "telemetry":"real no-sample / via jump states",
                        })).unwrap()).unwrap();
                    }).unwrap());
                    if extended {
                        settings.update(|settings| {
                            settings.language = if english { AppLanguage::En } else { AppLanguage::ZhCn };
                            settings.appearance_mode = AppearanceMode::Light;
                            settings.light_theme_id = "cloud".into();
                            settings.hosts_view_mode = HostsViewMode::CompactList;
                        }).unwrap();
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, _cx| {
                            window.resize(size(px(1280.0), px(820.0)));
                        }).unwrap());
                        // Native window resize and popup dismissal are delivered by the
                        // platform event loop; each dependent action uses a new transaction.
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(window.viewport_size(), size(px(1280.0), px(820.0)));
                            window.click("home-src-all", cx);
                            window.render_frame(cx);
                            assert_eq!(visible_host_count(window, false), 28);
                            assert_eq!(window.find("home-title-count").label(), Some("28"));
                            for (key, expected) in [("prod", 10), ("data", 4), ("replicas", 2)] {
                                window.click(SharedString::from(format!("home-src-group-{}", groups[key])), cx);
                                window.render_frame(cx);
                                assert_eq!(visible_host_count(window, false), expected);
                                window.render_to_image().unwrap().save(capture.join(format!("scope-{key}-list.png"))).unwrap();
                            }
                            window.click(SharedString::from(format!("home-breadcrumb-{}", groups["data"])), cx);
                            window.click("home-mode-grid", cx);
                            window.render_frame(cx);
                            assert_eq!(visible_host_count(window, true), 4);
                            window.render_to_image().unwrap().save(capture.join("scope-data-cards.png")).unwrap();
                            window.click("home-src-all", cx);
                            window.click("home-mode-list", cx);
                            for (key, count) in [("replicas", 2), ("data", 4), ("prod", 10), ("data", 6)] {
                                click_content(window, format!("home-folder-select-{}", groups[key]).into(), cx);
                                assert!(window.find("inventory-move-to-group").label().unwrap().ends_with(&format!("({count})")));
                                window.render_to_image().unwrap().save(capture.join(format!("selection-{count}-list.png"))).unwrap();
                            }
                            window.click("home-mode-grid", cx);
                            window.render_frame(cx);
                            assert!(window.find("inventory-move-to-group").label().unwrap().ends_with("(6)"));
                            window.click("home-mode-list", cx);
                            window.click("inventory-clear-selection", cx);
                            for (key, count) in [("data", 24), ("prod", 18), ("prod", 24), ("data", 28)] {
                                click_content(window, format!("home-folder-{}", groups[key]).into(), cx);
                                assert_eq!(visible_host_count(window, false), count);
                                assert_eq!(window.find("home-title-count").label(), Some("28"));
                            }
                            window.click("home-toggle-groups", cx);
                            assert_eq!(visible_host_count(window, false), 3);
                            window.render_to_image().unwrap().save(capture.join("fold-all-list.png")).unwrap();
                            window.click("home-toggle-groups", cx);
                            assert_eq!(visible_host_count(window, false), 28);
                            window.click(SharedString::from(format!("home-nav-toggle-{}", groups["prod"])), cx);
                            assert_eq!(visible_host_count(window, false), 28);
                            assert!(window.try_find(SharedString::from(format!("home-src-group-{}", groups["replicas"]))).is_none());
                            window.render_to_image().unwrap().save(capture.join("navigation-fold-independent.png")).unwrap();
                            window.click(SharedString::from(format!("home-nav-toggle-{}", groups["prod"])), cx);
                            click_content(window, format!("home-folder-{}", groups["data"]).into(), cx);
                            let input = window.find_all_by_role(Role::TextInput)[0].path().last().unwrap().clone();
                            window.click(input.clone(), cx);
                            window.input("只读副本", cx);
                            window.render_frame(cx);
                            assert_eq!(visible_host_count(window, false), 2);
                            assert_eq!(window.find("home-title-count").label(), Some("2"));
                            window.render_to_image().unwrap().save(capture.join("search-replicas-temporary-expansion.png")).unwrap();
                            window.click(input, cx);
                            window.press("cmd-a", cx);
                            window.press("backspace", cx);
                            assert_eq!(visible_host_count(window, false), 24);
                            click_content(window, format!("home-folder-{}", groups["data"]).into(), cx);
                            window.click("inventory-protocol-filter", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            for _ in 0..6 { window.press("down", cx); }
                            window.press("enter", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(visible_host_count(window, false), 4);
                            assert!(!window.elements().iter().any(|element| matches!(element.path().last(), Some(ElementId::Name(name)) if name.starts_with("host-sftp-"))));
                            window.render_to_image().unwrap().save(capture.join("rdp-no-system-metrics.png")).unwrap();
                            window.click("inventory-tag-filter", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            for _ in 0..2 { window.press("down", cx); }
                            window.press("enter", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(visible_host_count(window, false), 0);
                            assert!(window.find("home-clear-filter").visible());
                            window.render_to_image().unwrap().save(capture.join("no-matches-intersection.png")).unwrap();
                            window.click("home-clear-filter", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.render_to_image().unwrap().save(capture.join("after-clear-filters.png")).unwrap();
                            std::fs::write(capture.join("after-clear-filters.json"), serde_json::to_vec_pretty(&serde_json::json!({
                                "count":window.find("home-title-count").label(),
                                "protocol":window.find("inventory-protocol-filter").label(),
                                "tag":window.find("inventory-tag-filter").label(),
                                "hosts":window.elements().into_iter().filter_map(|element| {
                                    let Some(ElementId::Name(name))=element.path().last() else { return None; };
                                    name.strip_prefix("home-row-").and_then(|id| Uuid::parse_str(id).ok())
                                }).collect::<Vec<_>>()
                            })).unwrap()).unwrap();
                            assert_eq!(visible_host_count(window, false), 28);
                            window.click(SharedString::from(format!("home-src-group-{}", groups["prod"])), cx);
                            let direct_heading: SharedString = format!("home-direct-heading-{}", groups["prod"]).into();
                            reveal(window, direct_heading.clone(), cx);
                            window.hover(direct_heading, cx);
                            window.render_frame(cx);
                            click_content(window, format!("home-direct-select-{}", groups["prod"]).into(), cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert!(window.find("inventory-move-to-group").label().unwrap().ends_with("(3)"));
                            window.click("inventory-move-to-group", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.render_to_image().unwrap().save(capture.join("direct-move-menu.png")).unwrap();
                            assert!(window.try_find("popup-menu").is_some(), "native direct selection must open the move-to-group menu");
                            assert!(window.try_find("batch-host-apply").is_none());
                            window.press("escape", cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click("inventory-clear-selection", cx);
                            window.click(SharedString::from(format!("home-src-group-{}", groups["data"])), cx);
                            window.click("home-mode-grid", cx);
                            click_content(window, format!("host-telemetry-action-{}", host_ids[6]).into(), cx);
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert!(acceptance_registry.is_empty(), "sampling must not open an authentication session");
                            window.render_to_image().unwrap().save(capture.join("manual-sampling-auth-boundary.png")).unwrap();
                            shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
                        }).unwrap());
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        let owned_session = acceptance_registry.list()[0].id;
                        cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click("tab-pinned-home", cx);
                            window.click("home-mode-list", cx);
                            window.click("home-mode-grid", cx);
                            window.render_frame(cx);
                            assert_eq!(acceptance_registry.len(), 1);
                            assert_eq!(acceptance_registry.list()[0].id, owned_session);
                            window.render_to_image().unwrap().save(capture.join("owned-session-returned-to-inventory.png")).unwrap();
                            window.click("rail-recent", cx);
                            window.render_frame(cx);
                            assert!(window.find("recent-page").visible());
                            assert_eq!(acceptance_registry.len(), 1);
                            window.render_to_image().unwrap().save(capture.join("recent-native-timeline.png")).unwrap();
                            window.click("rail-hosts", cx);
                            window.render_frame(cx);
                            window.click("home-src-all", cx);
                            window.click(SharedString::from(format!("home-src-group-{}", groups["prod"])), cx);
                            window.render_frame(cx);
                            let direct_heading: SharedString = format!("home-direct-heading-{}", groups["prod"]).into();
                            reveal(window, direct_heading.clone(), cx);
                            window.hover(direct_heading, cx);
                            window.render_frame(cx);
                            click_content(window, format!("home-direct-select-{}", groups["prod"]).into(), cx);
                            click_content(window, format!("host-more-{}", host_ids[3]).into(), cx);
                            acceptance_vault.lock();
                            window.render_frame(cx);
                            assert!(window.find("home-vault-form").visible());
                            assert!(window.try_find("home-title-count").is_none());
                            assert!(window.try_find("inventory-move-to-group").is_none());
                            assert!(window.try_find("ctx-host-edit").is_none());
                            assert_eq!(visible_host_count(window, true), 0);
                            assert_eq!(acceptance_registry.list()[0].id, owned_session);
                            window.render_to_image().unwrap().save(capture.join("locked-transition-no-inventory.png")).unwrap();
                            std::fs::write(capture.join("native-scenarios.json"), serde_json::to_vec_pretty(&serde_json::json!({
                                "native_window":true,"counts":[28,10,4,2],"selection":[2,4,10,6],
                                "folded_visible":[24,18,24,28,3,28],"search":2,"rdp":4,
                                "filter_intersection":0,"scope_and_navigation_independent":true,
                                "sampling_authentication_sessions":0,"owned_local_pty":owned_session,
                                "lock_current_frame_has_no_inventory_or_menu":true,
                                "system_ime":"not exercised by the program; requires OS interaction",
                            })).unwrap()).unwrap();
                        }).unwrap());
                    }
                    eprintln!("HOST_INVENTORY_NATIVE_CAPTURE_COMPLETE {}", capture.display());
                    cx.update(|cx| cx.quit());
                }).detach();
            }
        });
}
