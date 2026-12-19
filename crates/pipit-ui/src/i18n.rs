//! Lightweight bilingual (English & Simplified Chinese) localization for Pipit Term.

use pipit_core::{
    AppLanguage, AppearanceMode, BellMode, CornerStyle, DesktopScalingMode, DuplicatePolicy,
    MiddleClickAction, OptionAsMeta, ResolvedLanguage, RightClickAction, SessionState, SidebarMode,
    SyncStatus, TerminalCursorStyle, UiDensity, VaultStatus,
};

/// Select between English and Simplified Chinese text at zero runtime allocation cost.
#[inline]
pub const fn tr(lang: ResolvedLanguage, en: &'static str, zh: &'static str) -> &'static str {
    match lang {
        ResolvedLanguage::En => en,
        ResolvedLanguage::ZhCn => zh,
    }
}

pub fn app_language_label(lang: ResolvedLanguage, opt: AppLanguage) -> &'static str {
    match opt {
        AppLanguage::System => tr(lang, "Follow System", "跟随系统"),
        AppLanguage::En => "English",
        AppLanguage::ZhCn => "简体中文",
    }
}

pub fn sidebar_mode_label(lang: ResolvedLanguage, opt: SidebarMode) -> &'static str {
    match opt {
        SidebarMode::Expanded => tr(lang, "Expanded", "展开"),
        SidebarMode::IconRail => tr(lang, "Icons Only", "仅图标"),
        SidebarMode::Hidden => tr(lang, "Hidden", "隐藏"),
    }
}

pub fn density_label(lang: ResolvedLanguage, opt: UiDensity) -> &'static str {
    match opt {
        UiDensity::Compact => tr(lang, "Compact", "紧凑"),
        UiDensity::Comfortable => tr(lang, "Comfortable", "舒适"),
    }
}

pub fn corner_style_label(lang: ResolvedLanguage, opt: CornerStyle) -> &'static str {
    match opt {
        CornerStyle::Sharp => tr(lang, "Sharp", "直角"),
        CornerStyle::Subtle => tr(lang, "Subtle", "微圆角"),
        CornerStyle::Rounded => tr(lang, "Rounded", "圆角"),
    }
}

pub fn appearance_mode_label(lang: ResolvedLanguage, opt: AppearanceMode) -> &'static str {
    match opt {
        AppearanceMode::System => tr(lang, "Follow System", "跟随系统"),
        AppearanceMode::Dark => tr(lang, "Dark", "深色"),
        AppearanceMode::Light => tr(lang, "Light", "浅色"),
    }
}

pub fn cursor_style_label(lang: ResolvedLanguage, opt: TerminalCursorStyle) -> &'static str {
    match opt {
        TerminalCursorStyle::Block => tr(lang, "Block", "方块"),
        TerminalCursorStyle::Beam => tr(lang, "Beam", "竖线"),
        TerminalCursorStyle::Underline => tr(lang, "Underline", "下划线"),
    }
}

pub fn bell_mode_label(lang: ResolvedLanguage, opt: BellMode) -> &'static str {
    match opt {
        BellMode::Visual => tr(lang, "Visual Flash", "视觉闪烁"),
        BellMode::None => tr(lang, "Disabled", "关闭"),
    }
}

pub fn middle_click_label(lang: ResolvedLanguage, opt: MiddleClickAction) -> &'static str {
    match opt {
        MiddleClickAction::Paste => tr(lang, "Paste Clipboard", "直接粘贴"),
        MiddleClickAction::ContextMenu => tr(lang, "Context Menu", "右键菜单"),
        MiddleClickAction::None => tr(lang, "Disabled", "无操作"),
    }
}

pub fn right_click_label(lang: ResolvedLanguage, opt: RightClickAction) -> &'static str {
    match opt {
        RightClickAction::ContextMenu => tr(lang, "Context Menu", "右键菜单"),
        RightClickAction::Paste => tr(lang, "Paste Clipboard", "直接粘贴"),
    }
}

pub fn option_as_meta_label(lang: ResolvedLanguage, opt: OptionAsMeta) -> &'static str {
    match opt {
        OptionAsMeta::None => tr(lang, "Default (macOS)", "默认（macOS）"),
        OptionAsMeta::LeftOnly => tr(lang, "Left Option", "仅左 Option 键"),
        OptionAsMeta::Both => tr(lang, "Both Options", "双 Option 键"),
    }
}

pub fn vault_status_label(lang: ResolvedLanguage, status: VaultStatus) -> &'static str {
    match status {
        VaultStatus::Unlocked => tr(lang, "Workspace Unlocked", "工作台已解锁"),
        VaultStatus::Locked => tr(lang, "Workspace Locked", "工作台已锁定"),
        VaultStatus::Uninitialized => tr(lang, "Set Master Password", "设置主密码"),
    }
}

pub fn sync_status_label(lang: ResolvedLanguage, status: &SyncStatus) -> &'static str {
    match status {
        SyncStatus::Disabled => tr(lang, "Sync Off", "未开启同步"),
        SyncStatus::Synced => tr(lang, "Synced", "已同步"),
        SyncStatus::Syncing => tr(lang, "Syncing…", "同步中…"),
        SyncStatus::Offline(_) => tr(lang, "Sync Error", "同步异常"),
        SyncStatus::Conflict(_) => tr(lang, "Sync Conflict", "同步冲突"),
    }
}

pub fn session_state_label(lang: ResolvedLanguage, state: &SessionState) -> &'static str {
    match state {
        SessionState::Connecting => tr(lang, "Connecting", "连接中"),
        SessionState::Running => tr(lang, "Running", "运行中"),
        SessionState::Disconnected { .. } => tr(lang, "Disconnected", "已断开"),
        SessionState::Exited { .. } => tr(lang, "Exited", "已退出"),
    }
}

pub fn duplicate_policy_label(lang: ResolvedLanguage, policy: DuplicatePolicy) -> &'static str {
    match policy {
        DuplicatePolicy::Skip => tr(lang, "Skip", "跳过"),
        DuplicatePolicy::Rename => tr(lang, "Rename", "重命名"),
        DuplicatePolicy::Overwrite => tr(lang, "Overwrite", "覆盖"),
    }
}

pub fn desktop_scaling_label(lang: ResolvedLanguage, mode: DesktopScalingMode) -> &'static str {
    match mode {
        DesktopScalingMode::FitToPane => tr(lang, "Fit", "自适应"),
        DesktopScalingMode::Actual1to1 => tr(lang, "1:1", "原始 1:1"),
        DesktopScalingMode::DynamicResize => tr(lang, "Dynamic", "动态分辨率"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bilingual_helper_returns_expected_locale_strings() {
        assert_eq!(tr(ResolvedLanguage::En, "Settings", "偏好设置"), "Settings");
        assert_eq!(
            tr(ResolvedLanguage::ZhCn, "Settings", "偏好设置"),
            "偏好设置"
        );
        assert_eq!(
            vault_status_label(ResolvedLanguage::ZhCn, VaultStatus::Unlocked),
            "工作台已解锁"
        );
        assert_eq!(
            sidebar_mode_label(ResolvedLanguage::ZhCn, SidebarMode::IconRail),
            "仅图标"
        );
        assert_eq!(
            session_state_label(ResolvedLanguage::ZhCn, &SessionState::Running),
            "运行中"
        );
        assert_eq!(
            duplicate_policy_label(ResolvedLanguage::ZhCn, DuplicatePolicy::Overwrite),
            "覆盖"
        );
        assert_eq!(
            desktop_scaling_label(ResolvedLanguage::ZhCn, DesktopScalingMode::FitToPane),
            "自适应"
        );
    }
}
