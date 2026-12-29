use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions,
    point, px, size,
};
use parking_lot::RwLock;
use pipit_core::external_plugin_service::{
    ExternalPluginService, PluginError, PluginInfo, PluginPreview, PluginStatus,
};
use pipit_core::external_tools::{PLUGIN_FORMAT_VERSION, PluginManifest, ToolId};
use pipit_core::online_plugin_registry::{
    LocalizedText, OnlineInstallPhase, OnlineInstallProgress, OnlineInstallRequest,
    OnlinePluginCatalog, OnlinePluginEntry, OnlinePluginError, OnlinePluginService,
    OnlinePluginTarget, OnlineProgressCallback, OnlineServiceFuture, current_platform_target,
};
use pipit_core::{AppLanguage, ResolvedLanguage, SettingsStore};
use pipit_vault::VaultService;
use tokio_util::sync::CancellationToken;

use super::{
    PendingAction, PluginPanelGlobal, PluginTab, register_external_plugin_service,
    register_online_plugin_service,
};
use crate::settings_window::{SettingsNavGroup, SettingsSection, SettingsWindow};
use crate::themes::ThemeRegistry;

fn install_root() -> PathBuf {
    PathBuf::from(r"C:\Users\测试 用户\Pipit Term\plugins")
}

fn path_for(tool: ToolId) -> PathBuf {
    install_root()
        .join(tool.as_str())
        .join(tool.executable_name())
}

fn row(tool: ToolId, status: PluginStatus, version: Option<&str>) -> PluginInfo {
    PluginInfo {
        tool,
        version: version.map(str::to_owned),
        status,
        executable: path_for(tool),
    }
}

fn all_not_installed() -> Vec<PluginInfo> {
    ToolId::ALL
        .into_iter()
        .map(|tool| row(tool, PluginStatus::NotInstalled, None))
        .collect()
}

fn manifest(tool: ToolId, version: &str) -> PluginManifest {
    PluginManifest {
        format_version: PLUGIN_FORMAT_VERSION,
        tool_id: tool,
        version: version.to_owned(),
        purpose: tool.protocol(),
        executable: tool.executable_name().into(),
    }
}

fn sample_catalog(include_xshell_current_platform: bool) -> OnlinePluginCatalog {
    let platform = current_platform_target();
    let mut plugins = Vec::new();
    for (tool, version) in [
        (ToolId::Xshell, "2.0.0"),
        (ToolId::Putty, "1.2.0"),
        (ToolId::Winscp, "1.1.0"),
        (ToolId::Filezilla, "1.0.0"),
        (ToolId::Xftp, "1.0.0"),
    ] {
        let mut targets = BTreeMap::new();
        let target_platform = if tool == ToolId::Xshell && !include_xshell_current_platform {
            "unsupported-arch".to_owned()
        } else {
            platform.clone()
        };
        targets.insert(
            target_platform,
            OnlinePluginTarget {
                url: format!("https://github.com/example/{tool}.pipit-plugin"),
                sha256: "a".repeat(64),
                size: 400_000,
            },
        );
        plugins.push(OnlinePluginEntry {
            id: tool,
            kind: "tool-adapter".into(),
            purpose: tool.protocol(),
            name: LocalizedText {
                en: tool.display_name().into(),
                zh: format!("{} 中文", tool.display_name()),
            },
            summary: LocalizedText {
                en: format!("Adapter for {}", tool.display_name()),
                zh: format!("{} 适配器简介", tool.display_name()),
            },
            version: version.into(),
            release_tag: format!("plugin-{tool}-v{version}"),
            published_at: Some("2026-12-21T10:00:00Z".into()),
            targets,
        });
    }
    OnlinePluginCatalog {
        schema_version: 1,
        generated_at: Some("2026-12-21T11:00:00Z".into()),
        plugins,
    }
}

struct MockState {
    rows: Vec<PluginInfo>,
    preview_tool: ToolId,
    preview_version: String,
    preview_error: Option<PluginError>,
    remove_error: Option<PluginError>,
    calls: Vec<String>,
}

struct MockService {
    state: Mutex<MockState>,
}

impl MockService {
    fn new(rows: Vec<PluginInfo>) -> Self {
        Self {
            state: Mutex::new(MockState {
                rows,
                preview_tool: ToolId::Putty,
                preview_version: "1.0.0".into(),
                preview_error: None,
                remove_error: None,
                calls: Vec::new(),
            }),
        }
    }

    fn set_preview(&self, tool: ToolId, version: &str, error: Option<PluginError>) {
        let mut state = self.state.lock().unwrap();
        state.preview_tool = tool;
        state.preview_version = version.to_owned();
        state.preview_error = error;
    }

    fn set_remove_error(&self, error: Option<PluginError>) {
        self.state.lock().unwrap().remove_error = error;
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }

    fn rows(&self) -> Vec<PluginInfo> {
        self.state.lock().unwrap().rows.clone()
    }
}

impl ExternalPluginService for MockService {
    fn list(&self) -> Vec<PluginInfo> {
        self.state.lock().unwrap().rows.clone()
    }

    fn preview_package(&self, path: &Path) -> Result<PluginPreview, PluginError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("preview:{}", path.display()));
        if let Some(error) = state.preview_error {
            return Err(error);
        }
        let tool = state.preview_tool;
        let manifest = manifest(tool, &state.preview_version);
        Ok(PluginPreview {
            manifest,
            source: path.to_owned(),
            destination: path_for(tool),
        })
    }

    fn install(&self, preview: &PluginPreview) -> Result<(), PluginError> {
        let mut state = self.state.lock().unwrap();
        let tool = preview.manifest.tool_id;
        state.calls.push(format!(
            "install:{}:{}",
            tool.as_str(),
            preview.manifest.version
        ));
        if let Some(row) = state.rows.iter_mut().find(|row| row.tool == tool) {
            if !matches!(row.status, PluginStatus::Disabled) {
                row.status = PluginStatus::Enabled;
            }
            row.version = Some(preview.manifest.version.clone());
            row.executable = path_for(tool);
        }
        Ok(())
    }

    fn set_enabled(&self, tool: ToolId, enabled: bool) -> Result<(), PluginError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!(
            "{}:{}",
            if enabled { "enable" } else { "disable" },
            tool.as_str()
        ));
        if let Some(row) = state.rows.iter_mut().find(|row| row.tool == tool) {
            if matches!(
                row.status,
                PluginStatus::Enabled | PluginStatus::Disabled | PluginStatus::InUse
            ) {
                row.status = if enabled {
                    PluginStatus::Enabled
                } else {
                    PluginStatus::Disabled
                };
            }
        }
        Ok(())
    }

    fn remove(&self, tool: ToolId) -> Result<(), PluginError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("remove:{}", tool.as_str()));
        if let Some(error) = state.remove_error {
            return Err(error);
        }
        if let Some(row) = state.rows.iter_mut().find(|row| row.tool == tool) {
            row.status = PluginStatus::NotInstalled;
            row.version = None;
            row.executable = path_for(tool);
        }
        Ok(())
    }

    fn usable_path(&self, tool: ToolId) -> Result<PathBuf, PluginError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("usable:{}", tool.as_str()));
        let row = state
            .rows
            .iter()
            .find(|row| row.tool == tool)
            .ok_or(PluginError::Missing)?;
        if matches!(row.status, PluginStatus::Enabled | PluginStatus::Disabled) {
            Ok(row.executable.clone())
        } else {
            Err(PluginError::Missing)
        }
    }
}

struct MockInstallController {
    progress_cb: OnlineProgressCallback,
    finish_tx: tokio::sync::oneshot::Sender<Result<(), OnlinePluginError>>,
    cancel: CancellationToken,
    tool: ToolId,
    version: String,
    local_service: Arc<MockService>,
}

impl MockInstallController {
    fn emit(&self, phase: OnlineInstallPhase, percent: u8) {
        (self.progress_cb)(OnlineInstallProgress {
            phase,
            downloaded_bytes: (u64::from(percent)) * 4_000,
            total_bytes: Some(400_000),
            percent: Some(percent),
        });
    }

    fn complete_ok(self) {
        let preview = PluginPreview {
            manifest: manifest(self.tool, &self.version),
            source: PathBuf::from("online"),
            destination: path_for(self.tool),
        };
        let _ = self.local_service.install(&preview);
        let _ = self.finish_tx.send(Ok(()));
    }

    fn complete_err(self, err: OnlinePluginError) {
        let _ = self.finish_tx.send(Err(err));
    }
}

struct MockOnlineState {
    registry_result: Result<OnlinePluginCatalog, OnlinePluginError>,
    fetch_calls: Vec<Option<String>>,
    hold_installs: bool,
    pending: HashMap<ToolId, MockInstallController>,
}

struct MockOnlineService {
    local_service: Arc<MockService>,
    state: Mutex<MockOnlineState>,
    started_notify: tokio::sync::Notify,
}

impl MockOnlineService {
    fn new(
        local_service: Arc<MockService>,
        registry_result: Result<OnlinePluginCatalog, OnlinePluginError>,
    ) -> Self {
        Self {
            local_service,
            state: Mutex::new(MockOnlineState {
                registry_result,
                fetch_calls: Vec::new(),
                hold_installs: false,
                pending: HashMap::new(),
            }),
            started_notify: tokio::sync::Notify::new(),
        }
    }

    fn set_hold_installs(&self, hold: bool) {
        self.state.lock().unwrap().hold_installs = hold;
    }

    fn set_registry_result(&self, res: Result<OnlinePluginCatalog, OnlinePluginError>) {
        self.state.lock().unwrap().registry_result = res;
    }

    fn fetch_calls(&self) -> Vec<Option<String>> {
        self.state.lock().unwrap().fetch_calls.clone()
    }

    fn take_pending(&self, tool: ToolId) -> Option<MockInstallController> {
        self.state.lock().unwrap().pending.remove(&tool)
    }

    fn pending_count(&self) -> usize {
        self.state.lock().unwrap().pending.len()
    }
}

impl OnlinePluginService for MockOnlineService {
    fn fetch_registry(
        &self,
        mirror: Option<String>,
    ) -> OnlineServiceFuture<'_, Result<OnlinePluginCatalog, OnlinePluginError>> {
        let result = {
            let mut state = self.state.lock().unwrap();
            state.fetch_calls.push(mirror);
            state.registry_result.clone()
        };
        Box::pin(async move { result })
    }

    fn install_online(
        &self,
        request: OnlineInstallRequest,
        on_progress: OnlineProgressCallback,
        cancel: CancellationToken,
    ) -> OnlineServiceFuture<'_, Result<(), OnlinePluginError>> {
        let tool = request.tool;
        let version = request.expected_version.clone();
        let hold = self.state.lock().unwrap().hold_installs;
        if !hold {
            let local_service = Arc::clone(&self.local_service);
            return Box::pin(async move {
                on_progress(OnlineInstallProgress {
                    phase: OnlineInstallPhase::Downloading,
                    downloaded_bytes: 200_000,
                    total_bytes: Some(400_000),
                    percent: Some(50),
                });
                on_progress(OnlineInstallProgress {
                    phase: OnlineInstallPhase::Downloading,
                    downloaded_bytes: 400_000,
                    total_bytes: Some(400_000),
                    percent: Some(100),
                });
                let preview = PluginPreview {
                    manifest: manifest(tool, &version),
                    source: PathBuf::from("online"),
                    destination: path_for(tool),
                };
                local_service.install(&preview)?;
                Ok(())
            });
        }

        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut state = self.state.lock().unwrap();
            state.pending.insert(
                tool,
                MockInstallController {
                    progress_cb: on_progress,
                    finish_tx: tx,
                    cancel: cancel.clone(),
                    tool,
                    version,
                    local_service: Arc::clone(&self.local_service),
                },
            );
        }
        self.started_notify.notify_waiters();

        Box::pin(async move {
            tokio::select! {
                _ = cancel.cancelled() => Err(OnlinePluginError::Cancelled),
                res = rx => res.unwrap_or(Err(OnlinePluginError::Cancelled)),
            }
        })
    }
}

struct SettingsFixture {
    window: AnyWindowHandle,
    settings: Entity<SettingsWindow>,
    settings_store: Arc<SettingsStore>,
    runtime: tokio::runtime::Runtime,
    directory: tempfile::TempDir,
}

impl SettingsFixture {
    fn close(self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, _| window.remove_window())
            .unwrap();
        drop(self.settings);
        drop(self.runtime);
        drop(self.directory);
    }
}

fn open_settings(
    cx: &mut TestAppContext,
    language: AppLanguage,
    service: Arc<MockService>,
    online_service: Option<Arc<MockOnlineService>>,
) -> SettingsFixture {
    cx.background_executor.allow_parking();
    cx.update(gpui_kit::init);
    let directory = tempfile::tempdir().unwrap();
    let settings_store = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings_store
        .update(|settings| {
            settings.language = language;
            settings.reduce_motion = true;
        })
        .unwrap();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (window, settings) = cx.update(|cx| {
        let service: Arc<dyn ExternalPluginService> = service;
        register_external_plugin_service(service, cx);
        if let Some(online) = online_service {
            let online: Arc<dyn OnlinePluginService> = online;
            register_online_plugin_service(online, cx);
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(1400.0), px(1040.0)),
            ))),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| {
                SettingsWindow::new(
                    SettingsSection::ExternalTools,
                    settings_store.clone(),
                    vault.clone(),
                    Arc::new(RwLock::new(ThemeRegistry::new())),
                    runtime.handle().clone(),
                    window,
                    cx,
                )
            })
        })
        .unwrap()
    });
    SettingsFixture {
        window,
        settings,
        settings_store,
        runtime,
        directory,
    }
}

fn is_disabled(window: &gpui_kit::Window, id: impl Into<gpui_kit::ElementId>) -> bool {
    window.find(id).disabled() == Some(true)
}

fn maybe(window: &gpui_kit::Window, id: impl Into<gpui_kit::ElementId>) -> bool {
    window.try_find(id).is_some()
}

fn has_text(window: &gpui_kit::Window, needle: &str) -> bool {
    gpui_kit::base::test_support::texts(window)
        .iter()
        .any(|snapshot| snapshot.text().contains(needle))
}

fn open_tool_menu(window: &mut gpui_kit::Window, index: usize, cx: &mut gpui_kit::App) {
    window.render_frame(cx);
    window.click(("plugin-more", index), cx);
    window.render_frame(cx);
}

fn assert_compact_card_layout(window: &gpui_kit::Window, index: usize, online: bool) {
    let (card_id, accent_id, icon_id, version_id, status_id, summary_id, footer_id) = if online {
        (
            "plugin-online-tool",
            "plugin-online-card-accent",
            "plugin-online-icon",
            "plugin-online-version",
            "plugin-online-status",
            "plugin-online-summary",
            "plugin-online-footer",
        )
    } else {
        (
            "plugin-tool",
            "plugin-card-accent",
            "plugin-icon",
            "plugin-version",
            "plugin-status",
            "plugin-summary",
            "plugin-footer",
        )
    };
    let card = window.find((card_id, index)).bounds();
    let accent = window.find((accent_id, index)).bounds();
    let icon = window.find((icon_id, index)).bounds();
    let version = window.find((version_id, index)).bounds();
    let status = window.find((status_id, index)).bounds();
    let summary = window.find((summary_id, index)).bounds();
    let footer = window.find((footer_id, index)).bounds();
    assert_eq!(card.size.height, px(144.0), "{card_id} {index}: {card:?}");
    assert!(
        accent.origin.y >= card.origin.y + px(6.0)
            && accent.bottom() <= card.bottom() - px(6.0),
        "accent bar extends into card corners: {accent:?}, {card:?}"
    );
    assert!(
        summary.size.height >= px(17.0),
        "summary vertically clipped: {summary:?}"
    );
    assert!(
        summary.size.height <= px(35.0),
        "summary exceeds two lines: {summary:?}"
    );
    for (label, bounds) in [
        ("icon", icon),
        ("version", version),
        ("status", status),
        ("summary", summary),
        ("footer", footer),
    ] {
        assert!(bounds.size.width > px(0.0), "{label} {index}: {bounds:?}");
        assert!(bounds.size.height > px(0.0), "{label} {index}: {bounds:?}");
        assert!(
            bounds.origin.x >= card.origin.x,
            "{label} {index}: {bounds:?}"
        );
        assert!(
            bounds.origin.y >= card.origin.y,
            "{label} {index}: {bounds:?}"
        );
        assert!(
            bounds.right() <= card.right() + px(1.0),
            "{label} {index}: {bounds:?}"
        );
        assert!(
            bounds.bottom() <= card.bottom() + px(1.0),
            "{label} {index}: {bounds:?}"
        );
    }
    assert!(
        icon.right() <= status.origin.x,
        "header overlap: {icon:?}, {status:?}"
    );
    assert!(
        status.origin.y >= version.bottom() - px(1.0),
        "status overlaps title: {version:?}, {status:?}"
    );
    assert!(version.bottom() <= summary.origin.y + px(1.0));
    assert!(icon.bottom() <= summary.origin.y + px(1.0));
    assert!(status.bottom() <= summary.origin.y + px(1.0));
    assert!(summary.bottom() <= footer.origin.y + px(1.0));
    if online {
        let action = window.find(("plugin-online-action", index)).bounds();
        assert!(action.origin.x >= footer.origin.x);
        assert!(action.origin.y >= footer.origin.y);
        assert!(action.right() <= footer.right() + px(1.0));
        assert!(action.bottom() <= footer.bottom() + px(1.0));
        assert!(action.size.width < footer.size.width - px(80.0));
    } else {
        let path = window.find(("plugin-path", index)).bounds();
        assert!(path.origin.y >= footer.origin.y);
        assert!(path.bottom() <= footer.bottom() + px(1.0));
        let action_bounds = window
            .try_find(("plugin-disable", index))
            .or_else(|| window.try_find(("plugin-enable", index)))
            .or_else(|| window.try_find(("plugin-online-update", index)))
            .or_else(|| window.try_find(("plugin-online-reinstall", index)))
            .map(|el| el.bounds());
        if let Some(action) = action_bounds {
            assert!(
                (path.center().y - action.center().y).abs() <= px(1.0),
                "path and action button not vertically aligned: {path:?}, {action:?}"
            );
            assert!(
                (path.size.height - action.size.height).abs() <= px(1.0),
                "path and action button heights differ: {path:?}, {action:?}"
            );
        }
    }
}

async fn wait_rows(cx: &mut TestAppContext, window: AnyWindowHandle, count: usize) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        app.global::<PluginPanelGlobal>().0.read(app).rows.len() == count
    })
    .await;
}

async fn wait_idle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        !panel.local_import_busy && !panel.local_list_loading && panel.tool_tasks.is_empty()
    })
    .await;
}

async fn wait_registry_done(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        !panel.registry_loading
            && (panel.registry_cache.is_some() || panel.registry_error.is_some())
    })
    .await;
}

async fn wait_pending(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        !panel.local_import_busy && panel.pending.is_some()
    })
    .await;
}

async fn wait_error(cx: &mut TestAppContext, window: AnyWindowHandle, expected: PluginError) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        !panel.local_import_busy && panel.tool_tasks.is_empty() && panel.error == Some(expected)
    })
    .await;
}

#[gpui_kit::test]
async fn panel_groups_tools_and_enables_only_applicable_actions(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    rows[0] = row(ToolId::Xshell, PluginStatus::Enabled, Some("1.0.0"));
    rows[1] = row(ToolId::Putty, PluginStatus::Disabled, Some("1.2.0"));
    rows[2] = row(ToolId::Winscp, PluginStatus::Missing, Some("1.0.0"));
    rows[3] = row(ToolId::Filezilla, PluginStatus::InUse, Some("1.0.0"));
    rows[4] = row(ToolId::Xftp, PluginStatus::NotInstalled, None);
    let service = Arc::new(MockService::new(rows));
    let online = Arc::new(MockOnlineService::new(
        service.clone(),
        Ok(sample_catalog(true)),
    ));
    let fixture = open_settings(cx, AppLanguage::En, service.clone(), Some(online.clone()));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;

    // Silent auto-fetch ran once on opening Plugin Management.
    assert_eq!(online.fetch_calls().len(), 1);

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-management-title").label(),
            Some("Plugin Management")
        );
        assert_eq!(window.find("plugin-import").label(), Some("Import local"));
        assert_eq!(window.find("plugin-group-ssh").label(), Some("SSH"));
        assert_eq!(window.find("plugin-group-sftp").label(), Some("SFTP"));
        assert!(!maybe(window, "plugin-empty"));
        assert!(!has_text(window, "Keep each client type"));
        let xshell_card = window.find(("plugin-tool", 0usize)).bounds();
        let putty_card = window.find(("plugin-tool", 1usize)).bounds();
        assert_eq!(xshell_card.origin.y, putty_card.origin.y);
        assert!(xshell_card.origin.x < putty_card.origin.x);
        assert!(xshell_card.size.width >= px(240.0));
        assert!(xshell_card.size.width <= px(256.0));
        assert_eq!(putty_card.size.width, xshell_card.size.width);
        assert!(xshell_card.right() <= putty_card.origin.x);
        for index in 0..4 {
            assert_compact_card_layout(window, index, false);
            for action in ["plugin-copy-path", "plugin-reveal", "plugin-remove"] {
                assert!(!maybe(window, (action, index)));
            }
            assert!(maybe(window, ("plugin-more", index)));
        }

        // Installed cards only show an upgrade button when a newer version exists.
        assert_eq!(
            window.find(("plugin-online-update", 0usize)).label(),
            Some("Upgrade")
        );
        assert!(!maybe(window, ("plugin-online-update", 1usize)));
        assert_eq!(
            window.find(("plugin-online-reinstall", 2usize)).label(),
            Some("Reinstall")
        );

        // Upgrade takes the primary slot; secondary actions live in the menu.
        assert!(!maybe(window, ("plugin-disable", 0usize)));
        assert_eq!(
            window.find(("plugin-enable", 1usize)).label(),
            Some("Enable")
        );
        assert!(!maybe(window, ("plugin-disable", 1usize)));
        assert_eq!(
            window.find(("plugin-disable", 3usize)).label(),
            Some("Disable")
        );
        assert!(!maybe(window, ("plugin-online-update", 3usize)));
        assert!(!maybe(window, ("plugin-tool", 4usize)));

        open_tool_menu(window, 0, cx);
        assert!(!is_disabled(window, ("plugin-copy-path", 0usize)));
        assert!(!is_disabled(window, ("plugin-reveal", 0usize)));
        assert_eq!(
            window.find(("plugin-disable", 0usize)).label(),
            Some("Disable")
        );
        assert!(!maybe(window, ("plugin-enable", 0usize)));
        assert!(!maybe(window, ("plugin-upgrade", 0usize)));
        assert_eq!(
            window.find(("plugin-remove", 0usize)).label(),
            Some("Remove")
        );

        // Switching cards closes the previous menu without altering card bounds.
        open_tool_menu(window, 1, cx);
        assert!(!maybe(window, ("plugin-copy-path", 0usize)));
        assert!(!maybe(window, ("plugin-disable", 0usize)));
        assert_eq!(window.find(("plugin-tool", 0usize)).bounds(), xshell_card);
        assert_eq!(window.find(("plugin-tool", 1usize)).bounds(), putty_card);

        // Disabled: copy and reveal remain available, enable stays primary.
        assert!(!is_disabled(window, ("plugin-copy-path", 1usize)));
        assert!(!is_disabled(window, ("plugin-reveal", 1usize)));
        assert_eq!(
            window.find(("plugin-enable", 1usize)).label(),
            Some("Enable")
        );
        assert!(!maybe(window, ("plugin-disable", 1usize)));
        assert!(!maybe(window, ("plugin-upgrade", 1usize)));
        assert_eq!(
            window.find(("plugin-remove", 1usize)).label(),
            Some("Remove")
        );

        open_tool_menu(window, 2, cx);
        assert!(!maybe(window, ("plugin-copy-path", 1usize)));
        // Missing: copy and reveal are disabled; remove remains.
        assert!(is_disabled(window, ("plugin-copy-path", 2usize)));
        assert!(is_disabled(window, ("plugin-reveal", 2usize)));
        assert!(!maybe(window, ("plugin-upgrade", 2usize)));
        assert_eq!(
            window.find(("plugin-remove", 2usize)).label(),
            Some("Remove")
        );

        open_tool_menu(window, 3, cx);
        assert!(!maybe(window, ("plugin-remove", 2usize)));
        // In use: copy, reveal, upgrade and remove are blocked; disable stays primary.
        assert!(is_disabled(window, ("plugin-copy-path", 3usize)));
        assert!(is_disabled(window, ("plugin-reveal", 3usize)));
        assert!(!maybe(window, ("plugin-upgrade", 3usize)));
        assert!(!maybe(window, ("plugin-remove", 3usize)));
        assert!(!maybe(window, ("plugin-online-update", 3usize)));
        assert_eq!(
            window.find(("plugin-disable", 3usize)).label(),
            Some("Disable")
        );

        // Not imported: no card is rendered on Installed tab.
        assert!(!maybe(window, ("plugin-tool", 4usize)));
    })
    .unwrap();

    cx.update_window(fixture.window, |_, window, cx| {
        open_tool_menu(window, 1, cx);
        window.click(("plugin-copy-path", 1usize), cx);
        window.render_frame(cx);
        assert!(!maybe(window, ("plugin-copy-path", 1usize)));
        assert!(!maybe(window, ("plugin-remove", 1usize)));
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(path_for(ToolId::Putty).to_string_lossy().as_ref())
    );
    fixture.close(cx);
}

#[gpui_kit::test]
async fn plugin_action_menu_dismisses_without_moving_cards(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    rows[0] = row(ToolId::Xshell, PluginStatus::Enabled, Some("1.0.0"));
    rows[1] = row(ToolId::Putty, PluginStatus::Enabled, Some("1.0.0"));
    let service = Arc::new(MockService::new(rows));
    let fixture = open_settings(cx, AppLanguage::En, service.clone(), None);
    wait_rows(cx, fixture.window, 6).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        let card_bounds = window.find(("plugin-tool", 0usize)).bounds();
        open_tool_menu(window, 0, cx);
        assert!(maybe(window, ("plugin-copy-path", 0usize)));
        assert_eq!(window.find(("plugin-tool", 0usize)).bounds(), card_bounds);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!maybe(window, ("plugin-copy-path", 0usize)));
        assert!(!maybe(window, ("plugin-remove", 0usize)));

        open_tool_menu(window, 0, cx);
        window.click("plugin-management-title", cx);
        window.render_frame(cx);
        assert!(!maybe(window, ("plugin-copy-path", 0usize)));
        assert_eq!(window.find(("plugin-tool", 0usize)).bounds(), card_bounds);

        open_tool_menu(window, 0, cx);
        window.click(("plugin-more", 0usize), cx);
        window.render_frame(cx);
        assert!(!maybe(window, ("plugin-remove", 0usize)));

        open_tool_menu(window, 0, cx);
        open_tool_menu(window, 1, cx);
        assert!(!maybe(window, ("plugin-copy-path", 0usize)));
        assert!(maybe(window, ("plugin-copy-path", 1usize)));
        window.click(("plugin-remove", 1usize), cx);
        window.render_frame(cx);
        assert!(!maybe(window, ("plugin-copy-path", 1usize)));
        assert!(maybe(window, "plugin-confirmation"));
        window.click("plugin-action-cancel", cx);
    })
    .unwrap();
    assert!(
        service
            .calls()
            .iter()
            .all(|call| !call.starts_with("remove:"))
    );
    fixture.close(cx);
}

#[gpui_kit::test]
async fn narrow_plugin_cards_stack_without_clipping_or_overlapping(cx: &mut TestAppContext) {
    let rows = ToolId::ALL
        .into_iter()
        .map(|tool| row(tool, PluginStatus::Enabled, Some("1.0.0")))
        .collect();
    let service = Arc::new(MockService::new(rows));
    let online = Arc::new(MockOnlineService::new(
        service.clone(),
        Ok(sample_catalog(true)),
    ));
    let fixture = open_settings(cx, AppLanguage::En, service, Some(online));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;
    cx.simulate_window_resize(fixture.window, size(px(720.0), px(1280.0)));

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        for index in 0..5 {
            assert_compact_card_layout(window, index, false);
            let bounds = window.find(("plugin-tool", index)).bounds();
            assert!(bounds.origin.x >= px(0.0));
            assert!(bounds.right() <= window.viewport_size().width);
        }
        for (first, second) in [(0usize, 1usize), (2, 3), (3, 4)] {
            let first = window.find(("plugin-tool", first)).bounds();
            let second = window.find(("plugin-tool", second)).bounds();
            assert_eq!(first.origin.x, second.origin.x);
            assert_eq!(first.size.width, second.size.width);
            assert!(first.bottom() <= second.origin.y);
        }
        window.click("plugin-tab-online", cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        for index in 0..5 {
            assert_compact_card_layout(window, index, true);
            let bounds = window.find(("plugin-online-tool", index)).bounds();
            assert!(bounds.origin.x >= px(0.0));
            assert!(bounds.right() <= window.viewport_size().width);
        }
        for (first, second) in [(0usize, 1usize), (2, 3), (3, 4)] {
            let first = window.find(("plugin-online-tool", first)).bounds();
            let second = window.find(("plugin-online-tool", second)).bounds();
            assert_eq!(first.origin.x, second.origin.x);
            assert_eq!(first.size.width, second.size.width);
            assert!(first.bottom() <= second.origin.y);
        }
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
async fn empty_state_hides_unimported_tools_and_links_to_online_tab(cx: &mut TestAppContext) {
    let service = Arc::new(MockService::new(all_not_installed()));
    let online = Arc::new(MockOnlineService::new(
        service.clone(),
        Ok(sample_catalog(false)),
    ));
    let fixture = open_settings(cx, AppLanguage::En, service.clone(), Some(online));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-empty").label(),
            Some("No plugins imported yet.")
        );
        assert!(!is_disabled(window, "plugin-import"));
        // Click friendly button to jump to Online tab.
        window.click("plugin-empty-browse-online", cx);
    })
    .unwrap();

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(maybe(window, "plugin-online-group-ssh"));
        assert!(maybe(window, "plugin-online-group-sftp"));
        // Xshell lacks target for current platform => disabled Unsupported.
        assert_eq!(
            window.find(("plugin-online-action", 0usize)).label(),
            Some("Unsupported")
        );
        assert!(is_disabled(window, ("plugin-online-action", 0usize)));
        // PuTTY has target => Install enabled.
        assert_eq!(
            window.find(("plugin-online-action", 1usize)).label(),
            Some("Install")
        );
        assert!(!is_disabled(window, ("plugin-online-action", 1usize)));
    })
    .unwrap();

    // Switch back to Installed tab and verify local import flow still works.
    cx.update_window(fixture.window, |_, window, cx| {
        window.click("plugin-tab-installed", cx);
    })
    .unwrap();
    let package = fixture.directory.path().join("putty.pipit-plugin");
    std::fs::write(&package, b"fixture package").unwrap();
    service.set_preview(ToolId::Putty, "1.0.0", None);
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-import", cx);
    })
    .unwrap();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response({
        let package = package.clone();
        move |_| Some(vec![package])
    });
    wait_pending(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(service.rows()[1].status, PluginStatus::Enabled);
    fixture.close(cx);
}

#[gpui_kit::test]
async fn online_cards_use_single_state_action_button(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    rows[0] = row(ToolId::Xshell, PluginStatus::Enabled, Some("1.0.0"));
    rows[2] = row(ToolId::Winscp, PluginStatus::Enabled, Some("1.1.0"));
    let service = Arc::new(MockService::new(rows));
    let mut catalog = sample_catalog(true);
    catalog.plugins[2].summary = LocalizedText {
        en: "Adapter for WinSCP with a longer description that wraps across two lines".into(),
        zh: "用于连接远程主机的工具适配器，支持会话管理、密钥认证与终端仿真，并可在多平台环境中稳定运行。"
            .into(),
    };
    let online = Arc::new(MockOnlineService::new(service.clone(), Ok(catalog)));
    let fixture = open_settings(cx, AppLanguage::ZhCn, service.clone(), Some(online));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-tab-online", cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(("plugin-online-action", 0usize)).label(),
            Some("更新")
        );
        assert!(!is_disabled(window, ("plugin-online-action", 0usize)));
        assert_eq!(
            window.find(("plugin-online-action", 1usize)).label(),
            Some("安装")
        );
        assert!(!is_disabled(window, ("plugin-online-action", 1usize)));
        assert_eq!(
            window.find(("plugin-online-action", 2usize)).label(),
            Some("已是最新")
        );
        assert!(is_disabled(window, ("plugin-online-action", 2usize)));
        assert_eq!(
            window.find(("plugin-online-status", 1usize)).label(),
            Some("可安装")
        );
        assert_eq!(
            window.find(("plugin-online-status", 0usize)).label(),
            Some("有更新")
        );
        assert!(!has_text(window, "更新到"));
        let ssh_first = window.find(("plugin-online-tool", 0usize)).bounds();
        let ssh_second = window.find(("plugin-online-tool", 1usize)).bounds();
        assert_eq!(ssh_first.origin.y, ssh_second.origin.y);
        assert!(ssh_first.origin.x < ssh_second.origin.x);
        assert!(ssh_first.size.width >= px(240.0));
        assert!(ssh_first.size.width <= px(256.0));
        assert_eq!(ssh_second.size.width, ssh_first.size.width);
        assert!(ssh_first.right() <= ssh_second.origin.x);
        let sftp_first = window.find(("plugin-online-tool", 2usize)).bounds();
        let sftp_second = window.find(("plugin-online-tool", 3usize)).bounds();
        let sftp_third = window.find(("plugin-online-tool", 4usize)).bounds();
        assert_eq!(sftp_first.origin.y, sftp_second.origin.y);
        assert_eq!(sftp_second.origin.y, sftp_third.origin.y);
        assert!(sftp_first.origin.x < sftp_second.origin.x);
        assert!(sftp_second.origin.x < sftp_third.origin.x);
        assert!(sftp_second.right() <= sftp_third.origin.x);
        assert_eq!(sftp_first.size.width, ssh_first.size.width);
        assert_eq!(sftp_second.size.width, ssh_first.size.width);
        assert_eq!(sftp_third.size.width, sftp_first.size.width);
        let wrapped_summary = window.find(("plugin-online-summary", 2usize)).bounds();
        assert!(
            wrapped_summary.size.height >= px(30.0) && wrapped_summary.size.height <= px(35.0),
            "two-line summary height mismatch: {wrapped_summary:?}"
        );
        for index in 0..5 {
            assert_compact_card_layout(window, index, true);
        }
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
async fn concurrent_online_installs_show_progress_support_cancel_and_isolate_errors(
    cx: &mut TestAppContext,
) {
    let service = Arc::new(MockService::new(all_not_installed()));
    let online = Arc::new(MockOnlineService::new(
        service.clone(),
        Ok(sample_catalog(true)),
    ));
    online.set_hold_installs(true);
    let fixture = open_settings(cx, AppLanguage::En, service.clone(), Some(online.clone()));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;

    // Switch to Online tab and start 3 concurrent installs at once (Xshell, PuTTY, WinSCP).
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-tab-online", cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("plugin-online-action", 0usize), cx);
        window.click(("plugin-online-action", 1usize), cx);
        window.click(("plugin-online-action", 2usize), cx);
    })
    .unwrap();

    cx.wait_for(fixture.window, Duration::from_secs(2), |_, _| {
        online.pending_count() == 3
    })
    .await;

    let xshell_ctrl = online.take_pending(ToolId::Xshell).unwrap();
    let putty_ctrl = online.take_pending(ToolId::Putty).unwrap();
    let winscp_ctrl = online.take_pending(ToolId::Winscp).unwrap();

    // Emit progress percentages independently.
    xshell_ctrl.emit(OnlineInstallPhase::Downloading, 42);
    putty_ctrl.emit(OnlineInstallPhase::Downloading, 65);
    winscp_ctrl.emit(OnlineInstallPhase::Downloading, 20);

    cx.wait_for(fixture.window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        matches!(
            panel.tool_tasks.get(&ToolId::Xshell).map(|t| t.phase),
            Some(super::ToolTaskPhase::Downloading {
                percent: Some(42),
                ..
            })
        ) && matches!(
            panel.tool_tasks.get(&ToolId::Putty).map(|t| t.phase),
            Some(super::ToolTaskPhase::Downloading {
                percent: Some(65),
                ..
            })
        ) && matches!(
            panel.tool_tasks.get(&ToolId::Winscp).map(|t| t.phase),
            Some(super::ToolTaskPhase::Downloading {
                percent: Some(20),
                ..
            })
        )
    })
    .await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .find(("plugin-online-progress", 0usize))
                .label()
                .unwrap_or_default()
                .contains("42%")
        );
        assert!(
            window
                .find(("plugin-online-progress", 1usize))
                .label()
                .unwrap_or_default()
                .contains("65%")
        );
        // Cancel WinSCP mid-flight while Xshell and PuTTY keep running.
        window.click(("plugin-online-cancel", 2usize), cx);
    })
    .unwrap();

    cx.wait_for(fixture.window, Duration::from_secs(2), |_, app| {
        !app.global::<PluginPanelGlobal>()
            .0
            .read(app)
            .tool_tasks
            .contains_key(&ToolId::Winscp)
    })
    .await;
    assert!(winscp_ctrl.cancel.is_cancelled());
    drop(winscp_ctrl);

    // Fail PuTTY while Xshell succeeds => isolated error for PuTTY, Xshell installed cleanly.
    putty_ctrl.complete_err(OnlinePluginError::IntegrityMismatch);
    xshell_ctrl.complete_ok();

    wait_idle(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        // Xshell is now Up to date.
        assert_eq!(
            window.find(("plugin-online-action", 0usize)).label(),
            Some("Up to date")
        );
        // PuTTY displays isolated error + Retry button.
        assert!(maybe(window, ("plugin-online-error", 1usize)));
        assert!(maybe(window, ("plugin-online-retry", 1usize)));
        // WinSCP is back to Install (no error after user cancel).
        assert!(!maybe(window, ("plugin-online-error", 2usize)));
        assert_eq!(
            window.find(("plugin-online-action", 2usize)).label(),
            Some("Install")
        );
    })
    .unwrap();

    assert_eq!(service.rows()[0].status, PluginStatus::Enabled);
    assert_eq!(service.rows()[1].status, PluginStatus::NotInstalled);
    assert_eq!(service.rows()[2].status, PluginStatus::NotInstalled);

    // Dismiss PuTTY error.
    cx.update_window(fixture.window, |_, window, cx| {
        window.click(("plugin-online-error-dismiss", 1usize), cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!maybe(window, ("plugin-online-error", 1usize)));
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
async fn mirror_validation_save_reset_and_offline_resilience_work(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    rows[1] = row(ToolId::Putty, PluginStatus::Enabled, Some("1.0.0"));
    let service = Arc::new(MockService::new(rows));
    let online = Arc::new(MockOnlineService::new(
        service.clone(),
        Ok(sample_catalog(true)),
    ));
    let fixture = open_settings(cx, AppLanguage::ZhCn, service.clone(), Some(online.clone()));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;

    // Switch to Online tab.
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("plugin-import").label(), Some("本地导入"));
        window.click("plugin-tab-online", cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        // Mirror popover is closed by default; opening it must not push the toolbar.
        assert!(!maybe(window, "plugin-mirror-form"));
        assert!(maybe(window, "plugin-mirror-toggle"));
        let refresh_bounds = window.find("plugin-registry-refresh").bounds();
        window.click("plugin-mirror-toggle", cx);
        window.render_frame(cx);
        assert!(maybe(window, "plugin-mirror-form"));
        assert_eq!(
            window.find("plugin-registry-refresh").bounds(),
            refresh_bounds
        );
    })
    .unwrap();

    // 1. Reject insecure http:// mirror URL without overwriting saved settings.
    cx.update_window(fixture.window, |_, window, cx| {
        let input = cx
            .global::<PluginPanelGlobal>()
            .0
            .read(cx)
            .mirror_input
            .clone()
            .unwrap();
        input.update(cx, |state, cx| {
            state.set_value("http://insecure.example/", window, cx)
        });
        window.click("plugin-mirror-save", cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(maybe(window, "plugin-mirror-error"));
    })
    .unwrap();
    assert_eq!(fixture.settings_store.snapshot().plugin_github_mirror, None);
    assert_eq!(online.fetch_calls().len(), 1);

    // 2. Save valid HTTPS prefix => normalized, persisted, and auto-refreshed.
    cx.update_window(fixture.window, |_, window, cx| {
        let input = cx
            .global::<PluginPanelGlobal>()
            .0
            .read(cx)
            .mirror_input
            .clone()
            .unwrap();
        input.update(cx, |state, cx| {
            state.set_value("https://gh-proxy.com", window, cx)
        });
        window.click("plugin-mirror-save", cx);
    })
    .unwrap();
    wait_registry_done(cx, fixture.window).await;
    assert_eq!(
        fixture
            .settings_store
            .snapshot()
            .plugin_github_mirror
            .as_deref(),
        Some("https://gh-proxy.com/")
    );
    assert_eq!(
        online.fetch_calls().last().cloned().flatten().as_deref(),
        Some("https://gh-proxy.com/")
    );

    // 3. Offline refresh failure keeps cached list and shows non-blocking error banner + Retry.
    online.set_registry_result(Err(OnlinePluginError::Network("timeout".into())));
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-registry-refresh", cx);
    })
    .unwrap();
    wait_registry_done(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(maybe(window, "plugin-registry-error"));
        assert!(maybe(window, "plugin-registry-retry"));
        // Cached tools stay visible!
        assert!(maybe(window, "plugin-online-group-ssh"));
        assert!(maybe(window, ("plugin-online-tool", 1usize)));
    })
    .unwrap();

    // 4. Re-open Mirror form, Reset clears mirror to None, collapses form, and triggers refresh.
    online.set_registry_result(Ok(sample_catalog(true)));
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!maybe(window, "plugin-mirror-form"));
        window.click("plugin-mirror-toggle", cx);
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(maybe(window, "plugin-mirror-form"));
        window.click("plugin-mirror-reset", cx);
    })
    .unwrap();
    wait_registry_done(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!maybe(window, "plugin-mirror-form"));
    })
    .unwrap();
    assert_eq!(fixture.settings_store.snapshot().plugin_github_mirror, None);
    assert_eq!(online.fetch_calls().last().cloned(), Some(None));

    // Installed tab local management remains fully usable even when registry failed earlier.
    cx.update(|cx| {
        let panel = cx.global::<PluginPanelGlobal>().0.clone();
        panel.update(cx, |panel, cx| {
            panel.active_tab = PluginTab::Installed;
            panel.registry_error = Some("offline".into());
            cx.notify();
        });
    });
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        open_tool_menu(window, 1, cx);
        assert!(!is_disabled(window, ("plugin-disable", 1usize)));
        assert!(!is_disabled(window, "plugin-import"));
        window.click(("plugin-disable", 1usize), cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(service.rows()[1].status, PluginStatus::Disabled);
    fixture.close(cx);
}

#[gpui_kit::test]
async fn import_confirmation_twice_upgraded_path_and_state_stay_consistent(
    cx: &mut TestAppContext,
) {
    let service = Arc::new(MockService::new(all_not_installed()));
    let fixture = open_settings(cx, AppLanguage::En, service.clone(), None);
    wait_rows(cx, fixture.window, 6).await;
    let package = fixture.directory.path().join("putty.pipit-plugin");
    std::fs::write(&package, b"fixture package").unwrap();

    service.set_preview(ToolId::Putty, "1.0.0", None);
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-import", cx);
    })
    .unwrap();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response({
        let package = package.clone();
        move |_| Some(vec![package])
    });
    wait_pending(cx, fixture.window).await;
    cx.update(|cx| {
        let panel = cx.global::<PluginPanelGlobal>().0.read(cx);
        let Some(PendingAction::Import(preview)) = panel.pending.as_ref() else {
            panic!("expected an import preview confirmation");
        };
        assert_eq!(preview.manifest.tool_id, ToolId::Putty);
        assert_eq!(preview.manifest.version, "1.0.0");
        assert!(
            service
                .calls()
                .iter()
                .all(|call| !call.starts_with("install:"))
        );
    });
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-confirmation").label(),
            Some("Import or upgrade this plugin?")
        );
        assert_eq!(
            window.find("plugin-action-confirm").label(),
            Some("Confirm import / upgrade")
        );
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    let path = path_for(ToolId::Putty);
    assert_eq!(service.rows()[1].status, PluginStatus::Enabled);
    assert_eq!(service.rows()[1].executable, path);

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("plugin-disable", 1usize), cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(service.rows()[1].status, PluginStatus::Disabled);

    for (version, expected_installs) in [("1.1.0", 2), ("1.2.0", 3)] {
        service.set_preview(ToolId::Putty, version, None);
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("plugin-import", cx);
        })
        .unwrap();
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response({
            let package = package.clone();
            move |_| Some(vec![package])
        });
        wait_pending(cx, fixture.window).await;
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("plugin-action-confirm", cx);
        })
        .unwrap();
        wait_idle(cx, fixture.window).await;
        assert_eq!(service.rows()[1].status, PluginStatus::Disabled);
        assert_eq!(service.rows()[1].executable, path);
        assert_eq!(service.rows()[1].version.as_deref(), Some(version));
        assert_eq!(
            service
                .calls()
                .iter()
                .filter(|call| call.starts_with("install:putty:"))
                .count(),
            expected_installs
        );
    }

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        open_tool_menu(window, 1, cx);
        window.click(("plugin-remove", 1usize), cx);
    })
    .unwrap();
    wait_pending(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(service.rows()[1].status, PluginStatus::NotInstalled);
    fixture.close(cx);
}

#[gpui_kit::test]
async fn localized_errors_use_plugin_management_wording_without_legacy_actions(
    cx: &mut TestAppContext,
) {
    let mut rows = all_not_installed();
    rows[1] = row(ToolId::Putty, PluginStatus::Enabled, Some("1.0.0"));
    let service = Arc::new(MockService::new(rows));
    let fixture = open_settings(cx, AppLanguage::ZhCn, service.clone(), None);
    wait_rows(cx, fixture.window, 6).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-management-title").label(),
            Some("插件管理")
        );
        assert_eq!(window.find("plugin-import").label(), Some("本地导入"));
        assert_eq!(
            window.find(("plugin-disable", 1usize)).label(),
            Some("停用")
        );
        assert!(!maybe(window, "plugin-empty"));
        for legacy in ["plugin-rebind", "signature", "binding"] {
            assert!(window.try_find(legacy).is_none());
        }
    })
    .unwrap();

    service.set_remove_error(Some(PluginError::Busy));
    cx.update_window(fixture.window, |_, window, cx| {
        open_tool_menu(window, 1, cx);
        window.click(("plugin-remove", 1usize), cx);
    })
    .unwrap();
    wait_pending(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_error(cx, fixture.window, PluginError::Busy).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-error").label(),
            Some("插件使用中，请关闭相关会话后重试。")
        );
    })
    .unwrap();
    service.set_remove_error(None);

    for (error, expected) in [
        (
            PluginError::InvalidPackage,
            "插件包结构无效或已损坏，请重新下载后重试。",
        ),
        (
            PluginError::PermissionDenied,
            "无法写入插件目录，请检查目录权限或改用可写位置。",
        ),
        (PluginError::Missing, "插件文件或状态缺失，请重新导入。"),
        (
            PluginError::UnsafePath,
            "插件包含有不安全路径或文件类型，或目标目录存在其他文件，已拒绝导入。",
        ),
    ] {
        service.set_preview(ToolId::Xshell, "1.0.0", Some(error));
        let package = fixture.directory.path().join("invalid.pipit-plugin");
        std::fs::write(&package, b"fixture").unwrap();
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("plugin-import", cx);
        })
        .unwrap();
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response({
            let package = package.clone();
            move |_| Some(vec![package])
        });
        wait_error(cx, fixture.window, error).await;
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("plugin-error").label(), Some(expected));
            for forbidden in ["签名", "验证", "兼容", "绑定"] {
                assert!(!expected.contains(forbidden));
            }
        })
        .unwrap();
    }
    fixture.close(cx);
}

#[gpui_kit::test]
async fn plugin_cards_keep_fixed_height_through_progress_and_errors(cx: &mut TestAppContext) {
    let rows = ToolId::ALL
        .into_iter()
        .map(|tool| row(tool, PluginStatus::Enabled, Some("1.0.0")))
        .collect();
    let service = Arc::new(MockService::new(rows));
    let online = Arc::new(MockOnlineService::new(
        service.clone(),
        Ok(sample_catalog(true)),
    ));
    let fixture = open_settings(cx, AppLanguage::En, service, Some(online));
    wait_rows(cx, fixture.window, 6).await;
    wait_registry_done(cx, fixture.window).await;

    for width in [1400.0, 720.0] {
        cx.simulate_window_resize(fixture.window, size(px(width), px(1280.0)));
        for online in [false, true] {
            for state in ["summary", "downloading", "verifying", "installing", "error"] {
                cx.update(|cx| {
                    let panel = cx.global::<PluginPanelGlobal>().0.clone();
                    panel.update(cx, |panel, cx| {
                        panel.active_tab = if online {
                            PluginTab::Online
                        } else {
                            PluginTab::Installed
                        };
                        panel.tool_tasks.clear();
                        panel.tool_errors.clear();
                        panel.open_tool_menu = None;
                        for tool in ToolId::ALL {
                            let phase = match state {
                                "downloading" => Some(super::ToolTaskPhase::Downloading {
                                    downloaded: 200_000,
                                    total: Some(400_000),
                                    percent: Some(50),
                                }),
                                "verifying" => Some(super::ToolTaskPhase::Verifying),
                                "installing" => Some(super::ToolTaskPhase::Installing),
                                _ => None,
                            };
                            if let Some(phase) = phase {
                                panel.tool_tasks.insert(
                                    tool,
                                    super::ToolTaskState {
                                        phase,
                                        cancel: Some(CancellationToken::new()),
                                    },
                                );
                            }
                            if state == "error" {
                                panel.tool_errors.insert(
                                    tool,
                                    "A long plugin error message with diagnostic details. "
                                        .repeat(32),
                                );
                            }
                        }
                        cx.notify();
                    });
                });
                cx.update_window(fixture.window, |_, window, cx| {
                    window.render_frame(cx);
                    let (card_id, icon_id, footer_id, body_id) = if online {
                        ("plugin-online-tool", "plugin-online-icon", "plugin-online-footer", match state {
                            "error" => "plugin-online-error",
                            "summary" => "plugin-online-summary",
                            _ => "plugin-online-progress",
                        })
                    } else {
                        ("plugin-tool", "plugin-icon", "plugin-footer", match state {
                            "error" => "plugin-tool-error",
                            "summary" => "plugin-summary",
                            _ => "plugin-progress",
                        })
                    };
                    for index in 0..5usize {
                        let card = window.find((card_id, index)).bounds();
                        let icon = window.find((icon_id, index)).bounds();
                        let body = window.find((body_id, index)).bounds();
                        let footer = window.find((footer_id, index)).bounds();
                        assert_eq!(card.size.height, px(144.0), "{width} {online} {state} {index}: {card:?}");
                        assert!(body.origin.y >= icon.bottom() - px(1.0), "body overlaps header: {width} {online} {state} {body:?}");
                        assert!(body.bottom() <= footer.origin.y + px(1.0), "body overlaps footer: {width} {online} {state} {body:?}, {footer:?}");
                        assert!(body.origin.x >= card.origin.x && body.right() <= card.right());
                        assert!(footer.bottom() <= card.bottom());
                        let controls: &[&str] = match (online, state) {
                            (true, "downloading" | "verifying") => &["plugin-online-cancel"],
                            (false, "downloading" | "verifying") => &["plugin-cancel"],
                            (true, "error") => &["plugin-online-retry", "plugin-online-error-dismiss"],
                            (false, "error") => &["plugin-tool-retry", "plugin-tool-error-dismiss"],
                            _ => &[],
                        };
                        for &control in controls {
                            let bounds = window.find((control, index)).bounds();
                            assert!(bounds.origin.y >= body.origin.y - px(1.0) && bounds.bottom() <= body.bottom() + px(1.0), "clipped control {control}: {width} {online} {state} {bounds:?}, {body:?}");
                            assert!(bounds.origin.x >= body.origin.x && bounds.right() <= body.right() + px(1.0));
                        }
                    }
                }).unwrap();
            }
        }
    }
    fixture.close(cx);
}

#[test]
fn plugin_management_section_is_available_on_every_platform() {
    assert!(SettingsSection::ALL.contains(&SettingsSection::ExternalTools));
    assert!(SettingsSection::ALL.contains(&SettingsSection::RemoteMonitoring));
    assert_eq!(
        SettingsSection::ExternalTools.nav_group(),
        SettingsNavGroup::AiPlugins
    );
    assert_eq!(
        SettingsNavGroup::AiPlugins.title(ResolvedLanguage::ZhCn),
        "智能与插件"
    );
    assert_eq!(
        SettingsSection::SshNetwork.nav_group(),
        SettingsNavGroup::Connections
    );
    assert_eq!(
        SettingsSection::RemoteDesktop.nav_group(),
        SettingsNavGroup::Connections
    );
    assert_eq!(
        SettingsSection::RemoteMonitoring.nav_group(),
        SettingsNavGroup::Connections
    );
    assert_eq!(
        SettingsNavGroup::Connections.title(ResolvedLanguage::ZhCn),
        "连接"
    );
    assert_eq!(
        SettingsSection::VaultSecurity.nav_group(),
        SettingsNavGroup::SecurityData
    );
    assert_eq!(
        SettingsSection::Cloud.nav_group(),
        SettingsNavGroup::SecurityData
    );
    assert_eq!(
        SettingsSection::SessionHistory.nav_group(),
        SettingsNavGroup::SecurityData
    );
    assert_eq!(
        SettingsNavGroup::SecurityData.title(ResolvedLanguage::ZhCn),
        "安全与数据"
    );
    assert_eq!(
        SettingsSection::Keybindings.nav_group(),
        SettingsNavGroup::System
    );
    assert_eq!(SettingsSection::About.nav_group(), SettingsNavGroup::System);
    assert_eq!(
        SettingsSection::SshNetwork.title(ResolvedLanguage::ZhCn),
        "SSH 与 SFTP"
    );
    assert_eq!(
        SettingsSection::RemoteMonitoring.title(ResolvedLanguage::ZhCn),
        "远程监控"
    );
    assert_eq!(
        SettingsSection::Keybindings.title(ResolvedLanguage::ZhCn),
        "快捷键"
    );
    assert_eq!(SettingsSection::About.title(ResolvedLanguage::ZhCn), "关于");
}
