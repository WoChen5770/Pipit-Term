//! Dual-tab Plugin Management panel with local `.pipit-plugin` import, online
//! GitHub registry browsing, custom mirror configuration, and unlimited
//! concurrent verified installations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::{Disableable, Popover};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::external_plugin_service::{
    ExternalPluginService, PluginError, PluginInfo, PluginPreview, PluginStatus,
};
use pipit_core::external_tools::{ToolId, ToolProtocol};
use pipit_core::online_plugin_registry::{
    OnlineInstallPhase, OnlineInstallProgress, OnlineInstallRequest, OnlinePluginCatalog,
    OnlinePluginEntry, OnlinePluginError, OnlinePluginService, OnlinePluginTarget,
    OnlineUpdateStatus, current_platform_target, format_bytes, normalize_mirror_input,
};
use pipit_core::{ResolvedLanguage, SettingsStore};
use pipit_ui_controls::Button;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use super::icons::SettingsIcon;
use super::settings_input;
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4};
use crate::i18n::tr;
use crate::ui_kit::{
    ProgressTone, StatusChip, inset_group_card, menu_card, menu_divider, menu_header, progress_bar,
    segmented_option, segmented_shell, setting_group_title, surface_card, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

/// Matches `PANE_MAX_WIDTH_PX` in `panes.rs` and the content column width in `mod.rs`.
const PANE_MAX_WIDTH_PX: f32 = 760.0;
const PLUGIN_CARD_WIDTH_PX: f32 = 372.0;
const PLUGIN_CARD_HEIGHT_PX: f32 = 144.0;
const COPY_FEEDBACK_MS: u64 = 2_000;

struct PluginServiceGlobal(Arc<dyn ExternalPluginService>);
impl Global for PluginServiceGlobal {}

struct OnlinePluginServiceGlobal(Arc<dyn OnlinePluginService>);
impl Global for OnlinePluginServiceGlobal {}

struct PluginPanelGlobal(Entity<ExternalPluginsPanel>);
impl Global for PluginPanelGlobal {}

pub fn register_external_plugin_service(service: Arc<dyn ExternalPluginService>, cx: &mut App) {
    cx.set_global(PluginServiceGlobal(service.clone()));
    if let Some(panel) = cx
        .try_global::<PluginPanelGlobal>()
        .map(|global| global.0.clone())
    {
        panel.update(cx, |panel, cx| {
            panel.service = Some(service);
            panel.refresh_local(cx);
        });
    }
}

pub fn register_online_plugin_service(service: Arc<dyn OnlinePluginService>, cx: &mut App) {
    cx.set_global(OnlinePluginServiceGlobal(service.clone()));
    if let Some(panel) = cx
        .try_global::<PluginPanelGlobal>()
        .map(|global| global.0.clone())
    {
        panel.update(cx, |panel, _cx| {
            panel.online_service = Some(service);
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginTab {
    Installed,
    Online,
}

enum PendingAction {
    Import(PluginPreview),
    Remove(ToolId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolTaskPhase {
    Downloading {
        downloaded: u64,
        total: Option<u64>,
        percent: Option<u8>,
    },
    Verifying,
    Installing,
    LocalMutation,
}

struct ToolTaskState {
    phase: ToolTaskPhase,
    cancel: Option<CancellationToken>,
}

enum InstallEvent {
    Progress(OnlineInstallProgress),
    Finished(Result<Vec<PluginInfo>, OnlinePluginError>),
}

pub(crate) struct ExternalPluginsPanel {
    settings: Arc<SettingsStore>,
    runtime: Handle,
    service: Option<Arc<dyn ExternalPluginService>>,
    online_service: Option<Arc<dyn OnlinePluginService>>,
    active_tab: PluginTab,
    rows: Vec<PluginInfo>,
    pending: Option<PendingAction>,
    local_import_busy: bool,
    local_list_loading: bool,
    error: Option<PluginError>,
    registry_loading: bool,
    registry_generation: u64,
    registry_cache: Option<OnlinePluginCatalog>,
    registry_error: Option<String>,
    tool_tasks: HashMap<ToolId, ToolTaskState>,
    tool_errors: HashMap<ToolId, String>,
    mirror_input: Option<Entity<InputState>>,
    mirror_editor_open: bool,
    mirror_error: Option<String>,
    platform_target: String,
    open_tool_menu: Option<ToolId>,
    copied_tool: Option<ToolId>,
    copy_generation: u64,
}

impl ExternalPluginsPanel {
    pub fn init(settings: Arc<SettingsStore>, runtime: Handle, cx: &mut App) {
        if cx.has_global::<PluginPanelGlobal>() {
            return;
        }
        let service = cx
            .try_global::<PluginServiceGlobal>()
            .map(|global| global.0.clone());
        let online_service = cx
            .try_global::<OnlinePluginServiceGlobal>()
            .map(|global| global.0.clone());
        let panel = cx.new(|_| Self {
            settings,
            runtime,
            service,
            online_service,
            active_tab: PluginTab::Installed,
            rows: Vec::new(),
            pending: None,
            local_import_busy: false,
            local_list_loading: false,
            error: None,
            registry_loading: false,
            registry_generation: 0,
            registry_cache: None,
            registry_error: None,
            tool_tasks: HashMap::new(),
            tool_errors: HashMap::new(),
            mirror_input: None,
            mirror_editor_open: false,
            mirror_error: None,
            platform_target: current_platform_target(),
            open_tool_menu: None,
            copied_tool: None,
            copy_generation: 0,
        });
        cx.set_global(PluginPanelGlobal(panel.clone()));
        panel.update(cx, |panel, cx| panel.refresh_local(cx));
    }

    pub fn get_or_init(
        settings: Arc<SettingsStore>,
        runtime: Handle,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::init(settings, runtime, cx);
        cx.global::<PluginPanelGlobal>().0.clone()
    }

    /// Called whenever Plugin Management becomes active (initial open or section switch).
    /// Silently refreshes the online registry without blocking local management.
    pub(crate) fn on_panel_opened(&mut self, cx: &mut Context<Self>) {
        self.open_tool_menu = None;
        self.mirror_editor_open = false;
        self.mirror_error = None;
        if self.online_service.is_some() && !self.registry_loading {
            self.fetch_registry(cx);
        }
    }

    fn ensure_mirror_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.mirror_input {
            return input.clone();
        }
        let current = self
            .settings
            .snapshot()
            .plugin_github_mirror
            .clone()
            .unwrap_or_default();
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("https://gh-proxy.com/ or https://.../registry.json");
            if !current.is_empty() {
                state.set_value(current, window, cx);
            }
            state
        });
        self.mirror_input = Some(input.clone());
        input
    }

    fn refresh_local(&mut self, cx: &mut Context<Self>) {
        if self.local_list_loading {
            return;
        }
        let Some(service) = self.service.clone() else {
            return;
        };
        self.local_list_loading = true;
        let task = self.runtime.spawn_blocking(move || service.list());
        cx.spawn(async move |panel, cx| {
            let result = task.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.local_list_loading = false;
                if let Ok(rows) = result {
                    panel.rows = rows;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fetch_registry(&mut self, cx: &mut Context<Self>) {
        self.fetch_registry_with_force(false, cx);
    }

    fn fetch_registry_with_force(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.registry_loading && !force {
            return;
        }
        let Some(online_service) = self.online_service.clone() else {
            return;
        };
        let mirror = self.settings.snapshot().plugin_github_mirror.clone();
        self.registry_generation = self.registry_generation.wrapping_add(1);
        let generation = self.registry_generation;
        self.registry_loading = true;
        self.registry_error = None;
        let task = self
            .runtime
            .spawn(async move { online_service.fetch_registry(mirror).await });
        cx.spawn(async move |panel, cx| {
            let result = task
                .await
                .unwrap_or_else(|err| Err(OnlinePluginError::Network(err.to_string())));
            let _ = panel.update(cx, |panel, cx| {
                if panel.registry_generation != generation {
                    return;
                }
                let lang = panel.settings.snapshot().language.resolve();
                panel.registry_loading = false;
                match result {
                    Ok(catalog) => {
                        panel.registry_cache = Some(catalog);
                        panel.registry_error = None;
                    }
                    Err(err) => {
                        panel.registry_error = Some(online_error_label(&err, lang));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_mirror(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.settings.snapshot().language.resolve();
        let raw = self
            .mirror_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        match normalize_mirror_input(&raw) {
            Ok(normalized) => {
                if let Err(err) = self.settings.update(|settings| {
                    settings.plugin_github_mirror = normalized.clone();
                }) {
                    self.mirror_error = Some(err.to_string());
                    cx.notify();
                    return;
                }
                self.mirror_error = None;
                self.mirror_editor_open = false;
                if let Some(input) = &self.mirror_input {
                    let display = normalized.unwrap_or_default();
                    input.update(cx, |state, cx| state.set_value(display, window, cx));
                }
                self.fetch_registry_with_force(true, cx);
            }
            Err(err) => {
                self.mirror_error = Some(online_error_label(&err, lang));
                cx.notify();
            }
        }
    }

    fn reset_mirror(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = self.settings.update(|settings| {
            settings.plugin_github_mirror = None;
        }) {
            self.mirror_error = Some(err.to_string());
            cx.notify();
            return;
        }
        self.mirror_error = None;
        self.mirror_editor_open = false;
        if let Some(input) = &self.mirror_input {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.fetch_registry_with_force(true, cx);
    }

    fn start_online_install(
        &mut self,
        tool: ToolId,
        expected_version: String,
        target: OnlinePluginTarget,
        cx: &mut Context<Self>,
    ) {
        if self.tool_tasks.contains_key(&tool) {
            return;
        }
        let lang = self.settings.snapshot().language.resolve();
        let Some(online_service) = self.online_service.clone() else {
            self.tool_errors.insert(
                tool,
                tr(
                    lang,
                    "Online plugin service is unavailable.",
                    "在线插件服务不可用。",
                )
                .to_owned(),
            );
            cx.notify();
            return;
        };
        let local_service = self.service.clone();
        let mirror = self.settings.snapshot().plugin_github_mirror.clone();
        let cancel = CancellationToken::new();
        let total = (target.size > 0).then_some(target.size);

        self.tool_errors.remove(&tool);
        self.tool_tasks.insert(
            tool,
            ToolTaskState {
                phase: ToolTaskPhase::Downloading {
                    downloaded: 0,
                    total,
                    percent: total.map(|_| 0),
                },
                cancel: Some(cancel.clone()),
            },
        );

        let (tx, rx) = async_channel::unbounded::<InstallEvent>();
        let tx_progress = tx.clone();
        let on_progress = Arc::new(move |progress: OnlineInstallProgress| {
            let _ = tx_progress.try_send(InstallEvent::Progress(progress));
        });

        let request = OnlineInstallRequest {
            tool,
            expected_version,
            target,
            mirror,
        };

        self.runtime.spawn(async move {
            let outcome = online_service
                .install_online(request, on_progress, cancel)
                .await;
            let final_event = match outcome {
                Ok(()) => {
                    let rows = if let Some(svc) = local_service {
                        tokio::task::spawn_blocking(move || svc.list())
                            .await
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    InstallEvent::Finished(Ok(rows))
                }
                Err(err) => InstallEvent::Finished(Err(err)),
            };
            let _ = tx.send(final_event).await;
        });

        cx.spawn(async move |panel, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = panel.update(cx, |panel, cx| {
                    match event {
                        InstallEvent::Progress(progress) => {
                            if let Some(task) = panel.tool_tasks.get_mut(&tool) {
                                task.phase = match progress.phase {
                                    OnlineInstallPhase::Downloading => ToolTaskPhase::Downloading {
                                        downloaded: progress.downloaded_bytes,
                                        total: progress.total_bytes,
                                        percent: progress.percent,
                                    },
                                    OnlineInstallPhase::Verifying => ToolTaskPhase::Verifying,
                                    OnlineInstallPhase::Installing => ToolTaskPhase::Installing,
                                };
                            }
                        }
                        InstallEvent::Finished(Ok(rows)) => {
                            panel.tool_tasks.remove(&tool);
                            panel.tool_errors.remove(&tool);
                            if !rows.is_empty() || panel.service.is_none() {
                                panel.rows = rows;
                            }
                        }
                        InstallEvent::Finished(Err(OnlinePluginError::Cancelled)) => {
                            panel.tool_tasks.remove(&tool);
                        }
                        InstallEvent::Finished(Err(err)) => {
                            panel.tool_tasks.remove(&tool);
                            let lang = panel.settings.snapshot().language.resolve();
                            panel
                                .tool_errors
                                .insert(tool, online_error_label(&err, lang));
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn cancel_tool_task(&mut self, tool: ToolId, cx: &mut Context<Self>) {
        if let Some(token) = self
            .tool_tasks
            .get(&tool)
            .and_then(|task| task.cancel.as_ref())
        {
            token.cancel();
            cx.notify();
        }
    }

    fn run_local_import_work<T: Send + 'static>(
        &mut self,
        job: impl FnOnce(Arc<dyn ExternalPluginService>) -> Result<T, PluginError> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.local_import_busy {
            return;
        }
        let Some(service) = self.service.clone() else {
            self.error = Some(PluginError::Io);
            cx.notify();
            return;
        };
        self.local_import_busy = true;
        self.error = None;
        let task = self.runtime.spawn_blocking(move || job(service));
        cx.spawn(async move |panel, cx| {
            let result = task.await.unwrap_or(Err(PluginError::Io));
            let _ = panel.update(cx, |panel, cx| {
                panel.local_import_busy = false;
                match result {
                    Ok(value) => done(panel, value, cx),
                    Err(error) => panel.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run_tool_local_work<T: Send + 'static>(
        &mut self,
        tool: ToolId,
        job: impl FnOnce(Arc<dyn ExternalPluginService>) -> Result<T, PluginError> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.tool_tasks.contains_key(&tool) {
            return;
        }
        let Some(service) = self.service.clone() else {
            self.error = Some(PluginError::Io);
            cx.notify();
            return;
        };
        self.error = None;
        self.tool_errors.remove(&tool);
        self.tool_tasks.insert(
            tool,
            ToolTaskState {
                phase: ToolTaskPhase::LocalMutation,
                cancel: None,
            },
        );
        let task = self.runtime.spawn_blocking(move || job(service));
        cx.spawn(async move |panel, cx| {
            let result = task.await.unwrap_or(Err(PluginError::Io));
            let _ = panel.update(cx, |panel, cx| {
                panel.tool_tasks.remove(&tool);
                match result {
                    Ok(value) => done(panel, value, cx),
                    Err(error) => panel.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.run_local_import_work(
            move |service| service.preview_package(&path),
            |panel, preview, _| {
                panel.pending = Some(PendingAction::Import(preview));
            },
            cx,
        );
    }

    fn choose_package(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.local_import_busy {
            return;
        }
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                tr(
                    self.settings.snapshot().language.resolve(),
                    "Select a .pipit-plugin package",
                    "选择 .pipit-plugin 插件包",
                )
                .into(),
            ),
        });
        cx.spawn_in(window, async move |panel, cx| {
            let Some(path) = choice
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|mut paths| paths.pop())
            else {
                return;
            };
            let _ = panel.update(cx, |panel, cx| panel.load_preview(path, cx));
        })
        .detach();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.pending.take() else {
            return;
        };
        match action {
            PendingAction::Import(preview) => {
                self.run_local_import_work(
                    move |service| {
                        service.install(&preview)?;
                        Ok(service.list())
                    },
                    |panel, rows, _| panel.rows = rows,
                    cx,
                );
            }
            PendingAction::Remove(tool) => {
                self.run_tool_local_work(
                    tool,
                    move |service| {
                        service.remove(tool)?;
                        Ok(service.list())
                    },
                    |panel, rows, _| panel.rows = rows,
                    cx,
                );
            }
        }
    }

    fn set_enabled(&mut self, tool: ToolId, enabled: bool, cx: &mut Context<Self>) {
        self.run_tool_local_work(
            tool,
            move |service| {
                service.set_enabled(tool, enabled)?;
                Ok(service.list())
            },
            |panel, rows, _| panel.rows = rows,
            cx,
        );
    }

    fn use_path(&mut self, tool: ToolId, reveal: bool, cx: &mut Context<Self>) {
        self.run_tool_local_work(
            tool,
            move |service| service.usable_path(tool),
            move |panel, path, cx| {
                if reveal {
                    cx.reveal_path(&path);
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(display_path(&path)));
                    panel.copied_tool = Some(tool);
                    panel.copy_generation = panel.copy_generation.wrapping_add(1);
                    let generation = panel.copy_generation;
                    let executor = cx.background_executor().clone();
                    cx.spawn(async move |panel, cx| {
                        executor
                            .timer(Duration::from_millis(COPY_FEEDBACK_MS))
                            .await;
                        let _ = panel.update(cx, |panel, cx| {
                            if panel.copy_generation == generation {
                                panel.copied_tool = None;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            },
            cx,
        );
    }

    fn online_status_for(&self, tool: ToolId) -> Option<OnlineUpdateStatus> {
        let catalog = self.registry_cache.as_ref()?;
        let local = self.rows.iter().find(|row| row.tool == tool);
        Some(catalog.status_for(tool, local, &self.platform_target))
    }

    fn online_entry_and_target(
        &self,
        tool: ToolId,
    ) -> Option<(OnlinePluginEntry, OnlinePluginTarget)> {
        let entry = self.registry_cache.as_ref()?.entry(tool)?.clone();
        let target = entry.target_for(&self.platform_target)?.clone();
        Some((entry, target))
    }

    fn render_detail_row(
        &self,
        label: &'static str,
        value: String,
        mono: bool,
        palette: &UiSemanticPalette,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_3))
            .child(
                div()
                    .w(px(88.0))
                    .flex_shrink_0()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(label),
            )
            .child(
                truncate_text(value)
                    .text_size(palette.font_caption())
                    .text_color(palette.text_primary)
                    .when(mono, |el| el.font_family(ui_mono_font())),
            )
            .into_any_element()
    }

    fn render_confirmation(
        &self,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let action = self.pending.as_ref()?;
        let is_remove = matches!(action, PendingAction::Remove(_));
        let confirm_busy = match action {
            PendingAction::Import(_) => self.local_import_busy,
            PendingAction::Remove(tool) => self.tool_tasks.contains_key(tool),
        };
        let (title, button, details) = match action {
            PendingAction::Import(preview) => (
                tr(lang, "Import or upgrade this plugin?", "导入或升级此插件？"),
                tr(lang, "Confirm import / upgrade", "确认导入 / 升级"),
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.0))
                    .p(px(SPACE_3))
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_hairline)
                    .child(self.render_detail_row(
                        tr(lang, "Tool", "工具"),
                        preview.manifest.tool_id.display_name().to_owned(),
                        false,
                        palette,
                    ))
                    .child(self.render_detail_row(
                        tr(lang, "Version", "版本"),
                        preview.manifest.version.clone(),
                        true,
                        palette,
                    ))
                    .child(self.render_detail_row(
                        tr(lang, "Purpose", "用途"),
                        protocol_label(preview.manifest.purpose).to_owned(),
                        true,
                        palette,
                    ))
                    .child(self.render_detail_row(
                        tr(lang, "Install Path", "安装路径"),
                        display_path(&preview.destination),
                        true,
                        palette,
                    ))
                    .into_any_element(),
            ),
            PendingAction::Remove(tool) => (
                tr(lang, "Remove this plugin?", "移除此插件？"),
                tr(lang, "Confirm removal", "确认移除"),
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .rounded(palette.radius_control())
                    .bg(palette.danger_bg)
                    .border_1()
                    .border_color(palette.danger_dot.opacity(0.28))
                    .child(
                        div()
                            .flex_shrink_0()
                            .pt(px(1.0))
                            .text_color(palette.danger_fg)
                            .child(Icon::new(IconName::TriangleAlert).xsmall()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .text_color(palette.danger_fg)
                            .child(format!(
                                "{}{}{}",
                                tool.display_name(),
                                tr(lang, " — ", "："),
                                tr(
                                    lang,
                                    "Restore the original client path in your bastion first.",
                                    "请先在堡垒机中恢复原客户端路径。",
                                )
                            )),
                    )
                    .into_any_element(),
            ),
        };
        let confirm_button = Button::new("plugin-action-confirm")
            .small()
            .loading(confirm_busy)
            .label(button)
            .disabled(confirm_busy);
        let confirm_button = if is_remove {
            confirm_button.danger()
        } else {
            confirm_button.primary()
        }
        .on_click(cx.listener(|panel, _, _, cx| panel.confirm(cx)));
        Some(
            v_flex()
                .id("plugin-confirmation")
                .role(Role::Group)
                .aria_label(title)
                .test_support()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_3))
                .px(palette.style.inset_row_px())
                .py(palette.style.inset_row_py())
                .rounded(palette.radius_card())
                .border_1()
                .border_color(if is_remove {
                    palette.danger_dot.opacity(0.4)
                } else {
                    palette.accent_line
                })
                .bg(palette.card)
                .child(
                    div()
                        .text_size(palette.font_body())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .child(details)
                .child(
                    h_flex()
                        .justify_end()
                        .gap(px(SPACE_2))
                        .child(
                            Button::new("plugin-action-cancel")
                                .small()
                                .ghost()
                                .label(tr(lang, "Cancel", "取消"))
                                .disabled(confirm_busy)
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    panel.pending = None;
                                    cx.notify();
                                })),
                        )
                        .child(confirm_button),
                )
                .into_any_element(),
        )
    }

    fn render_tool_progress(
        &self,
        tool: ToolId,
        index: usize,
        task: &ToolTaskState,
        cancel_id: &'static str,
        progress_id: &'static str,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (fraction, label, can_cancel) = match task.phase {
            ToolTaskPhase::Downloading {
                downloaded,
                total,
                percent,
            } => {
                let pct_text = match percent {
                    Some(pct) => format!("{pct}%"),
                    None => format_bytes(downloaded),
                };
                let frac = percent.map(|p| p as f32 / 100.0).unwrap_or(0.0);
                let detail = match total {
                    Some(t) if t > 0 => format!(
                        "{} {pct_text} ({} / {})",
                        tr(lang, "Downloading", "下载中"),
                        format_bytes(downloaded),
                        format_bytes(t)
                    ),
                    _ => format!("{} {pct_text}", tr(lang, "Downloading", "下载中")),
                };
                (frac, detail, task.cancel.is_some())
            }
            ToolTaskPhase::Verifying => (
                1.0,
                tr(lang, "Verifying…", "正在校验…").to_owned(),
                task.cancel.is_some(),
            ),
            ToolTaskPhase::Installing => {
                (1.0, tr(lang, "Installing…", "正在安装…").to_owned(), false)
            }
            ToolTaskPhase::LocalMutation => return None,
        };
        Some(
            h_flex()
                .id((progress_id, index))
                .role(Role::Status)
                .aria_label(label.clone())
                .test_support()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(SPACE_2))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.0))
                        .child(progress_bar(fraction, ProgressTone::Default, palette))
                        .child(
                            truncate_text(label)
                                .text_size(palette.font_micro())
                                .font_family(ui_mono_font())
                                .text_color(palette.text_secondary),
                        ),
                )
                .when(can_cancel, |row| {
                    row.child(
                        Button::new((cancel_id, index))
                            .small()
                            .ghost()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel.cancel_tool_task(tool, cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_tool_error(
        &self,
        tool: ToolId,
        index: usize,
        error_text: &str,
        error_id: &'static str,
        retry_id: &'static str,
        dismiss_id: &'static str,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let retry_payload = self.online_entry_and_target(tool);
        h_flex()
            .id((error_id, index))
            .role(Role::Status)
            .aria_label(error_text.to_owned())
            .test_support()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_1))
            .text_color(palette.danger_fg)
            .child(
                Button::new((error_id, index + ToolId::ALL.len()))
                    .small()
                    .ghost()
                    .flex_shrink_0()
                    .icon(IconName::TriangleAlert)
                    .accessibility_label(error_text.to_owned())
                    .tooltip(error_text.to_owned()),
            )
            .child(
                truncate_text(error_text.to_owned())
                    .flex_1()
                    .min_w_0()
                    .text_size(palette.font_caption()),
            )
            .when_some(retry_payload, |row, (entry, target)| {
                let version = entry.version.clone();
                row.child(
                    Button::new((retry_id, index))
                        .small()
                        .outline()
                        .flex_shrink_0()
                        .label(tr(lang, "Retry", "重试"))
                        .disabled(self.tool_tasks.contains_key(&tool))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.start_online_install(tool, version.clone(), target.clone(), cx);
                        })),
                )
            })
            .child(
                Button::new((dismiss_id, index))
                    .small()
                    .ghost()
                    .flex_shrink_0()
                    .icon(IconName::Close)
                    .accessibility_label(tr(lang, "Dismiss", "关闭"))
                    .tooltip(tr(lang, "Dismiss", "关闭"))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.tool_errors.remove(&tool);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_tool_menu(
        &self,
        info: &PluginInfo,
        index: usize,
        show_state_action: bool,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tool = info.tool;
        let busy = self.tool_tasks.contains_key(&tool);
        let can_use_path = matches!(info.status, PluginStatus::Enabled | PluginStatus::Disabled);
        let is_open = self.open_tool_menu == Some(tool);
        let mut popover = Popover::new(("plugin-more-popover", index))
            .anchor(Anchor::TopRight)
            .offset(px(4.0))
            .open(is_open)
            .trigger(
                Button::new(("plugin-more", index))
                    .small()
                    .ghost()
                    .icon(IconName::Ellipsis)
                    .accessibility_label(tr(lang, "More actions", "更多操作"))
                    .tooltip(tr(lang, "More actions", "更多操作"))
                    .aria_expanded(is_open)
                    .disabled(busy),
            )
            .on_open_change(cx.listener(move |panel, open: &bool, _, cx| {
                if *open {
                    panel.open_tool_menu = Some(tool);
                } else if panel.open_tool_menu == Some(tool) {
                    panel.open_tool_menu = None;
                }
                cx.notify();
            }));

        if is_open {
            let copy_label = if self.copied_tool == Some(tool) {
                tr(lang, "Copied", "已复制")
            } else {
                tr(lang, "Copy Path", "复制路径")
            };
            let copy_icon = if self.copied_tool == Some(tool) {
                IconName::Check
            } else {
                IconName::Copy
            };
            let header = menu_header(
                SettingsIcon::Plugins
                    .icon()
                    .xsmall()
                    .text_color(palette.accent_ink(palette.popover))
                    .into_any_element(),
                tool.display_name(),
                palette,
            );
            let menu = menu_card(palette)
                .id(("plugin-menu", index))
                .role(Role::Menu)
                .aria_label(tr(lang, "Plugin actions", "插件操作"))
                .test_support()
                .w(px(208.0))
                .child(header)
                .child(plugin_menu_item(
                    ("plugin-copy-path", index),
                    copy_icon,
                    copy_label,
                    false,
                    busy || !can_use_path,
                    palette,
                    cx.listener(move |panel, _, _, cx| {
                        panel.open_tool_menu = None;
                        panel.use_path(tool, false, cx);
                    }),
                ))
                .child(plugin_menu_item(
                    ("plugin-reveal", index),
                    IconName::FolderOpen,
                    tr(lang, "Reveal File", "定位文件"),
                    false,
                    busy || !can_use_path,
                    palette,
                    cx.listener(move |panel, _, _, cx| {
                        panel.open_tool_menu = None;
                        panel.use_path(tool, true, cx);
                    }),
                ))
                .when(
                    show_state_action && info.status == PluginStatus::Disabled,
                    |menu| {
                        menu.child(plugin_menu_item(
                            ("plugin-enable", index),
                            IconName::Eye,
                            tr(lang, "Enable", "启用"),
                            false,
                            busy,
                            palette,
                            cx.listener(move |panel, _, _, cx| {
                                panel.open_tool_menu = None;
                                panel.set_enabled(tool, true, cx);
                            }),
                        ))
                    },
                )
                .when(
                    show_state_action
                        && matches!(info.status, PluginStatus::Enabled | PluginStatus::InUse),
                    |menu| {
                        menu.child(plugin_menu_item(
                            ("plugin-disable", index),
                            IconName::EyeOff,
                            tr(lang, "Disable", "停用"),
                            false,
                            busy,
                            palette,
                            cx.listener(move |panel, _, _, cx| {
                                panel.open_tool_menu = None;
                                panel.set_enabled(tool, false, cx);
                            }),
                        ))
                    },
                )
                .when(info.status != PluginStatus::InUse, |menu| {
                    menu.child(menu_divider(palette)).child(plugin_menu_item(
                        ("plugin-remove", index),
                        IconName::Delete,
                        tr(lang, "Remove", "移除"),
                        true,
                        busy,
                        palette,
                        cx.listener(move |panel, _, _, cx| {
                            panel.open_tool_menu = None;
                            panel.pending = Some(PendingAction::Remove(tool));
                            cx.notify();
                        }),
                    ))
                });
            popover = popover.content(move |_, _, _| menu);
        }
        popover.into_any_element()
    }

    fn render_installed_tool(
        &self,
        info: &PluginInfo,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tool = info.tool;
        let index = ToolId::ALL
            .iter()
            .position(|entry| *entry == tool)
            .unwrap_or(0);
        let status = info.status;
        let active_task = self.tool_tasks.get(&tool);
        let tool_busy = active_task.is_some();
        let version = info.version.as_deref().unwrap_or("—");
        let online_status = self.online_status_for(tool);
        let (status_text, status_tone) = match status {
            PluginStatus::Enabled
                if matches!(
                    &online_status,
                    Some(OnlineUpdateStatus::UpdateAvailable { .. })
                ) =>
            {
                (tr(lang, "Update available", "有更新"), StatusChip::Accent)
            }
            PluginStatus::Enabled => (status_chip_label(status, lang), StatusChip::Ok),
            PluginStatus::Disabled | PluginStatus::NotInstalled => {
                (status_chip_label(status, lang), StatusChip::Neutral)
            }
            PluginStatus::InUse => (status_chip_label(status, lang), StatusChip::Warn),
            PluginStatus::Missing => (status_chip_label(status, lang), StatusChip::Error),
        };
        let progress_el = active_task.and_then(|task| {
            self.render_tool_progress(
                tool,
                index,
                task,
                "plugin-cancel",
                "plugin-progress",
                lang,
                palette,
                cx,
            )
        });
        let inline_error = self.tool_errors.get(&tool).map(|err| {
            self.render_tool_error(
                tool,
                index,
                err,
                "plugin-tool-error",
                "plugin-tool-retry",
                "plugin-tool-error-dismiss",
                lang,
                palette,
                cx,
            )
        });
        let online_action = match (&online_status, self.online_entry_and_target(tool)) {
            (Some(OnlineUpdateStatus::UpdateAvailable { .. }), Some((entry, target)))
                if status != PluginStatus::InUse =>
            {
                let version = entry.version.clone();
                Some(
                    Button::new(("plugin-online-update", index))
                        .small()
                        .primary()
                        .label(tr(lang, "Upgrade", "升级"))
                        .disabled(tool_busy)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.open_tool_menu = None;
                            panel.start_online_install(tool, version.clone(), target.clone(), cx);
                        })),
                )
            }
            (Some(OnlineUpdateStatus::MissingNeedsReinstall { .. }), Some((entry, target))) => {
                let version = entry.version.clone();
                Some(
                    Button::new(("plugin-online-reinstall", index))
                        .small()
                        .primary()
                        .label(tr(lang, "Reinstall", "重新安装"))
                        .disabled(tool_busy)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.open_tool_menu = None;
                            panel.start_online_install(tool, version.clone(), target.clone(), cx);
                        })),
                )
            }
            _ => None,
        };
        let show_state_action = online_action.is_some();
        let primary_action = online_action.or_else(|| match status {
            PluginStatus::Disabled => Some(
                Button::new(("plugin-enable", index))
                    .small()
                    .outline()
                    .label(tr(lang, "Enable", "启用"))
                    .disabled(tool_busy)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.open_tool_menu = None;
                        panel.set_enabled(tool, true, cx);
                    })),
            ),
            PluginStatus::Enabled | PluginStatus::InUse => Some(
                Button::new(("plugin-disable", index))
                    .small()
                    .outline()
                    .label(tr(lang, "Disable", "停用"))
                    .disabled(tool_busy)
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.open_tool_menu = None;
                        panel.set_enabled(tool, false, cx);
                    })),
            ),
            _ => None,
        });
        let summary = self
            .registry_cache
            .as_ref()
            .and_then(|catalog| catalog.entry(tool))
            .map(|entry| entry.summary.pick(lang))
            .filter(|summary| !summary.trim().is_empty())
            .unwrap_or_else(|| default_tool_summary(tool, lang));
        let version_text = match &online_status {
            Some(OnlineUpdateStatus::UpdateAvailable { version: available }) => {
                format!("v{version} → v{available}")
            }
            _ => format!("v{version}"),
        };

        // Progress and errors replace the summary, keeping every card at the same height.
        let body = progress_el.or(inline_error).unwrap_or_else(|| {
            div()
                .id(("plugin-summary", index))
                .aria_label(summary.to_owned())
                .test_support()
                .w_full()
                .min_w_0()
                .line_clamp(2)
                .text_size(palette.font_caption())
                .line_height(palette.style.line_height(17.0))
                .text_color(palette.text_muted)
                .child(summary.to_owned())
                .into_any_element()
        });

        plugin_card(palette, status_tone, ("plugin-card-accent", index))
            .id(("plugin-tool", index))
            .role(Role::Group)
            .aria_label(format!(
                "{} · {version} · {}",
                tool.display_name(),
                status_label(status, lang),
            ))
            .test_support()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(SPACE_2))
                    .child(plugin_identity(
                        tool,
                        tool.display_name(),
                        Some((("plugin-version", index), &version_text)),
                        ("plugin-icon", index),
                        lang,
                        palette,
                    ))
                    .child(plugin_status(
                        status_text,
                        status_tone,
                        ("plugin-status", index),
                        palette,
                    ))
                    .child(self.render_tool_menu(
                        info,
                        index,
                        show_state_action,
                        lang,
                        palette,
                        cx,
                    )),
            )
            .child(plugin_card_body(body))
            .child(
                h_flex()
                    .id(("plugin-footer", index))
                    .test_support()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .id(("plugin-path", index))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .h(palette.style.control_h_sm())
                            .items_center()
                            .px(px(8.0))
                            .rounded(palette.radius_control())
                            .bg(palette.bg_2)
                            .border_1()
                            .border_color(palette.border_hairline)
                            .child(
                                truncate_text(display_path(&info.executable))
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted),
                            ),
                    )
                    .when_some(primary_action, |footer, button| {
                        footer.child(button.flex_shrink_0())
                    }),
            )
            .into_any_element()
    }

    fn render_installed_tab(
        &self,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut view = v_flex().w_full().min_w_0().gap(palette.style.section_gap());

        if let Some(error) = self.error {
            let label = error_label(error, lang);
            view = view.child(
                h_flex()
                    .id("plugin-error")
                    .role(Role::Status)
                    .aria_label(label.clone())
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .rounded(palette.radius_control())
                    .bg(palette.danger_bg)
                    .border_1()
                    .border_color(palette.danger_dot.opacity(0.35))
                    .text_color(palette.danger_fg)
                    .child(
                        div()
                            .flex_shrink_0()
                            .pt(px(1.0))
                            .child(Icon::new(IconName::TriangleAlert).xsmall()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .child(label),
                    )
                    .test_support(),
            );
        }

        let installed: Vec<PluginInfo> = ToolId::ALL
            .into_iter()
            .filter_map(|tool| {
                self.rows
                    .iter()
                    .find(|row| row.tool == tool && row.status != PluginStatus::NotInstalled)
                    .cloned()
            })
            .collect();

        if installed.is_empty() {
            view = view.child(
                inset_group_card(palette).child(
                    v_flex()
                        .id("plugin-empty")
                        .role(Role::Status)
                        .aria_label(tr(lang, "No plugins imported yet.", "尚未导入任何插件。"))
                        .test_support()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_4))
                        .py(px(SPACE_4 * 2.0))
                        .child(
                            div()
                                .size(px(36.0))
                                .rounded(palette.radius_control())
                                .bg(palette.bg_2)
                                .border_1()
                                .border_color(palette.border_hairline)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(palette.text_muted)
                                .child(SettingsIcon::Plugins.icon().small()),
                        )
                        .child(
                            div()
                                .text_size(palette.font_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(lang, "No plugins imported yet.", "尚未导入任何插件。")),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "Browse the Online tab to install adapters with one click, or import a local package.",
                                    "前往「在线列表」一键安装适配器，或点击右上角「本地导入」。",
                                )),
                        )
                        .child(
                            Button::new("plugin-empty-browse-online")
                                .small()
                                .primary()
                                .label(tr(lang, "Browse Online List", "浏览在线列表"))
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    panel.open_tool_menu = None;
                                panel.active_tab = PluginTab::Online;
                                    cx.notify();
                                })),
                        ),
                ),
            );
        } else {
            for protocol in [ToolProtocol::Ssh, ToolProtocol::Sftp] {
                let tools: Vec<&PluginInfo> = installed
                    .iter()
                    .filter(|row| row.tool.protocol() == protocol)
                    .collect();
                if tools.is_empty() {
                    continue;
                }
                let label = protocol_label(protocol);
                let mut cards = h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_stretch()
                    .gap(px(SPACE_2));
                for info in tools {
                    cards = cards.child(self.render_installed_tool(info, lang, palette, cx));
                }
                view = view.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(
                            setting_group_title(label, palette)
                                .id(match protocol {
                                    ToolProtocol::Ssh => "plugin-group-ssh",
                                    ToolProtocol::Sftp => "plugin-group-sftp",
                                })
                                .role(Role::Heading)
                                .aria_label(label)
                                .test_support(),
                        )
                        .child(cards),
                );
            }
        }
        view.into_any_element()
    }

    fn render_online_tool(
        &self,
        tool: ToolId,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let index = ToolId::ALL
            .iter()
            .position(|entry| *entry == tool)
            .unwrap_or(0);
        let entry = self
            .registry_cache
            .as_ref()
            .and_then(|catalog| catalog.entry(tool));
        let target = entry.and_then(|item| item.target_for(&self.platform_target));
        let name = entry
            .map(|item| item.name.pick(lang))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| tool.display_name());
        let summary = entry
            .map(|item| item.summary.pick(lang))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_tool_summary(tool, lang));
        let version_text = entry.map(|item| format!("v{}", item.version));
        let size_text = target.map(|t| format_bytes(t.size));
        let status = self
            .online_status_for(tool)
            .unwrap_or(OnlineUpdateStatus::NotPublished);
        let active_task = self.tool_tasks.get(&tool);
        let tool_busy = active_task.is_some();

        let status_text = online_status_label(&status, lang);

        let progress_el = active_task.and_then(|task| {
            self.render_tool_progress(
                tool,
                index,
                task,
                "plugin-online-cancel",
                "plugin-online-progress",
                lang,
                palette,
                cx,
            )
        });
        let inline_error = self.tool_errors.get(&tool).map(|err| {
            self.render_tool_error(
                tool,
                index,
                err,
                "plugin-online-error",
                "plugin-online-retry",
                "plugin-online-error-dismiss",
                lang,
                palette,
                cx,
            )
        });

        let action_btn = if tool_busy {
            None
        } else {
            let local_in_use = self
                .rows
                .iter()
                .any(|row| row.tool == tool && row.status == PluginStatus::InUse);
            let btn = match (&status, entry, target) {
                (OnlineUpdateStatus::NotInstalled, Some(item), Some(tgt)) => {
                    let ver = item.version.clone();
                    let tgt = tgt.clone();
                    Button::new(("plugin-online-action", index))
                        .small()
                        .primary()
                        .label(tr(lang, "Install", "安装"))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.start_online_install(tool, ver.clone(), tgt.clone(), cx);
                        }))
                }
                (OnlineUpdateStatus::UpdateAvailable { .. }, Some(item), Some(tgt)) => {
                    let ver = item.version.clone();
                    let tgt = tgt.clone();
                    Button::new(("plugin-online-action", index))
                        .small()
                        .primary()
                        .label(tr(lang, "Update", "更新"))
                        .disabled(local_in_use)
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.start_online_install(tool, ver.clone(), tgt.clone(), cx);
                        }))
                }
                (OnlineUpdateStatus::MissingNeedsReinstall { .. }, Some(item), Some(tgt)) => {
                    let ver = item.version.clone();
                    let tgt = tgt.clone();
                    Button::new(("plugin-online-action", index))
                        .small()
                        .primary()
                        .label(tr(lang, "Reinstall", "重新安装"))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.start_online_install(tool, ver.clone(), tgt.clone(), cx);
                        }))
                }
                (OnlineUpdateStatus::UpToDate, _, _) => {
                    Button::new(("plugin-online-action", index))
                        .small()
                        .outline()
                        .label(tr(lang, "Up to date", "已是最新"))
                        .disabled(true)
                }
                (OnlineUpdateStatus::NotPublished, _, _) => {
                    Button::new(("plugin-online-action", index))
                        .small()
                        .outline()
                        .label(tr(lang, "Not published", "尚未发布"))
                        .disabled(true)
                }
                _ => Button::new(("plugin-online-action", index))
                    .small()
                    .outline()
                    .label(tr(lang, "Unsupported", "暂不支持"))
                    .disabled(true),
            };
            Some(btn)
        };

        let status_tone = match &status {
            OnlineUpdateStatus::NotInstalled | OnlineUpdateStatus::UpdateAvailable { .. } => {
                StatusChip::Accent
            }
            OnlineUpdateStatus::UpToDate => StatusChip::Ok,
            OnlineUpdateStatus::MissingNeedsReinstall { .. } => StatusChip::Error,
            OnlineUpdateStatus::NotPublished | OnlineUpdateStatus::UnsupportedPlatform => {
                StatusChip::Neutral
            }
        };
        // Progress and errors replace the summary, keeping every card at the same height.
        let body = progress_el.or(inline_error).unwrap_or_else(|| {
            div()
                .id(("plugin-online-summary", index))
                .aria_label(summary.to_owned())
                .test_support()
                .w_full()
                .min_w_0()
                .line_clamp(2)
                .text_size(palette.font_caption())
                .line_height(palette.style.line_height(17.0))
                .text_color(palette.text_muted)
                .child(summary.to_owned())
                .into_any_element()
        });

        plugin_card(palette, status_tone, ("plugin-online-card-accent", index))
            .id(("plugin-online-tool", index))
            .role(Role::Group)
            .aria_label(format!("{name} · {status_text}"))
            .test_support()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(SPACE_2))
                    .child(plugin_identity(
                        tool,
                        name,
                        version_text
                            .as_deref()
                            .map(|v| (("plugin-online-version", index), v)),
                        ("plugin-online-icon", index),
                        lang,
                        palette,
                    ))
                    .child(plugin_status(
                        status_text,
                        status_tone,
                        ("plugin-online-status", index),
                        palette,
                    )),
            )
            .child(plugin_card_body(body))
            .child(
                h_flex()
                    .id(("plugin-online-footer", index))
                    .test_support()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .when_some(size_text, |meta, size| {
                                meta.child(
                                    div()
                                        .text_size(palette.font_micro())
                                        .font_family(ui_mono_font())
                                        .text_color(palette.text_muted)
                                        .child(size),
                                )
                            }),
                    )
                    .when_some(action_btn, |footer, button| {
                        footer.child(button.flex_shrink_0())
                    }),
            )
            .into_any_element()
    }

    fn render_mirror_form(
        &self,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        mirror_input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("plugin-mirror-form")
            .role(Role::Group)
            .test_support()
            .w(px(420.0))
            .max_w_full()
            .gap(px(SPACE_3))
            .p(px(SPACE_3))
            .rounded(palette.radius_control())
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_lg()
            .occlude()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(
                                lang,
                                "GitHub Mirror / Custom Registry",
                                "GitHub 加速源 / 自定义源",
                            )),
                    )
                    .child(
                        Button::new("plugin-mirror-close")
                            .small()
                            .ghost()
                            .label(tr(lang, "Close", "关闭"))
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.mirror_editor_open = false;
                                panel.mirror_error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(settings_input(mirror_input, palette).max_w_full())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(palette.font_micro())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Leave empty for official GitHub. Enter an HTTPS prefix (e.g. https://gh-proxy.com/) to accelerate downloads, or a full .json URL for a custom registry.",
                        "留空使用官方 GitHub；填写 HTTPS 加速前缀（如 https://gh-proxy.com/）可同时加速索引与下载，或填写完整 .json 地址作为自定义索引源。",
                    )),
            )
            .when_some(self.mirror_error.clone(), |col, err| {
                col.child(
                    h_flex()
                        .id("plugin-mirror-error")
                        .role(Role::Status)
                        .aria_label(err.clone())
                        .test_support()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_2))
                        .py(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .border_1()
                        .border_color(palette.danger_dot.opacity(0.32))
                        .text_color(palette.danger_fg)
                        .child(Icon::new(IconName::TriangleAlert).xsmall())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.font_caption())
                                .child(err),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("plugin-mirror-reset")
                            .small()
                            .outline()
                            .label(tr(lang, "Reset", "重置"))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.reset_mirror(window, cx);
                            })),
                    )
                    .child(
                        Button::new("plugin-mirror-save")
                            .small()
                            .primary()
                            .label(tr(lang, "Save", "保存"))
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.save_mirror(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_online_tab(
        &mut self,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current_mirror = self.settings.snapshot().plugin_github_mirror.clone();
        let has_mirror = current_mirror.is_some();
        let source_summary = match &current_mirror {
            Some(url) => format!("{}{url}", tr(lang, "Source: ", "当前源：")),
            None => tr(lang, "Source: Official GitHub", "当前源：官方 GitHub").to_owned(),
        };
        let mirror_btn_label = if has_mirror {
            tr(lang, "Mirror (Active)", "加速源（已配置）")
        } else {
            tr(lang, "Mirror", "加速源")
        };
        let mut view = v_flex().w_full().min_w_0().gap(palette.style.section_gap());

        // Compact online toolbar: current source summary + Mirror popover + Refresh.
        let mirror_toggle = Button::new("plugin-mirror-toggle")
            .small()
            .outline()
            .aria_expanded(self.mirror_editor_open)
            .label(mirror_btn_label);
        let mut mirror_popover = Popover::new("plugin-mirror-popover")
            .anchor(Anchor::TopRight)
            .offset(px(6.0))
            .open(self.mirror_editor_open)
            .trigger(mirror_toggle)
            .on_open_change(cx.listener(|panel, open: &bool, _, cx| {
                panel.mirror_editor_open = *open;
                if !*open {
                    panel.mirror_error = None;
                }
                cx.notify();
            }));
        if self.mirror_editor_open {
            let mirror_input = self.ensure_mirror_input(window, cx);
            let form = self.render_mirror_form(lang, palette, &mirror_input, cx);
            mirror_popover = mirror_popover.content(move |_, _, _| form);
        }

        view = view.child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(SPACE_2))
                .child(
                    truncate_text(source_summary)
                        .flex_1()
                        .min_w(px(160.0))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .child(mirror_popover)
                        .child(
                            Button::new("plugin-registry-refresh")
                                .small()
                                .outline()
                                .loading(self.registry_loading)
                                .disabled(self.registry_loading || self.online_service.is_none())
                                .label(tr(lang, "Refresh", "刷新"))
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    panel.fetch_registry(cx);
                                })),
                        ),
                ),
        );

        // Non-blocking registry error banner (keeps cached catalog visible below).
        if let Some(err) = self.registry_error.clone() {
            view = view.child(
                h_flex()
                    .id("plugin-registry-error")
                    .role(Role::Status)
                    .aria_label(err.clone())
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .rounded(palette.radius_control())
                    .bg(palette.warning_bg)
                    .border_1()
                    .border_color(palette.warning_fg.opacity(0.28))
                    .text_color(palette.warning_fg)
                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .child(err),
                    )
                    .child(
                        Button::new("plugin-registry-retry")
                            .small()
                            .outline()
                            .label(tr(lang, "Retry", "重试"))
                            .disabled(self.registry_loading)
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.fetch_registry(cx);
                            })),
                    ),
            );
        }

        if self.registry_loading && self.registry_cache.is_none() {
            view = view.child(
                inset_group_card(palette).child(
                    h_flex()
                        .id("plugin-online-loading")
                        .role(Role::Status)
                        .aria_label(tr(
                            lang,
                            "Loading online plugin list…",
                            "正在加载在线插件列表…",
                        ))
                        .test_support()
                        .w_full()
                        .justify_center()
                        .py(px(SPACE_4 * 2.0))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Loading online plugin list…",
                            "正在加载在线插件列表…",
                        )),
                ),
            );
        } else if self.registry_cache.is_some() {
            for protocol in [ToolProtocol::Ssh, ToolProtocol::Sftp] {
                let tools: Vec<ToolId> = ToolId::ALL
                    .into_iter()
                    .filter(|tool| tool.protocol() == protocol)
                    .collect();
                let label = protocol_label(protocol);
                let mut cards = h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_stretch()
                    .gap(px(SPACE_2));
                for tool in tools {
                    cards = cards.child(self.render_online_tool(tool, lang, palette, cx));
                }
                view = view.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(
                            setting_group_title(label, palette)
                                .id(match protocol {
                                    ToolProtocol::Ssh => "plugin-online-group-ssh",
                                    ToolProtocol::Sftp => "plugin-online-group-sftp",
                                })
                                .role(Role::Heading)
                                .aria_label(label)
                                .test_support(),
                        )
                        .child(cards),
                );
            }
        } else if self.online_service.is_none() {
            view = view.child(
                inset_group_card(palette).child(
                    div()
                        .w_full()
                        .py(px(SPACE_4 * 2.0))
                        .text_center()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Online plugin registry is not configured in this build.",
                            "当前构建未配置在线插件服务。",
                        )),
                ),
            );
        }

        view.into_any_element()
    }
}

fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned()
}

fn protocol_label(protocol: ToolProtocol) -> &'static str {
    match protocol {
        ToolProtocol::Ssh => "SSH",
        ToolProtocol::Sftp => "SFTP",
    }
}

fn default_tool_summary(tool: ToolId, lang: ResolvedLanguage) -> &'static str {
    match tool {
        ToolId::Xshell => tr(
            lang,
            "Forward bastion Xshell SSH launches to Pipit Term.",
            "接管堡垒机 Xshell SSH 启动参数并交由 Pipit Term 打开。",
        ),
        ToolId::Putty => tr(
            lang,
            "Forward bastion PuTTY SSH launches to Pipit Term.",
            "接管堡垒机 PuTTY SSH 启动参数并交由 Pipit Term 打开。",
        ),
        ToolId::Winscp => tr(
            lang,
            "Forward bastion WinSCP SFTP launches to Pipit Term.",
            "接管堡垒机 WinSCP SFTP 启动参数并交由 Pipit Term 打开。",
        ),
        ToolId::Filezilla => tr(
            lang,
            "Forward bastion FileZilla SFTP launches to Pipit Term.",
            "接管堡垒机 FileZilla SFTP 启动参数并交由 Pipit Term 打开。",
        ),
        ToolId::Xftp => tr(
            lang,
            "Forward bastion Xftp SFTP launches to Pipit Term.",
            "接管堡垒机 Xftp SFTP 启动参数并交由 Pipit Term 打开。",
        ),
        ToolId::Securecrt => tr(
            lang,
            "Forward bastion SecureCRT SSH launches to Pipit Term.",
            "接管堡垒机 SecureCRT SSH 启动参数并交由 Pipit Term 打开。",
        ),
    }
}

fn plugin_status_color(tone: StatusChip, palette: &UiSemanticPalette) -> Hsla {
    match tone {
        StatusChip::Neutral => palette.text_muted,
        StatusChip::Ok => palette.success_fg,
        StatusChip::Warn => palette.warning_fg,
        StatusChip::Error => palette.danger_dot,
        StatusChip::Accent => palette.accent_ink(palette.card),
    }
}

fn plugin_menu_item(
    id: (&'static str, usize),
    icon: IconName,
    label: &'static str,
    danger: bool,
    disabled: bool,
    palette: &UiSemanticPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let text_color = if danger {
        palette.danger_fg
    } else {
        palette.text_primary
    };
    let icon_color = if danger {
        palette.danger_fg
    } else {
        palette.text_secondary
    };
    let row_h = palette.style.row_height(28.0, 24.0);
    Button::new(id)
        .preserve_layout()
        .ghost()
        .w_full()
        .h(row_h)
        .min_h(row_h)
        .max_h(row_h)
        .px(px(SPACE_2))
        .py_0()
        .justify_start()
        .rounded(palette.radius_control_inner())
        .shadow_none()
        .accessibility_label(label)
        .disabled(disabled)
        .on_click(on_click)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(SPACE_2))
                .child(
                    div()
                        .w(px(14.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(Icon::new(icon).xsmall().text_color(icon_color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .text_size(palette.font_item())
                        .font_weight(if danger {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(text_color)
                        .child(label),
                ),
        )
}

fn plugin_card(
    palette: &UiSemanticPalette,
    tone: StatusChip,
    accent_id: (&'static str, usize),
) -> Div {
    let accent_inset = palette.radius_card();
    surface_card(palette)
        .relative()
        .flex_shrink_0()
        .w(px(PLUGIN_CARD_WIDTH_PX))
        .max_w_full()
        .h(px(PLUGIN_CARD_HEIGHT_PX))
        .min_h(px(PLUGIN_CARD_HEIGHT_PX))
        .max_h(px(PLUGIN_CARD_HEIGHT_PX))
        .justify_between()
        .gap(px(SPACE_2))
        .px(px(14.0))
        .py(px(12.0))
        .child(
            div()
                .id(accent_id)
                .test_support()
                .absolute()
                .left_0()
                .top(accent_inset)
                .bottom(accent_inset)
                .w(px(3.0))
                .rounded_r(palette.radius_indicator())
                .bg(plugin_status_color(tone, palette).opacity(0.85)),
        )
}

fn plugin_card_body(content: AnyElement) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .flex_1()
        .min_h_0()
        .justify_center()
        .overflow_hidden()
        .child(content)
}

fn plugin_identity(
    tool: ToolId,
    name: &str,
    version_text: Option<((&'static str, usize), &str)>,
    icon_id: (&'static str, usize),
    lang: ResolvedLanguage,
    palette: &UiSemanticPalette,
) -> Div {
    let initials = match tool {
        ToolId::Putty => "P",
        ToolId::Xshell => "XS",
        ToolId::Winscp => "WS",
        ToolId::Filezilla => "FZ",
        ToolId::Xftp => "XF",
        ToolId::Securecrt => "SC",
    };
    h_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(SPACE_2))
        .child(
            div()
                .id(icon_id)
                .aria_label(tool.display_name())
                .test_support()
                .size(px(36.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(palette.radius_control())
                .bg(palette.accent_soft)
                .text_color(palette.accent_ink(palette.card.blend(palette.accent_soft)))
                .text_size(palette.font_caption())
                .font_weight(FontWeight::SEMIBOLD)
                .child(initials),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.0))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_baseline()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.font_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(name.to_owned()),
                        )
                        .when_some(version_text, |row, (version_id, version)| {
                            row.child(
                                truncate_text(version.to_owned())
                                    .id(version_id)
                                    .test_support()
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(format!(
                            "{} · {}",
                            protocol_label(tool.protocol()),
                            tr(lang, "Tool adapter", "工具适配器"),
                        )),
                ),
        )
}

fn plugin_status(
    label: &'static str,
    tone: StatusChip,
    id: (&'static str, usize),
    palette: &UiSemanticPalette,
) -> AnyElement {
    h_flex()
        .id(id)
        .role(Role::Status)
        .aria_label(label)
        .test_support()
        .flex_shrink_0()
        .items_center()
        .gap(px(5.0))
        .text_size(palette.font_micro())
        .text_color(plugin_status_color(tone, palette))
        .child(
            div()
                .size(px(6.0))
                .rounded_full()
                .bg(plugin_status_color(tone, palette)),
        )
        .child(label)
        .into_any_element()
}
fn status_label(status: PluginStatus, lang: ResolvedLanguage) -> &'static str {
    match status {
        PluginStatus::NotInstalled => tr(lang, "Not installed", "未安装"),
        PluginStatus::Enabled => tr(lang, "Enabled", "已启用"),
        PluginStatus::Disabled => tr(lang, "Disabled", "已停用"),
        PluginStatus::Missing => tr(lang, "Files missing — reimport", "文件缺失，请重新导入"),
        PluginStatus::InUse => tr(
            lang,
            "In use — close sessions to retry",
            "使用中，关闭会话后重试",
        ),
    }
}

fn status_chip_label(status: PluginStatus, lang: ResolvedLanguage) -> &'static str {
    match status {
        PluginStatus::NotInstalled => tr(lang, "Not installed", "未安装"),
        PluginStatus::Enabled => tr(lang, "Enabled", "已启用"),
        PluginStatus::Disabled => tr(lang, "Disabled", "已停用"),
        PluginStatus::Missing => tr(lang, "Missing", "文件缺失"),
        PluginStatus::InUse => tr(lang, "In use", "使用中"),
    }
}

fn online_status_label(status: &OnlineUpdateStatus, lang: ResolvedLanguage) -> &'static str {
    match status {
        OnlineUpdateStatus::NotInstalled => tr(lang, "Available", "可安装"),
        OnlineUpdateStatus::UpdateAvailable { .. } => tr(lang, "Update available", "有更新"),
        OnlineUpdateStatus::UpToDate => tr(lang, "Up to date", "已是最新"),
        OnlineUpdateStatus::MissingNeedsReinstall { .. } => tr(lang, "Files missing", "文件缺失"),
        OnlineUpdateStatus::NotPublished => tr(lang, "Not published", "尚未发布"),
        OnlineUpdateStatus::UnsupportedPlatform => tr(lang, "Unsupported", "暂不支持"),
    }
}

fn error_label(error: PluginError, lang: ResolvedLanguage) -> String {
    if !lang.is_zh() {
        return error.to_string();
    }
    match error {
        PluginError::InvalidPackage => "插件包结构无效或已损坏，请重新下载后重试。",
        PluginError::SizeLimit => "插件包超过支持的大小限制。",
        PluginError::UnsafePath => {
            "插件包含有不安全路径或文件类型，或目标目录存在其他文件，已拒绝导入。"
        }
        PluginError::PermissionDenied => "无法写入插件目录，请检查目录权限或改用可写位置。",
        PluginError::Disabled => "该插件已停用，请在插件管理中启用。",
        PluginError::Busy => "插件使用中，请关闭相关会话后重试。",
        PluginError::Missing => "插件文件或状态缺失，请重新导入。",
        PluginError::Recovery => "插件更新未完成，已保留原有文件，请关闭占用程序后重试。",
        PluginError::Io => "无法读取或替换插件文件，请检查文件访问权限后重试。",
    }
    .to_owned()
}

fn online_error_label(error: &OnlinePluginError, lang: ResolvedLanguage) -> String {
    if !lang.is_zh() {
        return error.to_string();
    }
    match error {
        OnlinePluginError::InvalidMirror(reason) => {
            format!("加速源地址无效，仅支持无内嵌凭据的 HTTPS 地址（{reason}）。")
        }
        OnlinePluginError::Network(_) => {
            "无法连接到在线插件源，请检查网络或加速源设置后重试。".to_owned()
        }
        OnlinePluginError::HttpStatus(404) => "在线插件索引暂不可用（HTTP 404）。".to_owned(),
        OnlinePluginError::HttpStatus(code) => format!("在线插件源返回错误（HTTP {code}）。"),
        OnlinePluginError::InvalidRegistry(_) => "在线插件索引格式无效或超出大小限制。".to_owned(),
        OnlinePluginError::SizeLimit => "插件包超出允许的最大体积（64 MiB）。".to_owned(),
        OnlinePluginError::IntegrityMismatch => {
            "插件校验失败（SHA-256 或文件大小不匹配），已丢弃临时文件。".to_owned()
        }
        OnlinePluginError::ToolMismatch => "下载的插件包与目标工具不匹配，已拒绝安装。".to_owned(),
        OnlinePluginError::UnsupportedPlatform => "当前平台暂未提供该插件安装包。".to_owned(),
        OnlinePluginError::Cancelled => "已取消下载。".to_owned(),
        OnlinePluginError::Install(err) => error_label(*err, lang),
    }
}

impl Render for ExternalPluginsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.settings.snapshot().language.resolve();
        let palette = UiSemanticPalette::current(cx);
        let installed_count = ToolId::ALL
            .into_iter()
            .filter(|tool| {
                self.rows
                    .iter()
                    .any(|row| row.tool == *tool && row.status != PluginStatus::NotInstalled)
            })
            .count();

        let installed_tab_label = if lang.is_zh() {
            format!("已安装 ({installed_count})")
        } else {
            format!("Installed ({installed_count})")
        };
        let online_tab_label = tr(lang, "Online", "在线列表");

        let mut view = v_flex()
            .id("external-tool-adapters")
            .w_full()
            .max_w(px(PANE_MAX_WIDTH_PX))
            .min_w_0()
            .gap(palette.style.section_gap())
            .text_color(palette.text_primary)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(px(SPACE_3))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(220.0))
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .id("plugin-management-title")
                                    .role(Role::Heading)
                                    .aria_label(tr(lang, "Plugin Management", "插件管理"))
                                    .text_size(palette.font_page_title())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .test_support()
                                    .child(tr(lang, "Plugin Management", "插件管理")),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(palette.font_item())
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        lang,
                                        "Install or update tool adapters from the online registry or import a local .pipit-plugin package.",
                                        "从在线列表一键安装或更新工具适配器，或通过本地 .pipit-plugin 包导入。",
                                    )),
                            ),
                    )
                    .child(
                        Button::new("plugin-import")
                            .small()
                            .outline()
                            .icon(Icon::new(IconName::Plus).xsmall())
                            .loading(self.local_import_busy)
                            .label(tr(lang, "Import local", "本地导入"))
                            .disabled(self.local_import_busy || self.service.is_none())
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.choose_package(window, cx)
                            })),
                    ),
            )
            .child(
                h_flex().w_full().child(
                    segmented_shell(&palette)
                        .child(
                            segmented_option(
                                "plugin-tab-installed",
                                installed_tab_label,
                                self.active_tab == PluginTab::Installed,
                                &palette,
                            )
                            .test_support()
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.open_tool_menu = None;
                                panel.active_tab = PluginTab::Installed;
                                panel.mirror_editor_open = false;
                                panel.mirror_error = None;
                                cx.notify();
                            })),
                        )
                        .child(
                            segmented_option(
                                "plugin-tab-online",
                                online_tab_label,
                                self.active_tab == PluginTab::Online,
                                &palette,
                            )
                            .test_support()
                            .on_click(cx.listener(|panel, _, _, cx| {
                                panel.open_tool_menu = None;
                                panel.active_tab = PluginTab::Online;
                                cx.notify();
                            })),
                        ),
                ),
            );

        if let Some(confirmation) = self.render_confirmation(lang, &palette, cx) {
            view = view.child(confirmation);
        }

        let body = match self.active_tab {
            PluginTab::Installed => self.render_installed_tab(lang, &palette, cx),
            PluginTab::Online => self.render_online_tab(lang, &palette, window, cx),
        };
        view.child(body)
    }
}

#[cfg(test)]
mod tests;
