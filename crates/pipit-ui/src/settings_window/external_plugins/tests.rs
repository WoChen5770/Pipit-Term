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
use pipit_core::{AppLanguage, ResolvedLanguage, SettingsStore};
use pipit_vault::VaultService;

use super::{PendingAction, PluginPanelGlobal, register_external_plugin_service};
use crate::settings_window::{SettingsNavGroup, SettingsSection, SettingsWindow};
use crate::themes::ThemeRegistry;

fn install_root() -> PathBuf {
    PathBuf::from(r"C:\Users\测试 用户\Pipit Term\plugins")
}

fn path_for(tool: ToolId) -> PathBuf {
    install_root().join(tool.as_str()).join(tool.executable_name())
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
            if matches!(row.status, PluginStatus::Enabled | PluginStatus::Disabled | PluginStatus::InUse)
            {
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

struct SettingsFixture {
    window: AnyWindowHandle,
    settings: Entity<SettingsWindow>,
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
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (window, settings) = cx.update(|cx| {
        let service: Arc<dyn ExternalPluginService> = service;
        register_external_plugin_service(service, cx);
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
        runtime,
        directory,
    }
}

fn is_disabled(window: &gpui_kit::Window, id: impl Into<gpui_kit::ElementId>) -> bool {
    window.find(id).disabled() == Some(true)
}

async fn wait_rows(cx: &mut TestAppContext, window: AnyWindowHandle, count: usize) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        app.global::<PluginPanelGlobal>().0.read(app).rows.len() == count
    })
    .await;
}

async fn wait_idle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        !app.global::<PluginPanelGlobal>().0.read(app).busy
    })
    .await;
}

async fn wait_pending(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        !panel.busy && panel.pending.is_some()
    })
    .await;
}

async fn wait_error(cx: &mut TestAppContext, window: AnyWindowHandle, expected: PluginError) {
    cx.wait_for(window, Duration::from_secs(2), |_, app| {
        let panel = app.global::<PluginPanelGlobal>().0.read(app);
        !panel.busy && panel.error == Some(expected)
    })
    .await;
}

fn maybe(window: &gpui_kit::Window, id: impl Into<gpui_kit::ElementId>) -> bool {
    window.try_find(id).is_some()
}

#[gpui_kit::test]
async fn panel_groups_tools_and_enables_only_applicable_actions(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    rows[0] = row(ToolId::Xshell, PluginStatus::Enabled, Some("1.0.0"));
    rows[1] = row(ToolId::Putty, PluginStatus::Disabled, Some("1.0.0"));
    rows[2] = row(ToolId::Winscp, PluginStatus::Missing, Some("1.0.0"));
    rows[3] = row(ToolId::Filezilla, PluginStatus::InUse, Some("1.0.0"));
    rows[4] = row(ToolId::Xftp, PluginStatus::NotInstalled, None);
    let service = Arc::new(MockService::new(rows));
    let fixture = open_settings(cx, AppLanguage::En, service.clone());
    wait_rows(cx, fixture.window, 5).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("plugin-management-title").label(), Some("Plugin Management"));
        assert_eq!(window.find("plugin-import").label(), Some("Import plugin"));
        assert!(!maybe(window, "plugin-download"));
        assert!(!maybe(window, "plugin-refresh"));
        assert_eq!(window.find("plugin-group-ssh").label(), Some("SSH"));
        assert_eq!(window.find("plugin-group-sftp").label(), Some("SFTP"));
        assert!(!maybe(window, "plugin-empty"));
        // Enabled: copy, reveal, disable, upgrade, remove.
        assert!(!is_disabled(window, ("plugin-copy-path", 0usize)));
        assert!(!is_disabled(window, ("plugin-reveal", 0usize)));
        assert_eq!(window.find(("plugin-disable", 0usize)).label(), Some("Disable"));
        assert!(!maybe(window, ("plugin-enable", 0usize)));
        assert_eq!(window.find(("plugin-upgrade", 0usize)).label(), Some("Upgrade"));
        assert_eq!(window.find(("plugin-remove", 0usize)).label(), Some("Remove"));

        // Disabled: copy and reveal remain available, enable replaces disable.
        assert!(!is_disabled(window, ("plugin-copy-path", 1usize)));
        assert!(!is_disabled(window, ("plugin-reveal", 1usize)));
        assert_eq!(window.find(("plugin-enable", 1usize)).label(), Some("Enable"));
        assert!(!maybe(window, ("plugin-disable", 1usize)));
        assert_eq!(window.find(("plugin-upgrade", 1usize)).label(), Some("Upgrade"));
        assert_eq!(window.find(("plugin-remove", 1usize)).label(), Some("Remove"));

        // Missing: copy, reveal and replace are disabled; remove remains.
        assert!(is_disabled(window, ("plugin-copy-path", 2usize)));
        assert!(is_disabled(window, ("plugin-reveal", 2usize)));
        assert!(!maybe(window, ("plugin-upgrade", 2usize)));
        assert_eq!(window.find(("plugin-remove", 2usize)).label(), Some("Remove"));

        // In use: copy, reveal, upgrade and remove are blocked; disable remains.
        assert!(is_disabled(window, ("plugin-copy-path", 3usize)));
        assert!(is_disabled(window, ("plugin-reveal", 3usize)));
        assert!(!maybe(window, ("plugin-upgrade", 3usize)));
        assert!(!maybe(window, ("plugin-remove", 3usize)));
        assert_eq!(window.find(("plugin-disable", 3usize)).label(), Some("Disable"));

        // Not imported: no card is rendered for this tool.
        assert!(!maybe(window, ("plugin-tool", 4usize)));
        assert!(!maybe(window, ("plugin-copy-path", 4usize)));

        for (index, expected) in [
            (0usize, ["Xshell", "1.0.0", "Enabled"]),
            (1, ["PuTTY", "1.0.0", "Disabled"]),
            (2, ["WinSCP", "1.0.0", "Files missing"]),
            (3, ["FileZilla", "1.0.0", "In use"]),
        ] {
            let label = window
                .find(("plugin-tool", index))
                .label()
                .unwrap_or_default()
                .to_owned();
            for part in expected {
                assert!(label.contains(part), "expected {part:?} in tool card label: {label}");
            }
        }
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("plugin-copy-path", 1usize), cx);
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
async fn empty_state_hides_unimported_tools_until_one_is_imported(cx: &mut TestAppContext) {
    let service = Arc::new(MockService::new(all_not_installed()));
    let fixture = open_settings(cx, AppLanguage::En, service.clone());
    wait_rows(cx, fixture.window, 5).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-empty").label(),
            Some("No plugins imported yet.")
        );
        for index in 0usize..5 {
            assert!(!maybe(window, ("plugin-tool", index)));
        }
        assert!(!maybe(window, "plugin-group-ssh"));
        assert!(!maybe(window, "plugin-group-sftp"));
        assert!(!is_disabled(window, "plugin-import"));
        assert!(!maybe(window, "plugin-download"));
        assert!(!maybe(window, "plugin-refresh"));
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
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!maybe(window, "plugin-empty"));
        assert!(!maybe(window, ("plugin-tool", 0usize)));
        assert!(!maybe(window, "plugin-group-sftp"));
        assert_eq!(window.find("plugin-group-ssh").label(), Some("SSH"));
        let label = window
            .find(("plugin-tool", 1usize))
            .label()
            .unwrap_or_default()
            .to_owned();
        for part in ["PuTTY", "1.0.0", "Enabled"] {
            assert!(label.contains(part), "expected {part:?} in tool card label: {label}");
        }
    })
    .unwrap();
    assert_eq!(service.rows()[1].status, PluginStatus::Enabled);
    assert_eq!(service.rows()[0].status, PluginStatus::NotInstalled);
    fixture.close(cx);
}

#[gpui_kit::test]
async fn import_confirmation_twice_upgraded_path_and_state_stay_consistent(cx: &mut TestAppContext) {
    let service = Arc::new(MockService::new(all_not_installed()));
    let fixture = open_settings(cx, AppLanguage::En, service.clone());
    wait_rows(cx, fixture.window, 5).await;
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

    // Disable first so the two upgrades can prove state and path preservation.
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
            window.click(("plugin-upgrade", 1usize), cx);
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
        window.click(("plugin-copy-path", 1usize), cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(path.to_string_lossy().into_owned())
    );

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("plugin-enable", 1usize), cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(service.rows()[1].status, PluginStatus::Enabled);
    assert_eq!(service.rows()[1].executable, path);
    assert!(service.calls().contains(&"enable:putty".to_owned()));

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("plugin-remove", 1usize), cx);
    })
    .unwrap();
    wait_pending(cx, fixture.window).await;
    cx.update(|cx| {
        let panel = cx.global::<PluginPanelGlobal>().0.read(cx);
        assert!(matches!(
            panel.pending,
            Some(PendingAction::Remove(ToolId::Putty))
        ));
    });
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-confirmation").label(),
            Some("Remove this plugin?")
        );
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(service.rows()[1].status, PluginStatus::NotInstalled);
    assert_eq!(service.rows()[1].version, None);
    assert!(service.calls().contains(&"remove:putty".to_owned()));
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-empty").label(),
            Some("No plugins imported yet.")
        );
    })
    .unwrap();
    fixture.close(cx);
}

#[gpui_kit::test]
async fn localized_errors_use_plugin_management_wording_without_legacy_actions(
    cx: &mut TestAppContext,
) {
    let mut rows = all_not_installed();
    rows[1] = row(ToolId::Putty, PluginStatus::Enabled, Some("1.0.0"));
    let service = Arc::new(MockService::new(rows));
    let fixture = open_settings(cx, AppLanguage::ZhCn, service.clone());
    wait_rows(cx, fixture.window, 5).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-management-title").label(),
            Some("插件管理")
        );
        assert_eq!(window.find("plugin-import").label(), Some("导入插件"));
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

#[test]
fn plugin_management_section_is_available_on_every_platform() {
    assert!(SettingsSection::ALL.contains(&SettingsSection::ExternalTools));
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
        SettingsNavGroup::ConnectionData
    );
    assert_eq!(
        SettingsSection::Keybindings.nav_group(),
        SettingsNavGroup::System
    );
    assert_eq!(
        SettingsSection::About.nav_group(),
        SettingsNavGroup::System
    );
    assert_eq!(
        SettingsSection::Keybindings.title(ResolvedLanguage::ZhCn),
        "快捷键"
    );
    assert_eq!(
        SettingsSection::About.title(ResolvedLanguage::ZhCn),
        "关于"
    );
}
