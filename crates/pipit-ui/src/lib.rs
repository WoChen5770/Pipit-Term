//! Motty-inspired desktop workspace shell and standalone native Preferences window built on `gpui-kit`.

pub mod actions;
pub(crate) mod cloud_sync;
pub mod design_tokens;
pub mod i18n;
mod icon_assets;
#[cfg(target_os = "macos")]
mod mac_window_controls;
mod motion;
pub mod session_panel;
pub mod settings_window;
pub mod shell;
pub(crate) mod smooth_scroll;
pub mod themes;
pub mod ui_kit;
pub mod ui_theme;
pub mod vault_bridge;

pub use actions::*;
pub use i18n::tr;
pub use icon_assets::CrispIconAssets;
pub use pipit_terminal_gpui::fonts::register_terminal_fonts;
pub use session_panel::{SessionPanel, SessionPanelEvent};
pub use settings_window::{SettingsSection, SettingsWindow, SettingsWindowManager};
pub use settings_window::external_plugins::{
    register_external_plugin_service, register_online_plugin_service,
};
pub use shell::AppShell;
pub use shell::editor_window::EditorWindowManager;
pub use themes::{ThemeRegistry, contrast_ratio, contrast_ratio_rgb, relative_luminance};
pub use ui_kit::{clamp_popup_origin, strip_ansi_escapes};
pub use ui_theme::{UiSemanticPalette, apply_ui_theme, apply_ui_theme_with_accent};
pub use vault_bridge::{
    AdhocSshTarget, VaultHostKeyStore, fuzzy_score, parse_adhoc_ssh, rank_hosts,
};
