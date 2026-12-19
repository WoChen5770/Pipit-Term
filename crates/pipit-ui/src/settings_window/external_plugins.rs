//! Explicitly confirmed installation and lifecycle management for external tool
//! plugins.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::external_plugin_service::{
    ExternalPluginService, PluginError, PluginInfo, PluginPreview, PluginStatus,
};
use pipit_core::external_tools::{ToolId, ToolProtocol};
use pipit_core::{ResolvedLanguage, SettingsStore};
use tokio::runtime::Handle;

use super::icons::SettingsIcon;
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, setting_group_title, status_chip,
    truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

/// Matches `PANE_MAX_WIDTH_PX` in `panes.rs` and the content column width in `mod.rs`.
const PANE_MAX_WIDTH_PX: f32 = 760.0;
const COPY_FEEDBACK_MS: u64 = 2_000;

struct PluginServiceGlobal(Arc<dyn ExternalPluginService>);
impl Global for PluginServiceGlobal {}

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
            panel.refresh(cx);
        });
    }
}

enum PendingAction {
    Import(PluginPreview),
    Remove(ToolId),
}

pub(crate) struct ExternalPluginsPanel {
    settings: Arc<SettingsStore>,
    runtime: Handle,
    service: Option<Arc<dyn ExternalPluginService>>,
    rows: Vec<PluginInfo>,
    pending: Option<PendingAction>,
    busy: bool,
    error: Option<PluginError>,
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
        let panel = cx.new(|_| Self {
            settings,
            runtime,
            service,
            rows: Vec::new(),
            pending: None,
            busy: false,
            error: None,
            copied_tool: None,
            copy_generation: 0,
        });
        cx.set_global(PluginPanelGlobal(panel.clone()));
        panel.update(cx, |panel, cx| panel.refresh(cx));
    }

    pub fn get_or_init(
        settings: Arc<SettingsStore>,
        runtime: Handle,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::init(settings, runtime, cx);
        cx.global::<PluginPanelGlobal>().0.clone()
    }

    fn work<T: Send + 'static>(
        &mut self,
        job: impl FnOnce(Arc<dyn ExternalPluginService>) -> Result<T, PluginError> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some(service) = self.service.clone() else {
            self.error = Some(PluginError::Io);
            cx.notify();
            return;
        };
        self.busy = true;
        self.error = None;
        let task = self.runtime.spawn_blocking(move || job(service));
        cx.spawn(async move |panel, cx| {
            let result = task.await.unwrap_or(Err(PluginError::Io));
            let _ = panel.update(cx, |panel, cx| {
                panel.busy = false;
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

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.service.is_some() {
            self.work(
                |service| Ok(service.list()),
                |panel, rows, _| panel.rows = rows,
                cx,
            );
        }
    }

    fn load_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.work(
            move |service| service.preview_package(&path),
            |panel, preview, _| {
                panel.pending = Some(PendingAction::Import(preview));
            },
            cx,
        );
    }

    fn choose_package(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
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
        if self.busy {
            return;
        }
        let Some(action) = self.pending.take() else {
            return;
        };
        self.work(
            move |service| {
                match action {
                    PendingAction::Import(preview) => service.install(&preview)?,
                    PendingAction::Remove(tool) => service.remove(tool)?,
                }
                Ok(service.list())
            },
            |panel, rows, _| panel.rows = rows,
            cx,
        );
    }

    fn set_enabled(&mut self, tool: ToolId, enabled: bool, cx: &mut Context<Self>) {
        self.work(
            move |service| {
                service.set_enabled(tool, enabled)?;
                Ok(service.list())
            },
            |panel, rows, _| panel.rows = rows,
            cx,
        );
    }

    fn use_path(&mut self, tool: ToolId, reveal: bool, cx: &mut Context<Self>) {
        self.work(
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
            .loading(self.busy)
            .label(button)
            .disabled(self.busy);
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
                                .disabled(self.busy)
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

    fn render_tool(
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
        let can_copy_or_reveal = matches!(status, PluginStatus::Enabled | PluginStatus::Disabled);
        let can_replace = matches!(status, PluginStatus::Enabled | PluginStatus::Disabled);
        let can_disable = matches!(status, PluginStatus::Enabled | PluginStatus::InUse);
        let can_enable = status == PluginStatus::Disabled;
        let can_remove = status != PluginStatus::InUse;
        let version = info.version.as_deref().unwrap_or("—");
        let is_copied = self.copied_tool == Some(tool);
        let status_tone = match status {
            PluginStatus::Enabled => StatusChip::Ok,
            PluginStatus::Disabled | PluginStatus::NotInstalled => StatusChip::Neutral,
            PluginStatus::InUse => StatusChip::Warn,
            PluginStatus::Missing => StatusChip::Error,
        };
        v_flex()
            .id(("plugin-tool", index))
            .role(Role::Group)
            .aria_label(format!(
                "{} · {version} · {}",
                tool.display_name(),
                status_label(status, lang)
            ))
            .test_support()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .px(palette.style.inset_row_px())
            .py(palette.style.inset_row_py())
            .child(
                h_flex()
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
                            .child(
                                truncate_text(tool.display_name())
                                    .text_size(palette.font_body())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(palette.radius_badge())
                                    .bg(palette.bg_4)
                                    .border_1()
                                    .border_color(palette.border_hairline)
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .child(version.to_owned()),
                            ),
                    )
                    .child(status_chip(status_label(status, lang), status_tone, palette)),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_hairline)
                    .child(
                        truncate_text(display_path(&info.executable))
                            .font_family(ui_mono_font())
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(px(SPACE_2))
                            .child(
                                Button::new(("plugin-copy-path", index))
                                    .small()
                                    .outline()
                                    .icon(if is_copied {
                                        Icon::new(IconName::Check).xsmall()
                                    } else {
                                        Icon::new(IconName::Copy).xsmall()
                                    })
                                    .label(if is_copied {
                                        tr(lang, "Copied", "已复制")
                                    } else {
                                        tr(lang, "Copy Path", "复制路径")
                                    })
                                    .disabled(self.busy || !can_copy_or_reveal)
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.use_path(tool, false, cx)
                                    })),
                            )
                            .child(
                                Button::new(("plugin-reveal", index))
                                    .small()
                                    .outline()
                                    .label(tr(lang, "Reveal File", "定位文件"))
                                    .disabled(self.busy || !can_copy_or_reveal)
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.use_path(tool, true, cx)
                                    })),
                            )
                            .when(can_enable, |view| {
                                view.child(
                                    Button::new(("plugin-enable", index))
                                        .small()
                                        .outline()
                                        .label(tr(lang, "Enable", "启用"))
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            panel.set_enabled(tool, true, cx)
                                        })),
                                )
                            })
                            .when(can_disable, |view| {
                                view.child(
                                    Button::new(("plugin-disable", index))
                                        .small()
                                        .outline()
                                        .label(tr(lang, "Disable", "停用"))
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            panel.set_enabled(tool, false, cx)
                                        })),
                                )
                            })
                            .when(can_replace, |view| {
                                view.child(
                                    Button::new(("plugin-upgrade", index))
                                        .small()
                                        .outline()
                                        .label(tr(lang, "Upgrade", "升级"))
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|panel, _, window, cx| {
                                            panel.choose_package(window, cx)
                                        })),
                                )
                            }),
                    )
                    .when(can_remove, |view| {
                        view.child(
                            Button::new(("plugin-remove", index))
                                .small()
                                .danger()
                                .label(tr(lang, "Remove", "移除"))
                                .disabled(self.busy)
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel.pending = Some(PendingAction::Remove(tool));
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .into_any_element()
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
        PluginError::PermissionDenied => {
            "无法写入插件目录，请检查目录权限或改用可写位置。"
        }
        PluginError::Disabled => "该插件已停用，请在插件管理中启用。",
        PluginError::Busy => "插件使用中，请关闭相关会话后重试。",
        PluginError::Missing => "插件文件或状态缺失，请重新导入。",
        PluginError::Recovery => {
            "插件更新未完成，已保留原有文件，请关闭占用程序后重试。"
        }
        PluginError::Io => "无法读取或替换插件文件，请检查文件访问权限后重试。",
    }
    .to_owned()
}

impl Render for ExternalPluginsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.settings.snapshot().language.resolve();
        let palette = UiSemanticPalette::current(cx);
        let mut view = v_flex()
            .id("external-tool-adapters")
            .w_full()
            .max_w(px(PANE_MAX_WIDTH_PX))
            .min_w_0()
            .gap(palette.style.section_gap())
            .text_color(palette.text_primary)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_1))
                    .pb(px(SPACE_1))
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
                                "Import .pipit-plugin packages from GitHub or local files and manage each tool's enabled state. Every call requires an unlocked workspace and confirmation.",
                                "从 GitHub 或本地文件导入 .pipit-plugin 包，管理各工具的启用状态。每次调用都需要解锁工作台并确认目标。",
                            )),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_3))
                    .child(
                        Button::new("plugin-import")
                            .small()
                            .primary()
                            .icon(Icon::new(IconName::Plus).xsmall())
                            .loading(self.busy)
                            .label(tr(lang, "Import plugin", "导入插件"))
                            .disabled(self.busy || self.service.is_none())
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.choose_package(window, cx)
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .rounded(palette.radius_control())
                    .bg(palette.info_bg)
                    .border_1()
                    .border_color(palette.info_fg.opacity(0.24))
                    .child(
                        div()
                            .flex_shrink_0()
                            .pt(px(1.0))
                            .text_color(palette.info_fg)
                            .child(Icon::new(IconName::Info).xsmall()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .text_color(palette.info_fg)
                            .child(tr(
                                lang,
                                "Keep each client type in your bastion and replace only its program path with the executable path shown on the plugin card.",
                                "在堡垒机中保留对应的客户端类型，仅将其程序路径替换为下方插件卡片显示的可执行文件路径。",
                            )),
                    ),
            );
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
        if let Some(confirmation) = self.render_confirmation(lang, &palette, cx) {
            view = view.child(confirmation);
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
                inset_group_card(&palette).child(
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
                                    "Use Import plugin to add an adapter. Imported plugins appear here.",
                                    "点击「导入插件」添加适配器，导入后会显示在这里。",
                                )),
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
                let mut group_card = inset_group_card(&palette);
                for (row_idx, info) in tools.into_iter().enumerate() {
                    if row_idx > 0 {
                        group_card = group_card.child(inset_group_divider(&palette));
                    }
                    group_card = group_card.child(self.render_tool(info, lang, &palette, cx));
                }
                view = view.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(
                            setting_group_title(label, &palette)
                                .id(match protocol {
                                    ToolProtocol::Ssh => "plugin-group-ssh",
                                    ToolProtocol::Sftp => "plugin-group-sftp",
                                })
                                .role(Role::Heading)
                                .aria_label(label)
                                .test_support(),
                        )
                        .child(group_card),
                );
            }
        }
        let _ = window;
        view
    }
}

#[cfg(test)]
mod tests;
