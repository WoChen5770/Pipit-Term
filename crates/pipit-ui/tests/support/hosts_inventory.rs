//! Disposable fixtures and observations for rebuild-native-host-inventory.
//! Keep these records in tests: no real inventory, credentials, or network dial.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::base::test_support::texts;
use gpui_kit::test::{TestQueryExt, TestWindowExt};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, ElementId, Entity, Role, ScrollDelta, SharedString,
    TestAppContext, Window, WindowBounds, WindowOptions, point, px, size,
};
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, AppearanceMode, CoreResult, DesktopScalingMode, HostAppearance, HostGroup, HostOs,
    HostProfile, HostsViewMode, ProtocolConfig, ProxyJumpSpec, RdpConfig, SessionDestination,
    SessionId, SessionMetadata, SessionRegistry, SettingsStore, SshHostConfig, TerminalSize,
    TerminalTransport, TransportOutput, VaultRecordMeta,
};
use pipit_ui::{AppShell, QuickConnect, ThemeRegistry};
use pipit_vault::VaultService;
use uuid::Uuid;

pub const MODES: [HostsViewMode; 2] = [HostsViewMode::CompactList, HostsViewMode::CardGrid];
pub const GROUP_KEYS: [&str; 9] = [
    "prod", "web", "data", "replicas", "dev", "build", "lab", "edge", "desk",
];
pub const TOP_LEVEL: [&str; 5] = ["prod", "dev", "lab", "edge", "desk"];
pub const CARD_HEIGHT: f32 = 198.0;
pub const LIST_HEIGHT: f32 = 54.0;
pub const METRIC_WIDTHS: [f32; 6] = [66.0, 48.0, 48.0, 48.0, 44.0, 82.0];

pub fn id(prefix: &str, uuid: Uuid) -> SharedString {
    format!("{prefix}-{uuid}").into()
}

pub fn host_id(mode: HostsViewMode, uuid: Uuid) -> SharedString {
    id(
        if mode == HostsViewMode::CompactList {
            "home-row"
        } else {
            "home-card"
        },
        uuid,
    )
}

pub struct InventoryFixture {
    pub directory: tempfile::TempDir,
    pub vault: Arc<VaultService>,
    pub settings: Arc<SettingsStore>,
    pub registry: Arc<SessionRegistry>,
    pub groups: HashMap<&'static str, HostGroup>,
    pub hosts: Vec<HostProfile>,
    // Deliberately never drive this runtime. Missing routes additionally protect
    // every fixture if an interaction requests RTT or an SSH connection.
    runtime: tokio::runtime::Runtime,
}

impl InventoryFixture {
    pub fn empty(initialized: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        if initialized {
            vault
                .initialize("disposable inventory test fixture")
                .unwrap();
        }
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::En;
                settings.reduce_motion = true;
                settings.default_shell = "/bin/sh".into();
            })
            .unwrap();
        Self {
            directory,
            vault,
            settings,
            registry: Arc::new(SessionRegistry::new()),
            groups: HashMap::new(),
            hosts: Vec::new(),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        }
    }

    pub fn mixed() -> Self {
        let mut fixture = Self::empty(true);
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
            let parent = parent.map(|key| fixture.group(key));
            let group = fixture.vault.create_group_in(name, parent).unwrap();
            fixture.groups.insert(key, group);
        }
        // Same group membership, names, OS and tags as the native baseline.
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
            let hostname = format!("host-{index:02}.acceptance.invalid");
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
                let mut config = SshHostConfig::new(hostname, 22, "fixture");
                config.proxy_jump.push(ProxyJumpSpec::HostId(Uuid::nil()));
                ProtocolConfig::Ssh(config)
            };
            let host = fixture
                .vault
                .save_host(HostProfile {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: name.into(),
                    group_id: fixture.groups.get(group).map(|group| group.meta.id),
                    tags: vec![tag.into()],
                    protocol,
                    notes: None,
                    appearance: HostAppearance {
                        icon: Some(system),
                        ..Default::default()
                    },
                })
                .unwrap();
            fixture
                .settings
                .update(|settings| {
                    settings.detected_host_os.insert(host.meta.id, system);
                })
                .unwrap();
            fixture.hosts.push(host);
        }
        assert_eq!(fixture.vault.list_hosts().unwrap().len(), 28);
        assert_eq!(fixture.vault.list_groups().unwrap().len(), 9);
        fixture
    }

    pub fn group(&self, key: &str) -> Uuid {
        self.groups[key].meta.id
    }
    pub fn host(&self, index: usize) -> Uuid {
        self.hosts[index].meta.id
    }
    pub fn all(&self) -> BTreeSet<Uuid> {
        self.hosts.iter().map(|host| host.meta.id).collect()
    }
    pub fn ids(&self, indices: &[usize]) -> BTreeSet<Uuid> {
        indices.iter().map(|&index| self.host(index)).collect()
    }

    // Explicit golden membership, independent of the production projection.
    pub fn direct_indices(key: &str) -> &'static [usize] {
        match key {
            "" => &[0, 1, 2],
            "prod" => &[3, 8, 9],
            "web" => &[4, 5, 10],
            "data" => &[6, 7],
            "replicas" => &[11, 12],
            "dev" => &[13, 15, 16],
            "build" => &[14, 17],
            "lab" => &[18, 19, 20, 21],
            "edge" => &[22, 23, 24],
            "desk" => &[25, 26, 27],
            _ => panic!("unknown fixture group {key}"),
        }
    }

    pub fn subtree_indices(key: &str) -> &'static [usize] {
        match key {
            "prod" => &[3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            "data" => &[6, 7, 11, 12],
            "dev" => &[13, 14, 15, 16, 17],
            _ => Self::direct_indices(key),
        }
    }

    pub fn direct(&self, key: &str) -> BTreeSet<Uuid> {
        self.ids(Self::direct_indices(key))
    }
    pub fn subtree(&self, key: &str) -> BTreeSet<Uuid> {
        self.ids(Self::subtree_indices(key))
    }

    pub fn register_fixture_session(&self, index: usize) -> (SessionId, Arc<FixtureTransport>) {
        let host = &self.hosts[index];
        let transport = Arc::new(FixtureTransport {
            closed: AtomicBool::new(false),
        });
        let mut metadata = SessionMetadata::new_terminal(SessionId::new(), &host.name, "SSH");
        metadata.destination = Some(SessionDestination {
            host_profile_id: Some(host.meta.id),
            address: host.connection_address(),
            temporary_ssh: false,
        });
        let session = self
            .registry
            .register_terminal(metadata, transport.clone(), None)
            .unwrap();
        (session, transport)
    }
}

/// Registry ownership fixture, not a protocol implementation or remote login.
pub struct FixtureTransport {
    closed: AtomicBool,
}

impl FixtureTransport {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

impl TerminalTransport for FixtureTransport {
    fn write(&self, _: &[u8]) -> CoreResult<()> {
        Ok(())
    }
    fn resize(&self, _: TerminalSize) -> CoreResult<()> {
        Ok(())
    }
    fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
        None
    }
    fn close(&self) -> CoreResult<()> {
        self.closed.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn protocol_label(&self) -> &'static str {
        "SSH"
    }
}

pub struct InventoryHarness {
    pub fixture: InventoryFixture,
    pub window: AnyWindowHandle,
    pub shell: Entity<AppShell>,
}

impl InventoryHarness {
    pub fn new(cx: &mut TestAppContext, mode: HostsViewMode) -> Self {
        Self::open(cx, InventoryFixture::mixed(), mode, 1280.0, 820.0)
    }

    pub fn open(
        cx: &mut TestAppContext,
        fixture: InventoryFixture,
        mode: HostsViewMode,
        width: f32,
        height: f32,
    ) -> Self {
        fixture
            .settings
            .update(|settings| settings.hosts_view_mode = mode)
            .unwrap();
        let (window, shell) = cx.update(|cx| {
            // Same platform shortcuts as pipit-app, dispatched to AppShell's
            // native action handler rather than a test replacement callback.
            cx.bind_keys([
                gpui_kit::KeyBinding::new("cmd-k", QuickConnect, None),
                gpui_kit::KeyBinding::new("ctrl-shift-k", QuickConnect, None),
            ]);
            let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            fixture.registry.clone(),
                            fixture.vault.clone(),
                            fixture.settings.clone(),
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            fixture.runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        Self {
            fixture,
            window,
            shell,
        }
    }

    pub fn update<R>(
        &self,
        cx: &mut TestAppContext,
        action: impl FnOnce(&InventoryFixture, &Entity<AppShell>, &mut Window, &mut App) -> R,
    ) -> R {
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            action(&self.fixture, &self.shell, window, cx)
        })
        .unwrap()
    }

    pub fn settle(&self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        self.update(cx, |_, _, _, _| {});
    }

    pub fn click(&self, cx: &mut TestAppContext, target: impl Into<ElementId>) {
        let target = target.into();
        self.update(cx, |_, _, window, cx| {
            assert!(
                window.try_find(target.clone()).is_some(),
                "missing observed control {target:?}"
            );
            window.click(target.clone(), cx);
            window.render_frame(cx);
        });
        self.settle(cx);
    }

    pub fn press(&self, cx: &mut TestAppContext, keystroke: &str) {
        self.update(cx, |_, _, window, cx| {
            window.press(keystroke, cx);
            window.render_frame(cx);
        });
        self.settle(cx);
    }

    pub fn resize(&self, cx: &mut TestAppContext, width: f32, height: f32) {
        // Window::resize changes TestWindow's stored bounds without invoking
        // GPUI's native resize callback. Exercise the same path as a user resize.
        cx.simulate_window_resize(self.window, size(px(width), px(height)));
        self.settle(cx);
        self.update(cx, |_, _, window, _| {
            assert_eq!(window.viewport_size(), size(px(width), px(height)));
        });
    }

    pub fn choose_filter(&self, cx: &mut TestAppContext, filter: &'static str, label: &str) {
        self.choose_dropdown(cx, filter, label);
    }

    pub fn choose_dropdown(&self, cx: &mut TestAppContext, trigger: &'static str, label: &str) {
        self.click(cx, trigger);
        self.update(cx, |_, _, window, cx| choose_menu_item(window, label, cx));
        self.settle(cx);
        self.update(cx, |_, _, window, _| {
            assert!(
                window.try_find("popup-menu").is_none(),
                "dropdown popup must dismiss after native event effects settle"
            );
        });
    }

    pub fn close(self, cx: &mut TestAppContext) {
        self.update(cx, |_, shell, window, cx| {
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        });
        cx.run_until_parked();
    }
}

pub fn rendered_hosts(window: &Window, mode: HostsViewMode) -> BTreeSet<Uuid> {
    let prefix = if mode == HostsViewMode::CompactList {
        "home-row-"
    } else {
        "home-card-"
    };
    let mut hosts = BTreeSet::new();
    for element in window.elements() {
        if mode == HostsViewMode::CardGrid
            && let Some(ElementId::Name(name)) = element.path().last()
            && let Some(uuid) = name.strip_prefix("home-card-metrics-")
        {
            let _ = Uuid::parse_str(uuid)
                .unwrap_or_else(|error| panic!("invalid card metrics ID {name:?}: {error}"));
            continue;
        }
        if let Some(ElementId::Name(name)) = element.path().last()
            && let Some(uuid) = name.strip_prefix(prefix)
        {
            let uuid = Uuid::parse_str(uuid)
                .unwrap_or_else(|error| panic!("invalid inventory host ID {name:?}: {error}"));
            assert!(
                hosts.insert(uuid),
                "duplicate rendered host {uuid}: {element:?}"
            );
        }
    }
    hosts
}

pub fn rendered_groups(window: &Window) -> BTreeSet<Uuid> {
    let mut groups = BTreeSet::new();
    for element in window.elements() {
        if let Some(ElementId::Name(name)) = element.path().last()
            && let Some(uuid) = name.strip_prefix("home-folder-heading-")
        {
            let uuid = Uuid::parse_str(uuid).unwrap();
            assert!(
                groups.insert(uuid),
                "duplicate rendered group {uuid}: {element:?}"
            );
        }
    }
    groups
}

pub fn scope_text(window: &Window, scope: impl Into<ElementId>) -> Vec<String> {
    let scope = scope.into();
    let mut result: Vec<_> = texts(window)
        .into_iter()
        .filter(|text| text.path().contains(&scope))
        .map(|text| text.text().to_owned())
        .collect();
    // Read actual native captions within this identity scope, including the
    // scope itself. Plain String children need not register painted text.
    for element in window
        .elements()
        .into_iter()
        .filter(|element| element.path().contains(&scope))
    {
        if let Some(label) = element.label()
            && !result.iter().any(|text| text == label)
        {
            result.push(label.to_owned());
        }
    }
    result
}

pub fn assert_count(window: &Window, scope: impl Into<ElementId>, count: usize) {
    let scope = scope.into();
    let text = scope_text(window, scope.clone());
    assert!(
        text.iter().any(|text| text == &count.to_string()),
        "missing count {count} in {scope:?}: {text:?}"
    );
}

pub fn assert_batch(window: &Window, count: usize) {
    if count == 0 {
        assert!(window.try_find("inventory-move-to-group").is_none());
    } else {
        let button = window.find("inventory-move-to-group");
        assert!(button.visible());
        assert_eq!(
            button.label(),
            Some(format!("Move to Group ({count})").as_str())
        );
    }
}

#[derive(Clone, Copy, Debug)]
pub enum CheckState {
    Empty,
    Mixed,
    Checked,
}

pub fn assert_check(window: &Window, target: impl Into<ElementId>, state: CheckState) {
    let target = window.find(target);
    assert_eq!(
        target.role(),
        Some(Role::CheckBox),
        "checkbox role: {target:?}"
    );
    let (checked, mixed) = match state {
        CheckState::Empty => (false, false),
        CheckState::Mixed => (false, true),
        CheckState::Checked => (true, false),
    };
    assert_eq!(target.checked(), Some(checked), "{state:?}: {target:?}");
    assert_eq!(target.indeterminate(), Some(mixed), "{state:?}: {target:?}");
}

pub fn assert_selected(window: &Window, mode: HostsViewMode, selected: &BTreeSet<Uuid>) {
    for uuid in rendered_hosts(window, mode) {
        assert_check(
            window,
            id("host-select", uuid),
            if selected.contains(&uuid) {
                CheckState::Checked
            } else {
                CheckState::Empty
            },
        );
    }
}

pub fn set_query(window: &mut Window, query: &str, cx: &mut App) {
    let inputs = window.find_all_by_role(Role::TextInput);
    assert_eq!(
        inputs.len(),
        1,
        "expected the native inventory input: {inputs:?}"
    );
    window.click(inputs[0].path().last().unwrap().clone(), cx);
    window.press(
        if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        },
        cx,
    );
    window.press("backspace", cx);
    window.input(query, cx);
    window.render_frame(cx);
}

fn choose_menu_item(window: &mut Window, label: &str, cx: &mut App) {
    assert!(window.find("popup-menu").visible());
    let target = window
        .within("popup-menu")
        .try_find_by_label(label)
        .unwrap_or_else(|| panic!("missing native menu item {label:?}"));
    let role = target
        .role()
        .unwrap_or_else(|| panic!("menu item {label:?} has no native role"));
    let items: Vec<_> = window
        .within("popup-menu")
        .elements()
        .into_iter()
        .filter(|item| item.role() == Some(role) && item.label().is_some())
        .collect();
    let index = items
        .iter()
        .position(|item| item.path() == target.path())
        .unwrap_or_else(|| panic!("menu item {label:?} is absent from native item order"));
    // Match the existing regression's real menu keyboard path. Enter can
    // emit deferred dismissal effects; the harness verifies the next frame.
    for _ in 0..=index {
        window.press("down", cx);
    }
    window.press("enter", cx);
    window.render_frame(cx);
}

pub fn reveal(
    window: &mut Window,
    target: impl Into<ElementId>,
    scroller: &'static str,
    cx: &mut App,
) {
    let target = target.into();
    scroll_into_view(window, target.clone(), scroller, cx);
    let element = window.find(target.clone());
    assert!(
        element.visible(),
        "{target:?} is hidden despite its center being in {scroller}: {}",
        click_diagnostics(window, target.clone())
    );
}

fn scroll_into_view(window: &mut Window, target: ElementId, scroller: &'static str, cx: &mut App) {
    for _ in 0..64 {
        window.render_frame(cx);
        let element = window
            .within(scroller)
            .try_find(target.clone())
            .unwrap_or_else(|| panic!("missing content target {target:?} in {scroller}"));
        let bounds = element.bounds();
        let clip = scroll_clip(window, scroller);
        let center = bounds.center();
        if center.x >= clip.left()
            && center.x < clip.right()
            && center.y >= clip.top()
            && center.y < clip.bottom()
        {
            return;
        }
        assert!(
            center.x >= clip.left() && center.x < clip.right(),
            "horizontal clipping: {}",
            click_diagnostics(window, target.clone())
        );
        let delta = (f32::from(clip.center().y) - f32::from(center.y))
            .clamp(-f32::from(clip.size.height), f32::from(clip.size.height));
        window.scroll(scroller, ScrollDelta::Pixels(point(px(0.0), px(delta))), cx);
        assert_ne!(
            window.within(scroller).find(target.clone()).bounds(),
            bounds,
            "cannot reveal {target:?} in {scroller}: {}",
            click_diagnostics(window, target.clone())
        );
    }
    panic!(
        "scroll limit for {target:?}: {}",
        click_diagnostics(window, target.clone())
    );
}

fn scroll_clip(window: &Window, scroller: &'static str) -> Bounds<gpui_kit::Pixels> {
    let viewport = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
    let clip = window.find(scroller).bounds().intersect(&viewport);
    if scroller == "home-gallery-scroll" {
        let top = window
            .try_find("home-list-header")
            .map_or(clip.top(), |header| {
                clip.top().max(header.bounds().bottom())
            });
        let bottom = window
            .try_find("inventory-batch-dock")
            .map_or(clip.bottom(), |dock| {
                clip.bottom().min(dock.bounds().top() - px(8.0))
            });
        return Bounds::new(
            point(clip.left(), top),
            size(clip.size.width, (bottom - top).max(px(0.0))),
        );
    }
    clip
}

pub fn click_content(window: &mut Window, target: impl Into<ElementId>, cx: &mut App) {
    let target = target.into();
    scroll_into_view(window, target.clone(), "home-gallery-scroll", cx);
    let element = window.within("home-gallery-scroll").find(target.clone());
    if !element.visible() && element.role() == Some(Role::CheckBox) {
        let hover_target = element.path().iter().rev().nth(1).cloned();
        assert!(
            hover_target.is_some(),
            "hidden checkbox {target:?} has no parent row to hover"
        );
        window
            .within("home-gallery-scroll")
            .hover(hover_target.unwrap(), cx);
        window.render_frame(cx);
    }
    let element = window.within("home-gallery-scroll").find(target.clone());
    assert!(
        element.visible(),
        "{target:?} is hidden despite its center being in home-gallery-scroll: {}",
        click_diagnostics(window, target.clone())
    );
    window.within("home-gallery-scroll").click(target, cx);
    window.render_frame(cx);
}

pub fn click_nav(window: &mut Window, uuid: Uuid, cx: &mut App) {
    let target = id("home-src-group", uuid);
    reveal(window, target.clone(), "hosts-hub-navigation", cx);
    window.click(target, cx);
    window.render_frame(cx);
}

pub fn click_diagnostics(window: &Window, target: impl Into<ElementId>) -> String {
    let target = window.find(target);
    let viewport = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
    let gallery = window
        .try_find("home-gallery-scroll")
        .map(|element| element.bounds());
    let clip = if gallery.is_some() {
        scroll_clip(window, "home-gallery-scroll")
    } else {
        viewport
    };
    let header = window
        .try_find("home-list-header")
        .map(|element| element.bounds());
    let center = target.bounds().center();
    let center_in_clip = center.x >= clip.left()
        && center.x < clip.right()
        && center.y >= clip.top()
        && center.y < clip.bottom();
    format!(
        "target={target:?}, center={center:?}, gallery={gallery:?}, fixed_header={header:?}, content_clip={clip:?}, viewport={viewport:?}, center_in_content_clip={center_in_clip}, pointer={:?}",
        window.mouse_position()
    )
}

pub fn set_theme(fixture: &InventoryFixture, theme: &str, language: AppLanguage) {
    fixture
        .settings
        .update(|settings| {
            settings.language = language;
            settings.appearance_mode = if matches!(theme, "cloud" | "stone" | "linen") {
                AppearanceMode::Light
            } else {
                AppearanceMode::Dark
            };
            if matches!(theme, "cloud" | "stone" | "linen") {
                settings.light_theme_id = theme.into();
            } else {
                settings.dark_theme_id = theme.into();
            }
        })
        .unwrap();
}
