mod ai;
mod cloud;
mod highlighting;
mod icons;
mod panes;
pub(crate) mod remote_desktop;
mod remote_monitoring;
mod search;
mod typography;
mod updates;
pub(crate) mod external_plugins;

pub(crate) use updates::{UpdateNotice, UpdatePanel};

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::color_picker::{ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{
    SearchableVec, Select, SelectDelegate, SelectEvent, SelectItem, SelectState,
};
use gpui_kit::component::{Icon, Sizable, ThemeMode, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, AppSettings, AppearanceMode, ResolvedLanguage, SettingsEvent,
    SettingsStore, RgbColor, VaultEvent,
};
use pipit_vault::{VaultService, VaultUnlockAttempt};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::oneshot;

use self::icons::SettingsIcon;
use self::search::{SettingItem, matching_settings_for, normalize};
use crate::actions::{CloseTab, Quit};
use crate::design_tokens::{PREFS_SIDEBAR_WIDTH_PX, SPACE_1, SPACE_2, SPACE_3, SPACE_6, SPACE_8};
use crate::i18n::tr;
use crate::smooth_scroll::{CaptureScrollActivity, SmoothScrollExt};
use crate::themes::ThemeRegistry;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, confirm_dialog_shell, kbd_cap, reset_secret_input,
};
use crate::ui_theme::{UiSemanticPalette, apply_ui_theme_from_settings};

/// Semantic visual tone for the Preferences window top feedback banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BannerTone {
    Info,
    Success,
    Warning,
    Danger,
}

/// A themed confirmation dialog awaiting the user's answer.
pub(crate) struct PendingConfirmAction {
    pub(crate) action: ConfirmAction,
    pub(crate) reply: Option<oneshot::Sender<bool>>,
}

/// How long a centered transient toast stays visible before dismissing itself.
const SETTINGS_TOAST_MS: u64 = 2_400;
pub(super) const SETTINGS_INPUT_MAX_WIDTH_PX: f32 = 360.0;
pub(super) const SETTINGS_SELECT_WIDTH_PX: f32 = 196.0;
pub(super) const SETTINGS_WIDE_CONTROL_MAX_WIDTH_PX: f32 = 320.0;
pub(super) const SETTINGS_MENU_WIDTH_PX: f32 = 240.0;

fn hsla_from_accent(color: RgbColor) -> Hsla {
    rgb(color.to_u32()).into()
}

fn accent_from_hsla(color: Hsla) -> RgbColor {
    let rgba: Rgba = color.into();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    RgbColor::new(channel(rgba.r), channel(rgba.g), channel(rgba.b))
}

/// Semantic-palette single-line input matching the Hosts and Library controls.
pub(super) fn settings_input(state: &Entity<InputState>, palette: &UiSemanticPalette) -> Input {
    crate::ui_kit::form_input(state, palette)
        .max_w(px(SETTINGS_INPUT_MAX_WIDTH_PX))
}

/// Semantic-palette dropdown trigger matching the compact controls in the main UI.
pub(super) fn settings_select<D>(
    select: Select<D>,
    palette: &UiSemanticPalette,
) -> Select<D>
where
    D: SelectDelegate + 'static,
    D::Item: SelectItem,
    <D::Item as SelectItem>::Value: PartialEq + Clone,
{
    select
        .appearance(false)
        .w_full()
        .h(palette.style.control_h_sm())
        .px(px(10.0))
        .py(px(0.0))
        .text_size(palette.font_item())
        .text_color(palette.text_primary)
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
        .rounded(palette.radius_control())
}

/// Logical sidebar groups for the Preferences window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsNavGroup {
    GeneralAppearance,
    TerminalExperience,
    Connections,
    SecurityData,
    AiPlugins,
    System,
}

impl SettingsNavGroup {
    pub fn title(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::GeneralAppearance => tr(lang, "App", "应用"),
            Self::TerminalExperience => tr(lang, "Terminal", "终端"),
            Self::Connections => tr(lang, "Connections", "连接"),
            Self::SecurityData => tr(lang, "Security & Data", "安全与数据"),
            Self::AiPlugins => tr(lang, "AI & Plugins", "智能与插件"),
            Self::System => tr(lang, "System", "系统"),
        }
    }
}

/// Focused categories in the standalone native Preferences window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    General,
    Appearance,
    Terminal,
    Highlighting,
    Interaction,
    SshNetwork,
    RemoteDesktop,
    RemoteMonitoring,
    ExternalTools,
    VaultSecurity,
    Cloud,
    SessionHistory,
    Ai,
    Mcp,
    Keybindings,
    About,
}

impl SettingsSection {
    pub const ALL: [Self; 16] = [
        Self::General,
        Self::Appearance,
        Self::Terminal,
        Self::Interaction,
        Self::Highlighting,
        Self::SshNetwork,
        Self::RemoteDesktop,
        Self::RemoteMonitoring,
        Self::VaultSecurity,
        Self::Cloud,
        Self::SessionHistory,
        Self::Ai,
        Self::Mcp,
        Self::ExternalTools,
        Self::Keybindings,
        Self::About,
    ];

    pub fn nav_group(self) -> SettingsNavGroup {
        match self {
            Self::General | Self::Appearance => SettingsNavGroup::GeneralAppearance,
            Self::Terminal | Self::Interaction | Self::Highlighting => {
                SettingsNavGroup::TerminalExperience
            }
            Self::SshNetwork | Self::RemoteDesktop | Self::RemoteMonitoring => {
                SettingsNavGroup::Connections
            }
            Self::VaultSecurity | Self::Cloud | Self::SessionHistory => {
                SettingsNavGroup::SecurityData
            }
            Self::Ai | Self::Mcp | Self::ExternalTools => SettingsNavGroup::AiPlugins,
            Self::Keybindings | Self::About => SettingsNavGroup::System,
        }
    }

    pub fn title(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::General => tr(lang, "General", "常规"),
            Self::Appearance => tr(lang, "Appearance", "外观"),
            Self::Terminal => tr(lang, "Fonts & Display", "字体与显示"),
            Self::Highlighting => tr(lang, "Keyword Highlighting", "关键词高亮"),
            Self::Interaction => tr(lang, "Input & Interaction", "输入与交互"),
            Self::SshNetwork => tr(lang, "SSH & SFTP", "SSH 与 SFTP"),
            Self::RemoteDesktop => tr(lang, "Remote Desktop", "远程桌面"),
            Self::RemoteMonitoring => tr(lang, "Remote Monitoring", "远程监控"),
            Self::ExternalTools => tr(lang, "Plugin Management", "插件管理"),
            Self::VaultSecurity => tr(lang, "Workspace Security", "工作台安全"),
            Self::Cloud => tr(lang, "Cloud Sync", "云同步"),
            Self::SessionHistory => tr(lang, "History & Recording", "历史与录制"),
            Self::Ai => tr(lang, "AI Assistant", "AI 助手"),
            Self::Mcp => tr(lang, "MCP Service", "MCP 服务"),
            Self::Keybindings => tr(lang, "Keybindings", "快捷键"),
            Self::About => tr(lang, "About", "关于"),
        }
    }

    pub fn id_key(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Terminal => "terminal",
            Self::Highlighting => "highlighting",
            Self::Interaction => "interaction",
            Self::SshNetwork => "ssh",
            Self::RemoteDesktop => "remote-desktop",
            Self::RemoteMonitoring => "remote-monitoring",
            Self::ExternalTools => "external-tools",
            Self::VaultSecurity => "vault",
            Self::Cloud => "cloud",
            Self::SessionHistory => "history",
            Self::Ai => "ai",
            Self::Mcp => "mcp",
            Self::Keybindings => "keybindings",
            Self::About => "about",
        }
    }

    fn symbol(self) -> SettingsIcon {
        match self {
            Self::General => SettingsIcon::General,
            Self::Appearance => SettingsIcon::Appearance,
            Self::Terminal => SettingsIcon::Terminal,
            Self::Highlighting => SettingsIcon::Highlighting,
            Self::Interaction => SettingsIcon::Interaction,
            Self::SshNetwork => SettingsIcon::Network,
            Self::RemoteDesktop => SettingsIcon::RemoteDesktop,
            Self::RemoteMonitoring => SettingsIcon::Monitoring,
            Self::ExternalTools => SettingsIcon::Plugins,
            Self::VaultSecurity => SettingsIcon::Vault,
            Self::Cloud => SettingsIcon::Cloud,
            Self::SessionHistory => SettingsIcon::History,
            Self::Ai => SettingsIcon::Ai,
            Self::Mcp => SettingsIcon::Mcp,
            Self::Keybindings => SettingsIcon::Keyboard,
            Self::About => SettingsIcon::Info,
        }
    }

    pub fn icon(self) -> Icon {
        self.symbol().icon()
    }

    pub fn search_keywords(self) -> &'static str {
        match self {
            Self::General => {
                "general layout language 语言 中文 english sidebar icon rail hidden 侧边栏 status bar 状态栏 shell local terminal 本地终端 confirm close minimize tray 托盘 窗口 标签页 通用"
            }
            Self::Appearance => {
                "appearance theme dark light system 外观 主题 深色 浅色 配色 color scheme cloud stone linen graphite abyss 云白 素石 石墨 深海 accent 强调色 ui font family size 界面字体 字号 缩放 corner radius sharp subtle rounded 直角 微圆角 圆角 边角 density compact comfortable 密度 紧凑 舒适 reduce motion animation 减弱动态效果 动画"
            }
            Self::Terminal => {
                "terminal font family size line height padding ligatures cursor timestamps zebra 终端 字体 字号 字体大小 行高 内边距 连字 光标 时间戳 斑马纹 block beam underline blink scrollback 缓冲区 bell"
            }
            Self::Highlighting => {
                "highlighting regex keyword log error warn ipv4 高亮 关键词 正则 规则"
            }
            Self::Interaction => {
                "interaction copy on select middle click right click paste multiline guard delay 交互 输入 鼠标 复制 中键 右键 粘贴 多行保护 延迟 option meta osc52 clipboard 剪贴板 url command blocks osc 133 suggestions ghost history image 命令块 候选 补全 幽灵提示 图片"
            }
            Self::SshNetwork => {
                "ssh sftp network keepalive reconnect auto open auto upload editor archive tar upload concurrency 网络 心跳 重连 编辑器 打包 加速 上传 SSH, SFTP & Monitoring SSH、SFTP 与监控 SSH 与监控"
            }
            Self::RemoteDesktop => {
                "rdp remote desktop cliprdr clipboard file copy paste transfer type clipboard keystroke cmd ctrl macos limit size count 远程桌面 剪贴板 文件 复制粘贴 模拟键入 快捷键 上限"
            }
            Self::RemoteMonitoring => {
                "remote monitor monitoring telemetry docker podman cpu memory disk network processes ports gpu npu poll interval 远程监控 监控 采样 轮询 频率 容器 进程 端口 显卡 加速器"
            }
            Self::ExternalTools => "plugin management plugins xshell putty securecrt winscp filezilla xftp bastion offline import upgrade enable disable remove path github 插件 管理 外部工具 导入 升级 启用 停用 删除 路径",
            Self::VaultSecurity => {
                "vault security workspace lock auto lock timeout sleep wake biometric touch id windows hello master password known hosts fingerprint revoke 保险库 安全与保险库 工作台与安全 工作台锁定 自动锁定 休眠 生物识别 主密码 指纹 主机密钥"
            }
            Self::Cloud => {
                "data cloud sync webdav gist s3 r2 minio gitlab gitea forgejo gogs google drive auto sync interval push restore scope hosts credentials snippets notes 数据与云同步 多云 自动同步 定时同步 同步到远端 恢复 同步内容"
            }
            Self::SessionHistory => {
                "session history recording command cast retention capacity 会话历史与录制 命令历史 录制 录像 留存 容量"
            }
            Self::Ai => {
                "ai assistant provider openai anthropic gemini deepseek ollama model api key proxy context approval redact audit 助手 模型服务 提供商 审批 模型 脱敏 审计"
            }
            Self::Mcp => {
                "mcp service port http stdio token policy approve headless scope hosts client claude cursor codex 服务 桥接 端口 令牌 审批 策略 授权 主机 客户端"
            }
            Self::Keybindings => "keybindings keyboard shortcuts hotkeys 快捷键 键盘快捷键",
            Self::About => {
                "about version update mirror channel config reveal diagnostics reset defaults 关于 版本 更新 镜像 配置 诊断 重置"
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct ShellChoice {
    pub value: String,
    pub label: String,
    pub detail: String,
}

impl SelectItem for ShellChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone().into()
    }

    fn value(&self) -> &String {
        &self.value
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(palette.font_item())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(self.label.clone()),
            )
            .when(!self.detail.is_empty(), |row| {
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .text_right()
                        .font_family(crate::actions::ui_mono_font())
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(self.detail.clone()),
                )
            })
    }
}

pub(crate) type ShellChoices = SearchableVec<ShellChoice>;

#[derive(Clone)]
pub(crate) struct UiFontChoice {
    pub value: String,
    pub label: String,
}

impl SelectItem for UiFontChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone().into()
    }

    fn value(&self) -> &String {
        &self.value
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let mut preview = div()
            .flex_shrink_0()
            .text_size(palette.font_caption())
            .text_color(palette.text_muted);
        if !self.value.is_empty() {
            preview = preview.font_family(self.value.clone());
        }
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_size(palette.font_item())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(self.label.clone()),
            )
            .child(preview.child("Aa 你好 123"))
    }

    fn matches(&self, query: &str) -> bool {
        let compact = |text: &str| {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_lowercase()
        };
        let q = compact(query);
        compact(&self.label).contains(&q) || compact(&self.value).contains(&q)
    }
}

pub(crate) type UiFontChoices = SearchableVec<UiFontChoice>;

fn build_ui_font_choices(
    available_fonts: &[String],
    current: &str,
    lang: ResolvedLanguage,
) -> UiFontChoices {
    let current_trimmed = current.trim();
    let mut items = vec![UiFontChoice {
        value: String::new(),
        label: tr(lang, "Follow System", "跟随系统").to_string(),
    }];
    let mut seen_current = current_trimmed.is_empty();
    let mut filtered: Vec<String> = available_fonts
        .iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            !name.starts_with('.')
                && !lower.contains("symbols nerd font")
                && !lower.contains("nerd font mono")
                && !lower.eq_ignore_ascii_case("jetbrainsmono nfm")
        })
        .cloned()
        .collect();
    filtered.sort_by_key(|name| name.to_lowercase());
    filtered.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    for name in filtered {
        if name.eq_ignore_ascii_case(current_trimmed) {
            seen_current = true;
        }
        items.push(UiFontChoice {
            value: name.clone(),
            label: name,
        });
    }
    if !seen_current {
        items.push(UiFontChoice {
            value: current_trimmed.to_string(),
            label: current_trimmed.to_string(),
        });
    }
    SearchableVec::new(items)
}

fn build_shell_choices(detected: &[String], current: &str, lang: ResolvedLanguage) -> ShellChoices {
    let mut items = vec![ShellChoice {
        value: String::new(),
        label: tr(lang, "Default", "默认").to_string(),
        detail: if cfg!(target_os = "windows") {
            tr(
                lang,
                "Auto-detect (PowerShell / cmd)",
                "自动检测 PowerShell / cmd",
            )
            .to_string()
        } else {
            tr(lang, "System default ($SHELL)", "系统默认 ($SHELL)").to_string()
        },
    }];
    let mut seen_current = current.trim().is_empty();
    for path in detected {
        if path == current.trim() {
            seen_current = true;
        }
        let short_name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path)
            .to_string();
        items.push(ShellChoice {
            value: path.clone(),
            label: short_name,
            detail: path.clone(),
        });
    }
    if !seen_current {
        let trimmed = current.trim().to_string();
        let short_name = Path::new(&trimmed)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&trimmed)
            .to_string();
        items.push(ShellChoice {
            value: trimmed.clone(),
            label: short_name,
            detail: trimmed,
        });
    }
    SearchableVec::new(items)
}

/// Unified search result entry so keyboard Up/Down/Enter works across both settings and sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchTarget {
    Setting(SettingItem),
    Section(SettingsSection),
}

/// Global single-instance manager for the standalone native Preferences window (`Cmd+,`).
pub struct SettingsWindowManager {
    pub(crate) handle: Option<AnyWindowHandle>,
    pub(crate) view: Option<WeakEntity<SettingsWindow>>,
    pub(crate) settings_store: Arc<SettingsStore>,
    pub(crate) vault: Arc<VaultService>,
    pub(crate) themes: Arc<RwLock<ThemeRegistry>>,
    pub(crate) tokio_handle: TokioHandle,
    pub(crate) registry: Arc<pipit_core::SessionRegistry>,
}

impl Global for SettingsWindowManager {}

impl SettingsWindowManager {
    pub fn init(
        settings_store: Arc<SettingsStore>,
        vault: Arc<VaultService>,
        themes: Arc<RwLock<ThemeRegistry>>,
        tokio_handle: TokioHandle,
        registry: Arc<pipit_core::SessionRegistry>,
        cx: &mut App,
    ) {
        updates::UpdatePanel::init(settings_store.clone(), tokio_handle.clone(), cx);
        external_plugins::ExternalPluginsPanel::init(settings_store.clone(), tokio_handle.clone(), cx);
        cx.set_global(Self {
            handle: None,
            view: None,
            settings_store,
            vault,
            themes,
            tokio_handle,
            registry,
        });
    }

    /// Open Preferences on the given section: opens/focuses an embedded tab in the active
    /// workspace window when available, or falls back to a standalone window otherwise.
    pub fn open_section(section: SettingsSection, cx: &mut App) {
        if crate::shell::WorkspaceServices::has_attached_shell(cx) {
            cx.defer(move |cx| {
                crate::shell::WorkspaceServices::open_settings_tab(section, cx);
            });
            return;
        }
        if !cx.has_global::<Self>() {
            return;
        }

        let existing = {
            let mgr = cx.global::<Self>();
            (mgr.handle, mgr.view.clone())
        };

        if let Some(handle) = existing.0 {
            let focused = cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                if let Some(weak) = existing.1.as_ref()
                    && let Some(entity) = weak.upgrade()
                {
                    entity.update(cx, |win, cx| {
                        win.select_section(section, cx);
                    });
                }
            });
            if focused.is_ok() {
                return;
            }
            // Stale handle (window was closed); clear and recreate below.
            let mgr = cx.global_mut::<Self>();
            mgr.handle = None;
            mgr.view = None;
        }

        let (settings_store, vault, themes, tokio_handle) = {
            let mgr = cx.global::<Self>();
            (
                Arc::clone(&mgr.settings_store),
                Arc::clone(&mgr.vault),
                Arc::clone(&mgr.themes),
                mgr.tokio_handle.clone(),
            )
        };

        let lang = settings_store.snapshot().language.resolve();
        let bounds = Bounds::centered(None, size(px(860.0), px(620.0)), cx);
        let mut options = TitleBar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
        options.window_min_size = Some(size(px(720.0), px(480.0)));
        if let Some(tb) = options.titlebar.as_mut() {
            tb.title = Some(tr(lang, "Settings", "PipitTerm 偏好设置").into());
        }

        let open_res = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| {
                SettingsWindow::new(
                    section,
                    settings_store,
                    vault,
                    themes,
                    tokio_handle,
                    window,
                    cx,
                )
            })
        });

        if let Ok((win_handle, view)) = open_res {
            let mgr = cx.global_mut::<Self>();
            mgr.handle = Some(win_handle);
            mgr.view = Some(view.downgrade());
        }
    }

    pub fn open(cx: &mut App) {
        Self::open_section(SettingsSection::General, cx);
    }
}

/// Standalone or embedded-tab Preferences view.
pub struct SettingsWindow {
    pub(crate) embedded: bool,
    pub(crate) active_section: SettingsSection,
    ai_preferences: ai::AiPreferences,
    cloud: cloud::CloudPreferences,
    located_setting: Option<SettingItem>,
    setting_scroll: ScrollHandle,
    setting_scroll_anchor: ScrollAnchor,
    scroll_to_setting: bool,
    search_selection: usize,
    pub(crate) settings_store: Arc<SettingsStore>,
    pub(crate) settings: AppSettings,
    pub(crate) vault: Arc<VaultService>,
    pub(crate) themes: Arc<RwLock<ThemeRegistry>>,
    pub(crate) tokio_handle: TokioHandle,
    pub(crate) search_input: Entity<InputState>,
    // General & Appearance & Terminal form inputs
    pub(crate) shell_picker: Entity<SelectState<ShellChoices>>,
    pub(crate) detected_shells: Vec<String>,
    pub(crate) ui_font_picker: Entity<SelectState<UiFontChoices>>,
    pub(crate) accent_picker: Entity<ColorPickerState>,
    pub(crate) available_ui_fonts: Vec<String>,
    typography: typography::TypographyControls,
    remote_desktop: remote_desktop::RemoteDesktopControls,
    // Highlighting form inputs & modal state
    pub(crate) hl_editor_open: bool,
    pub(crate) hl_editing_rule_id: Option<uuid::Uuid>,
    pub(crate) hl_name_input: Entity<InputState>,
    pub(crate) hl_pattern_input: Entity<InputState>,
    pub(crate) hl_fg_input: Entity<InputState>,
    pub(crate) hl_bg_input: Entity<InputState>,
    pub(crate) hl_bg_enabled: bool,
    pub(crate) hl_bold: bool,
    pub(crate) hl_underline: bool,
    pub(crate) hl_sample_input: Entity<InputState>,
    pub(crate) hl_error: Option<String>,
    // Vault & Security form inputs & drawer state
    pub(crate) vault_setup_open: bool,
    pub(crate) pending_vault_setup_open: bool,
    pub(crate) vault_setup_password_input: Entity<InputState>,
    pub(crate) vault_setup_confirm_input: Entity<InputState>,
    pub(crate) vault_setup_error: Option<String>,
    pub(crate) vault_setup_attempt: Option<VaultUnlockAttempt>,
    pub(crate) pw_change_open: bool,
    pub(crate) current_pw_input: Entity<InputState>,
    pub(crate) new_pw_input: Entity<InputState>,
    pub(crate) confirm_pw_input: Entity<InputState>,
    pub(crate) pw_change_busy: bool,
    pub(crate) pw_change_disable_unlock: bool,
    pub(crate) biometric_pw_input: Entity<InputState>,
    pub(crate) biometric_enrollment_attempt: Option<VaultUnlockAttempt>,
    pub(crate) known_host_filter_input: Entity<InputState>,
    pub(crate) mcp_port_input: Entity<InputState>,
    pub(crate) mcp_host_dropdown_open: bool,
    pub(crate) mcp_host_filter_input: Entity<InputState>,
    // Recording privacy consent prompt inside Session History & Recording
    pub(crate) pending_auto_record_consent: bool,
    // Themed confirmation dialog shared by all Preferences panes
    pub(crate) pending_confirm: Option<PendingConfirmAction>,
    // Unified semantic feedback banner
    pub(crate) status_banner: Option<(BannerTone, String)>,
    // Centered transient toast that dismisses itself
    pub(crate) toast: Option<(BannerTone, String)>,
    pub(crate) toast_task: Option<Task<()>>,
    pub(crate) focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl SettingsWindow {
    pub fn new(
        initial_section: SettingsSection,
        settings_store: Arc<SettingsStore>,
        vault: Arc<VaultService>,
        themes: Arc<RwLock<ThemeRegistry>>,
        tokio_handle: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            false,
            initial_section,
            settings_store,
            vault,
            themes,
            tokio_handle,
            window,
            cx,
        )
    }

    pub(crate) fn new_embedded(
        initial_section: SettingsSection,
        settings_store: Arc<SettingsStore>,
        vault: Arc<VaultService>,
        themes: Arc<RwLock<ThemeRegistry>>,
        tokio_handle: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            true,
            initial_section,
            settings_store,
            vault,
            themes,
            tokio_handle,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        embedded: bool,
        initial_section: SettingsSection,
        settings_store: Arc<SettingsStore>,
        vault: Arc<VaultService>,
        themes: Arc<RwLock<ThemeRegistry>>,
        tokio_handle: TokioHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = (*settings_store.snapshot()).clone();
        let lang = settings.language.resolve();
        #[cfg(target_os = "macos")]
        if !embedded {
            crate::mac_window_controls::install(window);
        }

        {
            let system_is_dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            let resolved = {
                let mut reg = themes.write();
                reg.resolve_active_theme(
                    settings.appearance_mode,
                    &settings.dark_theme_id,
                    &settings.light_theme_id,
                    system_is_dark,
                )
                .clone()
            };
            settings.palette = resolved.palette.clone();
            apply_ui_theme_from_settings(
                if resolved.is_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                &resolved,
                &settings,
                cx,
            );
        }

        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search settings…",
                "搜索偏好设置…",
            ))
        });
        let detected_shells = Self::detect_available_shells();
        let shell_picker = cx.new(|cx| {
            let mut state = SelectState::new(
                build_shell_choices(&detected_shells, &settings.default_shell, lang),
                None,
                window,
                cx,
            );
            state.set_selected_value(&settings.default_shell.trim().to_string(), window, cx);
            state
        });
        let typography = typography::TypographyControls::new(&settings, window, cx);
        let remote_desktop = remote_desktop::RemoteDesktopControls::new(&settings, window, cx);
        let available_ui_fonts = pipit_terminal_gpui::fonts::refresh_font_names(window, cx);
        let ui_font_picker = cx.new(|cx| {
            let mut state = SelectState::new(
                build_ui_font_choices(&available_ui_fonts, &settings.ui_font_family, lang),
                None,
                window,
                cx,
            )
            .searchable(true);
            state.set_selected_value(&settings.ui_font_family.trim().to_string(), window, cx);
            state
        });
        let initial_accent = settings
            .accent_color
            .map(hsla_from_accent)
            .unwrap_or_else(|| UiSemanticPalette::current(cx).accent);
        let accent_picker =
            cx.new(|cx| ColorPickerState::new(window, cx).default_value(initial_accent));

        let hl_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Rule name (e.g. HTTP 5xx)",
                "规则名称（如 HTTP 5xx）",
            ))
        });
        let hl_pattern_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                r"Regex (e.g. \b5\d{2}\b)",
                r"正则表达式（如 \b5\d{2}\b）",
            ))
        });
        let hl_fg_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("#F87171")
                .default_value("#F87171")
        });
        let hl_bg_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("#101820")
                .default_value("#101820")
        });
        let hl_sample_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("2026-12-06 ERROR upstream 10.0.1.42 WARN retry -> SUCCESS")
        });

        let vault_setup_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::ui_kit::vault_setup_password_placeholder(lang))
                .masked(true)
        });
        let vault_setup_confirm_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::ui_kit::vault_setup_confirm_placeholder(lang))
                .masked(true)
        });
        let current_pw_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Current Master Password", "当前主密码"))
                .masked(true)
        });
        let new_pw_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "New Master Password (min 6 chars)",
                    "新主密码（至少 6 个字符）",
                ))
                .masked(true)
        });
        let confirm_pw_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Confirm New Master Password", "确认新主密码"))
                .masked(true)
        });
        let known_host_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Filter known hosts…",
                "筛选已知主机…",
            ))
        });
        let biometric_pw_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "Confirm current master password",
                    "确认当前主密码",
                ))
                .masked(true)
        });
        let mcp_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.mcp.port.to_string())
                .placeholder("19222")
        });
        let mcp_host_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Filter saved hosts by name or address…",
                "按名称或地址筛选主机…",
            ))
        });

        let mut subscriptions = vec![
            cx.subscribe(&search_input, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.search_selection = 0;
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &shell_picker,
                window,
                |this: &mut Self, _, event: &SelectEvent<ShellChoices>, _, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        let next_shell = value.clone();
                        if this.mutate_settings(cx, |cfg| cfg.default_shell = next_shell.clone()) {
                            let l = this.lang();
                            this.show_toast(
                                BannerTone::Success,
                                if next_shell.is_empty() {
                                    tr(
                                        l,
                                        "Default restored",
                                        "已恢复默认",
                                    )
                                } else {
                                    tr(
                                        l,
                                        "Shell updated",
                                        "终端已更新",
                                    )
                                },
                                cx,
                            );
                        }
                    }
                },
            ),
            cx.subscribe_in(
                &ui_font_picker,
                window,
                |this: &mut Self, _, event: &SelectEvent<UiFontChoices>, window, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        let next_font = value.clone();
                        this.apply_ui_appearance(
                            move |s| s.ui_font_family = next_font,
                            window,
                            cx,
                        );
                    }
                },
            ),
            cx.subscribe_in(
                &accent_picker,
                window,
                |this: &mut Self, _, event: &ColorPickerEvent, window, cx| {
                    let ColorPickerEvent::Change(Some(value)) = event else {
                        return;
                    };
                    this.apply_appearance_theme_and_accent(
                        this.settings.appearance_mode,
                        this.settings.dark_theme_id.clone(),
                        this.settings.light_theme_id.clone(),
                        Some(accent_from_hsla(*value)),
                        window,
                        cx,
                    );
                },
            ),
            cx.observe(&accent_picker, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.settings.appearance_mode == AppearanceMode::System {
                    this.apply_appearance_and_theme(
                        this.settings.appearance_mode,
                        this.settings.dark_theme_id.clone(),
                        this.settings.light_theme_id.clone(),
                        window,
                        cx,
                    );
                }
            }),
        ];

        for inp in [
            &known_host_filter_input,
            &hl_sample_input,
            &mcp_host_filter_input,
            &current_pw_input,
            &new_pw_input,
            &confirm_pw_input,
        ] {
            subscriptions.push(cx.subscribe(inp, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        for inp in [&hl_name_input, &hl_pattern_input, &hl_fg_input, &hl_bg_input] {
            subscriptions.push(
                cx.subscribe(inp, |this: &mut Self, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.hl_error = None;
                        cx.notify();
                    }
                }),
            );
        }
        subscriptions.push(cx.subscribe_in(
            &biometric_pw_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.enroll_biometric_unlock(window, cx);
                }
            },
        ));
        for inp in [&vault_setup_password_input, &vault_setup_confirm_input] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        this.vault_setup_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } if this.vault_setup_open => {
                        this.submit_local_vault_setup(window, cx);
                    }
                    _ => {}
                },
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &confirm_pw_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_change_master_password(window, cx);
                }
            },
        ));

        let mut tasks = Vec::new();
        let mut cloud_updates =
            crate::cloud_sync::CloudSyncRuntime::shared_or_detached(cx).subscribe();
        tasks.push(cx.spawn(async move |this, cx| {
            while cloud_updates.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
        let mut settings_rx = settings_store.subscribe();
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                let next = match settings_rx.recv().await {
                    Ok(SettingsEvent::Updated(next)) => next,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        match this.update(cx, |win, _| win.settings_store.snapshot()) {
                            Ok(next) => next,
                            Err(_) => break,
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                let alive = this.update_in(cx, |win, window, cx| {
                    let old_language = win.lang();
                    let old_shell = win.settings.default_shell.clone();
                    let old_ui_font = win.settings.ui_font_family.clone();
                    let appearance_changed = win.settings.appearance_mode != next.appearance_mode
                        || win.settings.dark_theme_id != next.dark_theme_id
                        || win.settings.light_theme_id != next.light_theme_id
                        || win.settings.accent_color != next.accent_color
                        || win.settings.corner_style != next.corner_style
                        || win.settings.ui_font_family != next.ui_font_family
                        || win.settings.ui_font_size != next.ui_font_size
                        || win.settings.ui_density != next.ui_density;
                    win.settings = (*next).clone();
                    if old_language != win.lang() {
                        win.refresh_input_placeholders(window, cx);
                        win.refresh_shell_picker(window, cx);
                        win.refresh_ui_font_picker(window, cx);
                        if !win.embedded {
                            window.set_window_title(tr(
                                win.lang(),
                                "Settings",
                                "PipitTerm 偏好设置",
                            ));
                        }
                    } else {
                        if old_shell != win.settings.default_shell {
                            win.refresh_shell_picker(window, cx);
                        }
                        if old_ui_font != win.settings.ui_font_family {
                            win.refresh_ui_font_picker(window, cx);
                        }
                    }
                    if appearance_changed {
                        win.reapply_theme_now(window, cx);
                    }
                    win.typography.sync_from_settings(&win.settings, window, cx);
                    win.remote_desktop
                        .sync_from_settings(&win.settings, window, cx);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));

        // Live refresh MCP authorized sessions whenever tabs open or close.
        if let Some(registry) = cx
            .try_global::<SettingsWindowManager>()
            .map(|m| Arc::clone(&m.registry))
        {
            let mut reg_rx = registry.subscribe();
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while reg_rx.recv().await.is_ok() {
                    let alive = this.update_in(cx, |win, _, cx| {
                        if win.active_section == SettingsSection::Mcp {
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }

        let mut vault_rx = vault.subscribe();
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                let refresh_password = match vault_rx.recv().await {
                    Ok(VaultEvent::Unlocked | VaultEvent::Locked | VaultEvent::PasswordChanged)
                    | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Ok(_) => false,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if this
                    .update_in(cx, |win, window, cx| {
                        if refresh_password {
                            win.clear_master_password_inputs(window, cx);
                            win.clear_ai_secrets(window, cx);
                            win.clear_cloud_inputs(window, cx);
                            if win.vault.status() != pipit_core::VaultStatus::Uninitialized {
                                win.close_local_vault_setup_modal(window, cx);
                            }
                            if win.vault.status() != pipit_core::VaultStatus::Unlocked {
                                win.pw_change_open = false;
                                win.pw_change_disable_unlock = false;
                                win.close_ai_editor(window, cx);
                                win.close_cloud_editors(window, cx);
                                crate::cloud_sync::CloudSyncRuntime::shared_or_detached(cx)
                                    .clear_for_locked_vault();
                            }
                            if win.vault.status() != pipit_core::VaultStatus::Unlocked
                                && let Some(attempt) = win.biometric_enrollment_attempt.take()
                            {
                                win.vault.cancel_unlock_attempt(attempt);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));

        // Clear singleton handle only when a standalone Preferences window is closed or released.
        if !embedded {
            #[cfg(target_os = "macos")]
            {
                subscriptions
                    .push(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
                subscriptions.push(cx.observe_window_bounds(window, |_, _, cx| cx.notify()));
            }
            window.on_window_should_close(cx, |_, cx| {
                if cx.has_global::<SettingsWindowManager>() {
                    let mgr = cx.global_mut::<SettingsWindowManager>();
                    mgr.handle = None;
                    mgr.view = None;
                }
                true
            });
        }

        subscriptions.push(cx.on_release(|this, cx| {
            if let Some(attempt) = this.vault_setup_attempt.take() {
                this.vault.cancel_unlock_attempt(attempt);
            }
            if let Some(attempt) = this.biometric_enrollment_attempt.take() {
                this.vault.cancel_unlock_attempt(attempt);
            }
            if !this.embedded && cx.has_global::<SettingsWindowManager>() {
                let stale = cx
                    .try_global::<SettingsWindowManager>()
                    .is_some_and(|mgr| mgr.view.as_ref().and_then(|w| w.upgrade()).is_none());
                if stale {
                    let mgr = cx.global_mut::<SettingsWindowManager>();
                    mgr.handle = None;
                    mgr.view = None;
                }
            }
        }));

        let focus_handle = cx.focus_handle();
        let setting_scroll = ScrollHandle::new();
        let setting_scroll_anchor = ScrollAnchor::for_handle(setting_scroll.clone());
        window.focus(&focus_handle, cx);

        let mut win = Self {
            embedded,
            active_section: initial_section,
            ai_preferences: Default::default(),
            cloud: Default::default(),
            located_setting: None,
            setting_scroll,
            setting_scroll_anchor,
            scroll_to_setting: false,
            search_selection: 0,
            settings_store,
            settings,
            vault,
            themes,
            tokio_handle,
            search_input,
            shell_picker,
            detected_shells,
            ui_font_picker,
            accent_picker,
            available_ui_fonts,
            typography,
            remote_desktop,
            hl_editor_open: false,
            hl_editing_rule_id: None,
            hl_name_input,
            hl_pattern_input,
            hl_fg_input,
            hl_bg_input,
            hl_bg_enabled: false,
            hl_bold: true,
            hl_underline: false,
            hl_sample_input,
            hl_error: None,
            vault_setup_open: false,
            pending_vault_setup_open: false,
            vault_setup_password_input,
            vault_setup_confirm_input,
            vault_setup_error: None,
            vault_setup_attempt: None,
            pw_change_open: false,
            current_pw_input,
            new_pw_input,
            confirm_pw_input,
            pw_change_busy: false,
            pw_change_disable_unlock: false,
            biometric_pw_input,
            biometric_enrollment_attempt: None,
            known_host_filter_input,
            mcp_port_input,
            mcp_host_dropdown_open: false,
            mcp_host_filter_input,
            pending_auto_record_consent: false,
            pending_confirm: None,
            status_banner: None,
            toast: None,
            toast_task: None,
            focus_handle,
            _subscriptions: subscriptions,
            _tasks: tasks,
        };
        if initial_section == SettingsSection::Ai {
            win.refresh_ai_audit_silently();
        }
        if initial_section == SettingsSection::ExternalTools {
            let panel = external_plugins::ExternalPluginsPanel::get_or_init(
                win.settings_store.clone(),
                win.tokio_handle.clone(),
                cx,
            );
            panel.update(cx, |panel, cx| panel.on_panel_opened(cx));
        }
        if initial_section == SettingsSection::Cloud
            && win.vault.status() == pipit_core::VaultStatus::Uninitialized
        {
            win.request_vault_setup_modal(true, Some(window), cx);
        }
        win
    }

    pub(super) fn request_vault_setup_modal(
        &mut self,
        require_cloud_section: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.vault.status() != pipit_core::VaultStatus::Uninitialized {
            return;
        }
        if self.embedded && crate::shell::WorkspaceServices::has_attached_shell(cx) {
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let still_valid = weak.upgrade().is_some_and(|win| {
                    let win = win.read(cx);
                    win.vault.status() == pipit_core::VaultStatus::Uninitialized
                        && (!require_cloud_section || win.active_section == SettingsSection::Cloud)
                });
                if still_valid {
                    crate::shell::WorkspaceServices::open_vault_setup_modal(cx);
                }
            });
        } else if let Some(window) = window {
            self.open_local_vault_setup_modal(window, cx);
        } else {
            self.pending_vault_setup_open = true;
            cx.notify();
        }
    }

    pub(crate) fn set_banner(&mut self, tone: BannerTone, message: impl Into<String>) {
        self.status_banner = Some((tone, message.into()));
    }

    /// Show a centered transient toast that dismisses itself after `SETTINGS_TOAST_MS`.
    pub(crate) fn show_toast(
        &mut self,
        tone: BannerTone,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let message = message.into();
        self.toast = Some((tone, message.clone()));
        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SETTINGS_TOAST_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.toast.as_ref().map(|(_, msg)| msg.as_str()) == Some(message.as_str()) {
                    this.toast = None;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Open a themed confirmation dialog and return the caller's async answer channel.
    pub(crate) fn request_confirmation(
        &mut self,
        action: ConfirmAction,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<bool> {
        let (reply, receiver) = oneshot::channel();
        self.pending_confirm = Some(PendingConfirmAction {
            action,
            reply: Some(reply),
        });
        cx.notify();
        receiver
    }

    /// Resolve the active themed confirmation dialog as accepted or cancelled.
    pub(crate) fn resolve_confirmation(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let Some(mut pending) = self.pending_confirm.take() else {
            return;
        };
        if let Some(tx) = pending.reply.take() {
            let _ = tx.send(confirmed);
        }
        cx.notify();
    }

    pub fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.active_section = section;
        self.located_setting = None;
        self.scroll_to_setting = false;
        self.pending_auto_record_consent = false;
        self.mcp_host_dropdown_open = false;
        if section != SettingsSection::Cloud {
            self.pending_vault_setup_open = false;
            if self.vault_setup_open {
                self.vault_setup_open = false;
                self.vault_setup_error = None;
                if let Some(attempt) = self.vault_setup_attempt.take() {
                    self.vault.cancel_unlock_attempt(attempt);
                }
            }
        }
        self.setting_scroll.set_offset(point(px(0.0), px(0.0)));
        if section == SettingsSection::Ai {
            self.refresh_ai_audit_silently();
        }
        if section == SettingsSection::ExternalTools {
            let panel = external_plugins::ExternalPluginsPanel::get_or_init(
                self.settings_store.clone(),
                self.tokio_handle.clone(),
                cx,
            );
            panel.update(cx, |panel, cx| panel.on_panel_opened(cx));
        }
        if section == SettingsSection::Cloud
            && self.vault.status() == pipit_core::VaultStatus::Uninitialized
        {
            self.request_vault_setup_modal(true, None, cx);
        }
        cx.notify();
    }

    fn select_setting(&mut self, setting: SettingItem, cx: &mut Context<Self>) {
        self.select_section(setting.section(), cx);
        self.located_setting = Some(setting);
        self.scroll_to_setting = true;
        cx.notify();
    }

    fn filtered_sections(&self, query: &str, lang: ResolvedLanguage) -> Vec<SettingsSection> {
        let norm_query = normalize(query);
        if norm_query.is_empty() {
            return SettingsSection::ALL.to_vec();
        }
        SettingsSection::ALL
            .into_iter()
            .filter(|sec| {
                normalize(sec.title(lang)).contains(&norm_query)
                    || normalize(sec.title(ResolvedLanguage::En)).contains(&norm_query)
                    || normalize(sec.title(ResolvedLanguage::ZhCn)).contains(&norm_query)
                    || normalize(sec.search_keywords()).contains(&norm_query)
            })
            .collect()
    }

    fn search_targets(&self, query: &str, lang: ResolvedLanguage) -> Vec<SearchTarget> {
        let mut targets: Vec<SearchTarget> = matching_settings_for(query, Some(&self.settings))
            .into_iter()
            .map(SearchTarget::Setting)
            .collect();
        if !query.trim().is_empty() {
            for sec in self.filtered_sections(query, lang) {
                targets.push(SearchTarget::Section(sec));
            }
        }
        targets
    }

    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.embedded {
            return;
        }
        if cx.has_global::<SettingsWindowManager>() {
            let mgr = cx.global_mut::<SettingsWindowManager>();
            mgr.handle = None;
            mgr.view = None;
        }
        window.remove_window();
    }

    fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_window(window, cx);
    }

    fn on_quit(&mut self, _: &Quit, _window: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.vault.touch_activity();
        let key = ev.keystroke.key.as_str();
        let modifiers = &ev.keystroke.modifiers;

        if self.pending_confirm.is_some() {
            match key {
                "escape" => self.resolve_confirmation(false, cx),
                "enter" => self.resolve_confirmation(true, cx),
                _ => {}
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        // Cmd+F / Ctrl+F focuses the sidebar settings search field.
        let primary_mod = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if primary_mod && key == "f" && !modifiers.alt && !modifiers.shift {
            window.focus(&self.search_input.focus_handle(cx), cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if self.search_input.focus_handle(cx).is_focused(window) {
            let search = self.search_input.read(cx);
            if search.is_composing() {
                return;
            }
            let query = search.value();
            if !query.trim().is_empty() {
                let targets = self.search_targets(&query, self.lang());
                match key {
                    "escape" => self
                        .search_input
                        .update(cx, |search, cx| search.set_value("", window, cx)),
                    "up" if !targets.is_empty() => {
                        self.search_selection =
                            (self.search_selection + targets.len() - 1) % targets.len();
                        cx.notify();
                    }
                    "down" if !targets.is_empty() => {
                        self.search_selection = (self.search_selection + 1) % targets.len();
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(&target) = targets
                            .get(self.search_selection)
                            .or_else(|| targets.first())
                        {
                            match target {
                                SearchTarget::Setting(setting) => self.select_setting(setting, cx),
                                SearchTarget::Section(section) => self.select_section(section, cx),
                            }
                        }
                    }
                    _ => return,
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }

        if key == "escape" {
            // Layered Escape handling: never abruptly close Preferences while editing forms/editors.
            if self.dismiss_open_inline_editor(window, cx) {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !self.focus_handle.is_focused(window) {
                window.focus(&self.focus_handle, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !self.embedded {
                self.close_window(window, cx);
                cx.stop_propagation();
            }
        }
    }

    fn dismiss_open_inline_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pending_confirm.is_some() {
            self.resolve_confirmation(false, cx);
            return true;
        }
        if self.mcp_host_dropdown_open {
            self.mcp_host_dropdown_open = false;
            cx.notify();
            return true;
        }
        if self.hl_editor_open {
            self.close_highlight_rule_editor(cx);
            return true;
        }
        if self.vault_setup_open {
            self.close_local_vault_setup_modal(window, cx);
            return true;
        }
        if self.pw_change_open {
            self.pw_change_open = false;
            self.pw_change_disable_unlock = false;
            self.clear_master_password_inputs(window, cx);
            cx.notify();
            return true;
        }
        if self.pending_auto_record_consent {
            self.pending_auto_record_consent = false;
            cx.notify();
            return true;
        }
        if self.has_open_cloud_editor() {
            self.close_cloud_editors(window, cx);
            return true;
        }
        if self.dismiss_ai_popovers(window, cx) {
            return true;
        }
        if self.has_open_ai_editor() {
            self.close_ai_editor(window, cx);
            return true;
        }
        false
    }

    pub(crate) fn lang(&self) -> ResolvedLanguage {
        self.settings.language.resolve()
    }

    /// Detect installed local shells for quick selection in General settings.
    fn detect_available_shells() -> Vec<String> {
        let mut shells = Vec::new();
        let mut push_if_valid = |candidate: &str| {
            let trimmed = candidate.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return;
            }
            let path = std::path::Path::new(trimmed);
            if path.is_file() && !shells.iter().any(|existing: &String| existing == trimmed) {
                shells.push(trimmed.to_string());
            }
        };

        #[cfg(target_os = "windows")]
        {
            for candidate in [
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                r"C:\Windows\System32\cmd.exe",
            ] {
                push_if_valid(candidate);
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            if let Ok(contents) = std::fs::read_to_string("/etc/shells") {
                for line in contents.lines() {
                    push_if_valid(line);
                }
            }
            for candidate in [
                "/bin/zsh",
                "/bin/bash",
                "/opt/homebrew/bin/fish",
                "/usr/local/bin/fish",
                "/opt/homebrew/bin/nu",
                "/usr/local/bin/nu",
                "/usr/bin/fish",
                "/bin/sh",
            ] {
                push_if_valid(candidate);
            }
        }

        shells.truncate(6);
        shells
    }

    pub(crate) fn refresh_shell_picker(&self, window: &mut Window, cx: &mut Context<Self>) {
        let items = build_shell_choices(
            &self.detected_shells,
            &self.settings.default_shell,
            self.lang(),
        );
        let selected = self.settings.default_shell.trim().to_string();
        self.shell_picker.update(cx, |state, cx| {
            state.set_items(items, window, cx);
            state.set_selected_value(&selected, window, cx);
        });
    }

    pub(crate) fn refresh_input_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        self.search_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(lang, "Search settings…", "搜索偏好设置…"),
                window,
                cx,
            );
        });
        self.mcp_host_filter_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(
                    lang,
                    "Filter saved hosts by name or address…",
                    "按名称或地址筛选主机…",
                ),
                window,
                cx,
            );
        });
        self.hl_name_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(lang, "Rule name (e.g. HTTP 5xx)", "规则名称（如 HTTP 5xx）"),
                window,
                cx,
            );
        });
        self.hl_pattern_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(
                    lang,
                    r"Regex (e.g. \b5\d{2}\b)",
                    r"正则表达式（如 \b5\d{2}\b）",
                ),
                window,
                cx,
            );
        });
        self.vault_setup_password_input.update(cx, |s, cx| {
            s.set_placeholder(
                crate::ui_kit::vault_setup_password_placeholder(lang),
                window,
                cx,
            );
        });
        self.vault_setup_confirm_input.update(cx, |s, cx| {
            s.set_placeholder(
                crate::ui_kit::vault_setup_confirm_placeholder(lang),
                window,
                cx,
            );
        });
        self.current_pw_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(lang, "Current Master Password", "当前主密码"),
                window,
                cx,
            );
        });
        self.new_pw_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(
                    lang,
                    "New Master Password (min 6 chars)",
                    "新主密码（至少 6 个字符）",
                ),
                window,
                cx,
            );
        });
        self.confirm_pw_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(lang, "Confirm New Master Password", "确认新主密码"),
                window,
                cx,
            );
        });
        self.known_host_filter_input.update(cx, |s, cx| {
            s.set_placeholder(
                tr(lang, "Filter known hosts…", "筛选已知主机…"),
                window,
                cx,
            );
        });
        self.biometric_pw_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr(lang, "Confirm current master password", "确认当前主密码"),
                window,
                cx,
            )
        });
    }

    pub(crate) fn refresh_ui_font_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let current = self.settings.ui_font_family.trim().to_string();
        let choices = build_ui_font_choices(&self.available_ui_fonts, &current, lang);
        self.ui_font_picker.update(cx, |state, cx| {
            state.set_items(choices, window, cx);
            state.set_selected_value(&current, window, cx);
        });
    }

    pub(crate) fn reapply_theme_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let system_is_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let resolved = {
            let mut reg = self.themes.write();
            reg.resolve_active_theme(
                self.settings.appearance_mode,
                &self.settings.dark_theme_id,
                &self.settings.light_theme_id,
                system_is_dark,
            )
            .clone()
        };
        apply_ui_theme_from_settings(
            if resolved.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            &resolved,
            &self.settings,
            cx,
        );
        let picker_color = self
            .settings
            .accent_color
            .map(hsla_from_accent)
            .unwrap_or_else(|| UiSemanticPalette::current(cx).accent);
        self.accent_picker
            .update(cx, |picker, cx| picker.set_value(picker_color, window, cx));
    }

    pub(crate) fn apply_ui_appearance<F>(
        &mut self,
        f: F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&mut AppSettings),
    {
        if self.mutate_settings(cx, f) {
            self.reapply_theme_now(window, cx);
            self.refresh_ui_font_picker(window, cx);
            cx.refresh_windows();
        }
    }

    pub(crate) fn sync_inputs_from_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = self.settings.clone();
        self.refresh_shell_picker(window, cx);
        self.refresh_ui_font_picker(window, cx);
        self.reapply_theme_now(window, cx);
        self.close_highlight_rule_editor(cx);
        self.pw_change_open = false;
        self.pw_change_disable_unlock = false;
        self.mcp_host_dropdown_open = false;
        self.typography.sync_from_settings(&s, window, cx);
        self.remote_desktop.sync_from_settings(&s, window, cx);
        self.close_cloud_editors(window, cx);
        self.close_ai_editor(window, cx);
        self.pending_auto_record_consent = false;
        self.refresh_input_placeholders(window, cx);
        if !self.embedded {
            window.set_window_title(tr(
                self.lang(),
                "Settings",
                "PipitTerm 偏好设置",
            ));
        }
    }

    pub(crate) fn apply_language(
        &mut self,
        language: AppLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resolved = language.resolve();
        gpui_kit::component::set_locale(resolved.gpui_locale());
        self.mutate_settings(cx, |s| s.language = language);
        self.refresh_input_placeholders(window, cx);
        self.refresh_shell_picker(window, cx);
        self.refresh_ui_font_picker(window, cx);
        self.remote_desktop
            .sync_from_settings(&self.settings, window, cx);
        if !self.embedded {
            window.set_window_title(tr(resolved, "Settings", "PipitTerm 偏好设置"));
        }
        cx.refresh_windows();
    }

    /// Returns `true` if settings persisted successfully, `false` if saving failed.
    pub(crate) fn mutate_settings<F>(&mut self, cx: &mut Context<Self>, f: F) -> bool
    where
        F: FnOnce(&mut AppSettings),
    {
        match self.settings_store.update(f) {
            Ok(next) => {
                self.settings = (*next).clone();
                self.typography.update_preview(&self.settings, cx);
                cx.notify();
                true
            }
            Err(err) => {
                let lang = self.lang();
                self.set_banner(
                    BannerTone::Danger,
                    format!(
                        "{}: {err}",
                        tr(lang, "Failed to save settings", "保存设置失败")
                    ),
                );
                cx.notify();
                false
            }
        }
    }

    pub(crate) fn apply_appearance_and_theme(
        &mut self,
        mode: AppearanceMode,
        dark_id: String,
        light_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let accent = self.settings.accent_color;
        self.apply_appearance_theme_and_accent(mode, dark_id, light_id, accent, window, cx);
    }

    pub(crate) fn apply_appearance_theme_and_accent(
        &mut self,
        mode: AppearanceMode,
        dark_id: String,
        light_id: String,
        accent: Option<RgbColor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let system_is_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let resolved = {
            let mut reg = self.themes.write();
            reg.resolve_active_theme(mode, &dark_id, &light_id, system_is_dark)
                .clone()
        };
        let target_mode = if resolved.is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        let mut preview_settings = self.settings.clone();
        preview_settings.appearance_mode = mode;
        preview_settings.dark_theme_id = dark_id.clone();
        preview_settings.light_theme_id = light_id.clone();
        preview_settings.accent_color = accent;
        apply_ui_theme_from_settings(target_mode, &resolved, &preview_settings, cx);

        self.mutate_settings(cx, |s| {
            s.appearance_mode = mode;
            s.dark_theme_id = dark_id;
            s.light_theme_id = light_id;
            s.accent_color = accent;
            s.palette = resolved.palette.clone();
        });
        let picker_color = accent
            .map(hsla_from_accent)
            .unwrap_or_else(|| UiSemanticPalette::current(cx).accent);
        self.accent_picker
            .update(cx, |picker, cx| picker.set_value(picker_color, window, cx));
        cx.refresh_windows();
    }

    pub(crate) fn render_status_banner(
        &self,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let lang = self.lang();
        self.status_banner.clone().map(|(tone, msg)| {
            let (bg_c, fg_c) = match tone {
                BannerTone::Info => (palette.info_bg, palette.info_fg),
                BannerTone::Success => (palette.success_bg, palette.success_fg),
                BannerTone::Warning => (palette.warning_bg, palette.warning_fg),
                BannerTone::Danger => (palette.danger_bg, palette.danger_fg),
            };
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(palette.radius_control())
                .bg(bg_c)
                .border_1()
                .border_color(fg_c.opacity(0.32))
                .justify_between()
                .items_center()
                .text_size(palette.font_caption())
                .text_color(fg_c)
                .child(div().flex_1().min_w_0().overflow_hidden().child(msg))
                .child(
                    div().flex_shrink_0().child(
                        Button::new("pref-banner-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(SettingsIcon::Close.icon())
                            .accessibility_label(tr(lang, "Dismiss", "关闭"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.status_banner = None;
                                cx.notify();
                            })),
                    ),
                )
        })
    }

    pub(crate) fn render_toast(&self, palette: &UiSemanticPalette) -> Option<AnyElement> {
        self.toast.clone().map(|(tone, msg)| {
            let (bg_c, fg_c) = match tone {
                BannerTone::Info => (palette.info_bg, palette.info_fg),
                BannerTone::Success => (palette.success_bg, palette.success_fg),
                BannerTone::Warning => (palette.warning_bg, palette.warning_fg),
                BannerTone::Danger => (palette.danger_bg, palette.danger_fg),
            };
            div()
                .id("pref-toast")
                .absolute()
                .bottom(px(16.0))
                .left(px(PREFS_SIDEBAR_WIDTH_PX))
                .right_0()
                .flex()
                .justify_center()
                .px(px(16.0))
                .child(
                    div()
                        .max_w(px(360.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .overflow_hidden()
                        .rounded(palette.radius_control())
                        .bg(bg_c)
                        .border_1()
                        .border_color(fg_c.opacity(0.32))
                        .shadow_md()
                        .text_size(palette.font_caption())
                        .text_color(fg_c)
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .child(msg),
                        ),
                )
                .into_any_element()
        })
    }

    fn render_confirm_action_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.pending_confirm.as_ref()?;
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let confirm_button = match pending.action.tone {
            ConfirmTone::Primary | ConfirmTone::Warning => {
                Button::new("pref-confirm-accept").primary().small()
            }
            ConfirmTone::Danger => Button::new("pref-confirm-accept").danger().small(),
        };
        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .child(kbd_cap("ESC", false, &palette))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(lang, "cancels", "取消")),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("pref-confirm-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.resolve_confirmation(false, cx);
                            })),
                    )
                    .child(
                        confirm_button
                            .label(pending.action.confirm_label.clone())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.resolve_confirmation(true, cx);
                            })),
                    ),
            )
            .into_any_element();

        Some(
            confirm_dialog_shell(
                "pref-confirm-dialog-scroll",
                viewport,
                &palette,
                &pending.action,
                footer,
            )
            .into_any_element(),
        )
    }

    fn render_active_modal_overlay(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog: AnyElement = if let Some(dialog) = self.render_confirm_action_modal(viewport, cx) {
            dialog
        } else if self.hl_editor_open {
            self.render_highlight_rule_modal(viewport, cx)
        } else if self.vault_setup_open
            && self.vault.status() == pipit_core::VaultStatus::Uninitialized
        {
            self.render_local_vault_setup_modal(viewport, cx)
        } else if self.pw_change_open && self.vault.status() == pipit_core::VaultStatus::Unlocked {
            self.render_change_master_password_modal(viewport, cx)
        } else if let Some(modal) = self.render_cloud_editor_modal(viewport, cx) {
            modal
        } else if let Some(modal) = self.render_cloud_rotation_modal(viewport, cx) {
            modal
        } else if let Some(modal) = self.render_ai_provider_modal(viewport, cx) {
            modal
        } else if self.mcp_host_dropdown_open
            && self.settings.mcp.authorization_scope()
                == pipit_core::ai_settings::McpAuthorizationScope::SelectedHosts
        {
            self.render_mcp_host_picker_modal(viewport, cx)
        } else {
            return None;
        };

        Some(dialog)
    }
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.pending_vault_setup_open)
            && self.vault.status() == pipit_core::VaultStatus::Uninitialized
        {
            self.open_local_vault_setup_modal(window, cx);
        }
        let palette = UiSemanticPalette::current(cx);
        let bg = palette.canvas;
        let sidebar_bg = palette.sidebar;
        let border = palette.border_subtle;
        let fg = palette.text_primary;
        let hover_bg = palette.hover;
        let nav_active_bg = palette.active_pill;
        let nav_active_fg = palette.text_primary;
        let nav_accent = palette.accent;

        let lang = self.lang();
        let query = self.search_input.read(cx).value().trim().to_string();
        let matches = matching_settings_for(&query, Some(&self.settings));
        let filtered_sections = self.filtered_sections(&query, lang);
        let total_targets = matches.len()
            + if query.is_empty() {
                0
            } else {
                filtered_sections.len()
            };
        let clamped_selection = self.search_selection.min(total_targets.saturating_sub(1));

        let mut nav_list = v_flex()
            .id("pref-nav-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .on_scroll(cx.listener(|this, _, _, _| this.vault.touch_activity()))
            .overflow_x_hidden()
            .pb(px(12.0))
            .gap(px(2.0));

        if !query.is_empty() && matches.is_empty() && filtered_sections.is_empty() {
            let label = tr(lang, "No matching settings.", "没有匹配的设置。");
            nav_list = nav_list.child(
                div()
                    .id("settings-search-no-results")
                    .role(Role::Status)
                    .text_size(palette.font_caption())
                    .p(px(10.0))
                    .text_color(palette.text_muted)
                    .aria_label(label)
                    .child(label)
                    .test_support(),
            );
        }

        let matches_count = matches.len();
        for (index, setting) in matches.into_iter().enumerate() {
            let label = setting.label(lang);
            let selected = !query.is_empty() && clamped_selection == index;
            nav_list = nav_list.child(
                v_flex()
                    .id(("setting-search-result", index))
                    .w_full()
                    .min_w_0()
                    .aria_label(label)
                    .px(px(10.0))
                    .py(px(6.0))
                    .gap(px(2.0))
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .bg(if selected {
                        nav_active_bg
                    } else {
                        transparent_black()
                    })
                    .hover(move |row| if selected { row } else { row.bg(hover_bg) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.search_selection = index;
                        this.select_setting(setting, cx);
                    }))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if selected {
                                nav_active_fg
                            } else {
                                palette.text_primary
                            })
                            .child(label),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(setting.section().title(lang)),
                    ),
            );
        }

        let mut last_group: Option<SettingsNavGroup> = None;
        let show_groups = query.is_empty();
        if !query.is_empty() && matches_count > 0 && !filtered_sections.is_empty() {
            nav_list = nav_list.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .pt(px(10.0))
                    .pb(px(3.0))
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_faint)
                    .child(tr(lang, "Sections", "相关分类").to_uppercase()),
            );
        }

        for (sec_idx, sec) in filtered_sections.into_iter().enumerate() {
            if show_groups {
                let group = sec.nav_group();
                if last_group != Some(group) {
                    let is_first = last_group.is_none();
                    nav_list = nav_list.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .pt(if is_first { px(SPACE_1) } else { px(SPACE_3) })
                            .pb(px(SPACE_1))
                            .text_size(palette.font_micro())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_faint)
                            .child(group.title(lang).to_uppercase()),
                    );
                    last_group = Some(group);
                }
            }
            let search_selected = !query.is_empty() && clamped_selection == matches_count + sec_idx;
            let is_current = sec == self.active_section;
            let highlighted = is_current || search_selected;
            let row_bg = if search_selected {
                hover_bg
            } else if is_current {
                nav_active_bg
            } else {
                transparent_black()
            };
            let row_border = if search_selected {
                palette.accent_line
            } else {
                transparent_black()
            };
            nav_list = nav_list.child(
                h_flex()
                    .id(SharedString::from(format!("pref-nav-{}", sec.id_key())))
                    .role(Role::Button)
                    .aria_label(sec.title(lang))
                    .tab_stop(true)
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px(px(10.0))
                    .py(px(if palette.style.is_compact() { 5.0 } else { 6.0 }))
                    .gap(px(9.0))
                    .rounded(palette.radius_control())
                    .border_1()
                    .border_color(row_border)
                    .items_center()
                    .cursor_pointer()
                    .bg(row_bg)
                    .text_color(if highlighted {
                        nav_active_fg
                    } else {
                        palette.text_secondary
                    })
                    .hover(move |s| if highlighted { s } else { s.bg(hover_bg) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_section(sec, cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(20.0))
                            .rounded(palette.radius_badge())
                            .text_color(if is_current {
                                nav_accent
                            } else if search_selected {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(sec.icon().size(px(15.0))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .text_size(palette.font_item())
                            .font_weight(if is_current {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .child(sec.title(lang)),
                    )
                    .test_support(),
            );
        }

        let content = self.render_active_pane(window, cx);
        if std::mem::take(&mut self.scroll_to_setting) {
            self.setting_scroll_anchor.scroll_to(window, cx);
        }

        crate::smooth_scroll::set_reduced_motion(self.settings.reduce_motion, cx);
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
        let section_progress = crate::motion::enter_progress(
            "settings-section-motion",
            self.active_section,
            reduced,
            window,
            cx,
        );

        let raw_modal = self.render_active_modal_overlay(window.viewport_size(), cx);
        let modal_sample = crate::motion::presence(
            "settings-modal-motion",
            raw_modal.is_some(),
            crate::motion::PresenceKind::Overlay,
            reduced,
            window,
            cx,
        );
        let modal_overlay = raw_modal.map(|dialog| {
            let p = modal_sample.progress;
            div()
                .id("pref-modal-backdrop")
                .absolute()
                .inset_0()
                .opacity(p)
                .bg(palette.scrim())
                .flex()
                .items_center()
                .justify_center()
                .p(px(20.0))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.dismiss_open_inline_editor(window, cx);
                    }),
                )
                .child(
                    div()
                        .relative()
                        .top(crate::motion::overlay_offset(p))
                        .child(dialog),
                )
        });
        let banner_el = if modal_overlay.is_some() {
            None
        } else {
            self.render_status_banner(&palette, cx)
        };
        let top_padding = if cfg!(target_os = "macos") && !self.embedded {
            SPACE_2
        } else {
            SPACE_6
        };
        let scroll_top_padding = if banner_el.is_some() {
            SPACE_1
        } else {
            top_padding
        };

        let scroll_body = div()
            .id("pref-content-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(SPACE_6))
            .pt(px(scroll_top_padding))
            .pb(px(SPACE_8))
            .child(
                h_flex().w_full().min_w_0().justify_center().child(
                    v_flex()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .max_w(px(760.0))
                        .gap(palette.style.section_gap())
                        .top(crate::motion::surface_offset(section_progress))
                        .opacity(section_progress)
                        .child(content),
                ),
            )
            .smooth_y_scroll_with("pref-content-scroll", &self.setting_scroll);

        let content_pane = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .when(cfg!(target_os = "macos") && !self.embedded, |el| {
                // Full-width macOS drag region across the right content pane top edge.
                el.child(
                    div()
                        .window_control_area(WindowControlArea::Drag)
                        .h(px(34.0))
                        .w_full()
                        .flex_shrink_0(),
                )
            })
            .when_some(banner_el, |pane, banner| {
                pane.child(
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .px(px(SPACE_6))
                        .pt(px(top_padding))
                        .pb(px(SPACE_3))
                        .child(
                            h_flex().w_full().min_w_0().justify_center().child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .max_w(px(760.0))
                                    .child(banner),
                            ),
                        ),
                )
            })
            .child(scroll_body);

        let search_bar = div().flex_shrink_0().w_full().child(
            settings_input(&self.search_input, &palette)
                .id("settings-search")
                .prefix(
                    SettingsIcon::Search
                        .icon()
                        .xsmall()
                        .text_color(palette.text_muted),
                )
                .cleanable(true)
                .aria_label(tr(lang, "Search settings", "搜索偏好设置")),
        );

        let nav_list = nav_list.smooth_y_scroll("pref-nav-scroll");
        let vault_for_scroll = Arc::clone(&self.vault);

        if self.embedded {
            return CaptureScrollActivity::new(
                h_flex()
                    .id("pipit-settings-window")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .overflow_hidden()
                    .bg(bg)
                    .text_color(fg)
                    .track_focus(&self.focus_handle)
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .capture_any_mouse_down(cx.listener(|this, _, _, _| this.vault.touch_activity()))
                    .on_scroll(cx.listener(|this, _, _, _| this.vault.touch_activity()))
                    .child(
                        v_flex()
                            .w(px(PREFS_SIDEBAR_WIDTH_PX))
                            .h_full()
                            .min_h_0()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .bg(sidebar_bg)
                            .when(sidebar_bg == bg, |panel| {
                                panel.border_r_1().border_color(border)
                            })
                            .px(px(10.0))
                            .py(px(10.0))
                            .gap(px(10.0))
                            .child(search_bar)
                            .child(nav_list),
                    )
                    .child(content_pane)
                    .when_some(modal_overlay, |root, modal| root.child(modal))
                    .when_some(self.render_toast(&palette), |root, toast| root.child(toast))
                    .test_support(),
                move |_, _| vault_for_scroll.touch_activity(),
            )
            .into_any_element();
        }

        #[cfg(target_os = "macos")]
        {
            let chrome_state =
                crate::mac_window_controls::WindowChromeState::current(window, palette.is_dark);
            let on_close = cx.listener(|this, _, window, cx| this.close_window(window, cx));
            CaptureScrollActivity::new(
                h_flex()
                    .id("pipit-settings-window")
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .bg(bg)
                    .text_color(fg)
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(Self::on_close_tab))
                    .on_action(cx.listener(Self::on_quit))
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .capture_any_mouse_down(cx.listener(|this, _, _, _| this.vault.touch_activity()))
                    .on_scroll(cx.listener(|this, _, _, _| this.vault.touch_activity()))
                    .child(
                        v_flex()
                            .w(px(PREFS_SIDEBAR_WIDTH_PX))
                            .h_full()
                            .min_h_0()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .bg(sidebar_bg)
                            .when(sidebar_bg == bg, |panel| {
                                panel.border_r_1().border_color(border)
                            })
                            .child(
                                TitleBar::new()
                                    .bg(sidebar_bg)
                                    .border_b_0()
                                    .pl(px(0.0))
                                    .child(crate::mac_window_controls::render(
                                        lang,
                                        chrome_state,
                                        window,
                                        cx,
                                        on_close,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .overflow_hidden()
                                    .px(px(10.0))
                                    .pt(px(4.0))
                                    .pb(px(10.0))
                                    .gap(px(10.0))
                                    .child(search_bar)
                                    .child(nav_list),
                            ),
                    )
                    .child(content_pane)
                    .when_some(modal_overlay, |root, modal| root.child(modal))
                    .when_some(self.render_toast(&palette), |root, toast| root.child(toast)),
                move |_, _| vault_for_scroll.touch_activity(),
            )
            .into_any_element()
        }

        #[cfg(not(target_os = "macos"))]
        {
            CaptureScrollActivity::new(
                v_flex()
                    .id("pipit-settings-window")
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .bg(bg)
                    .text_color(fg)
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(Self::on_close_tab))
                    .on_action(cx.listener(Self::on_quit))
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .capture_any_mouse_down(cx.listener(|this, _, _, _| this.vault.touch_activity()))
                    .on_scroll(cx.listener(|this, _, _, _| this.vault.touch_activity()))
                    .child(
                        TitleBar::new().bg(sidebar_bg).child(
                            h_flex()
                                .h_full()
                                .items_center()
                                .pl(px(12.0))
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(tr(lang, "Settings", "PipitTerm 偏好设置")),
                        ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(
                                v_flex()
                                    .w(px(PREFS_SIDEBAR_WIDTH_PX))
                                    .h_full()
                                    .min_h_0()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .bg(sidebar_bg)
                                    .when(sidebar_bg == bg, |panel| {
                                        panel.border_r_1().border_color(border)
                                    })
                                    .px(px(10.0))
                                    .py(px(10.0))
                                    .gap(px(10.0))
                                    .child(search_bar)
                                    .child(nav_list),
                            )
                            .child(content_pane),
                    )
                    .when_some(modal_overlay, |root, modal| root.child(modal))
                    .when_some(self.render_toast(&palette), |root, toast| root.child(toast)),
                move |_, _| vault_for_scroll.touch_activity(),
            )
            .into_any_element()
        }
    }
}

#[cfg(test)]
mod confirm_tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::SettingsStore;
    use pipit_vault::VaultService;

    use super::{ConfirmAction, ConfirmTone, SettingsSection, SettingsWindow};
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn confirmation_dialog_answers_clicks_and_escape(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings_store.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::General,
                        settings_store,
                        vault,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });

        let request = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                let receiver = settings.update(cx, |settings, cx| {
                    settings.request_confirmation(
                        ConfirmAction::new(
                            "Restore factory defaults?",
                            "Restore",
                            ConfirmTone::Danger,
                        )
                        .message("This resets every preference in this window."),
                        cx,
                    )
                });
                window.render_frame(cx);
                receiver
            })
            .unwrap()
        };

        let answer = request(cx);
        cx.update_window(handle, |_, window, cx| {
            window.click("pref-confirm-accept", cx);
        })
        .unwrap();
        assert_eq!(runtime.block_on(answer).unwrap(), true);

        let answer = request(cx);
        cx.update_window(handle, |_, window, cx| {
            window.press("escape", cx);
        })
        .unwrap();
        assert_eq!(runtime.block_on(answer).unwrap(), false);
    }
}
