use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use gpui_kit::test::{ClickOptions, TestEventExt, TestWindowExt};
use gpui_kit::{
    AppContext, Bounds, MouseButton, Role, ScrollDelta, SharedString, TestAppContext, Window,
    WindowBounds, WindowOptions, point, px, size,
};
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, DesktopScalingMode, HostAppearance, HostColor, HostOs, HostProfile, HostsViewMode,
    ProtocolConfig, RdpConfig, RgbColor, SessionDestination, SessionRegistry, SessionState,
    SettingsStore, SshHostConfig, TelnetConfig, VaultRecordMeta,
};
use pipit_ui::{AppShell, ThemeRegistry};
use pipit_vault::VaultService;
use uuid::Uuid;

#[path = "support/hosts_inventory.rs"]
mod hosts_inventory;
use hosts_inventory::{
    CARD_HEIGHT, CheckState, GROUP_KEYS, InventoryFixture, InventoryHarness, LIST_HEIGHT,
    METRIC_WIDTHS, MODES, TOP_LEVEL, assert_batch, assert_check, assert_count, assert_selected,
    click_content, click_diagnostics, click_nav, host_id, id, rendered_groups, rendered_hosts,
    reveal, set_query, set_theme,
};

#[gpui_kit::test]
fn host_color_uses_protocol_badge_without_address_line(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let mut fixture = InventoryFixture::empty(true);
        for (name, color) in [
            ("Colored host", HostColor::Custom(RgbColor::new(17, 34, 51))),
            ("Theme host", HostColor::Theme),
            ("Default host", HostColor::None),
        ] {
            let host = fixture
                .vault
                .save_host(HostProfile {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: name.into(),
                    group_id: None,
                    tags: vec!["prod".into()],
                    protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.1", 22, "root")),
                    notes: None,
                    appearance: HostAppearance {
                        color,
                        ..Default::default()
                    },
                })
                .unwrap();
            fixture.hosts.push(host);
        }
        let harness = InventoryHarness::open(cx, fixture, mode, 1600.0, 900.0);
        harness.update(cx, |fixture, _, window, _| {
            let colored = fixture.host(0);
            let themed = fixture.host(1);
            let default = fixture.host(2);
            let host = window.find(host_id(mode, colored)).bounds();
            assert!(window.try_find(id("host-address-color", colored)).is_none());
            assert!(window.find(id("host-protocol", colored)).visible());
            assert!(window.try_find(id("host-color-jewel", colored)).is_none());
            assert!(window.try_find(id("host-color-jewel", themed)).is_none());
            assert!(window.try_find(id("host-color-jewel", default)).is_none());
            let (colored_tint, absent_tint) = if mode == HostsViewMode::CompactList {
                ("host-row-wash", "host-card-bloom")
            } else {
                ("host-card-bloom", "host-row-wash")
            };
            assert!(window.find(id(colored_tint, colored)).visible());
            assert!(window.find(id(colored_tint, themed)).visible());
            if mode == HostsViewMode::CompactList {
                let tint = window.find(id(colored_tint, colored)).bounds();
                assert!(tint.origin.x > host.origin.x);
                assert!(tint.origin.y > host.origin.y);
                assert!(tint.bottom() < host.bottom());
            }
            assert!(window.try_find(id(absent_tint, colored)).is_none());
            assert!(window.try_find(id(absent_tint, themed)).is_none());
            assert!(window.try_find(id(colored_tint, default)).is_none());
            assert_eq!(
                host.size.height,
                px(if mode == HostsViewMode::CompactList {
                    LIST_HEIGHT
                } else {
                    CARD_HEIGHT
                })
            );
            assert!(window.try_find(id("host-address-color", default)).is_none());
            assert!(window.find(id("host-os-icon", colored)).visible());
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn address_copy_only_hits_text_and_restarts_toast_timeout(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let mut fixture = InventoryFixture::empty(true);
        let mut config = SshHostConfig::new("192.168.123.5", 22, "root");
        config
            .proxy_jump
            .push(pipit_core::ProxyJumpSpec::HostId(Uuid::nil()));
        let host = fixture
            .vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "192.168.123.5".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(config),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let uuid = host.meta.id;
        fixture.hosts.push(host);
        let harness = InventoryHarness::open(cx, fixture, mode, 1600.0, 900.0);
        harness.update(cx, |_, _, window, cx| {
            assert_eq!(
                window.find(host_id(mode, uuid)).label(),
                Some("192.168.123.5")
            );
            let address = window.find(id("host-copy-address", uuid)).bounds();
            let line = window.find(id("host-address-line", uuid)).bounds();
            assert!(
                address.right() + px(8.0) < line.right(),
                "address hit area must leave the trailing whitespace: {address:?}, {line:?}"
            );
            assert!(
                window
                    .try_find(id("host-copy-name", uuid))
                    .is_some_and(|name| name.visible()),
                "a name that matches the address must still be displayed"
            );
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unchanged".into()));
            let offset = point(line.size.width - px(2.0), line.size.height / 2.0);
            window.click_at(id("host-address-line", uuid), offset, cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("unchanged".into())
            );
            assert!(window.try_find("pipit-toast").is_none());
        });
        harness.settle(cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        harness.settle(cx);
        harness.update(cx, |_, _, window, cx| {
            assert!(window.try_find("host-copy-tooltip").is_none());
            window.hover(id("host-copy-address", uuid), cx);
        });
        harness.settle(cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        harness.settle(cx);
        harness.update(cx, |_, _, window, cx| {
            assert_eq!(
                window.find("host-copy-tooltip").label(),
                Some("192.168.123.5 · Copy Address")
            );
            let line = window.find(id("host-address-line", uuid)).bounds();
            window.pointer_move(point(line.right() - px(2.0), line.center().y), None, cx);
        });
        harness.settle(cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(window.try_find("host-copy-tooltip").is_none());
        });
        harness.click(cx, id("host-copy-address", uuid));
        harness.update(cx, |_, _, window, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("192.168.123.5".into())
            );
            assert!(window.find("pipit-toast").visible());
        });
        cx.executor().advance_clock(Duration::from_millis(1500));
        harness.settle(cx);
        harness.click(cx, id("host-copy-address", uuid));
        cx.executor().advance_clock(Duration::from_millis(700));
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(
                window.find("pipit-toast").visible(),
                "the old timeout must not close the new toast"
            );
        });
        cx.executor().advance_clock(Duration::from_millis(1400));
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(
                window.try_find("pipit-toast").is_none(),
                "the toast must close after two seconds"
            );
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn hosts_inventory_filters_and_sort_headers(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = AppLanguage::En;
            settings.hosts_view_mode = HostsViewMode::CompactList;
            settings.reduce_motion = true;
        })
        .unwrap();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("test password").unwrap();
    let add_host = |name: &str, protocol, tag: &str| {
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                group_id: None,
                tags: vec![tag.into()],
                protocol,
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        SharedString::from(format!("home-row-{}", host.meta.id))
    };
    let ssh = |address| ProtocolConfig::Ssh(SshHostConfig::new(address, 22, "test"));
    let high = add_host("Alpha", ssh("127.0.0.10"), "prod");
    let low = add_host(
        "Zulu",
        ProtocolConfig::Telnet(TelnetConfig::new("127.0.0.2", 23)),
        "dev",
    );
    let ipv6 = add_host("Delta", ssh("[::1]"), "dev");
    let hostname = add_host("Bravo", ssh("localhost"), "prod");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (handle, _) = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(1200.0), px(720.0)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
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
    let assert_order = |window: &Window, rows: [&SharedString; 4]| {
        let tops = rows.map(|row| window.find(row.clone()).bounds().top());
        assert!(tops.windows(2).all(|pair| pair[0] < pair[1]));
    };
    let choose_item = |cx: &mut TestAppContext, item: usize| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("popup-menu").visible());
            for _ in 0..=item {
                window.press("down", cx);
            }
            window.press("enter", cx);
        })
        .unwrap();
    };
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("inventory-connected-filter").is_none());
        assert!(window.try_find("home-sort-menu").is_none());
        assert_order(window, [&high, &hostname, &ipv6, &low]);
        assert_eq!(window.find("home-sort-address").label(), Some("Address"));
        assert_eq!(window.find("home-sort-metric-0").label(), Some("RTT"));
        assert!(window.find("home-sort-name").role().is_none());
        assert!(window.find("home-sort-metric-1").role().is_none());

        window.click("home-sort-address", cx);
        assert_order(window, [&low, &high, &ipv6, &hostname]);
        assert_eq!(
            window.find("home-sort-address").label(),
            Some("Address · ascending")
        );
        window.click("home-sort-address", cx);
        assert_order(window, [&ipv6, &high, &low, &hostname]);
        assert_eq!(
            window.find("home-sort-address").label(),
            Some("Address · descending")
        );
        window.click("home-sort-address", cx);
        assert_order(window, [&high, &hostname, &ipv6, &low]);
        assert_eq!(window.find("home-sort-address").label(), Some("Address"));

        window.click("home-sort-name", cx);
        assert_order(window, [&high, &hostname, &ipv6, &low]);
        window.click("home-sort-metric-1", cx);
        assert_order(window, [&high, &hostname, &ipv6, &low]);

        window.click("home-sort-metric-0", cx);
        assert_eq!(
            window.find("home-sort-metric-0").label(),
            Some("RTT · ascending")
        );
        window.click("home-sort-metric-0", cx);
        assert_eq!(
            window.find("home-sort-metric-0").label(),
            Some("RTT · descending")
        );
        window.click("home-sort-metric-0", cx);
        assert_eq!(window.find("home-sort-metric-0").label(), Some("RTT"));
        assert_order(window, [&high, &hostname, &ipv6, &low]);

        window.click("inventory-protocol-filter", cx);
        assert!(window.find("popup-menu").visible());
        assert!(window.find(high.clone()).visible());
    })
    .unwrap();
    choose_item(cx, 4); // Telnet (after All Protocols, SSH, ADB, Serial)

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("popup-menu").is_none());
        assert!(window.try_find(high.clone()).is_none());
        assert!(window.find(low.clone()).visible());
        window.click("inventory-tag-filter", cx);
    })
    .unwrap();
    choose_item(cx, 2); // prod

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(low.clone()).is_none());
        assert!(window.find("home-empty-state").visible());
        window.click("inventory-protocol-filter", cx);
    })
    .unwrap();
    choose_item(cx, 0); // All Protocols

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(high.clone()).visible());
        assert!(window.try_find(low.clone()).is_none());
        window.click("inventory-tag-filter", cx);
    })
    .unwrap();
    choose_item(cx, 0); // All Tags

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("popup-menu").is_none());
        assert_order(window, [&high, &hostname, &ipv6, &low]);
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn nested_groups_and_compact_host_rows(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("test password").unwrap();
    let parent = vault.create_group_in("Company", None).unwrap();
    let child = vault
        .create_group_in("Operations", Some(parent.meta.id))
        .unwrap();
    let host = vault
        .save_host(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Debian server".into(),
            group_id: Some(child.meta.id),
            tags: vec!["Production".into()],
            protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.10", 22, "root")),
            notes: None,
            appearance: HostAppearance::default(),
        })
        .unwrap();
    let windows_host = vault
        .save_host(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Windows desktop".into(),
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Rdp(RdpConfig {
                hostname: "192.0.2.11".into(),
                port: 3389,
                domain: None,
                username: "admin".into(),
                password: None,
                enable_nla: true,
                scaling_mode: DesktopScalingMode::FitToPane,
                via_ssh_jump: None,
                clipboard_mode: None,
                clipboard_file_transfer: None,
                map_cmd_clipboard_shortcuts: None,
            }),
            notes: None,
            appearance: HostAppearance {
                color: HostColor::None,
                icon: Some(HostOs::Windows),
            },
        })
        .unwrap();
    settings
        .update(|settings| {
            settings.language = AppLanguage::ZhCn;
            settings.hosts_view_mode = HostsViewMode::CompactList;
            settings.reduce_motion = true;
            settings
                .detected_host_os
                .insert(host.meta.id, HostOs::Debian);
            settings
                .detected_host_os
                .insert(windows_host.meta.id, HostOs::Linux);
        })
        .unwrap();
    // Keep background probes dormant while the GPUI test scheduler drives layout.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (handle, _) = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(1400.0), px(800.0)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault.clone(),
                        settings,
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
    let id = host.meta.id;
    let element = |name: &str| SharedString::from(format!("{name}-{id}"));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find(element("host-os-icon")).label(), Some("Debian"));
        assert_eq!(
            window
                .find(SharedString::from(format!(
                    "host-os-icon-{}",
                    windows_host.meta.id
                )))
                .label(),
            Some("Windows")
        );
        let protocol = window.find(element("host-protocol")).bounds();
        let name = window.find(element("host-copy-name")).bounds();
        let address = window.find(element("host-copy-address")).bounds();
        assert!(name.right() <= protocol.left());
        assert!(protocol.right() <= address.left());
        for sibling in [name, protocol] {
            assert!((sibling.center().y - address.center().y).abs() <= px(1.0));
        }

        let cpu = window.find("home-sort-metric-1").bounds();
        let memory = window.find("home-sort-metric-2").bounds();
        let rtt = window.find("home-sort-metric-0").bounds();
        let network = window.find("home-sort-metric-5").bounds();
        let row = window.find(element("home-row")).bounds();
        assert!(address.right() <= rtt.left());
        assert!(network.right() - rtt.left() <= px(356.0));
        let actions = window.find(element("host-actions")).bounds();
        let header = window.find("home-list-header").bounds();
        assert_eq!(actions.size.width, px(100.0));
        assert_eq!(row.right() - actions.right(), px(14.0));
        assert_eq!(header.right() - network.right(), px(100.0 + 14.0 + 8.0));
        assert!((actions.left() - network.right() - px(8.0)).abs() <= px(1.0));
        let action = window.find(element("host-telemetry-action"));
        assert_eq!(action.label(), Some("获取指标"));
        assert!(action.bounds().left() >= cpu.left());
        assert!(action.bounds().right() <= memory.right());

        let parent_nav = SharedString::from(format!("home-src-group-{}", parent.meta.id));
        let child_nav = SharedString::from(format!("home-src-group-{}", child.meta.id));
        let nav_toggle = SharedString::from(format!("home-nav-toggle-{}", parent.meta.id));
        assert!(
            window.find(child_nav.clone()).bounds().left()
                - window.find(parent_nav).bounds().left()
                >= px(16.0)
        );
        let parent_folder = SharedString::from(format!("home-folder-{}", parent.meta.id));
        let child_folder = SharedString::from(format!("home-folder-{}", child.meta.id));
        let parent_heading = window.find(parent_folder.clone()).bounds();
        let child_heading = window.find(child_folder.clone()).bounds();
        // Full-width disclosure buttons retain the shared checkbox track;
        // their caption content carries the tree indentation.
        assert_eq!(child_heading.left(), parent_heading.left());
        let parent_count = window
            .find(hosts_inventory::id("home-folder-count", parent.meta.id))
            .bounds();
        let child_count = window
            .find(hosts_inventory::id("home-folder-count", child.meta.id))
            .bounds();
        assert!(child_count.left() - parent_count.left() >= px(16.0));
        assert_eq!(
            window
                .find(hosts_inventory::id("home-folder-select", child.meta.id))
                .bounds()
                .center()
                .x,
            window
                .find(hosts_inventory::id("home-folder-select", parent.meta.id))
                .bounds()
                .center()
                .x
        );
        let parent_select = hosts_inventory::id("home-folder-select", parent.meta.id);
        assert!(!window.find(parent_select.clone()).visible());
        window.hover(
            hosts_inventory::id("home-folder-heading", parent.meta.id),
            cx,
        );
        window.render_frame(cx);
        assert!(window.find(parent_select.clone()).visible());
        window.pointer_move(point(px(2.0), px(2.0)), None, cx);
        window.render_frame(cx);
        assert!(!window.find(parent_select).visible());
        let parent_container = window
            .find(hosts_inventory::id("home-folder-heading", parent.meta.id))
            .bounds();
        let child_container = window
            .find(hosts_inventory::id("home-folder-heading", child.meta.id))
            .bounds();
        assert_eq!(parent_container.size.height, px(36.0));
        assert_eq!(child_container.size.height, px(36.0));
        assert!(child_container.top() >= parent_container.bottom());

        window.click(nav_toggle.clone(), cx);
        assert!(window.try_find(child_nav.clone()).is_none());
        assert!(window.find(element("home-row")).visible());
        window.click(nav_toggle, cx);
        assert!(window.find(child_nav.clone()).visible());

        window.click(parent_folder.clone(), cx);
        assert!(window.try_find(child_folder.clone()).is_none());
        assert!(window.try_find(element("home-row")).is_none());
        assert!(window.find(child_nav).visible());
        window.click(parent_folder, cx);
        assert!(window.find(element("home-row")).visible());

        window.click("home-toggle-groups", cx);
        assert!(window.try_find(element("home-row")).is_none());
        window.click("home-toggle-groups", cx);
        assert!(window.find(element("home-row")).visible());
        assert!(
            window
                .try_find(SharedString::from(format!("host-metric-value-{id}-3")))
                .is_none()
        );
        click_content(window, element("host-select"), cx);
        assert!(window.find("inventory-move-to-group").visible());
        window.click("inventory-clear-selection", cx);

        assert!(window.find("home-new-group").visible());
        assert!(
            window
                .try_find(SharedString::from(format!(
                    "home-new-subgroup-{}",
                    child.meta.id
                )))
                .is_none()
        );
        window.right_click(
            SharedString::from(format!("home-src-group-{}", child.meta.id)),
            cx,
        );
        assert!(window.find("ctx-host-group-new").visible());
        assert!(window.find("ctx-host-group-rename").visible());
        assert!(window.find("ctx-host-group-delete").visible());
        window.click("ctx-host-group-new", cx);
        window.render_frame(cx);
        window.input("Databases", cx);
        window.click("group-editor-save", cx);
        let groups = vault.list_groups().unwrap();
        let grandchild = groups
            .iter()
            .find(|group| group.name == "Databases")
            .unwrap();
        assert_eq!(grandchild.parent_id, Some(child.meta.id));
        assert!(
            window
                .find(SharedString::from(format!(
                    "home-src-group-{}",
                    grandchild.meta.id
                )))
                .visible()
        );

        let child_toggle = SharedString::from(format!("home-nav-toggle-{}", child.meta.id));
        window.click(child_toggle, cx);
        assert!(
            window
                .try_find(SharedString::from(format!(
                    "home-src-group-{}",
                    grandchild.meta.id
                )))
                .is_none()
        );
        window.right_click(
            SharedString::from(format!("home-src-group-{}", child.meta.id)),
            cx,
        );
        window.click("ctx-host-group-new", cx);
        window.render_frame(cx);
        window.input("Services", cx);
        window.click("group-editor-save", cx);
        assert!(
            window
                .find(SharedString::from(format!(
                    "home-src-group-{}",
                    grandchild.meta.id
                )))
                .visible()
        );

        window.click(
            SharedString::from(format!("home-src-group-{}", parent.meta.id)),
            cx,
        );
        assert!(window.find(element("home-row")).visible());
        let child_nav = SharedString::from(format!("home-src-group-{}", child.meta.id));
        window.right_click(child_nav.clone(), cx);
        window.click("ctx-host-group-rename", cx);
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            cx,
        );
        window.input("Operations renamed", cx);
        window.click("group-editor-save", cx);
        assert!(
            vault
                .list_groups()
                .unwrap()
                .iter()
                .any(|group| group.meta.id == child.meta.id && group.name == "Operations renamed")
        );

        window.click(child_nav.clone(), cx);
        window.right_click(child_nav.clone(), cx);
        window.click("ctx-host-group-delete", cx);
        window.click("del-group-cancel", cx);
        assert!(
            vault
                .list_groups()
                .unwrap()
                .iter()
                .any(|group| group.meta.id == child.meta.id)
        );
        window.right_click(child_nav, cx);
        window.click("ctx-host-group-delete", cx);
        window.click("del-group-confirm", cx);
        assert_eq!(
            vault.get_host(host.meta.id).unwrap().group_id,
            Some(parent.meta.id)
        );
        assert_eq!(
            vault
                .list_groups()
                .unwrap()
                .iter()
                .find(|group| group.meta.id == grandchild.meta.id)
                .unwrap()
                .parent_id,
            Some(parent.meta.id)
        );
        assert!(window.find(element("home-row")).visible());
        window.click("home-mode-grid", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let card = window.find(element("home-card")).bounds();
        let metrics = window.find(element("home-card-metrics")).bounds();
        let check = window.find(element("host-select")).bounds();
        let actions = window.find(element("host-actions")).bounds();
        assert_eq!(card.size.height, px(CARD_HEIGHT));
        assert!(check.bottom() <= metrics.top());
        assert!(metrics.bottom() <= actions.top());
        assert!(actions.right() <= card.right());
        click_content(window, element("host-select"), cx);
        assert!(window.find("inventory-move-to-group").visible());
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui_kit::test]
fn hosts_resource_navigation_layout_and_sessions_at_minimum_width(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = AppLanguage::En;
            settings.default_shell = "/bin/sh".into();
            settings.reduce_motion = true;
        })
        .unwrap();

    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("test password").unwrap();
    let parent = vault.upsert_group("Production", None).unwrap();
    let child = vault
        .create_group_in("Databases", Some(parent.meta.id))
        .unwrap();
    let save_host = |name: String, group_id, port| {
        vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name,
                group_id,
                tags: vec!["prod".into()],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new(
                    "127.0.0.1",
                    port,
                    "long_test_username_to_exercise_independent_endpoint_wrapping",
                )),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap()
    };
    let name = "Database name long enough to wrap independently from its address".to_owned();
    let host = save_host(name.clone(), Some(child.meta.id), 2201);
    let duplicate = save_host(name.clone(), Some(parent.meta.id), 2202);
    for index in 0..52 {
        save_host(format!("Worker {index:02}"), Some(parent.meta.id), 2201);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let registry = Arc::new(SessionRegistry::new());
    let (handle, shell) = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(720.0), px(480.0)), cx);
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
                        vault.clone(),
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
    let card = SharedString::from(format!("home-card-{}", host.meta.id));
    let row = SharedString::from(format!("home-row-{}", host.meta.id));
    let label = format!("{name}, 127.0.0.1");
    let group = SharedString::from(format!("home-src-group-{}", child.meta.id));
    let menu = SharedString::from(format!("host-more-{}", host.meta.id));
    let title = SharedString::from(format!("host-copy-name-{}", host.meta.id));
    let address = SharedString::from(format!("host-copy-address-{}", host.meta.id));
    let checkbox = SharedString::from(format!("host-select-{}", host.meta.id));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("hosts-hub-navigation").visible());
        assert_eq!(
            window.find("hosts-hub-navigation").bounds().size.width,
            px(212.0)
        );
        assert_eq!(window.find("tab-pinned-home").label(), Some("Hosts"));
        assert!(window.find("rail-vault").visible());
        assert!(window.find("rail-settings").visible());
        for removed in [
            "btn-new-tab",
            "btn-quick-connect",
            "btn-workspace-overflow",
            "btn-toggle-left-panel",
            "tab-workspace",
            "empty-workspace",
            "hub-Keychain",
            "home-footer-vault",
            "home-footer-settings",
            "workspace-tool-settings",
            "home-privacy-veil",
            "home-monitoring",
        ] {
            assert!(window.try_find(removed).is_none(), "unexpected {removed}");
        }
        window.click(group.clone(), cx);
        assert!(
            window
                .try_find(SharedString::from(format!(
                    "home-card-{}",
                    duplicate.meta.id
                )))
                .is_none()
        );
        let card_view = window.find(card.clone());
        assert!(card_view.visible());
        assert_eq!(card_view.label(), Some(label.as_str()));
        assert_eq!(card_view.bounds().size.height, px(CARD_HEIGHT));
        assert!(
            window
                .find(SharedString::from(format!(
                    "host-telemetry-action-{}",
                    host.meta.id
                )))
                .visible()
        );
        window.click("home-mode-list", cx);
        assert_eq!(
            settings.snapshot().hosts_view_mode,
            HostsViewMode::CompactList
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let list_row = window.find(row.clone());
        assert_eq!(list_row.label(), Some(label.as_str()));
        assert_eq!(list_row.bounds().size.height, px(LIST_HEIGHT));
        window.click(title, cx);
        assert!(window.try_find("inventory-move-to-group").is_none());
        assert!(window.find(address.clone()).bounds().size.height <= px(18.0));
        window.scroll(
            "home-gallery-scroll",
            ScrollDelta::Pixels(point(px(0.0), -list_row.bounds().size.height)),
            cx,
        );
        let before_copy = click_diagnostics(window, address.clone());
        eprintln!("minimum-width address click before: {before_copy}");
        // The original full-row scroll can put the address center underneath
        // the pinned header. Keep the scroll, reveal an actual content hit,
        // and retain the exact clipboard assertion below.
        reveal(window, address.clone(), "home-gallery-scroll", cx);
        let after_reveal = click_diagnostics(window, address.clone());
        eprintln!("minimum-width address click after reveal: {after_reveal}");
        window.click(address, cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("127.0.0.1".into()),
            "the native address click must copy the hostname; before={before_copy}; after_reveal={after_reveal}; after={}",
            click_diagnostics(window, SharedString::from(format!("host-copy-address-{}", host.meta.id)))
        );
        assert!(window.try_find("inventory-move-to-group").is_none());
        reveal(window, checkbox.clone(), "home-gallery-scroll", cx);
        window.hover(row.clone(), cx);
        window.click(checkbox, cx);
        assert!(window.find("inventory-move-to-group").visible());
        let clear = window.find("inventory-clear-selection");
        assert!(clear.visible(), "minimum-width selection Clear must remain clickable: clear={clear:?}, toolbar={:?}, viewport={:?}", window.find("home-toolbar").bounds(), window.viewport_size());
        window.click("inventory-clear-selection", cx);
        assert!(window.try_find("inventory-move-to-group").is_none());
        reveal(window, menu.clone(), "home-gallery-scroll", cx);
        let identity = window.find(row.clone()).bounds();
        let menu_position = window.find(menu.clone()).bounds();
        assert!(window.try_find("home-sort-metric-6").is_none());
        let metric = window.find("home-sort-metric-5").bounds();
        for _ in 0..8 {
            window.click("home-metrics-next", cx);
        }
        assert!(window.find("home-sort-metric-5").bounds().left() < metric.left());
        assert_eq!(window.find(row.clone()).bounds(), identity);
        assert_eq!(window.find(menu.clone()).bounds(), menu_position);
        window.click(menu.clone(), cx);
        assert!(window.find("ctx-host-sftp").visible());
        assert!(window.try_find("ctx-host-copy-address").is_none());
        window.press("escape", cx);

        shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
        window.render_frame(cx);
        let local = registry.list()[0].id;
        let tab = SharedString::from(format!("top-tab-{local}"));
        assert!(window.try_find("hosts-hub-navigation").is_none());
        assert!(window.find("workspace-utility-rail").visible());
        assert!(window.try_find("rail-sessions-scroll").is_none());
        assert!(
            window
                .try_find(SharedString::from(format!("rail-sess-{local}")))
                .is_none()
        );
        let top_tab = window.find(tab.clone()).bounds();
        assert!(
            (top_tab.center().y - window.find("tab-pinned-home").bounds().center().y).abs()
                <= px(1.0)
        );
        let size = registry
            .get(local)
            .unwrap()
            .metadata()
            .terminal_size
            .unwrap();
        assert!(size.rows >= 10, "terminal viewport is too short: {size:?}");
        let terminal = registry
            .get(local)
            .unwrap()
            .runtime_as::<pipit_terminal::TerminalSession>()
            .unwrap();
        window.input("printf '__%s_%s__\\n' FOCUS PASS", cx);
        window.press("enter", cx);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let visible_text: String = terminal
                .engine()
                .snapshot(true)
                .cells
                .iter()
                .flat_map(|row| row.iter().map(|cell| cell.c))
                .collect();
            if visible_text.contains("__FOCUS_PASS__") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "terminal did not receive keyboard input"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        window.click("tab-pinned-home", cx);
        assert!(window.find("hosts-hub-navigation").visible());
        assert!(window.try_find("workspace-utility-rail").is_none());
        assert_eq!(window.find(row.clone()).label(), Some(label.as_str()));
        assert!(registry.get(local).is_some());
        window.click(tab.clone(), cx);
        let size = registry
            .get(local)
            .unwrap()
            .metadata()
            .terminal_size
            .unwrap();
        assert!(
            size.rows >= 10,
            "terminal viewport is too short after switching: {size:?}"
        );
        window.hover(tab, cx);
        window.click(SharedString::from(format!("top-tab-close-{local}")), cx);
        assert!(registry.list().is_empty());
        assert!(window.find("hosts-hub-navigation").visible());
        assert!(window.find(row.clone()).visible());
        vault.lock();
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("home-vault-form").visible());
        assert!(window.try_find("hosts-hub-navigation").is_none());
        assert!(window.try_find("btn-new-tab").is_none());
        assert!(window.find("rail-new-tab").visible());
        assert!(window.try_find(group).is_none());
        assert!(window.try_find(row).is_none());
        assert!(window.try_find("home-toolbar").is_none());
        assert!(window.try_find("home-src-ssh-config").is_none());
        window.click("rail-new-tab", cx);
        assert_eq!(registry.list().len(), 1);
        window.click("tab-pinned-home", cx);
        assert!(window.find("home-vault-form").visible());
        assert!(window.try_find("home-new-host").is_none());
        shell.update(cx, |shell, _| shell.close_workspace_sessions());
        window.remove_window();
    })
    .unwrap();
}

#[gpui_kit::test]
fn default_window_fits_four_compact_host_cards(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut fixture = InventoryFixture::empty(true);
    for index in 0..8 {
        let host = fixture
            .vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: format!("Host {index}"),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.1", 22, "root")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        fixture.hosts.push(host);
    }
    let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CardGrid, 1280.0, 800.0);
    harness.update(cx, |fixture, _, window, _| {
        let first = window
            .find(host_id(HostsViewMode::CardGrid, fixture.host(0)))
            .bounds();
        let row_count = (0..8)
            .take_while(|&index| {
                window
                    .find(host_id(HostsViewMode::CardGrid, fixture.host(index)))
                    .bounds()
                    .top()
                    == first.top()
            })
            .count();
        assert!(
            (2..=4).contains(&row_count),
            "default window should lay out 2..=4 equal-width cards per row: {row_count}"
        );
        for index in 0..8 {
            let card = window
                .find(host_id(HostsViewMode::CardGrid, fixture.host(index)))
                .bounds();
            assert_eq!(card.size, first.size);
            assert_eq!(card.size.height, px(CARD_HEIGHT));
            assert_eq!(
                card.left(),
                first.left() + (first.size.width + px(12.0)) * (index % row_count) as f32
            );
            if index < row_count {
                assert_eq!(card.top(), first.top());
            } else {
                assert!(card.top() > first.bottom());
            }
            let footer = window
                .find(id("host-card-footer", fixture.host(index)))
                .bounds();
            let actions = window
                .find(id("host-actions", fixture.host(index)))
                .bounds();
            assert!(actions.left() >= footer.left());
            assert!(actions.right() <= footer.right());
        }
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn list_header_select_all_follows_selection_without_shifting_name(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::new(cx, HostsViewMode::CompactList);
    harness.update(cx, |fixture, _, window, cx| {
        let header = "home-header-select-all";
        let name_left = window.find("home-sort-name").bounds().left();
        window.pointer_move(point(px(2.0), px(2.0)), None, cx);
        window.render_frame(cx);
        assert!(!window.find(header).visible());
        let first_row = host_id(HostsViewMode::CompactList, fixture.host(0));
        reveal(window, first_row.clone(), "home-gallery-scroll", cx);
        window.hover(first_row, cx);
        window.render_frame(cx);
        assert!(window.find(header).visible());
        assert_check(window, header, CheckState::Empty);
        assert_eq!(window.find("home-sort-name").bounds().left(), name_left);
        click_content(window, id("host-select", fixture.host(0)), cx);
        assert_check(window, header, CheckState::Mixed);
        assert_eq!(window.find("home-sort-name").bounds().left(), name_left);
        window.pointer_move(point(px(2.0), px(2.0)), None, cx);
        window.render_frame(cx);
        assert!(window.find(header).visible());
        window.click(header, cx);
        window.render_frame(cx);
        assert_check(window, header, CheckState::Checked);
        window.click(header, cx);
        window.render_frame(cx);
        assert!(window.find(header).visible());
        window.pointer_move(point(px(2.0), px(2.0)), None, cx);
        window.render_frame(cx);
        assert!(!window.find(header).visible());
        assert_batch(window, 0);
        assert_eq!(window.find("home-sort-name").bounds().left(), name_left);
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn card_body_click_does_not_select_while_checkbox_still_selects(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let fixture = InventoryFixture::mixed();
    let uuid = fixture.host(0);
    let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CardGrid, 1280.0, 820.0);
    harness.update(cx, |_, _, window, cx| {
        assert!(window.try_find("home-select-all").is_none());
        let card = host_id(HostsViewMode::CardGrid, uuid);
        reveal(window, card.clone(), "home-gallery-scroll", cx);
        window.click_with_options(
            card,
            ClickOptions::new().with_offset(point(px(20.0), px(20.0))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find("inventory-batch-edit").is_none(),
            "clicking a card body must not select it"
        );
        click_content(window, id("host-select", uuid), cx);
        assert_batch(window, 1);
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn card_grid_keeps_tags_on_the_address_row_and_protocol_at_the_right(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let fixture = InventoryFixture::mixed();
    let uuid = fixture.host(0);
    let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CardGrid, 1280.0, 820.0);
    harness.update(cx, |_, _, window, cx| {
        window.render_frame(cx);
        let name = window.find(id("host-copy-name", uuid)).bounds();
        let protocol = window.find(id("host-protocol", uuid)).bounds();
        let address_line = window.find(id("host-address-line", uuid)).bounds();
        let address = window.find(id("host-copy-address", uuid)).bounds();
        let footer = window.find(id("host-card-footer", uuid)).bounds();
        let tag = window.find(format!("host-tag-{uuid}-0")).bounds();
        assert!(
            name.bottom() <= protocol.top(),
            "v2 card gives host name its own line above protocol+address: {name:?} {protocol:?}"
        );
        assert!(
            protocol.right() <= address.left(),
            "protocol chip must precede the address on line 2: {protocol:?} {address:?}"
        );
        assert!(
            address_line.bottom() <= footer.top(),
            "address row must stay clean above the card footer"
        );
        assert!(
            tag.top() >= footer.top() && tag.bottom() <= footer.bottom(),
            "tag chip must live cleanly inside the card footer: {tag:?} {footer:?}"
        );
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn host_search_width_stays_fixed_when_selection_changes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        let host = harness.fixture.host(0);
        harness.update(cx, |_, _, window, cx| {
            let width = window.find("home-search-field").bounds().size.width;
            click_content(window, id("host-select", host), cx);
            assert_eq!(window.find("home-search-field").bounds().size.width, width);
            window.click("inventory-clear-selection", cx);
            window.render_frame(cx);
            assert_eq!(window.find("home-search-field").bounds().size.width, width);
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn selection_toolbar_moves_hosts_without_batch_editor(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::new(cx, HostsViewMode::CompactList);
    let host_id = harness.fixture.host(3);
    harness.update(cx, |_, _, window, cx| {
        assert_eq!(
            window.find("inventory-protocol-filter").label(),
            Some("All Protocols")
        );
        assert_eq!(window.find("inventory-tag-filter").label(), Some("All Tags"));
        click_content(window, id("host-select", host_id), cx);
        assert!(window.find("inventory-move-to-group").visible());
        assert_eq!(
            window.find("inventory-protocol-filter").label(),
            Some("All Protocols")
        );
        assert_eq!(window.find("inventory-tag-filter").label(), Some("All Tags"));
        assert!(window.try_find("inventory-select-all").is_none());
        assert!(window.try_find("inventory-batch-edit").is_none());
        let dock = window.find("inventory-batch-dock").bounds();
        let move_button = window.find("inventory-move-to-group");
        let copy_button = window.find("inventory-copy-addresses");
        let clear = window.find("inventory-clear-selection");
        assert!(move_button.visible());
        assert!(copy_button.visible());
        assert!(clear.visible());
        assert!(dock.top() > window.find("home-toolbar").bounds().bottom());
        assert!(move_button.bounds().left() < copy_button.bounds().left());
        let color_button = window.find("inventory-host-color");
        assert!(color_button.visible());
        let delete_button = window.find("inventory-delete-selected");
        assert!(delete_button.visible());
        assert_eq!(delete_button.label(), Some("Delete All (1)"));
        assert!(copy_button.bounds().left() < color_button.bounds().left());
        assert!(color_button.bounds().left() < delete_button.bounds().left());
        assert!(delete_button.bounds().left() < clear.bounds().left());
        assert!(dock.right() <= window.viewport_size().width - px(12.0));
        let search = window.find("home-search-field").bounds();
        let protocol = window.find("inventory-protocol-filter").bounds();
        let tag = window.find("inventory-tag-filter").bounds();
        assert!(window.try_find("inventory-sort-filter").is_none());
        let toggle_groups = window.find("home-toggle-groups").bounds();
        let toolbar_control_height = window.find("home-new-host").bounds().size.height;
        assert_eq!(search.size.height, toolbar_control_height);
        assert_eq!(clear.label(), Some("Clear Selection"));
        assert!(clear.bounds().size.width > clear.bounds().size.height);
        for control in [protocol, tag, toggle_groups] {
            assert!(
                (control.center().y - search.center().y).abs() <= px(2.0),
                "toolbar controls must stay on one aligned row: search={search:?}, control={control:?}"
            );
        }
        assert!(search.right() < protocol.left());
        assert!(protocol.right() < tag.left());
        assert!(
            tag.right() < toggle_groups.left(),
            "search={search:?}, protocol={protocol:?}, tag={tag:?}, toggle={toggle_groups:?}, toolbar={:?}",
            window.find("home-toolbar").bounds()
        );
        assert_eq!(
            search.left(),
            window.find("home-list-header").bounds().left(),
            "search must stay left-aligned as the command bar anchor"
        );
    });
    let destination = harness.fixture.group("lab");
    harness.choose_dropdown(cx, "inventory-move-to-group", "家庭实验室");
    harness.update(cx, |fixture, _, window, _| {
        assert_eq!(
            fixture.vault.get_host(host_id).unwrap().group_id,
            Some(destination)
        );
        assert!(window.try_find("move-hosts-cancel").is_none());
        assert!(window.try_find("inventory-batch-dock").is_none());
        assert_batch(window, 0);
        assert_eq!(
            window.find("home-search-field").bounds().left(),
            window.find("home-list-header").bounds().left()
        );
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_batch_delete_all_confirms_and_deletes_exact_selection(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let fixture = InventoryFixture::mixed();
        let (session, transport) = fixture.register_fixture_session(3);
        let harness = InventoryHarness::open(cx, fixture, mode, 1280.0, 820.0);
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, cx| {
            click_nav(window, fixture.group("prod"), cx);
            let direct_select = id("home-direct-select", fixture.group("prod"));
            window.hover(id("home-direct-heading", fixture.group("prod")), cx);
            window.render_frame(cx);
            window.click(direct_select, cx);
            assert_batch(window, 3);

            window.click("inventory-delete-selected", cx);
            window.render_frame(cx);
            assert!(window.find("confirm-prompt-accept").visible());
            assert!(window.find("confirm-dialog-code-scroll").visible());
        });
        assert_eq!(harness.fixture.vault.list_hosts().unwrap().len(), 28);

        harness.click(cx, "confirm-prompt-cancel");
        harness.update(cx, |_, _, window, _| {
            assert!(window.try_find("confirm-prompt-accept").is_none());
            assert_batch(window, 3);
        });

        harness.click(cx, "inventory-delete-selected");
        harness.press(cx, "escape");
        assert_eq!(harness.fixture.vault.list_hosts().unwrap().len(), 28);
        harness.update(cx, |_, _, window, _| assert_batch(window, 3));

        harness.click(cx, "inventory-delete-selected");
        harness.press(cx, "enter");
        cx.run_until_parked();
        harness.update(cx, |fixture, _, window, cx| {
            window.render_frame(cx);
            assert_eq!(fixture.vault.list_hosts().unwrap().len(), 25);
            for id in fixture.direct("prod") {
                assert!(fixture.vault.get_host(id).is_err());
            }
            assert_batch(window, 0);
            assert!(window.try_find("inventory-delete-selected").is_none());
            assert!(fixture.registry.get(session).is_some());
            assert!(!transport.is_closed());
            assert!(window.find("pipit-toast").visible());
            window.click("pipit-toast-close", cx);
        });

        set_theme(&harness.fixture, "cloud", AppLanguage::ZhCn);
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, cx| {
            window.click("home-src-all", cx);
            click_content(window, id("host-select", fixture.host(0)), cx);
            click_content(window, id("host-select", fixture.host(1)), cx);
            let button = window.find("inventory-delete-selected");
            assert!(button.visible());
            assert_eq!(button.label(), Some("删除全部 (2)"));
            window.click("inventory-delete-selected", cx);
            window.render_frame(cx);
            window.click("confirm-prompt-accept", cx);
        });
        cx.run_until_parked();
        harness.update(cx, |fixture, _, window, cx| {
            window.render_frame(cx);
            assert_eq!(fixture.vault.list_hosts().unwrap().len(), 23);
            assert_batch(window, 0);
            assert!(window.try_find("inventory-batch-dock").is_none());
        });
        harness.close(cx);
    }

    let fixture = InventoryFixture::mixed();
    let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CompactList, 900.0, 640.0);
    harness.settle(cx);
    let mut short_label_width = px(0.0);
    harness.update(cx, |fixture, _, window, cx| {
        click_content(window, id("host-select", fixture.host(0)), cx);
        click_content(window, id("host-select", fixture.host(1)), cx);
        let dock = window.find("inventory-batch-dock").bounds();
        let delete = window.find("inventory-delete-selected");
        assert_eq!(delete.label(), Some("Delete All (2)"));
        assert!(delete.visible());
        assert!(window.find("inventory-move-to-group").visible());
        assert!(window.find("inventory-clear-selection").visible());
        short_label_width = delete.bounds().size.width;
        assert!(
            dock.left() >= px(0.0),
            "dock overflowed left at narrow width: {dock:?}"
        );
        assert!(
            dock.right() <= window.viewport_size().width,
            "dock overflowed right at narrow width: dock={dock:?} viewport={:?}",
            window.viewport_size()
        );
    });
    harness.resize(cx, 560.0, 640.0);
    harness.update(cx, |_, _, window, _| {
        let delete = window.find("inventory-delete-selected");
        assert_eq!(delete.label(), Some("Delete All (2)"));
        assert!(delete.visible());
        assert!(delete.bounds().size.width < short_label_width);
        let dock = window.find("inventory-batch-dock").bounds();
        assert!(dock.left() >= px(0.0));
        assert!(dock.right() <= window.viewport_size().width);
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn selection_toolbar_sets_and_resets_host_colors(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::open(
        cx,
        InventoryFixture::mixed(),
        HostsViewMode::CompactList,
        1280.0,
        800.0,
    );
    let first = harness.fixture.host(0);
    let second = harness.fixture.host(1);
    harness.update(cx, |_, _, window, cx| {
        click_content(window, id("host-select", first), cx);
        click_content(window, id("host-select", second), cx);
        assert_batch(window, 2);
    });
    harness.click(cx, "inventory-host-color");
    harness.update(cx, |_, _, window, _| {
        assert!(window.find("inventory-host-color-panel").visible());
        assert!(window.find("inventory-host-color-swatch-0").visible());
        assert!(window.find("inventory-host-color-theme").visible());
        assert!(window.find("inventory-host-color-none").visible());
    });
    harness.click(cx, "inventory-host-color-swatch-0");
    harness.update(cx, |fixture, _, window, _| {
        assert_batch(window, 2);
        assert!(window.try_find("inventory-host-color-panel").is_none());
        assert!(window.find("inventory-host-color-indicator").visible());
        let expected = HostColor::Custom(pipit_core::RgbColor::new(214, 63, 75));
        assert_eq!(
            fixture.vault.get_host(first).unwrap().appearance.color,
            expected
        );
        assert_eq!(
            fixture.vault.get_host(second).unwrap().appearance.color,
            expected
        );
    });
    harness.click(cx, "inventory-host-color");
    harness.click(cx, "inventory-host-color-theme");
    harness.update(cx, |fixture, _, window, _| {
        assert_batch(window, 2);
        assert!(window.try_find("inventory-host-color-panel").is_none());
        assert!(window.find("inventory-host-color-indicator").visible());
        assert_eq!(
            fixture.vault.get_host(first).unwrap().appearance.color,
            HostColor::Theme
        );
        assert_eq!(
            fixture.vault.get_host(second).unwrap().appearance.color,
            HostColor::Theme
        );
    });
    harness.click(cx, "inventory-host-color");
    harness.click(cx, "inventory-host-color-none");
    harness.update(cx, |fixture, _, window, _| {
        assert_batch(window, 2);
        assert!(window.try_find("inventory-host-color-panel").is_none());
        assert!(window.try_find("inventory-host-color-indicator").is_none());
        assert_eq!(
            fixture.vault.get_host(first).unwrap().appearance.color,
            HostColor::None
        );
        assert_eq!(
            fixture.vault.get_host(second).unwrap().appearance.color,
            HostColor::None
        );
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn recent_connections_timeline_reads_attempts_without_dialing(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = AppLanguage::En;
            settings.reduce_motion = true;
        })
        .unwrap();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("test password").unwrap();
    let save_host = |name: &str, address: &str| {
        vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new(address, 22, "test")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap()
    };
    let older = save_host("Bravo", "127.0.0.11");
    let newer = save_host("Alpha", "127.0.0.10");
    let unused = save_host("Delta", "127.0.0.12");
    let older_attempt = Uuid::new_v4();
    let newer_attempt = Uuid::new_v4();
    let repeated_attempt = Uuid::new_v4();
    let entry = |event_id: Uuid, profile: Uuid, start_ms: u64| {
        serde_json::json!({
            "event_id": event_id,
            "session": Uuid::new_v4(),
            "title": "session",
            "protocol": "SSH",
            "profile": profile,
            "start_ms": start_ms,
            "end_ms": start_ms + 1_000,
            "elapsed_ms": 1_000,
            "outcome": "ended",
            "failure_stage": null,
        })
    };
    let history = serde_json::json!({
        "version": 1,
        "entries": [
            entry(older_attempt, older.meta.id, 1_700_000_000_000),
            entry(repeated_attempt, newer.meta.id, 1_750_000_000_000),
            entry(newer_attempt, newer.meta.id, 1_800_000_000_000),
        ],
    });
    std::fs::write(
        directory.path().join("connections.json"),
        serde_json::to_string(&history).unwrap(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let registry = Arc::new(SessionRegistry::new());
    let (handle, _) = cx.update(|cx| {
        let bounds = Bounds::centered(None, size(px(1200.0), px(720.0)), cx);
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
                        settings,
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
    let older_row = SharedString::from(format!("recent-row-{}", older_attempt));
    let newer_row = SharedString::from(format!("recent-row-{}", newer_attempt));
    let unused_row = SharedString::from(format!("recent-row-{}", unused.meta.id));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("home-gallery-scroll").visible());
        assert!(window.try_find("recent-page").is_none());

        window.click("rail-recent", cx);
        window.render_frame(cx);
        assert!(window.find("recent-page").visible());
        assert!(window.try_find("home-src-recent").is_none());
        assert!(registry.is_empty(), "reading recent attempts must not dial");
        assert!(window.try_find("home-gallery-scroll").is_none());
        assert!(window.try_find("home-toolbar").is_none());
        assert!(window.try_find(unused_row.clone()).is_none());

        let newer_snapshot = window.find(newer_row.clone());
        let older_snapshot = window.find(older_row.clone());
        assert!(newer_snapshot.visible());
        assert!(older_snapshot.visible());
        assert!(
            newer_snapshot
                .label()
                .is_some_and(|label| label.starts_with("Alpha, ") && label.contains("127.0.0.10"))
        );
        assert!(
            older_snapshot
                .label()
                .is_some_and(|label| label.starts_with("Bravo, ") && label.contains("127.0.0.11"))
        );
        assert!(newer_snapshot.bounds().top() < older_snapshot.bounds().top());

        assert!(
            window
                .find(SharedString::from(format!("recent-row-{repeated_attempt}")))
                .visible()
        );
        window.click(
            SharedString::from(format!("recent-open-{newer_attempt}")),
            cx,
        );
        window.render_frame(cx);
        assert!(window.find("history-reading-page").visible());
        assert!(
            registry.is_empty(),
            "opening recorded history must not dial"
        );
        window.click("history-back", cx);
        window.render_frame(cx);
        assert!(window.find("recent-page").visible());
        window.click("rail-hosts", cx);
        window.render_frame(cx);
        assert!(window.find("home-gallery-scroll").visible());
        assert!(window.try_find("recent-page").is_none());
        assert!(registry.is_empty(), "returning from history must not dial");
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn inventory_t01_mixed_tree_counts_and_direct_first_order(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, _| {
            assert_eq!(rendered_hosts(window, mode), fixture.all());
            assert_eq!(
                rendered_groups(window),
                GROUP_KEYS.map(|key| fixture.group(key)).into()
            );
            assert_count(window, "home-title-count", 28);
            for key in GROUP_KEYS {
                assert_count(
                    window,
                    id("home-folder-heading", fixture.group(key)),
                    fixture.subtree(key).len(),
                );
                assert_count(
                    window,
                    id("home-src-group", fixture.group(key)),
                    fixture.subtree(key).len(),
                );
            }
            let root_bottom = InventoryFixture::direct_indices("")
                .iter()
                .map(|&index| {
                    window
                        .find(host_id(mode, fixture.host(index)))
                        .bounds()
                        .bottom()
                })
                .max()
                .unwrap();
            for key in TOP_LEVEL {
                assert!(
                    root_bottom
                        <= window
                            .find(id("home-folder-heading", fixture.group(key)))
                            .bounds()
                            .top()
                );
            }
            for (parent, children) in [
                ("prod", &["web", "data"][..]),
                ("data", &["replicas"][..]),
                ("dev", &["build"][..]),
            ] {
                let direct_bottom = InventoryFixture::direct_indices(parent)
                    .iter()
                    .map(|&index| {
                        window
                            .find(host_id(mode, fixture.host(index)))
                            .bounds()
                            .bottom()
                    })
                    .max()
                    .unwrap();
                for child in children {
                    assert!(
                        direct_bottom
                            <= window
                                .find(id("home-folder-heading", fixture.group(child)))
                                .bounds()
                                .top(),
                        "{parent} direct hosts must precede {child}"
                    );
                }
            }
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t02_nested_content_fold_keeps_counts_and_child_preferences(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, cx| {
            click_content(window, id("home-folder", fixture.group("data")), cx);
            let without_data: BTreeSet<_> = fixture
                .all()
                .difference(&fixture.subtree("data"))
                .copied()
                .collect();
            assert_eq!(rendered_hosts(window, mode), without_data);
            assert_count(window, "home-title-count", 28);
            assert_count(window, id("home-folder-heading", fixture.group("prod")), 10);
            assert!(
                window
                    .find(id("home-src-group", fixture.group("replicas")))
                    .visible()
            );
            click_content(window, id("home-folder", fixture.group("prod")), cx);
            assert_eq!(
                rendered_hosts(window, mode),
                fixture
                    .all()
                    .difference(&fixture.subtree("prod"))
                    .copied()
                    .collect()
            );
            click_content(window, id("home-folder", fixture.group("prod")), cx);
            assert_eq!(rendered_hosts(window, mode), without_data);
            assert_check(
                window,
                id("home-folder-select", fixture.group("data")),
                CheckState::Empty,
            );
            click_content(window, id("home-folder", fixture.group("data")), cx);
            assert_eq!(rendered_hosts(window, mode), fixture.all());
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t03_fold_all_keeps_root_hosts_and_navigation_independent(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, cx| {
            window.click("home-toggle-groups", cx);
            assert_eq!(rendered_hosts(window, mode), fixture.direct(""));
            assert_eq!(
                rendered_groups(window),
                TOP_LEVEL.map(|key| fixture.group(key)).into()
            );
            assert_count(window, "home-title-count", 28);
            window.click("home-toggle-groups", cx);
            assert_eq!(rendered_hosts(window, mode), fixture.all());
            window.click(id("home-nav-toggle", fixture.group("prod")), cx);
            assert!(
                window
                    .try_find(id("home-src-group", fixture.group("replicas")))
                    .is_none()
            );
            assert_eq!(rendered_hosts(window, mode), fixture.all());
            window.click(id("home-nav-toggle", fixture.group("prod")), cx);
            click_nav(window, fixture.group("prod"), cx);
            window.click("home-toggle-groups", cx);
            assert_eq!(rendered_hosts(window, mode), fixture.direct("prod"));
            assert_count(window, "home-title-count", 10);
            assert_eq!(
                rendered_groups(window),
                [fixture.group("web"), fixture.group("data")].into()
            );
            window.click("home-toggle-groups", cx);
            assert_eq!(rendered_hosts(window, mode), fixture.subtree("prod"));
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_nav_merges_groups_under_all_hosts_and_expands_clicked_parent(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mode = HostsViewMode::CompactList;
    let harness = InventoryHarness::new(cx, mode);
    harness.update(cx, |fixture, _, window, cx| {
        // The redesigned Library pane places a subtle "GROUPS" micro-header
        // between All Hosts and the top-level group tree.
        let all_hosts = window.find("home-src-all").bounds();
        let groups_header = window.find("home-nav-groups-header").bounds();
        let mut top_level: Vec<_> = TOP_LEVEL
            .iter()
            .map(|key| {
                window
                    .find(id("home-src-group", fixture.group(key)))
                    .bounds()
            })
            .collect();
        top_level.sort_by_key(|bounds| bounds.top());
        assert!(groups_header.top() >= all_hosts.bottom());
        assert!(top_level[0].top() >= groups_header.bottom());

        // Clicking a parent group expands its subgroups in the merged tree
        // even after they were collapsed.
        window.click("home-expand-collapse-groups", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(id("home-src-group", fixture.group("web")))
                .is_none()
        );
        click_nav(window, fixture.group("prod"), cx);
        assert!(
            window
                .find(id("home-src-group", fixture.group("web")))
                .visible()
        );
        assert!(
            window
                .find(id("home-src-group", fixture.group("data")))
                .visible()
        );
        assert!(
            window
                .find(id("home-src-group", fixture.group("replicas")))
                .visible()
        );

        // Entering the parent also expands nested subgroups in the content
        // list by default instead of keeping them folded.
        window.click("home-toggle-groups", cx);
        window.render_frame(cx);
        assert_eq!(rendered_hosts(window, mode), fixture.direct("prod"));
        click_nav(window, fixture.group("prod"), cx);
        assert_eq!(rendered_hosts(window, mode), fixture.subtree("prod"));
        assert_eq!(
            rendered_groups(window),
            [
                fixture.group("web"),
                fixture.group("data"),
                fixture.group("replicas"),
            ]
            .into()
        );
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_nav_groups_support_drag_reparenting_and_reject_descendant_cycles(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::new(cx, HostsViewMode::CompactList);
    harness.update(cx, |fixture, _, window, cx| {
        let parent_of = |key: &str| {
            fixture
                .vault
                .list_groups()
                .unwrap()
                .into_iter()
                .find(|group| group.meta.id == fixture.group(key))
                .unwrap()
                .parent_id
        };
        assert_eq!(parent_of("lab"), None);
        window.click(id("home-nav-toggle", fixture.group("dev")), cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(id("home-src-group", fixture.group("build")))
                .is_none()
        );

        window.drag_to(
            id("home-nav-group-row", fixture.group("lab")),
            id("home-nav-group-row", fixture.group("dev")),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(parent_of("lab"), Some(fixture.group("dev")));
        assert!(
            window
                .find(id("home-src-group", fixture.group("lab")))
                .visible()
        );
        assert!(
            window
                .find(id("home-src-group", fixture.group("build")))
                .visible()
        );
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CompactList),
            fixture.all()
        );

        window.drag_to(
            id("home-nav-group-row", fixture.group("lab")),
            "home-src-all",
            cx,
        );
        window.render_frame(cx);
        assert_eq!(parent_of("lab"), None);

        window.drag_to(
            id("home-nav-group-row", fixture.group("prod")),
            id("home-nav-group-row", fixture.group("replicas")),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            parent_of("prod"),
            None,
            "dragging an ancestor onto its descendant must be rejected"
        );
        assert_eq!(parent_of("replicas"), Some(fixture.group("data")));
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CompactList),
            fixture.all()
        );
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_nav_groups_support_drag_sorting_and_reject_descendant_reorders(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::new(cx, HostsViewMode::CompactList);
    harness.update(cx, |fixture, _, window, cx| {
        let sibling_order = |parent_id| {
            let mut groups: Vec<_> = fixture
                .vault
                .list_groups()
                .unwrap()
                .into_iter()
                .filter(|group| group.parent_id == parent_id)
                .collect();
            groups.sort_by(|a, b| {
                a.sort_order
                    .cmp(&b.sort_order)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.meta.id.cmp(&b.meta.id))
            });
            groups
                .into_iter()
                .map(|group| group.meta.id)
                .collect::<Vec<_>>()
        };
        let parent_of = |key: &str| {
            fixture
                .vault
                .list_groups()
                .unwrap()
                .into_iter()
                .find(|group| group.meta.id == fixture.group(key))
                .unwrap()
                .parent_id
        };

        drag_group_to_zone(
            window,
            id("home-nav-group-row", fixture.group("lab")),
            id("home-nav-group-before", fixture.group("prod")),
            cx,
        );
        assert_eq!(
            sibling_order(None),
            vec![
                fixture.group("lab"),
                fixture.group("prod"),
                fixture.group("dev"),
                fixture.group("edge"),
                fixture.group("desk")
            ]
        );
        assert!(
            window
                .find(id("home-src-group", fixture.group("lab")))
                .bounds()
                .top()
                < window
                    .find(id("home-src-group", fixture.group("prod")))
                    .bounds()
                    .top()
        );

        drag_group_to_zone(
            window,
            id("home-nav-group-row", fixture.group("edge")),
            id("home-nav-group-after", fixture.group("build")),
            cx,
        );
        assert_eq!(parent_of("edge"), Some(fixture.group("dev")));
        assert_eq!(
            sibling_order(Some(fixture.group("dev"))),
            vec![fixture.group("build"), fixture.group("edge")]
        );

        drag_group_to_zone(
            window,
            id("home-nav-group-row", fixture.group("prod")),
            id("home-nav-group-after", fixture.group("replicas")),
            cx,
        );
        assert_eq!(parent_of("prod"), None);
        assert_eq!(
            sibling_order(Some(fixture.group("data"))),
            vec![fixture.group("replicas")]
        );
    });
    harness.close(cx);
}

fn drag_group_to_zone(
    window: &mut Window,
    source: impl Into<gpui_kit::ElementId>,
    target_zone: impl Into<gpui_kit::ElementId>,
    cx: &mut gpui_kit::App,
) {
    let source = window.find(source).bounds().center();
    window.pointer_move(source, None, cx);
    window.pointer_down(source, MouseButton::Left, cx);
    let started = point(source.x + px(24.0), source.y);
    window.pointer_move(started, Some(MouseButton::Left), cx);
    window.render_frame(cx);
    let target = window.find(target_zone).bounds().center();
    window.pointer_move(target, Some(MouseButton::Left), cx);
    window.render_frame(cx);
    window.pointer_up(target, MouseButton::Left, cx);
    window.render_frame(cx);
}

fn assert_drag_preview_follows_pointer(
    window: &mut Window,
    source: impl Into<gpui_kit::ElementId>,
    expected_label: &str,
    cx: &mut gpui_kit::App,
) {
    let start = window.find(source).bounds().center();
    window.pointer_move(start, None, cx);
    window.pointer_down(start, MouseButton::Left, cx);
    let triggered = point(start.x + px(24.0), start.y);
    window.pointer_move(triggered, Some(MouseButton::Left), cx);

    let preview = window.find("drag-preview");
    assert!(
        preview.visible(),
        "dragging must render a visible drag preview"
    );
    assert_eq!(preview.label(), Some(expected_label));
    let before = preview.bounds();

    let moved = point(triggered.x + px(52.0), triggered.y + px(18.0));
    window.pointer_move(moved, Some(MouseButton::Left), cx);
    let after = window.find("drag-preview").bounds();
    assert!(
        (after.left() - before.left() - px(52.0)).abs() <= px(0.5),
        "drag preview must follow horizontal pointer movement: {before:?} -> {after:?}"
    );
    assert!(
        (after.top() - before.top() - px(18.0)).abs() <= px(0.5),
        "drag preview must follow vertical pointer movement: {before:?} -> {after:?}"
    );

    let cancel = point(px(2.0), px(2.0));
    window.pointer_move(cancel, Some(MouseButton::Left), cx);
    window.pointer_up(cancel, MouseButton::Left, cx);
    window.render_frame(cx);
    assert!(
        window.try_find("drag-preview").is_none(),
        "drag preview must disappear after release"
    );
}

fn expected_host_drop_order(hosts: &[HostProfile], source_id: Uuid, target_id: Uuid) -> Vec<Uuid> {
    let mut order: Vec<_> = hosts.iter().map(|host| host.meta.id).collect();
    let source_pos = order
        .iter()
        .position(|id| *id == source_id)
        .expect("source host must exist");
    let target_pos = order
        .iter()
        .position(|id| *id == target_id)
        .expect("target host must exist");
    let moving_down = source_pos < target_pos;
    order.remove(source_pos);
    let target_pos = order
        .iter()
        .position(|id| *id == target_id)
        .expect("target host must still exist");
    let insert_at = if moving_down {
        target_pos + 1
    } else {
        target_pos
    };
    order.insert(insert_at, source_id);
    order
}

fn reading_order_before(a: Bounds<gpui_kit::Pixels>, b: Bounds<gpui_kit::Pixels>) -> bool {
    a.top() < b.top() || (a.top() == b.top() && a.left() < b.left())
}

#[gpui_kit::test]
fn hosts_drag_preview_follows_pointer_and_manual_order_persists(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let fixture = InventoryFixture::mixed();
        let source = fixture.host(2);
        let target = fixture.host(0);
        let source_name = fixture.hosts[2].name.clone();
        let settings_path = fixture.directory.path().join("settings.json");
        let initial_hosts = fixture.vault.list_hosts().unwrap();
        let source_pos = initial_hosts
            .iter()
            .position(|host| host.meta.id == source)
            .unwrap();
        let target_pos = initial_hosts
            .iter()
            .position(|host| host.meta.id == target)
            .unwrap();
        let expected = expected_host_drop_order(&initial_hosts, source, target);

        let harness = InventoryHarness::open(cx, fixture, mode, 1280.0, 820.0);
        harness.update(cx, |fixture, _, window, cx| {
            assert_drag_preview_follows_pointer(
                window,
                host_id(mode, source),
                &source_name,
                cx,
            );
            assert!(fixture.settings.snapshot().host_manual_order.is_empty());

            window.drag_to(host_id(mode, source), host_id(mode, target), cx);
            window.render_frame(cx);
            assert_eq!(
                fixture.settings.snapshot().host_manual_order,
                expected,
                "dropping a host onto another host must persist the resulting manual order"
            );
            let source_bounds = window.find(host_id(mode, source)).bounds();
            let target_bounds = window.find(host_id(mode, target)).bounds();
            if source_pos < target_pos {
                assert!(
                    reading_order_before(target_bounds, source_bounds),
                    "a host dragged downward must render after the drop target: {source_bounds:?}, {target_bounds:?}"
                );
            } else {
                assert!(
                    reading_order_before(source_bounds, target_bounds),
                    "a host dragged upward must render before the drop target: {source_bounds:?}, {target_bounds:?}"
                );
            }
        });

        let reloaded = SettingsStore::open(settings_path).snapshot();
        assert_eq!(
            reloaded.host_manual_order, expected,
            "host manual order must survive reopening settings"
        );
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn hosts_drag_to_sidebar_content_groups_and_host_targets(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mode = HostsViewMode::CompactList;
    let harness = InventoryHarness::new(cx, mode);
    harness.update(cx, |fixture, _, window, cx| {
        let lab = fixture.group("lab");
        let lab_name = fixture
            .vault
            .list_groups()
            .unwrap()
            .into_iter()
            .find(|group| group.meta.id == lab)
            .unwrap()
            .name;
        assert_drag_preview_follows_pointer(window, id("home-nav-group-row", lab), &lab_name, cx);
        assert!(
            fixture
                .vault
                .list_groups()
                .unwrap()
                .into_iter()
                .any(|group| { group.meta.id == lab && group.parent_id.is_none() })
        );

        reveal(
            window,
            id("home-nav-group-row", lab),
            "hosts-hub-navigation",
            cx,
        );
        window.drag_to(
            host_id(mode, fixture.host(0)),
            id("home-nav-group-row", lab),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            fixture.vault.get_host(fixture.host(0)).unwrap().group_id,
            Some(lab),
            "dropping a host on a sidebar group must move it into that group"
        );

        reveal(
            window,
            host_id(mode, fixture.host(0)),
            "home-gallery-scroll",
            cx,
        );
        window.drag_to(host_id(mode, fixture.host(0)), "home-src-all", cx);
        window.render_frame(cx);
        assert_eq!(
            fixture.vault.get_host(fixture.host(0)).unwrap().group_id,
            None,
            "dropping a host on All Hosts must return it to the root"
        );

        click_nav(window, fixture.group("prod"), cx);
        click_content(window, id("home-folder", fixture.group("web")), cx);
        assert!(
            window.try_find(host_id(mode, fixture.host(4))).is_none(),
            "the target group must start collapsed"
        );
        window.drag_to(
            host_id(mode, fixture.host(3)),
            id("home-folder-heading", fixture.group("web")),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            fixture.vault.get_host(fixture.host(3)).unwrap().group_id,
            Some(fixture.group("web")),
            "dropping a host on a content group header must move it into that group"
        );
        assert!(
            window.find(host_id(mode, fixture.host(3))).visible(),
            "the target group and dropped host must be expanded and visible"
        );

        click_nav(window, fixture.group("dev"), cx);
        let expected_order = expected_host_drop_order(
            &fixture.vault.list_hosts().unwrap(),
            fixture.host(13),
            fixture.host(14),
        );
        window.drag_to(
            host_id(mode, fixture.host(13)),
            host_id(mode, fixture.host(14)),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(
            fixture.vault.get_host(fixture.host(13)).unwrap().group_id,
            Some(fixture.group("build")),
            "dropping a host on another host must also adopt the target group"
        );
        let order = fixture.settings.snapshot().host_manual_order.clone();
        assert_eq!(
            order, expected_order,
            "the dragged host must be inserted adjacent to the target and persisted"
        );
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_t04_drilldown_direct_sections_and_breadcrumbs(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, cx| {
            for (key, count, direct) in [("prod", 10, 3), ("data", 4, 2), ("replicas", 2, 0)] {
                click_nav(window, fixture.group(key), cx);
                assert_eq!(rendered_hosts(window, mode), fixture.subtree(key));
                assert_count(window, "home-title-count", count);
                assert!(
                    window
                        .try_find(id("home-folder-heading", fixture.group(key)))
                        .is_none()
                );
                let direct_heading = id("home-direct-heading", fixture.group(key));
                if direct == 0 {
                    assert!(window.try_find(direct_heading).is_none());
                    assert!(
                        window
                            .try_find(id("home-direct-select", fixture.group(key)))
                            .is_none()
                    );
                    assert!(window.try_find("home-toggle-groups").is_none());
                } else {
                    assert_count(window, direct_heading, direct);
                    assert_check(
                        window,
                        id("home-direct-select", fixture.group(key)),
                        CheckState::Empty,
                    );
                }
            }
            window.click(id("home-breadcrumb", fixture.group("data")), cx);
            assert_eq!(rendered_hosts(window, mode), fixture.subtree("data"));
            window.click(id("home-breadcrumb", fixture.group("prod")), cx);
            assert_eq!(rendered_hosts(window, mode), fixture.subtree("prod"));
            window.click("home-breadcrumb-all", cx);
            assert_eq!(rendered_hosts(window, mode), fixture.all());
            assert_batch(window, 0);
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t05_path_search_temporarily_opens_only_matching_ancestors(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, cx| {
            click_content(window, id("home-folder", fixture.group("data")), cx);
            set_query(window, "只读副本", cx);
            assert_eq!(rendered_hosts(window, mode), fixture.subtree("replicas"));
            assert_eq!(
                rendered_groups(window),
                ["prod", "data", "replicas"]
                    .map(|key| fixture.group(key))
                    .into()
            );
            assert_count(window, "home-title-count", 2);
            for key in ["prod", "data", "replicas"] {
                assert_count(window, id("home-folder-heading", fixture.group(key)), 2);
            }
            assert_count(window, id("home-src-group", fixture.group("prod")), 10);
            set_query(window, "", cx);
            assert_eq!(
                rendered_hosts(window, mode),
                fixture
                    .all()
                    .difference(&fixture.subtree("data"))
                    .copied()
                    .collect()
            );
            click_content(window, id("home-folder", fixture.group("data")), cx);
            assert_eq!(rendered_hosts(window, mode), fixture.all());
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t06_protocol_and_tag_intersect_without_empty_or_locked_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.choose_filter(cx, "inventory-protocol-filter", "RDP");
        harness.update(cx, |fixture, _, window, _| {
            let rdp = fixture.ids(&[2, 25, 26, 27]);
            assert_eq!(rendered_hosts(window, mode), rdp);
            assert_count(window, "home-title-count", 4);
            for uuid in rdp {
                assert!(window.try_find(id("host-sftp", uuid)).is_none());
                let state = window.find(id("host-telemetry-state", uuid));
                assert_eq!(state.label(), Some("SSH metrics only"));
                assert!(
                    window.try_find(id("host-telemetry-action", uuid)).is_none(),
                    "RDP must not expose SSH sampling"
                );
            }
        });
        harness.choose_filter(cx, "inventory-tag-filter", "Web");
        harness.update(cx, |_, _, window, cx| {
            assert!(rendered_hosts(window, mode).is_empty());
            assert!(window.find("home-empty-state").visible());
            assert!(window.try_find("home-vault-form").is_none());
            assert!(window.try_find("home-empty-new-host").is_none());
            window.click("home-clear-filter", cx);
        });
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, _| {
            assert_eq!(rendered_hosts(window, mode), fixture.all());
            assert_batch(window, 0);
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t07_three_state_subtree_selection_survives_fold_and_view(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, cx| {
            click_content(
                window,
                id("home-folder-select", fixture.group("replicas")),
                cx,
            );
            window.pointer_move(point(px(2.0), px(2.0)), None, cx);
            window.render_frame(cx);
            assert!(
                window
                    .find(id("home-folder-select", fixture.group("replicas")))
                    .visible()
            );
            assert_batch(window, 2);
            assert_selected(window, mode, &fixture.subtree("replicas"));
            assert_check(
                window,
                id("home-folder-select", fixture.group("replicas")),
                CheckState::Checked,
            );
            assert_check(
                window,
                id("home-folder-select", fixture.group("data")),
                CheckState::Mixed,
            );
            assert_check(
                window,
                id("home-folder-select", fixture.group("prod")),
                CheckState::Mixed,
            );
            click_content(window, id("home-folder-select", fixture.group("data")), cx);
            assert_batch(window, 4);
            assert_selected(window, mode, &fixture.subtree("data"));
            click_content(window, id("home-folder-select", fixture.group("prod")), cx);
            assert_batch(window, 10);
            assert_selected(window, mode, &fixture.subtree("prod"));
            click_content(window, id("home-folder-select", fixture.group("data")), cx);
            let remaining = fixture
                .subtree("prod")
                .difference(&fixture.subtree("data"))
                .copied()
                .collect();
            assert_batch(window, 6);
            assert_selected(window, mode, &remaining);
            assert_check(
                window,
                id("home-folder-select", fixture.group("prod")),
                CheckState::Mixed,
            );
            click_content(window, id("home-folder", fixture.group("prod")), cx);
            assert_batch(window, 6);
            assert_check(
                window,
                id("home-folder-select", fixture.group("prod")),
                CheckState::Mixed,
            );
            window.click(
                if mode == HostsViewMode::CompactList {
                    "home-mode-grid"
                } else {
                    "home-mode-list"
                },
                cx,
            );
            assert_batch(window, 6);
            click_content(window, id("home-folder", fixture.group("prod")), cx);
            let other = if mode == HostsViewMode::CompactList {
                HostsViewMode::CardGrid
            } else {
                HostsViewMode::CompactList
            };
            assert_selected(window, other, &remaining);
            window.click("inventory-clear-selection", cx);
            assert_batch(window, 0);
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t08_direct_and_filtered_move_commands_use_exact_uuids(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let harness = InventoryHarness::new(cx, mode);
        harness.update(cx, |fixture, _, window, cx| {
            click_nav(window, fixture.group("prod"), cx);
            let direct_select = id("home-direct-select", fixture.group("prod"));
            assert!(!window.find(direct_select.clone()).visible());
            window.hover(id("home-direct-heading", fixture.group("prod")), cx);
            window.render_frame(cx);
            assert!(window.find(direct_select.clone()).visible());
            window.click(direct_select, cx);
            assert_batch(window, 3);
            assert_selected(window, mode, &fixture.direct("prod"));
            let button = window.find("inventory-move-to-group");
            assert!(button.visible());
            assert_eq!(button.label(), Some("Move to Group (3)"));
        });
        let direct_destination = harness.fixture.group("lab");
        harness.choose_dropdown(cx, "inventory-move-to-group", "家庭实验室");
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, cx| {
            for host in fixture.vault.list_hosts().unwrap() {
                assert_eq!(
                    host.group_id,
                    if fixture.direct("prod").contains(&host.meta.id) {
                        Some(direct_destination)
                    } else {
                        fixture
                            .hosts
                            .iter()
                            .find(|item| item.meta.id == host.meta.id)
                            .unwrap()
                            .group_id
                    },
                    "direct move affected {}",
                    host.meta.id
                );
            }
            window.click("home-src-all", cx);
            click_content(window, id("home-folder-select", fixture.group("prod")), cx);
            assert_batch(window, 7);
            set_query(window, "只读副本", cx);
        });
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, _| {
            assert_batch(window, 2);
            assert_check(
                window,
                id("home-folder-select", fixture.group("prod")),
                CheckState::Checked,
            );
        });
        let filtered_destination = harness.fixture.group("dev");
        harness.choose_dropdown(cx, "inventory-move-to-group", "开发测试");
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, cx| {
            for index in 0..fixture.hosts.len() {
                let host = fixture.vault.get_host(fixture.host(index)).unwrap();
                assert_eq!(
                    host.group_id,
                    if [11, 12].contains(&index) {
                        Some(filtered_destination)
                    } else if fixture.direct("prod").contains(&host.meta.id) {
                        Some(direct_destination)
                    } else {
                        fixture.hosts[index].group_id
                    },
                    "filtered move affected {index}"
                );
            }
            assert_batch(window, 0);
            set_query(window, "", cx);
        });
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, _| {
            assert_eq!(rendered_hosts(window, mode), fixture.all());
            assert_count(window, id("home-folder-heading", direct_destination), 7);
            assert_count(window, id("home-folder-heading", filtered_destination), 7);
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t09_direct_set_sort_and_preference_survive_view_switches(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::new(cx, HostsViewMode::CompactList);
    harness.update(cx, |fixture, _, window, cx| {
        let ordered = |window: &Window, mode, indices: &[usize]| {
            let mut indices = indices.to_vec();
            indices.sort_by_key(|&index| {
                let bounds = window.find(host_id(mode, fixture.host(index))).bounds();
                (bounds.top(), bounds.left())
            });
            indices
        };
        let vault_expected = |key: &str| {
            let mut expected = InventoryFixture::direct_indices(key).to_vec();
            expected.sort_by(|&a, &b| fixture.hosts[a].name.cmp(&fixture.hosts[b].name));
            expected
        };
        let address_expected = |key: &str, descending: bool| {
            let mut expected = InventoryFixture::direct_indices(key).to_vec();
            expected.sort_unstable(); // zero-padded .invalid hostnames
            if descending {
                expected.reverse();
            }
            expected
        };
        assert_eq!(window.find("home-sort-address").role(), Some(Role::Button));
        assert_eq!(window.find("home-sort-metric-0").role(), Some(Role::Button));
        assert!(window.find("home-sort-name").role().is_none());
        for metric in 1..=5 {
            assert!(
                window
                    .find(format!("home-sort-metric-{metric}"))
                    .role()
                    .is_none(),
                "metric {metric} must be a static header"
            );
        }
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                vault_expected(key),
                "default group={key}"
            );
        }

        window.click("home-sort-name", cx);
        window.click("home-sort-metric-1", cx);
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                vault_expected(key),
                "static headers group={key}"
            );
        }

        window.click("home-sort-address", cx);
        assert_eq!(
            window.find("home-sort-address").label(),
            Some("Address · ascending")
        );
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                address_expected(key, false),
                "address ascending group={key}"
            );
        }

        window.click("home-sort-address", cx);
        assert_eq!(
            window.find("home-sort-address").label(),
            Some("Address · descending")
        );
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                address_expected(key, true),
                "address descending group={key}"
            );
        }

        window.click("home-sort-address", cx);
        assert_eq!(window.find("home-sort-address").label(), Some("Address"));
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                vault_expected(key),
                "address cancelled group={key}"
            );
        }

        window.click("home-sort-metric-0", cx);
        assert_eq!(
            window.find("home-sort-metric-0").label(),
            Some("RTT · ascending")
        );
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                address_expected(key, false),
                "RTT ascending group={key}"
            );
        }

        window.click("home-sort-metric-0", cx);
        assert_eq!(
            window.find("home-sort-metric-0").label(),
            Some("RTT · descending")
        );
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                address_expected(key, false),
                "RTT descending keeps unavailable readings last in address order: group={key}"
            );
        }

        window.click("home-sort-metric-0", cx);
        assert_eq!(window.find("home-sort-metric-0").label(), Some("RTT"));
        for key in GROUP_KEYS {
            assert_eq!(
                ordered(
                    window,
                    HostsViewMode::CompactList,
                    InventoryFixture::direct_indices(key)
                ),
                vault_expected(key),
                "RTT cancelled group={key}"
            );
        }
        click_nav(window, fixture.group("prod"), cx);
    });
    harness.settle(cx);
    let search_width_before_filter = harness.update(cx, |_, _, window, _| {
        assert!(window.try_find("home-toolbar-clear-filters").is_none());
        window.find("home-search-field").bounds().size.width
    });
    harness.choose_filter(cx, "inventory-tag-filter", "Web");
    let visible = harness.update(cx, |fixture, _, window, cx| {
        let reset = window.find("home-toolbar-clear-filters").bounds();
        assert!(reset.size.width > reset.size.height);
        assert_eq!(
            window.find("home-search-field").bounds().size.width,
            search_width_before_filter
        );
        click_content(window, id("home-folder-select", fixture.group("web")), cx);
        click_content(window, id("home-folder", fixture.group("web")), cx);
        let visible = rendered_hosts(window, HostsViewMode::CompactList);
        assert!(visible.is_empty());
        assert_count(window, "home-title-count", 3);
        visible
    });
    harness.click(cx, "home-mode-grid");
    harness.update(cx, |fixture, _, window, _| {
        assert_eq!(rendered_hosts(window, HostsViewMode::CardGrid), visible);
        assert_batch(window, 3);
        assert_count(window, "home-title-count", 3);
        assert_eq!(
            SettingsStore::open(fixture.directory.path().join("settings.json"))
                .snapshot()
                .hosts_view_mode,
            HostsViewMode::CardGrid
        );
    });
    harness.click(cx, "home-mode-list");
    harness.update(cx, |fixture, _, window, _| {
        assert_eq!(rendered_hosts(window, HostsViewMode::CompactList), visible);
        assert_batch(window, 3);
        assert_eq!(
            SettingsStore::open(fixture.directory.path().join("settings.json"))
                .snapshot()
                .hosts_view_mode,
            HostsViewMode::CompactList
        );
    });
    harness.choose_filter(cx, "inventory-tag-filter", "All Tags");
    harness.update(cx, |fixture, _, window, cx| {
        click_content(window, id("home-folder", fixture.group("web")), cx);
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CompactList),
            fixture.subtree("prod")
        );
        assert_count(window, "home-title-count", 10);
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_t10_list_tracks_and_card_grids_align_at_every_depth(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::open(
        cx,
        InventoryFixture::mixed(),
        HostsViewMode::CompactList,
        1600.0,
        900.0,
    );
    harness.update(cx, |fixture, _, window, cx| {
        assert_eq!(
            window.find("home-list-header").bounds().size.height,
            px(36.0)
        );
        let headers: Vec<_> = (0..6)
            .map(|metric| window.find(format!("home-sort-metric-{metric}")).bounds())
            .collect();
        for (header, width) in headers.iter().zip(METRIC_WIDTHS) {
            assert_eq!(header.size.width, px(width));
        }
        assert!((headers[5].right() - headers[0].left() - px(356.0)).abs() <= px(1.0));
        let root_tag = window
            .find(format!("host-tag-{}-0", fixture.host(0)))
            .bounds();
        assert!(root_tag.right() <= window.find("home-sort-address").bounds().left());
        assert!(
            root_tag.left()
                >= window
                    .find(id("host-protocol", fixture.host(0)))
                    .bounds()
                    .right()
        );
        let root_check = window.find(id("host-select", fixture.host(0))).bounds();
        let root_band = window
            .find(id("home-list-metrics", fixture.host(0)))
            .bounds();
        let root_actions = window.find(id("host-actions", fixture.host(0))).bounds();
        let mut previous_icon = None;
        for index in [0, 3, 6, 11] {
            let uuid = fixture.host(index);
            let row = window
                .find(host_id(HostsViewMode::CompactList, uuid))
                .bounds();
            let check = window.find(id("host-select", uuid)).bounds();
            let band = window.find(id("home-list-metrics", uuid)).bounds();
            let actions = window.find(id("host-actions", uuid)).bounds();
            let rtt = window.find(format!("host-metric-cell-{uuid}-0")).bounds();
            assert_eq!(row.size.height, px(LIST_HEIGHT));
            let address = window.find(id("host-copy-address", uuid)).bounds();
            let heading = window.find("home-sort-address").bounds();
            let name = window.find(id("host-copy-name", uuid)).bounds();
            assert!(name.right() <= address.left());
            assert!((address.left() - heading.left()).abs() <= px(1.0));
            assert!((address.center().y - rtt.center().y).abs() <= px(1.0));
            assert_eq!(check.size.width, px(19.0));
            assert!((check.center().x - root_check.center().x).abs() <= px(1.0));
            assert!((band.left() - root_band.left()).abs() <= px(1.0));
            assert_eq!(band.size.width, px(356.0));
            assert!((rtt.center().x - headers[0].center().x).abs() <= px(1.0));
            assert!((actions.left() - root_actions.left()).abs() <= px(1.0));
            assert!((actions.right() - root_actions.right()).abs() <= px(1.0));
            assert!(band.right() <= actions.left());
            assert!(actions.right() <= row.right());
            let icon = window.find(id("host-os-icon", uuid)).bounds();
            if let Some(previous) = previous_icon {
                assert!(icon.left() > previous);
            }
            previous_icon = Some(icon.left());
        }
        for key in GROUP_KEYS {
            assert_eq!(
                window
                    .find(id("home-folder-heading", fixture.group(key)))
                    .bounds()
                    .size
                    .height,
                px(36.0)
            );
        }
        window.click("home-sort-address", cx);
        window.render_frame(cx);
        window.click("home-mode-grid", cx);
        let first = window
            .find(host_id(HostsViewMode::CardGrid, fixture.host(0)))
            .bounds();
        for index in [0, 3, 4, 6, 11, 13, 14, 18, 22, 25] {
            let uuid = fixture.host(index);
            let card = window.find(host_id(HostsViewMode::CardGrid, uuid)).bounds();
            let metrics = window.find(id("home-card-metrics", uuid)).bounds();
            let footer = window.find(id("host-card-footer", uuid)).bounds();
            assert_eq!(card.size.height, px(CARD_HEIGHT));
            assert_eq!(card.size.width, first.size.width);
            assert!((card.left() - first.left()).abs() <= px(1.0));
            assert_eq!(footer.size.height, px(43.0));
            assert!(metrics.bottom() <= footer.top());
            assert!(footer.bottom() <= card.bottom());
        }
        let first_three: Vec<_> = [0, 1, 2]
            .map(|index| {
                window
                    .find(host_id(HostsViewMode::CardGrid, fixture.host(index)))
                    .bounds()
            })
            .into();
        assert_eq!(first_three[0].top(), first_three[2].top());
        assert_eq!(first_three[1].left() - first_three[0].right(), px(12.0));
        assert_eq!(first_three[2].left() - first_three[1].right(), px(12.0));
    });
    for (grid_width, columns, card_width) in
        [(1156.0, 4, 280.0), (864.0, 3, 280.0), (596.0, 2, 292.0)]
    {
        for _ in 0..4 {
            let next_width = harness.update(cx, |fixture, _, window, _| {
                // W is the grid interior, excluding both gallery gutters.
                let scroll = window.find("home-gallery-scroll").bounds();
                let first = window
                    .find(host_id(HostsViewMode::CardGrid, fixture.host(0)))
                    .bounds();
                let gutter = first.left() - scroll.left();
                let delta = grid_width - f32::from(scroll.size.width - gutter * 2.0);
                (delta.abs() > 0.1).then_some(f32::from(window.viewport_size().width) + delta)
            });
            let Some(next_width) = next_width else { break };
            harness.resize(cx, next_width, 820.0);
        }
        harness.update(cx, |fixture, _, window, _| {
            let scroll = window.find("home-gallery-scroll").bounds();
            let first = window
                .find(host_id(HostsViewMode::CardGrid, fixture.host(0)))
                .bounds();
            assert_eq!(
                scroll.size.width - (first.left() - scroll.left()) * 2.0,
                px(grid_width)
            );
            for index in [0, 1, 2] {
                let card = window
                    .find(host_id(HostsViewMode::CardGrid, fixture.host(index)))
                    .bounds();
                assert_eq!(card.size.width, px(card_width));
                assert!(
                    (card.left()
                        - first.left()
                        - px((index % columns) as f32 * (card_width + 12.0)))
                    .abs()
                        <= px(1.0)
                );
                if index < columns {
                    assert_eq!(card.top(), first.top());
                } else {
                    assert!(card.top() > first.top());
                }
            }
        });
    }
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_t11_large_fleet_long_identity_ipv6_and_minimum_viewport(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut fixture = InventoryFixture::mixed();
    let mut deep = fixture.group("replicas");
    for depth in 0..6 {
        deep = fixture
            .vault
            .create_group_in(format!("深层分组 Deep {depth}"), Some(deep))
            .unwrap()
            .meta
            .id;
    }
    for index in 0..24 {
        let mut config = SshHostConfig::new(
            if index == 0 {
                "[2001:db8::1234]".to_owned()
            } else {
                format!("stress-{index:02}.acceptance.invalid")
            },
            2200 + index,
            "long_test_username_to_exercise_independent_endpoint_wrapping",
        );
        config
            .proxy_jump
            .push(pipit_core::ProxyJumpSpec::HostId(Uuid::nil()));
        let host = fixture.vault.save_host(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: if index < 2 { "同名主机 Database name long enough to wrap independently from its address 副本序号01".into() } else { format!("Worker {index:02}") },
            group_id: Some(if index < 2 { fixture.group("replicas") } else { deep }),
            tags: vec!["stress".into()], protocol: ProtocolConfig::Ssh(config),
            notes: None, appearance: Default::default(),
        }).unwrap();
        fixture.hosts.push(host);
    }
    let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CompactList, 1280.0, 820.0);
    for (width, height) in [(1280.0, 820.0), (1600.0, 900.0), (720.0, 480.0)] {
        harness.resize(cx, width, height);
        harness.update(cx, |fixture, _, window, cx| {
            assert_eq!(
                rendered_hosts(window, HostsViewMode::CompactList),
                fixture.all()
            );
            assert_count(window, "home-title-count", 52);
            let uuid = fixture.host(28);
            reveal(
                window,
                id("host-copy-address", uuid),
                "home-gallery-scroll",
                cx,
            );
            let row = window
                .find(host_id(HostsViewMode::CompactList, uuid))
                .bounds();
            let address = window.find(id("host-copy-address", uuid)).bounds();
            let actions = window.find(id("host-actions", uuid)).bounds();
            let name = window.find(id("host-copy-name", uuid)).bounds();
            assert_eq!(row.size.height, px(LIST_HEIGHT));
            assert!(name.size.width > px(0.0) && name.size.height <= px(19.0), "{name:?}");
            assert!(address.size.width > px(0.0) && address.size.height <= px(18.0), "{address:?}");
            assert!(name.right() <= address.left());
            assert!((address.center().y - name.center().y).abs() <= px(1.0));
            assert!(row.left() >= px(0.0) && row.right() <= window.viewport_size().width);
            assert!(address.right() <= actions.left());
            assert!(actions.right() <= row.right());
            let diagnostic = click_diagnostics(window, id("host-copy-address", uuid));
            window.click(id("host-copy-address", uuid), cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("2001:db8::1234".into()),
                "{diagnostic}"
            );
            assert_batch(window, 0);
            let band = window
                .within("home-list-header")
                .find("metrics-band")
                .bounds();
            if width == 720.0 {
                assert!(
                    band.size.width < px(356.0),
                    "minimum viewport must exercise metric overflow"
                );
            }
            if band.size.width < px(356.0) {
                assert!(
                    band.size.width > px(0.0),
                    "overflow controls must have a nonempty metrics viewport: {band:?}"
                );
                assert!(
                    window.try_find("home-metrics-next").is_some(),
                    "overflowing metric band needs its native scroll control: {band:?}"
                );
                let header = window.find("home-list-header").bounds();
                // The reveal wheel can pass through a horizontal metric band
                // and leave the shared handle at its right edge. Establish a
                // native left-edge baseline before testing forward movement.
                assert!(window.find("home-metrics-prev").visible());
                for _ in 0..16 {
                    window.click("home-metrics-prev", cx);
                }
                let first_metric = window.find("home-sort-metric-0").bounds();
                assert!(
                    (first_metric.left() - band.left()).abs() <= px(1.0),
                    "Previous metrics must reach the left edge before the Next regression: first={first_metric:?}, band={band:?}"
                );
                let metric = window.find("home-sort-metric-5").bounds();
                for _ in 0..8 {
                    window.click("home-metrics-next", cx);
                }
                assert!(window.find("home-sort-metric-5").bounds().left() < metric.left());
                assert_eq!(window.find("home-list-header").bounds(), header);
                assert_eq!(window.find(id("host-actions", uuid)).bounds(), actions);
                assert_eq!(
                    window
                        .find(host_id(HostsViewMode::CompactList, uuid))
                        .bounds(),
                    row
                );
            } else {
                assert!(window.try_find("home-metrics-next").is_none());
                for metric in 0..6 {
                    let cell = window.find(format!("home-sort-metric-{metric}")).bounds();
                    assert!(
                        cell.left() >= band.left() && cell.right() <= band.right(),
                        "full-width metric {metric} must be visible: cell={cell:?}, band={band:?}"
                    );
                }
            }
        });
    }
    harness.click(cx, "home-mode-grid");
    harness.update(cx, |fixture, _, window, _| {
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CardGrid),
            fixture.all()
        );
        let regular = window
            .find(host_id(HostsViewMode::CardGrid, fixture.host(0)))
            .bounds();
        let deep = window
            .find(host_id(HostsViewMode::CardGrid, fixture.host(29)))
            .bounds();
        assert_eq!(regular.size.width, deep.size.width);
        assert_eq!(regular.size.height, deep.size.height);
        assert!(deep.right() <= window.viewport_size().width);
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_t13_same_name_address_profiles_keep_copy_selection_and_menu_identity(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let mut fixture = InventoryFixture::mixed();
        for (index, port) in [(3, 2221), (9, 2222)] {
            let mut host = fixture.hosts[index].clone();
            host.name = "Same name and address".into();
            if let ProtocolConfig::Ssh(config) = &mut host.protocol {
                config.hostname = "duplicate.acceptance.invalid".into();
                config.port = port;
            }
            fixture.hosts[index] = fixture.vault.save_host(host).unwrap();
        }
        let harness = InventoryHarness::open(cx, fixture, mode, 1280.0, 820.0);
        harness.update(cx, |fixture, _, window, cx| {
            click_nav(window, fixture.group("prod"), cx);
            for index in [3, 9] {
                click_content(window, id("host-copy-address", fixture.host(index)), cx);
                assert_eq!(
                    cx.read_from_clipboard().and_then(|item| item.text()),
                    Some("duplicate.acceptance.invalid".into())
                );
                assert_batch(window, 0);
            }
            if mode == HostsViewMode::CardGrid {
                for index in [3, 9] {
                    click_content(window, id("host-select", fixture.host(index)), cx);
                    assert_selected(
                        window,
                        mode,
                        &fixture.ids(if index == 3 { &[3] } else { &[3, 9] }),
                    );
                }
                window.click("inventory-clear-selection", cx);
                assert_batch(window, 0);
            }
            click_content(window, id("host-select", fixture.host(3)), cx);
            assert_selected(window, mode, &fixture.ids(&[3]));
            click_content(window, id("host-more", fixture.host(9)), cx);
        });
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(window.find("ctx-host-sftp").visible());
        });
        harness.click(cx, "ctx-host-edit");
        harness.update(cx, |_, _, window, cx| {
            let port = window
                .within("host-editor-port-field")
                .find_all_by_role(Role::TextInput);
            assert_eq!(port.len(), 1);
            assert_eq!(port[0].value(), Some("2222"));
            window
                .within("host-editor-port-field")
                .click(port[0].path().last().unwrap().clone(), cx);
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-a"
                } else {
                    "ctrl-a"
                },
                cx,
            );
            window.input("2223", cx);
        });
        harness.click(cx, "host-editor-close");
        harness.update(cx, |fixture, _, window, cx| {
            let saved = fixture.vault.get_host(fixture.host(9)).unwrap();
            let ProtocolConfig::Ssh(config) = saved.protocol else {
                panic!("same-name fixture must remain SSH")
            };
            assert_eq!(
                config.port, 2222,
                "closing the editor must discard unsaved changes"
            );
            assert!(window.try_find("host-editor-close").is_none());
            assert_selected(window, mode, &fixture.ids(&[3]));
            let row = host_id(mode, fixture.host(9));
            reveal(window, row.clone(), "home-gallery-scroll", cx);
            window.right_click(row.clone(), cx);
        });
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(window.find("ctx-host-edit").visible());
        });
        harness.press(cx, "escape");
        harness.update(cx, |fixture, _, window, cx| {
            assert!(window.try_find("ctx-host-edit").is_none());
            // Checkbox selects its UUID and focuses the native inventory key
            // handler; Shift+F10 must open that same UUID's menu.
            click_content(window, id("host-select", fixture.host(9)), cx);
            window.press("shift-f10", cx);
        });
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(window.find("ctx-host-edit").visible());
        });
        harness.press(cx, "escape");
        // Opening the native Files workspace starts its existing Tokio
        // directory reader. Match file_workspace's test scheduler support for
        // that real I/O; the missing SSH jump still fails before any dial.
        cx.executor().allow_parking();
        harness.update(cx, |fixture, _, window, cx| {
            assert_count(window, "home-title-count", 10);
            assert!(
                fixture.registry.is_empty(),
                "copy/selection/menu must not dial"
            );
            let sftp_bounds = window.find(id("host-sftp", fixture.host(9))).bounds();
            let connect_bounds = window.find(id("host-connect", fixture.host(9))).bounds();
            let more_bounds = window.find(id("host-more", fixture.host(9))).bounds();
            assert!(sftp_bounds.right() <= connect_bounds.left());
            assert!(connect_bounds.right() <= more_bounds.left());
            click_content(window, id("host-sftp", fixture.host(9)), cx);
        });
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, _| {
            // An explicit SFTP action mounts its own SSH pane before resolving
            // the route. A missing jump fails synchronously, before any dial.
            let sessions = fixture.registry.list();
            assert_eq!(
                sessions.len(),
                1,
                "SFTP must create only the requested UUID's pane"
            );
            assert_eq!(sessions[0].protocol_label, "SSH");
            assert_eq!(
                sessions[0].destination,
                Some(SessionDestination {
                    host_profile_id: Some(fixture.host(9)),
                    address: fixture.hosts[9].connection_address(),
                    temporary_ssh: false,
                })
            );
            assert_eq!(
                sessions[0].state,
                SessionState::Disconnected {
                    reason: Some("SSH route unavailable".into())
                },
                "the fixture route must fail before a transport is dialed"
            );
            assert!(window.find("remote-files-workspace").visible());
        });
        harness.click(cx, "tab-pinned-home");
        harness.update(cx, |fixture, _, window, _| {
            assert!(window.try_find("remote-files-workspace").is_none());
            assert_selected(window, mode, &fixture.ids(&[3, 9]));
            assert_check(
                window,
                id("host-select", fixture.host(9)),
                CheckState::Checked,
            );
        });
        harness.close(cx);
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn inventory_t13_enter_and_context_keys_reuse_an_owned_session_and_never_activate_hidden_hosts(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let harness = InventoryHarness::new(cx, HostsViewMode::CompactList);
    let session = harness.update(cx, |fixture, shell, window, cx| {
        shell.update(cx, |shell, cx| shell.spawn_local_pty_tab(None, window, cx));
        let session = fixture.registry.list()[0].id;
        fixture
            .registry
            .update_metadata(session, |metadata| {
                metadata.destination = Some(SessionDestination {
                    host_profile_id: Some(fixture.host(3)),
                    address: fixture.hosts[3].connection_address(),
                    temporary_ssh: false,
                });
            })
            .unwrap();
        window.click("tab-pinned-home", cx);
        click_nav(window, fixture.group("prod"), cx);
        click_content(window, id("host-select", fixture.host(3)), cx);
        window.press("enter", cx);
        assert!(window.find(format!("top-tab-{session}")).visible());
        assert!(window.try_find("hosts-hub-navigation").is_none());
        assert_eq!(fixture.registry.len(), 1);
        window.click("tab-pinned-home", cx);
        window.click("home-mode-grid", cx);
        reveal(
            window,
            host_id(HostsViewMode::CardGrid, fixture.host(3)),
            "home-gallery-scroll",
            cx,
        );
        window.click_with_options(
            host_id(HostsViewMode::CardGrid, fixture.host(3)),
            ClickOptions::new()
                .with_offset(point(px(10.0), px(10.0)))
                .with_count(2),
            cx,
        );
        assert_eq!(
            fixture.registry.len(),
            1,
            "card double-click must reuse the same session"
        );
        assert!(window.try_find("hosts-hub-navigation").is_none());
        window.click("tab-pinned-home", cx);
        window.click("home-mode-list", cx);
        click_content(window, id("host-more", fixture.host(3)), cx);
        assert!(window.find("ctx-host-new-session").visible());
        window.press("escape", cx);
        click_content(window, id("host-more", fixture.host(9)), cx);
        assert!(window.try_find("ctx-host-new-session").is_none());
        window.press("escape", cx);
        click_content(window, id("host-select", fixture.host(6)), cx);
        click_content(window, id("home-folder", fixture.group("data")), cx);
        assert!(!rendered_hosts(window, HostsViewMode::CompactList).contains(&fixture.host(6)));
        window.press("shift-f10", cx);
        assert!(
            window.try_find("ctx-host-edit").is_none(),
            "hidden host must not own the context key"
        );
        window.press("escape", cx);
        window.press("enter", cx);
        assert_eq!(
            fixture.registry.len(),
            1,
            "hidden focus must not start another session"
        );
        assert_eq!(
            fixture
                .registry
                .get(session)
                .unwrap()
                .metadata()
                .destination
                .unwrap()
                .host_profile_id,
            Some(fixture.host(3))
        );
        session
    });
    harness.update(cx, |fixture, _, _, _| {
        assert!(fixture.registry.get(session).is_some())
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_t14_management_refreshes_paths_reattaches_records_and_preserves_ownership(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    let fixture = InventoryFixture::mixed();
    let empty = fixture
        .vault
        .create_group_in("空分组", None)
        .unwrap()
        .meta
        .id;
    let invalid_group = Uuid::new_v4();
    let mut orphan = fixture.hosts[27].clone();
    orphan.group_id = Some(invalid_group);
    fixture.vault.save_host(orphan).unwrap();
    let (session, transport) = fixture.register_fixture_session(3);
    let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CompactList, 1280.0, 820.0);
    harness.update(cx, |fixture, _, window, cx| {
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CompactList),
            fixture.all()
        );
        assert!(window.try_find(id("home-folder-heading", empty)).is_none());
        assert_count(window, id("home-src-group", empty), 0);
        assert_eq!(
            fixture.vault.get_host(fixture.host(27)).unwrap().group_id,
            Some(invalid_group),
            "projection must not repair stored data"
        );
        reveal(
            window,
            id("home-src-group", fixture.group("prod")),
            "hosts-hub-navigation",
            cx,
        );
        window.right_click(id("home-src-group", fixture.group("prod")), cx);
        window.click("ctx-host-group-rename", cx);
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            cx,
        );
        window.input("生产环境 renamed", cx);
        window.click("group-editor-save", cx);
        assert_eq!(
            fixture
                .vault
                .list_groups()
                .unwrap()
                .into_iter()
                .find(|group| group.meta.id == fixture.group("prod"))
                .unwrap()
                .name,
            "生产环境 renamed"
        );
        click_content(window, id("host-more", fixture.host(3)), cx);
        window.click("ctx-host-move", cx);
        window.click(id("move-hosts", fixture.group("data")), cx);
        assert_eq!(
            fixture.vault.get_host(fixture.host(3)).unwrap().group_id,
            Some(fixture.group("data"))
        );
        assert_count(window, id("home-folder-heading", fixture.group("data")), 5);
        assert_count(window, id("home-folder-heading", fixture.group("prod")), 10);
        window.right_click(id("home-src-group", fixture.group("prod")), cx);
        window.click("ctx-host-group-delete", cx);
        window.click("del-group-cancel", cx);
        assert!(
            fixture
                .vault
                .list_groups()
                .unwrap()
                .iter()
                .any(|group| group.meta.id == fixture.group("prod"))
        );
        window.right_click(id("home-src-group", fixture.group("prod")), cx);
        window.click("ctx-host-group-delete", cx);
        window.click("del-group-confirm", cx);
        for key in ["web", "data"] {
            assert_eq!(
                fixture
                    .vault
                    .list_groups()
                    .unwrap()
                    .into_iter()
                    .find(|group| group.meta.id == fixture.group(key))
                    .unwrap()
                    .parent_id,
                None
            );
        }
        for index in [8, 9] {
            assert_eq!(
                fixture
                    .vault
                    .get_host(fixture.host(index))
                    .unwrap()
                    .group_id,
                None
            );
        }
        assert_eq!(
            fixture.vault.get_host(fixture.host(11)).unwrap().group_id,
            Some(fixture.group("replicas"))
        );
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CompactList),
            fixture.all()
        );
        assert!(
            window
                .try_find(id("home-folder-heading", fixture.group("prod")))
                .is_none()
        );
        assert!(fixture.registry.get(session).is_some());
        assert!(
            !transport.is_closed(),
            "group edits must not close a registry-owned session"
        );
        window.click("home-mode-grid", cx);
        assert_eq!(
            rendered_hosts(window, HostsViewMode::CardGrid),
            fixture.all()
        );
        assert!(
            window
                .try_find(id("home-folder-heading", fixture.group("prod")))
                .is_none()
        );
        assert!(fixture.registry.get(session).is_some());
        assert!(!transport.is_closed());
    });
    harness.close(cx);
}

#[gpui_kit::test]
fn inventory_t15_vault_states_and_selected_transition_lock_do_not_reveal_old_inventory(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    for initialized in [false, true] {
        let fixture = InventoryFixture::empty(initialized);
        let harness = InventoryHarness::open(cx, fixture, HostsViewMode::CompactList, 720.0, 480.0);
        harness.update(cx, |_, _, window, _| {
            assert!(rendered_hosts(window, HostsViewMode::CompactList).is_empty());
            if initialized {
                assert!(window.find("home-empty-state").visible());
                assert!(window.find("home-empty-new-host").visible());
                assert!(window.find("home-import-hosts").visible());
                assert!(window.find("home-empty-import").visible());
                assert!(window.try_find("home-vault-form").is_none());
            } else {
                assert!(window.find("home-vault-form").visible());
                assert!(window.try_find("home-empty-state").is_none());
                assert!(window.try_find("home-toolbar").is_none());
                assert!(window.try_find("home-import-hosts").is_none());
                assert!(window.try_find("home-empty-import").is_none());
            }
        });
        harness.close(cx);
    }
    for (mode, transition) in MODES
        .into_iter()
        .flat_map(|mode| [false, true].map(move |transition| (mode, transition)))
    {
        let fixture = InventoryFixture::mixed();
        fixture
            .settings
            .update(|settings| settings.reduce_motion = false)
            .unwrap();
        let (session, transport) = fixture.register_fixture_session(3);
        let harness = InventoryHarness::open(cx, fixture, mode, 1280.0, 820.0);
        // SourcePresence starts at progress zero. Finish only this entrance
        // animation so native navigation is actionable before the lock test.
        harness.settle(cx);
        cx.executor().advance_clock(Duration::from_millis(500));
        harness.settle(cx);
        harness.update(cx, |_, _, window, cx| {
            set_query(window, "no-such-inventory-record", cx);
        });
        harness.settle(cx);
        harness.update(cx, |_, _, window, _| {
            assert!(window.find("home-empty-state").visible());
            assert!(window.find("home-clear-filter").visible());
            assert!(window.try_find("home-vault-form").is_none());
        });
        harness.click(cx, "home-clear-filter");
        harness.update(cx, |fixture, _, window, cx| {
            if transition {
                click_nav(window, fixture.group("prod"), cx);
            }
            if mode == HostsViewMode::CardGrid {
                window.click("home-mode-list", cx);
                window.render_frame(cx);
            }
            let first = fixture.host(if transition { 3 } else { 0 });
            click_content(window, id("host-select", first), cx);
            window.click("home-header-select-all", cx);
            window.render_frame(cx);
            if mode == HostsViewMode::CardGrid {
                window.click("home-mode-grid", cx);
                window.render_frame(cx);
            }
            assert_batch(window, if transition { 10 } else { 28 });
            if !transition {
                click_content(window, id("host-more", fixture.host(0)), cx);
                assert!(window.find("ctx-host-edit").visible());
                assert!(window.find("ctx-host-sftp").visible());
            }
            // Do not settle the scope transition or the asynchronous Vault
            // event: the current locked render must already remove overlays.
            fixture.vault.lock();
            window.render_frame(cx);
            assert!(window.find("home-vault-form").visible());
            assert!(rendered_hosts(window, mode).is_empty());
            assert!(rendered_groups(window).is_empty());
            for removed in [
                "home-toolbar",
                "home-export-hosts",
                "home-import-hosts",
                "home-empty-import",
                "home-title-count",
                "home-gallery-outgoing",
                "inventory-move-to-group",
                "ctx-host-edit",
                "ctx-host-sftp",
            ] {
                assert!(
                    window.try_find(removed).is_none(),
                    "locked inventory retained {removed}"
                );
            }
            for host in &fixture.hosts {
                assert!(
                    window
                        .try_find(id("home-src-group", host.group_id.unwrap_or_default()))
                        .is_none()
                );
            }
            assert!(fixture.registry.get(session).is_some());
            assert!(!transport.is_closed());
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        harness.settle(cx);
        harness.update(cx, |fixture, _, window, _| {
            assert!(window.find("home-vault-form").visible());
            assert!(rendered_hosts(window, mode).is_empty());
            assert!(rendered_groups(window).is_empty());
            assert!(fixture.registry.get(session).is_some());
            assert!(!transport.is_closed());
        });
        harness.close(cx);
    }
}

#[gpui_kit::test]
fn inventory_t16_four_themes_languages_keyboard_and_recent_keep_session_ownership(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    for mode in MODES {
        let fixture = InventoryFixture::mixed();
        let (session, transport) = fixture.register_fixture_session(3);
        let harness = InventoryHarness::open(cx, fixture, mode, 720.0, 480.0);
        for theme in ["cloud", "stone", "graphite", "abyss"] {
            for language in [AppLanguage::En, AppLanguage::ZhCn] {
                set_theme(&harness.fixture, theme, language);
                harness.settle(cx);
                let invoking_focus = harness.update(cx, |fixture, _, window, cx| {
                    assert_eq!(rendered_hosts(window, mode), fixture.all());
                    assert_count(window, "home-title-count", 28);
                    assert!(window.find("home-new-host").visible());
                    assert!(window.find("home-import-hosts").visible());
                    set_query(window, "只读副本", cx);
                    assert_eq!(rendered_hosts(window, mode), fixture.subtree("replicas"));
                    window.press("enter", cx);
                    assert_eq!(
                        fixture.registry.len(),
                        1,
                        "ordinary Chinese search must not dial"
                    );
                    set_query(window, "", cx);
                    window.press("tab", cx);
                    assert!(window.focused(cx).is_some());
                    window.press("escape", cx);
                    assert_eq!(fixture.registry.len(), 1);
                    window.focused(cx)
                });
                harness.press(
                    cx,
                    if cfg!(target_os = "macos") {
                        "cmd-k"
                    } else {
                        "ctrl-shift-k"
                    },
                );
                harness.update(cx, |fixture, _, window, _| {
                    assert!(window.find("quick-connect-mode").visible());
                    assert_eq!(fixture.registry.len(), 1);
                });
                harness.press(cx, "escape");
                harness.update(cx, |_, _, window, cx| {
                    assert!(window.try_find("quick-connect-mode").is_none());
                    assert_eq!(window.focused(cx), invoking_focus);
                });
                harness.click(cx, "rail-recent");
                harness.update(cx, |_, _, window, _| {
                    assert!(window.find("recent-page").visible());
                    assert!(window.try_find("home-toolbar").is_none());
                    assert!(window.try_find("home-src-recent").is_none());
                });
                harness.click(cx, "rail-hosts");
                harness.update(cx, |fixture, _, window, _| {
                    assert_eq!(rendered_hosts(window, mode), fixture.all());
                    assert!(fixture.registry.get(session).is_some());
                    assert!(!transport.is_closed());
                });
            }
        }
        harness.close(cx);
    }
    // Native marked-text behavior is separately retained by the existing
    // quick_connect::search_miss_and_ime_enter_do_not_connect... library test.
    // A system IME/candidate-window pass still requires main's native review.
}
