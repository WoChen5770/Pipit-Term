//! Windows-only, explicitly confirmed installation of external tool adapters.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::external_plugin_service::{
    ExternalPluginService, PluginError, PluginInfo, PluginPreview, PluginStatus,
};
use pipit_core::external_tools::{ToolId, ToolProtocol};
use pipit_core::{ResolvedLanguage, SettingsStore};
use tokio::runtime::Handle;

use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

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
    Rebind(ToolId),
}

pub(crate) struct ExternalPluginsPanel {
    settings: Arc<SettingsStore>,
    runtime: Handle,
    service: Option<Arc<dyn ExternalPluginService>>,
    rows: Vec<PluginInfo>,
    pending: Option<PendingAction>,
    busy: bool,
    error: Option<PluginError>,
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
            self.error = Some(PluginError::Unconfigured);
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
                    "Select a signed .pipit-plugin package",
                    "选择已签名的 .pipit-plugin 插件包",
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
                    PendingAction::Rebind(tool) => service.rebind(tool)?,
                }
                Ok(service.list())
            },
            |panel, rows, _| panel.rows = rows,
            cx,
        );
    }

    fn use_path(&mut self, tool: ToolId, reveal: bool, cx: &mut Context<Self>) {
        self.work(
            move |service| service.usable_path(tool),
            move |_, path, cx| {
                if reveal {
                    cx.reveal_path(&path);
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(display_path(&path)));
                }
            },
            cx,
        );
    }

    fn render_confirmation(
        &self,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let action = self.pending.as_ref()?;
        let (title, detail, button) = match action {
            PendingAction::Import(preview) => (
                tr(lang, "Install this verified plugin?", "安装此已验证插件？"),
                format!(
                    "{} · {} · {}\n{}: {}",
                    preview.manifest.tool_id.display_name(),
                    preview.manifest.version,
                    protocol_label(preview.manifest.purpose),
                    tr(lang, "Bind to application", "绑定到主程序"),
                    std::env::current_exe()
                        .ok()
                        .map(|path| display_path(&path))
                        .unwrap_or_default()
                ),
                tr(lang, "Confirm installation / upgrade", "确认安装 / 升级"),
            ),
            PendingAction::Remove(tool) => (
                tr(lang, "Remove this plugin?", "移除此插件？"),
                format!(
                    "{} — {}",
                    tool.display_name(),
                    tr(
                        lang,
                        "Restore the original client path in your bastion first.",
                        "请先在堡垒机中恢复原客户端路径。"
                    )
                ),
                tr(lang, "Confirm removal", "确认移除"),
            ),
            PendingAction::Rebind(tool) => (
                tr(
                    lang,
                    "Bind this plugin to the current application?",
                    "将此插件绑定到当前主程序？",
                ),
                format!(
                    "{} — {}",
                    tool.display_name(),
                    std::env::current_exe()
                        .ok()
                        .map(|path| display_path(&path))
                        .unwrap_or_default()
                ),
                tr(lang, "Confirm binding", "确认绑定"),
            ),
        };
        Some(
            v_flex()
                .id("plugin-confirmation")
                .role(Role::Group)
                .aria_label(title)
                .test_support()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(palette.accent_line)
                .bg(palette.card)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_sm().child(detail))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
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
                        .child(
                            Button::new("plugin-action-confirm")
                                .small()
                                .primary()
                                .label(button)
                                .disabled(self.busy)
                                .on_click(cx.listener(|panel, _, _, cx| panel.confirm(cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_tool(
        &self,
        tool: ToolId,
        lang: ResolvedLanguage,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let index = ToolId::ALL.iter().position(|entry| *entry == tool).unwrap();
        let info = self.rows.iter().find(|row| row.tool == tool);
        let status = info.map_or(PluginStatus::NotInstalled, |row| row.status);
        let usable = status == PluginStatus::Ready;
        let installed = !matches!(
            status,
            PluginStatus::NotInstalled | PluginStatus::Unconfigured
        );
        let version = info.and_then(|row| row.version.as_deref()).unwrap_or("—");
        v_flex().id(("plugin-tool", index)).role(Role::Group)
            .aria_label(format!("{} · {version} · {}", tool.display_name(), status_label(status, lang)))
            .test_support().gap_2().p_3().rounded_md()
            .bg(palette.card).border_1().border_color(palette.border_subtle)
            .child(h_flex().justify_between().gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(tool.display_name()))
                .child(div().text_sm().text_color(palette.text_muted)
                    .child(format!("{} · {version}", status_label(status, lang)))))
            .child(div().text_sm().text_color(palette.text_muted).child(tr(lang,
                "Keep this client type in your bastion and replace only its program path.",
                "在堡垒机中保留该客户端类型，只替换程序路径。")))
            .when_some(info, |view, row| view
                .child(div().text_xs().child(display_path(&row.executable)))
                .when_some(row.bound_app.as_ref(), |view, path| view.child(div().text_xs().text_color(palette.text_muted)
                    .child(format!("{}: {}", tr(lang, "Bound application", "已绑定主程序"), display_path(path))))))
            .child(h_flex().flex_wrap().gap_2()
                .child(Button::new(("plugin-download", index)).small().ghost()
                    .label(tr(lang, "GitHub download", "GitHub 下载"))
                    .on_click(move |_, _, cx| cx.open_url(&format!(
                        "https://github.com/WoChen5770/Pipit-TTY/releases?q=plugin-{}-v&expanded=true", tool.as_str()))))
                .child(Button::new(("plugin-copy-path", index)).small().ghost()
                    .label(tr(lang, "Copy path", "复制路径")).disabled(self.busy || !usable)
                    .on_click(cx.listener(move |panel, _, _, cx| panel.use_path(tool, false, cx))))
                .child(Button::new(("plugin-reveal", index)).small().ghost()
                    .label(tr(lang, "Reveal file", "定位文件")).disabled(self.busy || !usable)
                    .on_click(cx.listener(move |panel, _, _, cx| panel.use_path(tool, true, cx))))
                .when(status == PluginStatus::BindingChanged, |view| view.child(
                    Button::new(("plugin-rebind", index)).small().ghost()
                        .label(tr(lang, "Bind current application", "绑定当前主程序")).disabled(self.busy)
                        .on_click(cx.listener(move |panel, _, _, cx| { panel.pending = Some(PendingAction::Rebind(tool)); cx.notify(); }))))
                .when(installed, |view| view.child(Button::new(("plugin-remove", index)).small().ghost()
                    .label(tr(lang, "Remove", "移除")).disabled(self.busy || status == PluginStatus::Busy)
                    .on_click(cx.listener(move |panel, _, _, cx| { panel.pending = Some(PendingAction::Remove(tool)); cx.notify(); })))))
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
        PluginStatus::Ready => tr(lang, "Available", "可用"),
        PluginStatus::Missing => tr(lang, "Missing file — reimport", "文件缺失，请重新导入"),
        PluginStatus::Invalid => tr(
            lang,
            "Verification failed — reimport",
            "校验失败，请重新导入",
        ),
        PluginStatus::Incompatible => {
            tr(lang, "Incompatible — update plugin", "不兼容，请更新插件")
        }
        PluginStatus::Busy => tr(
            lang,
            "In use — close sessions to retry",
            "使用中，关闭会话后重试",
        ),
        PluginStatus::BindingChanged => tr(
            lang,
            "Application moved — confirm binding",
            "主程序已移动，请确认绑定",
        ),
        PluginStatus::Unconfigured => tr(lang, "Signing key not configured", "未配置签名公钥"),
    }
}

fn error_label(error: PluginError, lang: ResolvedLanguage) -> String {
    if !lang.is_zh() {
        return error.to_string();
    }
    match error {
        PluginError::Unconfigured => "当前构建未配置插件签名公钥，无法导入。",
        PluginError::InvalidPackage => "插件包格式无效，请选择官方 .pipit-plugin 文件。",
        PluginError::InvalidSignature => "插件签名无效，请重新下载官方插件包。",
        PluginError::Integrity => "程序摘要与签名清单不符，请重新下载。",
        PluginError::Incompatible => "此插件不支持当前系统、架构或主程序版本，请更新插件。",
        PluginError::UnsafePath => "包内路径不安全或安装目录被重定向，已拒绝导入。",
        PluginError::SizeLimit => "插件包超过支持的大小，已拒绝导入。",
        PluginError::Busy => "插件使用中，请关闭相关会话后重试。",
        PluginError::NotInstalled => "插件未安装，请先导入官方插件包。",
        PluginError::BindingChanged => "已绑定的主程序已移动或改变，请确认绑定到当前主程序。",
        PluginError::Io => "无法读取或替换插件文件，请检查文件访问权限后重试。",
    }
    .to_owned()
}

impl Render for ExternalPluginsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.settings.snapshot().language.resolve();
        let palette = UiSemanticPalette::current(cx);
        let mut view = v_flex().id("external-tool-adapters").w_full().min_w_0().gap_3()
            .text_color(palette.text_primary)
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD)
                .child(tr(lang, "External Tool Adapters", "外部工具兼容")))
            .child(div().text_sm().text_color(palette.text_muted).child(tr(lang,
                "Download the required signed plugin from GitHub, then import it locally. Each call requires an unlocked workspace and confirmation.",
                "从 GitHub 下载所需的签名插件，再从本地导入。每次调用都需要解锁工作台并确认目标。")))
            .child(h_flex().gap_2()
                .child(Button::new("plugin-import").small().primary()
                    .label(tr(lang, "Import / upgrade plugin", "导入 / 升级插件")).disabled(self.busy || self.service.is_none())
                    .on_click(cx.listener(|panel, _, window, cx| panel.choose_package(window, cx))))
                .child(Button::new("plugin-refresh").small().ghost()
                    .label(tr(lang, "Refresh status", "刷新状态")).disabled(self.busy || self.service.is_none())
                    .on_click(cx.listener(|panel, _, _, cx| panel.refresh(cx)))));
        if let Some(error) = self.error {
            let label = error_label(error, lang);
            view = view.child(
                div()
                    .id("plugin-error")
                    .role(Role::Status)
                    .aria_label(label.clone())
                    .text_sm()
                    .child(label)
                    .test_support(),
            );
        }
        if let Some(confirmation) = self.render_confirmation(lang, &palette, cx) {
            view = view.child(confirmation);
        }
        for protocol in [ToolProtocol::Ssh, ToolProtocol::Sftp] {
            let label = protocol_label(protocol);
            view = view.child(
                div()
                    .id(match protocol {
                        ToolProtocol::Ssh => "plugin-group-ssh",
                        ToolProtocol::Sftp => "plugin-group-sftp",
                    })
                    .role(Role::Heading)
                    .aria_label(label)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(label)
                    .test_support(),
            );
            for tool in ToolId::ALL
                .into_iter()
                .filter(|tool| tool.protocol() == protocol)
            {
                view = view.child(self.render_tool(tool, lang, &palette, cx));
            }
        }
        let _ = window;
        view
    }
}

#[cfg(test)]
mod tests;
