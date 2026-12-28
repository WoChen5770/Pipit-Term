use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{AppSettings, ResolvedLanguage};

use crate::i18n::tr;
use crate::ui_kit::setting_row;
use crate::ui_theme::UiSemanticPalette;

use super::{SettingsSection, SettingsWindow};

macro_rules! settings {
    ($($item:ident => $section:ident, $english:literal, $chinese:literal, $aliases:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(super) enum SettingItem {
            $($item,)*
        }

        impl SettingItem {
            const ALL: &'static [Self] = &[$(Self::$item,)*];

            pub(super) fn section(self) -> SettingsSection {
                match self { $(Self::$item => SettingsSection::$section,)* }
            }

            pub(super) fn label(self, lang: ResolvedLanguage) -> &'static str {
                match self { $(Self::$item => tr(lang, $english, $chinese),)* }
            }

            pub(super) fn id(self) -> &'static str {
                match self { $(Self::$item => concat!("pref-item-", stringify!($item)),)* }
            }

            fn searchable_labels(self) -> [&'static str; 3] {
                match self { $(Self::$item => [$english, $chinese, $aliases],)* }
            }
        }
    };
}

settings! {
    // General
    Language => General, "Language", "界面语言", "locale 中文 english",
    SidebarMode => General, "Sidebar Mode", "侧边栏模式", "图标导轨 仅图标 隐藏 icon rail hidden expanded",
    ShowTerminalStatusStrip => General, "Show Terminal Status Bar", "显示终端底部状态栏", "status strip 状态细条 status bar",
    ConfirmBeforeClosingActiveSession => General, "Confirm Before Closing Active Tabs", "关闭运行中的标签页时确认", "close tab confirmation prompt don't ask again 二次确认 不再提示 关闭标签",
    MinimizeToTrayOnClose => General, "Minimize to System Tray on Close", "关闭窗口时最小化到系统托盘", "windows close window background minimize tray 托盘 最小化 后台 关闭窗口",
    DefaultLocalShell => General, "Default Local Shell", "默认本地 Shell", "local terminal 本地终端 zsh bash fish pwsh",

    // Appearance
    AppearanceMode => Appearance, "Appearance Mode", "外观模式", "dark light system 深色 浅色 跟随系统",
    ThemeGallery => Appearance, "Color Schemes", "主题配色方案", "cloud stone linen graphite abyss 云白 素石 石墨 深海 theme 主题",
    AccentColor => Appearance, "Accent Color", "强调色", "iris mint sky amber rose color custom color 自定义颜色 跟随主题 follow theme 配色",
    UiFontFamily => Appearance, "Interface Font", "界面字体", "ui font family system typeface 全局字体 界面字体",
    UiFontSize => Appearance, "Interface Font Size", "界面字号", "ui font size scale zoom 文字大小 界面字号 缩放",
    CornerStyle => Appearance, "Corner Style", "边角样式", "corner radius sharp subtle rounded 直角 微圆角 圆角 边角",
    UiDensity => Appearance, "Interface Density", "界面密度", "density compact comfortable 紧凑 舒适 间距 密度",
    ReduceMotion => Appearance, "Reduce Motion", "减弱动态效果", "animation 动画",

    // Terminal
    FontFamily => Terminal, "Terminal Font", "终端字体", "jetbrains mono sf mono cascadia fira hack inconsolata plex monospace 等宽字体 字体与排版 fonts",
    FontSize => Terminal, "Font Size", "字体大小", "zoom 字号",
    LineHeightMultiplier => Terminal, "Line Height", "行高", "line spacing 行距",
    CellWidthMultiplier => Terminal, "Cell Width", "字符宽度", "cell width letter spacing 字间距 字符间距",
    TerminalPadding => Terminal, "Terminal Padding", "终端内边距", "margin padding 边距",
    FontLigatures => Terminal, "Font Ligatures", "字体连字", "ligature",
    LineTimestamps => Terminal, "Line Timestamps", "行首时间戳", "timestamp 时间戳 时区 timezone local",
    ZebraStripes => Terminal, "Alternate Row Shading", "交替行底色", "zebra stripes 斑马纹",
    CursorStyle => Terminal, "Cursor Style", "光标样式", "block beam underline 方块 竖线 下划线",
    CursorBlink => Terminal, "Cursor Blink", "光标闪烁", "blink",
    ScrollbackBuffer => Terminal, "Scrollback Buffer", "滚屏缓冲区", "lines buffer 缓冲区",
    TerminalBell => Terminal, "Terminal Bell", "终端响铃", "bell flash mute 响铃",

    // Highlighting
    EnableKeywordHighlighting => Highlighting, "Enable Keyword Highlighting", "启用关键词高亮", "highlight regex log error warn ipv4 高亮 正则 关键词",

    // Interaction
    CopyOnSelect => Interaction, "Copy on Select", "选中即复制", "selection clipboard",
    MiddleClickAction => Interaction, "Middle-Click Action", "鼠标中键行为", "middle click paste context menu 中键 粘贴",
    RightClickAction => Interaction, "Right-Click Action", "鼠标右键行为", "context menu paste 右键",
    MultiLinePasteProtection => Interaction, "Multi-Line Paste Protection", "多行粘贴安全保护", "clipboard paste 粘贴 剪贴板",
    PerLinePasteDelay => Interaction, "Per-Line Paste Delay", "逐行粘贴延迟", "paste delay 粘贴延迟",
    ClipboardImages => Interaction, "Paste Images as Local Paths", "粘贴图片为本地路径", "clipboard image 剪贴板图片",
    AllowOsc52ClipboardWrites => Interaction, "Allow OSC 52 Clipboard Writes", "允许 OSC 52 远程剪贴板", "osc52",
    ShowCommandSuggestions => Interaction, "Show Verified Command Suggestions", "显示已核实命令候选", "history suggestions 候选 提示",
    LocalHistorySuggestions => Interaction, "Local Session Ghost Suggestions", "本地会话命令幽灵提示", "ghost hint 幽灵提示 本地历史",
    ShellCommandBlocks => Interaction, "Shell Command Blocks", "Shell 命令块", "OSC 133 Bash Zsh Fish",
    MacOSOptionKeyAsMeta => Interaction, "macOS Option Key as Meta", "macOS Option 键作为 Meta", "alt esc meta",
    CmdClickUrls => Interaction, "Click to Open URLs", "点击打开终端链接", "cmd ctrl url link hyperlink 链接 超链接",

    // SSH, SFTP & Monitoring
    DefaultKeepaliveInterval => SshNetwork, "Default Keepalive Interval", "默认心跳保活间隔", "ssh keepalive 心跳",
    DefaultAutoReconnect => SshNetwork, "Default Auto-Reconnect", "默认自动重连", "reconnect 自动重连 断线重连",
    AutoOpenLeftSftpOnSsh => SshNetwork, "Auto-open Left SFTP on SSH", "连接 SSH 时自动展开左侧 SFTP", "file browser 远程文件 sftp",
    SftpAutoUploadOnLocalSave => SshNetwork, "SFTP Auto-Upload on Local Save", "SFTP 本地保存后自动上传", "sftp upload",
    SftpMaxConcurrentUploads => SshNetwork, "Max Concurrent Uploads", "同时上传文件数量", "sftp upload concurrency parallel 同时上传 并发",
    SftpDirectoryArchiveMode => SshNetwork, "Folder Archive Acceleration", "目录打包加速模式", "tar zip archive stream compress folder upload download 打包 压缩 加速",
    ExternalEditorCommand => SshNetwork, "External Editor", "外部编辑器", "code zed vim editor 编辑器",
    MonitorMetricsInterval => SshNetwork, "CPU, Memory, Disk & Network", "CPU、内存、磁盘与网络", "remote monitor poll interval 远程监控 采样 轮询",
    MonitorContainersInterval => SshNetwork, "Containers", "容器", "docker podman containers 容器 监控频率",
    MonitorProcessesInterval => SshNetwork, "Processes & Listening Ports", "进程与监听端口", "processes ports socket 进程 端口",
    MonitorAcceleratorsInterval => SshNetwork, "GPU & NPU", "GPU 与 NPU", "nvidia gpu npu 显卡 加速器",

    // Remote Desktop (RDP)
    RdpDefaultClipboardMode => RemoteDesktop, "Default Clipboard Sync Mode", "剪贴板默认同步模式", "rdp cliprdr clipboard sync bidirectional local remote disabled 剪贴板 双向 仅本地 禁用 远程桌面",
    RdpDefaultFileTransfer => RemoteDesktop, "Default Clipboard File Copy & Paste", "剪贴板文件复制粘贴默认值", "rdp cliprdr file copy paste transfer folder 文件复制 文件 复制粘贴 传输 远程桌面",
    RdpDefaultMapCmdShortcuts => RemoteDesktop, "Map Cmd+C/X/V to Remote Ctrl+C/X/V (macOS)", "macOS 下将 Cmd+C/X/V 映射为远端 Ctrl+C/X/V", "rdp macos cmd ctrl shortcut copy cut paste 组合键 映射 剪贴板 远程桌面",
    RdpMaxTextKib => RemoteDesktop, "Max Clipboard Text Size", "单次文本剪贴板上限", "rdp cliprdr text size limit kib mib 文本 上限 剪贴板 安全 远程桌面",
    RdpMaxImageMib => RemoteDesktop, "Max Clipboard Image Size", "单次图片剪贴板上限", "rdp cliprdr image size limit mib 图片 截图 上限 剪贴板 安全 远程桌面",
    RdpMaxFileCount => RemoteDesktop, "Max Files per Batch", "单批次文件数量上限", "rdp cliprdr file count batch limit 文件 数量 上限 批次 安全 远程桌面",
    RdpMaxFileTotalMib => RemoteDesktop, "Max Total File Batch Size", "单批次文件总大小上限", "rdp cliprdr file total size limit mib 文件 总大小 上限 批次 安全 远程桌面",
    RdpMaxTypeClipboardChars => RemoteDesktop, "Max \"Type Clipboard\" Characters", "「模拟键入粘贴」字符上限", "rdp type clipboard keystroke characters limit 模拟键入 粘贴 字符 上限 堡垒机 远程桌面",

    // Vault & Security
    WorkspaceLockEnabled => VaultSecurity, "Enable Workspace Locking", "启用工作台锁定", "workspace lock unlock auto lock idle sleep toggle 工作台锁定 启用锁定 关闭锁定 自动锁定",
    AutoLockAfterInactivity => VaultSecurity, "Auto-Lock Workspace After Inactivity", "空闲自动锁定界面", "idle lock 空闲锁定 界面锁定",
    LockOnSystemSleepAndWake => VaultSecurity, "Lock Workspace on System Sleep and Wake", "系统休眠与唤醒时锁定界面", "sleep wake 休眠",
    BiometricUnlock => VaultSecurity, "Biometric Quick Unlock", "生物识别快速解锁", "touch id windows hello biometric 指纹 生物识别",
    ChangeMasterPassword => VaultSecurity, "Change Master Password", "修改主密码", "master password rotate 主密码",
    KnownHosts => VaultSecurity, "Trusted SSH Known Hosts", "受信任的 SSH 主机密钥", "known hosts fingerprint revoke 主机密钥 指纹",

    // Data & Cloud Sync
    CloudDestinations => Cloud, "Cloud Sync Destinations", "云同步目标", "webdav gist gitlab gitea s3 r2 minio google drive 多云 同步",
    CloudAutoSync => Cloud, "Background Auto-Sync", "后台自动同步", "auto sync background 定时同步 自动同步",
    CloudSyncInterval => Cloud, "Auto-Sync Interval", "自动同步间隔", "sync interval 同步频率 同步间隔",
    CloudSyncScope => Cloud, "Sync Content", "同步内容", "hosts credentials passwords snippets notes known hosts ai api key mcp token 主机 密码 凭据 快捷片段 笔记 固定令牌",

    // Session History & Recording
    SaveVerifiedCommands => SessionHistory, "Save Verified Commands Locally", "在本机保存已核实命令", "session history command history 会话历史 命令历史",
    AutoRecordSessions => SessionHistory, "Automatically Record New Sessions", "自动录制新会话", "recording cast 录像 录制",
    CommandHistoryLimit => SessionHistory, "Command History Limit", "每身份命令上限", "history limit 命令上限",
    CommandRetentionDays => SessionHistory, "Command Retention", "命令留存天数", "retention 留存",
    RecordingRetentionDays => SessionHistory, "Recording Retention", "录像留存天数", "recording retention 录像留存",
    RecordingCapacityLimit => SessionHistory, "Recording Capacity", "录像总容量上限", "recording capacity 录像容量",

    // AI Assistant
    AiProviders => Ai, "AI Model Providers", "AI 模型提供商", "openai anthropic gemini deepseek ollama api key model 模型",
    AiRedactContext => Ai, "Redact Sensitive Terminal Output", "脱敏敏感终端输出", "redact privacy secret 隐私 脱敏",
    AiContextLines => Ai, "Maximum Terminal Context Lines", "最大终端上下文行数", "context lines 上下文",
    AiAuditRetention => Ai, "Command Audit Retention", "命令审计留存", "audit log 审计日志",

    // MCP Bridge
    McpEnableBridge => Mcp, "Enable Local MCP Bridge", "启用本地 MCP 桥接", "mcp server tool bridge 桥接",
    McpAllowAllSessions => Mcp, "Host Authorization Scope", "主机授权范围", "mcp authorize hosts connected selected 授权 允许所有主机 指定主机",
    McpAuthorizedSessions => Mcp, "Authorized Scope", "授权范围", "mcp host scope",

    // Plugins
    PluginManagement => ExternalTools, "Plugin Management", "插件管理", "plugin management plugins external tools xshell putty securecrt winscp filezilla xftp bastion import upgrade online registry mirror 插件管理 插件 外部工具 导入 升级 启用 停用 卸载 在线列表 加速源 镜像",

    // Keybindings
    KeyboardShortcuts => Keybindings, "Keyboard Shortcuts", "键盘快捷键", "keybindings hotkeys 快捷键",

    // About
    SoftwareUpdates => About, "Software Updates", "软件更新", "software update auto update mirror check release official 更新 检查更新 自动更新 官方源 镜像",
    AboutAndDiagnostics => About, "Configuration & Diagnostics", "配置目录与诊断", "about version config reveal diagnostics reset defaults 关于 版本 恢复默认 重置 诊断 配置目录",
}

pub(super) fn normalize(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
pub(super) fn matching_settings(query: &str) -> Vec<SettingItem> {
    matching_settings_for(query, None)
}

pub(super) fn matching_settings_for(
    query: &str,
    settings: Option<&AppSettings>,
) -> Vec<SettingItem> {
    let raw_trimmed = query.trim().to_lowercase();
    let query = normalize(query);
    if query.is_empty() {
        return Vec::new();
    }
    let short_ascii_prefix = raw_trimmed.is_ascii()
        && query.len() <= 3
        && !raw_trimmed.contains(char::is_whitespace);
    SettingItem::ALL
        .iter()
        .copied()
        .filter(|item| cfg!(target_os = "macos") || *item != SettingItem::MacOSOptionKeyAsMeta)
        .filter(|item| cfg!(windows) || *item != SettingItem::MinimizeToTrayOnClose)
        .filter(|item| {
            let Some(s) = settings else {
                return true;
            };
            match item {
                SettingItem::AutoLockAfterInactivity | SettingItem::LockOnSystemSleepAndWake => {
                    s.vault_security.workspace_lock_enabled
                }
                SettingItem::BiometricUnlock => pipit_vault::biometric_platform_supported(),
                _ => true,
            }
        })
        .filter(|item| {
            item.searchable_labels().iter().any(|label| {
                if short_ascii_prefix {
                    label
                        .to_lowercase()
                        .split(|ch: char| !ch.is_alphanumeric())
                        .any(|tok| tok.starts_with(&query))
                } else {
                    normalize(label).contains(&query)
                }
            })
        })
        .collect()
}

impl SettingsWindow {
    pub(super) fn searchable_inset_row(
        &self,
        item: SettingItem,
        description: &str,
        palette: &UiSemanticPalette,
        stacked: bool,
        control: impl IntoElement,
    ) -> impl IntoElement {
        let label = item.label(self.lang());
        div()
            .id(item.id())
            .role(Role::Group)
            .w_full()
            .min_w_0()
            .px(palette.style.inset_row_px())
            .py(palette.style.inset_row_py())
            .aria_label(label)
            .when(self.located_setting == Some(item), |row| {
                row.anchor_scroll(Some(self.setting_scroll_anchor.clone()))
                    .bg(palette.accent_soft)
            })
            .child(setting_row(label, description, palette, stacked, control))
            .test_support()
    }

    pub(super) fn searchable_block(
        &self,
        item: SettingItem,
        palette: &UiSemanticPalette,
        content: impl IntoElement,
    ) -> impl IntoElement {
        let label = item.label(self.lang());
        let located = self.located_setting == Some(item);
        div()
            .id(item.id())
            .role(Role::Group)
            .relative()
            .w_full()
            .min_w_0()
            .aria_label(label)
            .when(located, |block| {
                block
                    .anchor_scroll(Some(self.setting_scroll_anchor.clone()))
                    .child(
                        div()
                            .absolute()
                            .left(px(-8.0))
                            .top(px(2.0))
                            .bottom(px(2.0))
                            .w(px(3.0))
                            .rounded(palette.radius_badge())
                            .bg(palette.accent),
                    )
            })
            .child(content)
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions, hsla, point, px};
    use parking_lot::RwLock;
    use pipit_core::{AppLanguage, SettingsStore};
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{SettingItem, SettingsSection, SettingsWindow, matching_settings};
    use crate::themes::ThemeRegistry;

    #[test]
    fn finds_specific_controls_in_either_language() {
        assert_eq!(
            matching_settings("自动重连"),
            [SettingItem::DefaultAutoReconnect]
        );
        assert_eq!(
            matching_settings("auto reconnect"),
            [SettingItem::DefaultAutoReconnect]
        );
        assert_eq!(
            matching_settings("空闲锁定"),
            [SettingItem::AutoLockAfterInactivity]
        );
        assert!(matching_settings("工作台锁定").contains(&SettingItem::WorkspaceLockEnabled));
        assert!(matching_settings("粘贴").contains(&SettingItem::MiddleClickAction));
        assert!(matching_settings("粘贴").contains(&SettingItem::MultiLinePasteProtection));
        assert!(matching_settings("粘贴").contains(&SettingItem::PerLinePasteDelay));
        assert!(matching_settings("后台自动同步").contains(&SettingItem::CloudAutoSync));
        assert!(matching_settings("录像").contains(&SettingItem::AutoRecordSessions));
        assert!(matching_settings("mcp").contains(&SettingItem::McpEnableBridge));
        assert!(matching_settings("直角").contains(&SettingItem::CornerStyle));
        assert!(matching_settings("圆角").contains(&SettingItem::CornerStyle));
        assert!(matching_settings("界面字体").contains(&SettingItem::UiFontFamily));
        assert!(matching_settings("界面字号").contains(&SettingItem::UiFontSize));
        assert!(matching_settings("界面密度").contains(&SettingItem::UiDensity));
        assert_eq!(
            matching_settings("快捷键"),
            [SettingItem::KeyboardShortcuts]
        );
        assert_eq!(
            matching_settings("配置目录"),
            [SettingItem::AboutAndDiagnostics]
        );
        assert_eq!(
            SettingItem::KeyboardShortcuts.section(),
            SettingsSection::Keybindings
        );
        assert_eq!(
            SettingItem::SoftwareUpdates.section(),
            SettingsSection::About
        );
        assert_eq!(
            SettingItem::AboutAndDiagnostics.section(),
            SettingsSection::About
        );
        let rdp_matches = matching_settings("RDP");
        assert!(rdp_matches.contains(&SettingItem::RdpDefaultClipboardMode));
        assert!(rdp_matches.contains(&SettingItem::RdpDefaultFileTransfer));
        assert!(rdp_matches.contains(&SettingItem::RdpMaxFileTotalMib));
        assert!(rdp_matches
            .iter()
            .all(|item| item.section() == SettingsSection::RemoteDesktop));
        assert!(matching_settings("剪贴板").contains(&SettingItem::RdpDefaultClipboardMode));
        assert!(matching_settings("文件复制").contains(&SettingItem::RdpDefaultFileTransfer));
        assert!(matching_settings("模拟键入").contains(&SettingItem::RdpMaxTypeClipboardChars));
        assert!(matching_settings("missing pref").is_empty());
        if cfg!(windows) {
            assert_eq!(
                matching_settings("托盘"),
                [SettingItem::MinimizeToTrayOnClose]
            );
            assert_eq!(
                matching_settings("system tray"),
                [SettingItem::MinimizeToTrayOnClose]
            );
        } else {
            assert!(matching_settings("托盘").is_empty());
            assert!(matching_settings("system tray").is_empty());
        }
    }

    #[gpui_kit::test]
    fn general_close_to_tray_control_is_platform_specific_and_persists(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        store
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::General,
                        store.clone(),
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
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(!store.snapshot().minimize_to_tray_on_close);
            if cfg!(windows) {
                window.click("gen-minimize-to-tray", cx);
                window.render_frame(cx);
                assert!(
                    SettingsStore::open(store.path())
                        .snapshot()
                        .minimize_to_tray_on_close
                );
                window.click("gen-minimize-to-tray", cx);
                assert!(
                    !SettingsStore::open(store.path())
                        .snapshot()
                        .minimize_to_tray_on_close
                );
            } else {
                assert!(
                    window
                        .try_find(SettingItem::MinimizeToTrayOnClose.id())
                        .is_none()
                );
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn appearance_interface_style_controls_update_theme_and_reset_cleanly(cx: &mut TestAppContext) {
        use gpui_kit::component::ActiveTheme;
        use pipit_core::{AppSettings, CornerStyle, UiDensity};

        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("pipit-appearance-ui-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.join("settings.json")));
        settings_store
            .update(|s| {
                s.language = AppLanguage::ZhCn;
                s.reduce_motion = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.join("vault.db")).unwrap());
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::Appearance,
                        settings_store.clone(),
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
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);

            // Switch to Sharp corners
            window.click("appearance-corner-Sharp", cx);
            window.render_frame(cx);
            assert_eq!(settings_store.snapshot().corner_style, CornerStyle::Sharp);
            assert_eq!(cx.theme().radius, px(0.0));
            assert_eq!(
                crate::ui_theme::UiSemanticPalette::current(cx).radius_card(),
                px(0.0)
            );

            // Switch to Subtle corners
            window.click("appearance-corner-Subtle", cx);
            window.render_frame(cx);
            assert_eq!(settings_store.snapshot().corner_style, CornerStyle::Subtle);
            assert_eq!(cx.theme().radius, px(4.0));

            // Switch to Compact density
            window.click("appearance-density-Compact", cx);
            window.render_frame(cx);
            assert_eq!(settings_store.snapshot().ui_density, UiDensity::Compact);
            assert!(
                crate::ui_theme::UiSemanticPalette::current(cx)
                    .style
                    .is_compact()
            );

            // Increase UI font size via stepper
            window.click(("appearance-ui-font-size", 1usize), cx);
            window.render_frame(cx);
            assert_eq!(
                settings_store.snapshot().ui_font_size,
                AppSettings::DEFAULT_UI_FONT_SIZE + 1.0
            );
            assert!(cx.theme().font_size > px(16.0));

            // Reset interface style
            window.click("appearance-reset-interface-style", cx);
            window.render_frame(cx);
            let reset = settings_store.snapshot();
            assert_eq!(reset.corner_style, CornerStyle::Rounded);
            assert_eq!(reset.ui_density, UiDensity::Comfortable);
            assert_eq!(reset.ui_font_size, AppSettings::DEFAULT_UI_FONT_SIZE);
            assert_eq!(cx.theme().radius, px(8.0));

            // Custom accent color opens from the picker button and persists.
            window.click("accent-custom-picker", cx);
            window.render_frame(cx);
            let picker = settings.update(cx, |win, _| win.accent_picker.clone());
            assert!(picker.read(cx).is_open());
            assert!(window.try_find("accent-custom-swatch").is_none());
            picker.update(cx, |picker, cx| {
                picker.select_color(hsla(0.56, 0.75, 0.46, 1.0), window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(settings_store.snapshot().accent_color.is_some());

        // Follow-theme restores the automatic accent.
        cx.update_window(handle, |_, window, cx| {
            window.click("accent-preset-default", cx);
            window.render_frame(cx);
            assert!(window.try_find("accent-custom-swatch").is_none());
        })
        .unwrap();
        cx.run_until_parked();
        assert!(settings_store.snapshot().accent_color.is_none());

        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        drop(settings);
        drop(runtime);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn all_sections_render_cleanly_at_default_and_minimum_widths(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("pipit-settings-panes-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.join("settings.json")));
        let vault = Arc::new(VaultService::open(&dir.join("vault.db")).unwrap());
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
        cx.update_window(handle, |_, window, cx| {
            for section in SettingsSection::ALL {
                settings.update(cx, |win, cx| win.select_section(section, cx));
                window.render_frame(cx);
                assert_eq!(settings.read(cx).active_section, section);
                match section {
                    SettingsSection::Keybindings => {
                        assert!(window.find(SettingItem::KeyboardShortcuts.id()).visible());
                        assert!(
                            window
                                .try_find(SettingItem::AboutAndDiagnostics.id())
                                .is_none()
                        );
                    }
                    SettingsSection::About => {
                        assert!(
                            window
                                .try_find(SettingItem::KeyboardShortcuts.id())
                                .is_none()
                        );
                        assert!(window.find(SettingItem::AboutAndDiagnostics.id()).visible());
                    }
                    _ => {}
                }
            }
            // Verify long panes (e.g. Terminal) have positive scroll range and can scroll.
            settings.update(cx, |win, cx| {
                win.select_section(SettingsSection::Terminal, cx)
            });
            window.render_frame(cx);
            let max_y = settings.read(cx).setting_scroll.max_offset().y;
            assert!(
                max_y > px(0.0),
                "Terminal settings pane should be scrollable, got max_offset.y = {max_y:?}"
            );
            settings
                .read(cx)
                .setting_scroll
                .set_offset(point(px(0.0), px(-120.0)));
            window.render_frame(cx);
            assert!(
                settings.read(cx).setting_scroll.offset().y < px(0.0),
                "Expected settings scroll offset to move downward"
            );
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        drop(settings);
        drop(runtime);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn setting_results_support_keyboard_navigation_and_update_language(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("pipit-settings-search-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.join("settings.json")));
        settings_store
            .update(|settings| settings.language = AppLanguage::En)
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.join("vault.db")).unwrap());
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
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("settings-search", cx);
            window.input("does not match any setting", cx);
            window.render_frame(cx);
            assert!(window.find("settings-search-no-results").visible());
            window.press("escape", cx);
            window.input("粘贴", cx);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
            assert_eq!(
                settings.read(cx).located_setting,
                Some(SettingItem::MultiLinePasteProtection)
            );
            assert_eq!(
                settings.read(cx).active_section,
                SettingsSection::Interaction
            );

            window.press("escape", cx);
            window.input("自动重连", cx);
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert_eq!(
                settings.read(cx).located_setting,
                Some(SettingItem::DefaultAutoReconnect)
            );
            assert!(
                window
                    .find(SettingItem::DefaultAutoReconnect.id())
                    .visible()
            );
            window.press("escape", cx);
            window.input("空闲锁定", cx);
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(
                window
                    .find(SettingItem::AutoLockAfterInactivity.id())
                    .visible()
            );

            window.press("escape", cx);
            settings.update(cx, |settings, cx| {
                settings.apply_language(AppLanguage::ZhCn, window, cx)
            });
            window.render_frame(cx);
            let search = window.within("settings-search").find("input-state");
            assert_eq!(search.label(), Some("搜索偏好设置"));
            assert_eq!(search.placeholder(), Some("搜索偏好设置…"));
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        drop(settings);
        drop(runtime);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn workspace_lock_switch_replaces_status_row_and_keeps_vault_available(
        cx: &mut TestAppContext,
    ) {
        use pipit_core::VaultStatus;

        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("pipit-vault-switch-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.join("settings.json")));
        settings_store.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::VaultSecurity,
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
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let switch_top = window.find("sec-workspace-lock-enabled").bounds().top();
            let auto_lock_top = window
                .find("pref-item-AutoLockAfterInactivity")
                .bounds()
                .top();
            assert!(switch_top < auto_lock_top);
            assert!(window.try_find("pref-item-VaultStatus").is_none());
            assert!(window.try_find("sec-lock-now").is_none());
            assert!(window.find("sec-lock-on-sleep").visible());

            window.click("sec-workspace-lock-enabled", cx);
            window.render_frame(cx);
            assert!(
                !settings_store
                    .snapshot()
                    .vault_security
                    .workspace_lock_enabled
            );
            assert_eq!(vault.status(), VaultStatus::Unlocked);
            assert!(settings.read(cx).status_banner.is_none());
            assert!(window.try_find("sec-lock-on-sleep").is_none());
            assert!(window.try_find("sec-lock-now").is_none());

            window.click("sec-workspace-lock-enabled", cx);
            window.render_frame(cx);
            assert!(
                settings_store
                    .snapshot()
                    .vault_security
                    .workspace_lock_enabled
            );
            assert!(window.find("sec-lock-on-sleep").visible());
            assert_eq!(vault.status(), VaultStatus::Unlocked);
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
        drop(settings);
        drop(runtime);
        let _ = std::fs::remove_dir_all(dir);
    }
}
