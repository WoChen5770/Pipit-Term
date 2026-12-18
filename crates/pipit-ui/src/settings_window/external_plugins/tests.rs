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
use pipit_core::external_tools::{
    PLUGIN_FORMAT_VERSION, PluginManifest, TOOL_COMMUNICATION_VERSION, ToolId,
};
use pipit_core::{AppLanguage, SettingsStore};
use pipit_vault::VaultService;

use super::{PendingAction, PluginPanelGlobal, register_external_plugin_service};
use crate::settings_window::{SettingsSection, SettingsWindow};
use crate::themes::ThemeRegistry;

fn bound_app_path() -> PathBuf {
    PathBuf::from(r"C:\Users\测试 用户\Pipit Term\pipit-term.exe")
}

fn path_for(tool: ToolId) -> PathBuf {
    PathBuf::from(format!(
        r"C:\Users\测试 用户\AppData\Local\Pipit Term\plugins\{}\{}",
        tool.as_str(),
        tool.executable_name()
    ))
}

fn row(tool: ToolId, status: PluginStatus, version: Option<&str>) -> PluginInfo {
    PluginInfo {
        tool,
        version: version.map(str::to_owned),
        status,
        executable: path_for(tool),
        bound_app: Some(bound_app_path()),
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
        platform: "windows".into(),
        architecture: std::env::consts::ARCH.into(),
        app_version_range: ">=0.1.0, <1.0.0".into(),
        communication_version: TOOL_COMMUNICATION_VERSION,
        executable: tool.executable_name().into(),
        sha256: "0".repeat(64),
    }
}

struct MockState {
    rows: Vec<PluginInfo>,
    preview_tool: ToolId,
    preview_version: String,
    preview_error: Option<PluginError>,
    install_error: Option<PluginError>,
    remove_error: Option<PluginError>,
    rebind_error: Option<PluginError>,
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
                install_error: None,
                remove_error: None,
                rebind_error: None,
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

    fn set_install_error(&self, error: Option<PluginError>) {
        self.state.lock().unwrap().install_error = error;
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
        Ok(PluginPreview {
            manifest: manifest(state.preview_tool, &state.preview_version),
            source: path.to_owned(),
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
        if let Some(error) = state.install_error {
            return Err(error);
        }
        if let Some(row) = state.rows.iter_mut().find(|row| row.tool == tool) {
            row.status = PluginStatus::Ready;
            row.version = Some(preview.manifest.version.clone());
            row.executable = path_for(tool);
            row.bound_app = Some(bound_app_path());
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
            row.bound_app = None;
        }
        Ok(())
    }

    fn rebind(&self, tool: ToolId) -> Result<(), PluginError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("rebind:{}", tool.as_str()));
        if let Some(error) = state.rebind_error {
            return Err(error);
        }
        if let Some(row) = state.rows.iter_mut().find(|row| row.tool == tool) {
            row.status = PluginStatus::Ready;
            row.bound_app = Some(bound_app_path());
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
            .ok_or(PluginError::NotInstalled)?;
        if row.status == PluginStatus::Ready {
            Ok(row.executable.clone())
        } else {
            Err(PluginError::NotInstalled)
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

#[gpui_kit::test]
async fn panel_groups_tools_and_enables_only_verified_actions(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    let mut xshell = row(ToolId::Xshell, PluginStatus::Ready, Some("1.0.0"));
    xshell.executable = PathBuf::from(format!(r"\\?\{}", path_for(ToolId::Xshell).display()));
    rows[0] = xshell;
    rows[1] = row(ToolId::Putty, PluginStatus::BindingChanged, Some("1.0.0"));
    rows[2] = row(ToolId::Winscp, PluginStatus::Missing, Some("1.0.0"));
    rows[3] = row(ToolId::Filezilla, PluginStatus::Incompatible, Some("1.0.0"));
    rows[4] = row(ToolId::Xftp, PluginStatus::Busy, Some("1.0.0"));
    let service = Arc::new(MockService::new(rows));
    let fixture = open_settings(cx, AppLanguage::En, service.clone());
    wait_rows(cx, fixture.window, 5).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-import").label(),
            Some("Import / upgrade plugin")
        );
        assert_eq!(
            window.find("plugin-refresh").label(),
            Some("Refresh status")
        );
        assert_eq!(
            window.find(("plugin-download", 0usize)).label(),
            Some("GitHub download")
        );
        assert!(!is_disabled(window, ("plugin-copy-path", 0usize)));
        assert!(!is_disabled(window, ("plugin-reveal", 0usize)));
        assert!(is_disabled(window, ("plugin-copy-path", 1usize)));
        assert!(is_disabled(window, ("plugin-reveal", 1usize)));
        assert!(is_disabled(window, ("plugin-copy-path", 2usize)));
        assert!(is_disabled(window, ("plugin-copy-path", 3usize)));
        assert!(is_disabled(window, ("plugin-copy-path", 4usize)));
        assert_eq!(
            window.find(("plugin-rebind", 1usize)).label(),
            Some("Bind current application")
        );
        assert!(!is_disabled(window, ("plugin-remove", 0usize)));
        assert!(is_disabled(window, ("plugin-remove", 4usize)));

        assert_eq!(window.find("plugin-group-ssh").label(), Some("SSH"));
        assert_eq!(window.find("plugin-group-sftp").label(), Some("SFTP"));
        for (index, expected) in [
            (0usize, ["Xshell", "1.0.0", "Available"]),
            (1, ["PuTTY", "1.0.0", "Application moved — confirm binding"]),
            (2, ["WinSCP", "1.0.0", "Missing file — reimport"]),
            (3, ["FileZilla", "1.0.0", "Incompatible — update plugin"]),
            (4, ["Xftp", "1.0.0", "In use — close sessions to retry"]),
        ] {
            let label = window
                .find(("plugin-tool", index))
                .label()
                .unwrap_or_default()
                .to_owned();
            for part in expected {
                assert!(
                    label.contains(part),
                    "expected {part:?} in tool card label: {label}"
                );
            }
        }
        window.click(("plugin-download", 0usize), cx);
    })
    .unwrap();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/WoChen5770/Pipit-TTY/releases?q=plugin-xshell-v&expanded=true")
    );
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("plugin-copy-path", 0usize), cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(path_for(ToolId::Xshell).to_string_lossy().as_ref())
    );
    fixture.close(cx);
}

#[gpui_kit::test]
async fn import_preview_upgrade_and_remove_keep_the_absolute_path(cx: &mut TestAppContext) {
    let service = Arc::new(MockService::new(all_not_installed()));
    let fixture = open_settings(cx, AppLanguage::En, service.clone());
    wait_rows(cx, fixture.window, 5).await;
    let package = fixture.directory.path().join("putty.pipit-plugin");
    std::fs::write(&package, b"fixture package").unwrap();

    for (version, expected_installs) in [("1.0.0", 1), ("1.1.0", 2), ("1.2.0", 3)] {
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
        cx.update(|cx| {
            let panel = cx.global::<PluginPanelGlobal>().0.read(cx);
            let Some(PendingAction::Import(preview)) = panel.pending.as_ref() else {
                panic!("expected an import preview confirmation");
            };
            assert_eq!(preview.manifest.tool_id, ToolId::Putty);
            assert_eq!(preview.manifest.version, version);
        });
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("plugin-action-confirm").visible());
            assert_eq!(
                window.find("plugin-confirmation").label(),
                Some("Install this verified plugin?")
            );
            assert_eq!(
                window.find("plugin-action-confirm").label(),
                Some("Confirm installation / upgrade")
            );
            assert_eq!(
                service
                    .calls()
                    .iter()
                    .filter(|call| call.starts_with("install:putty:"))
                    .count(),
                expected_installs - 1,
                "installation must wait for explicit confirmation"
            );
            window.click("plugin-action-confirm", cx);
        })
        .unwrap();
        wait_idle(cx, fixture.window).await;
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("plugin-action-confirm").is_none());
            assert!(!is_disabled(window, ("plugin-copy-path", 1usize)));
            assert!(window.find(("plugin-remove", 1usize)).visible());
        })
        .unwrap();
        let calls = service.calls();
        assert!(calls.contains(&format!("install:putty:{version}")));
        assert_eq!(
            calls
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
    let expected_path = path_for(ToolId::Putty).to_string_lossy().into_owned();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(expected_path.clone())
    );
    assert_eq!(service.rows()[1].executable, PathBuf::from(&expected_path));
    assert_eq!(service.rows()[1].version.as_deref(), Some("1.2.0"));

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
        assert!(window.find("plugin-action-confirm").visible());
        assert_eq!(
            window.find("plugin-confirmation").label(),
            Some("Remove this plugin?")
        );
        assert_eq!(
            window.find("plugin-action-confirm").label(),
            Some("Confirm removal")
        );
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("plugin-action-confirm").is_none());
        assert!(window.try_find(("plugin-remove", 1usize)).is_none());
        assert!(is_disabled(window, ("plugin-copy-path", 1usize)));
    })
    .unwrap();
    let calls = service.calls();
    assert!(calls.contains(&"remove:putty".to_owned()));
    assert_eq!(service.rows()[1].status, PluginStatus::NotInstalled);
    assert!(service.rows()[1].version.is_none());
    assert_eq!(service.rows()[0].status, PluginStatus::NotInstalled);
    fixture.close(cx);
}

#[gpui_kit::test]
async fn rebind_and_localized_errors_are_confirmed_before_mutation(cx: &mut TestAppContext) {
    let mut rows = all_not_installed();
    rows[1] = row(ToolId::Putty, PluginStatus::BindingChanged, Some("1.0.0"));
    let service = Arc::new(MockService::new(rows));
    let fixture = open_settings(cx, AppLanguage::ZhCn, service.clone());
    wait_rows(cx, fixture.window, 5).await;

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-import").label(),
            Some("导入 / 升级插件")
        );
        assert_eq!(window.find("plugin-refresh").label(), Some("刷新状态"));
        assert_eq!(
            window.find(("plugin-download", 1usize)).label(),
            Some("GitHub 下载")
        );
        assert_eq!(
            window.find(("plugin-rebind", 1usize)).label(),
            Some("绑定当前主程序")
        );
        assert!(service.calls().is_empty());
        window.click(("plugin-rebind", 1usize), cx);
    })
    .unwrap();
    wait_pending(cx, fixture.window).await;
    cx.update(|cx| {
        let panel = cx.global::<PluginPanelGlobal>().0.read(cx);
        assert!(matches!(
            panel.pending,
            Some(PendingAction::Rebind(ToolId::Putty))
        ));
    });
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("plugin-action-confirm").visible());
        assert_eq!(
            window.find("plugin-confirmation").label(),
            Some("将此插件绑定到当前主程序？")
        );
        assert_eq!(
            window.find("plugin-action-confirm").label(),
            Some("确认绑定")
        );
        assert!(
            service.calls().is_empty(),
            "rebind must wait for explicit confirmation"
        );
        window.click("plugin-action-confirm", cx);
    })
    .unwrap();
    wait_idle(cx, fixture.window).await;
    assert!(service.calls().contains(&"rebind:putty".to_owned()));
    assert_eq!(service.rows()[1].status, PluginStatus::Ready);
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("plugin-rebind", 1usize)).is_none());
        assert!(!is_disabled(window, ("plugin-copy-path", 1usize)));
    })
    .unwrap();

    service.set_preview(ToolId::Xshell, "1.0.0", Some(PluginError::InvalidSignature));
    let package = fixture.directory.path().join("invalid.pipit-plugin");
    std::fs::write(&package, b"fixture package").unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.click("plugin-import", cx);
    })
    .unwrap();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response({
        let package = package.clone();
        move |_| Some(vec![package])
    });
    wait_error(cx, fixture.window, PluginError::InvalidSignature).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("plugin-error").visible());
        assert_eq!(
            window.find("plugin-error").label(),
            Some("插件签名无效，请重新下载官方插件包。")
        );
        assert!(
            service
                .calls()
                .iter()
                .all(|call| !call.starts_with("install:"))
        );
    })
    .unwrap();

    service.set_preview(ToolId::Xshell, "1.0.0", None);
    service.set_install_error(Some(PluginError::Busy));
    cx.update_window(fixture.window, |_, window, cx| {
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
    wait_error(cx, fixture.window, PluginError::Busy).await;
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("plugin-error").label(),
            Some("插件使用中，请关闭相关会话后重试。")
        );
        assert!(is_disabled(window, ("plugin-copy-path", 0usize)));
    })
    .unwrap();
    assert_eq!(service.rows()[0].status, PluginStatus::NotInstalled);
    fixture.close(cx);
}
