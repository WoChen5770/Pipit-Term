use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::error::{CoreError, CoreResult};
use crate::wave4_types::{
    HighlightRule, HighlightRuleSet, LEGACY_NETWORK_ADDRESS_PATTERN, NETWORK_ADDRESS_PATTERN,
};
use crate::wave5_types::{RdpClipboardFileMode, RdpClipboardMode};

/// Current JSON schema version for `settings.json`.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

/// 24-bit sRGB color token usable in UI-agnostic crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
        }
    }

    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    pub fn to_hex_string(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn parse_hex(s: &str) -> Option<Self> {
        let trimmed = s.trim().trim_start_matches('#');
        if trimmed.len() != 6 {
            return None;
        }
        let val = u32::from_str_radix(trimmed, 16).ok()?;
        Some(Self::from_hex(val))
    }
}

/// Motty three-state sidebar presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SidebarMode {
    /// Full resizable scrollable sidebar docked left of DockArea.
    Expanded,
    /// Icons only; session tabs fall back to the horizontal tab bar.
    #[default]
    IconRail,
    /// Sidebar completely hidden (100% terminal width).
    Hidden,
}

impl SidebarMode {
    pub fn cycle_next(self) -> Self {
        match self {
            Self::Expanded => Self::IconRail,
            Self::IconRail => Self::Hidden,
            Self::Hidden => Self::Expanded,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Expanded => "Expanded",
            Self::IconRail => "Icon Rail",
            Self::Hidden => "Hidden",
        }
    }
}

/// UI language preference (English and Simplified Chinese, or follow OS locale).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AppLanguage {
    #[default]
    System,
    En,
    ZhCn,
}

/// Concrete resolved UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedLanguage {
    En,
    ZhCn,
}

impl AppLanguage {
    pub const ALL: [Self; 3] = [Self::System, Self::En, Self::ZhCn];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System / 跟随系统",
            Self::En => "English",
            Self::ZhCn => "简体中文",
        }
    }

    /// Resolve `System` against the OS display language, falling back to environment
    /// locale variables (`LC_ALL`, `LC_MESSAGES`, `LANG`) and then English.
    pub fn resolve(self) -> ResolvedLanguage {
        match self {
            Self::En => ResolvedLanguage::En,
            Self::ZhCn => ResolvedLanguage::ZhCn,
            Self::System => detect_system_language(),
        }
    }
}

impl ResolvedLanguage {
    pub fn gpui_locale(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    pub fn is_zh(self) -> bool {
        matches!(self, Self::ZhCn)
    }
}

/// Detect whether the current OS environment prefers Simplified Chinese.
pub fn detect_system_language() -> ResolvedLanguage {
    resolve_system_language(
        native_system_language(),
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok()),
    )
}

fn resolve_system_language(
    native_language: Option<ResolvedLanguage>,
    locales: impl IntoIterator<Item = String>,
) -> ResolvedLanguage {
    if let Some(language) = native_language {
        return language;
    }
    for locale in locales {
        let lower = locale.trim().to_ascii_lowercase();
        let base = lower.split(['.', '@']).next().unwrap_or_default();
        if base.starts_with("zh") {
            return ResolvedLanguage::ZhCn;
        }
        if !base.is_empty() && base != "c" && base != "posix" {
            return ResolvedLanguage::En;
        }
    }
    ResolvedLanguage::En
}

#[cfg(target_os = "macos")]
fn native_system_language() -> Option<ResolvedLanguage> {
    static MACOS_LANG: std::sync::OnceLock<Option<ResolvedLanguage>> = std::sync::OnceLock::new();
    *MACOS_LANG.get_or_init(|| {
        let output = std::process::Command::new("/usr/bin/defaults")
            .args(["read", "-g", "AppleLanguages"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        resolved_language_from_apple_languages(&String::from_utf8_lossy(&output.stdout))
    })
}

#[cfg(any(target_os = "macos", test))]
fn resolved_language_from_apple_languages(text: &str) -> Option<ResolvedLanguage> {
    let first_language = text.lines().find_map(|line| {
        let language = line.trim().trim_matches(['"', ',', '(', ')']).trim();
        (!language.is_empty()).then_some(language)
    })?;
    Some(if first_language.to_ascii_lowercase().starts_with("zh") {
        ResolvedLanguage::ZhCn
    } else {
        ResolvedLanguage::En
    })
}

#[cfg(target_os = "windows")]
fn native_system_language() -> Option<ResolvedLanguage> {
    // SAFETY: Win32 `GetUserDefaultUILanguage` takes no pointers and returns a LANGID (`u16`).
    let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    (lang_id != 0).then(|| resolved_language_from_win32_lang_id(lang_id))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn native_system_language() -> Option<ResolvedLanguage> {
    None
}

/// Map a Win32 `LANGID` (`PRIMARYLANGID = lang_id & 0x03FF`, where `LANG_CHINESE == 0x04`)
/// to a supported UI language.
#[cfg(any(target_os = "windows", test))]
fn resolved_language_from_win32_lang_id(lang_id: u16) -> ResolvedLanguage {
    const LANG_CHINESE: u16 = 0x04;
    if (lang_id & 0x03FF) == LANG_CHINESE {
        ResolvedLanguage::ZhCn
    } else {
        ResolvedLanguage::En
    }
}

/// Global UI + paired terminal appearance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AppearanceMode {
    System,
    #[default]
    Dark,
    Light,
}

impl AppearanceMode {
    pub fn toggle_dark_light(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark | Self::System => Self::Light,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }
}

/// Default view mode on the Hosts Home Page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HostsViewMode {
    /// Responsive multi-column host cards (default).
    #[default]
    CardGrid,
    /// Strictly single-line compact rows (1 host per horizontal row).
    CompactList,
}

impl HostsViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::CardGrid => "Card Grid",
            Self::CompactList => "Compact List",
        }
    }
}

/// UI spacing density preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UiDensity {
    Compact,
    #[default]
    Comfortable,
}

impl UiDensity {
    pub const ALL: [Self; 2] = [Self::Compact, Self::Comfortable];

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Comfortable => "Comfortable",
        }
    }
}

/// Global UI corner radius style applied uniformly across all screens and controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CornerStyle {
    /// Zero-radius square corners across cards, controls, badges, and modals.
    Sharp,
    /// Subtle, restrained rounded corners.
    Subtle,
    /// Full concentric rounded corners (default).
    #[default]
    Rounded,
}

impl CornerStyle {
    pub const ALL: [Self; 3] = [Self::Sharp, Self::Subtle, Self::Rounded];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sharp => "Sharp",
            Self::Subtle => "Subtle",
            Self::Rounded => "Rounded",
        }
    }
}

/// Default terminal cursor shape preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TerminalCursorStyle {
    #[default]
    Block,
    Beam,
    Underline,
}

impl TerminalCursorStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::Block => "Block",
            Self::Beam => "Beam",
            Self::Underline => "Underline",
        }
    }
}

/// Middle-click behavior inside the terminal viewport when remote mouse reporting is inactive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MiddleClickAction {
    #[default]
    Paste,
    ContextMenu,
    None,
}

impl MiddleClickAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Paste => "Paste Clipboard",
            Self::ContextMenu => "Context Menu",
            Self::None => "Disabled",
        }
    }
}

/// Right-click behavior inside the terminal viewport when remote mouse reporting is inactive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RightClickAction {
    #[default]
    ContextMenu,
    Paste,
}

impl RightClickAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::ContextMenu => "Context Menu",
            Self::Paste => "Paste Clipboard",
        }
    }
}

/// Terminal bell feedback preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BellMode {
    #[default]
    Visual,
    None,
}

impl BellMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Visual => "Visual Flash",
            Self::None => "Disabled",
        }
    }
}

/// macOS Option key handling for terminal input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OptionAsMeta {
    /// Standard macOS behavior (compose special characters).
    #[default]
    None,
    /// Left Option sends ESC-prefixed Meta; Right Option composes special characters.
    LeftOnly,
    /// Both Left and Right Option send ESC-prefixed Meta.
    Both,
}

impl OptionAsMeta {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None (macOS Standard)",
            Self::LeftOnly => "Left Option Only",
            Self::Both => "Both Option Keys",
        }
    }
}

/// Directory transfer archive acceleration mode for SSH/SFTP folder uploads and downloads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryArchiveMode {
    /// Automatically enable streaming tar batching when a folder contains many small files.
    #[default]
    Auto,
    /// Always use streaming tar batching whenever the remote host supports it.
    Always,
    /// Always transfer directory entries individually over SFTP.
    Never,
}

/// SSH & SFTP default networking preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshDefaultsSettings {
    pub default_keepalive_secs: u64,
    pub default_auto_reconnect: bool,
    pub default_forward_agent: bool,
    pub sftp_auto_upload_on_save: bool,
    pub external_editor_command: String,
    /// Maximum number of concurrent upload jobs (and bounded fallback folder sub-concurrency).
    pub sftp_max_concurrent_uploads: u8,
    /// Mode controlling automatic streaming tar acceleration for folder transfers.
    pub sftp_directory_archive_mode: DirectoryArchiveMode,
}

impl SshDefaultsSettings {
    pub const DEFAULT_MAX_CONCURRENT_UPLOADS: u8 = 3;
    pub const MIN_MAX_CONCURRENT_UPLOADS: u8 = 1;
    pub const MAX_MAX_CONCURRENT_UPLOADS: u8 = 8;

    pub fn clamped_max_concurrent_uploads(&self) -> u8 {
        self.sftp_max_concurrent_uploads.clamp(
            Self::MIN_MAX_CONCURRENT_UPLOADS,
            Self::MAX_MAX_CONCURRENT_UPLOADS,
        )
    }
}

impl Default for SshDefaultsSettings {
    fn default() -> Self {
        Self {
            default_keepalive_secs: 30,
            default_auto_reconnect: false,
            default_forward_agent: false,
            sftp_auto_upload_on_save: true,
            external_editor_command: String::new(),
            sftp_max_concurrent_uploads: Self::DEFAULT_MAX_CONCURRENT_UPLOADS,
            sftp_directory_archive_mode: DirectoryArchiveMode::default(),
        }
    }
}

/// Global Remote Desktop (RDP) clipboard defaults and clamped safety limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RdpDefaultsSettings {
    pub default_clipboard_mode: RdpClipboardMode,
    pub default_clipboard_file_transfer: RdpClipboardFileMode,
    pub default_map_cmd_clipboard_shortcuts: bool,
    pub max_text_kib: u32,
    pub max_image_mib: u32,
    pub max_file_count: u32,
    pub max_file_total_mib: u32,
    pub max_type_clipboard_chars: u32,
}

impl RdpDefaultsSettings {
    pub const DEFAULT_MAX_TEXT_KIB: u32 = 2_048;
    pub const MIN_MAX_TEXT_KIB: u32 = 256;
    pub const MAX_MAX_TEXT_KIB: u32 = 16_384;

    pub const DEFAULT_MAX_IMAGE_MIB: u32 = 16;
    pub const MIN_MAX_IMAGE_MIB: u32 = 1;
    pub const MAX_MAX_IMAGE_MIB: u32 = 64;

    pub const DEFAULT_MAX_FILE_COUNT: u32 = 500;
    pub const MIN_MAX_FILE_COUNT: u32 = 10;
    pub const MAX_MAX_FILE_COUNT: u32 = 5_000;

    pub const DEFAULT_MAX_FILE_TOTAL_MIB: u32 = 256;
    pub const MIN_MAX_FILE_TOTAL_MIB: u32 = 10;
    pub const MAX_MAX_FILE_TOTAL_MIB: u32 = 2_048;

    pub const DEFAULT_MAX_TYPE_CLIPBOARD_CHARS: u32 = 4_096;
    pub const MIN_MAX_TYPE_CLIPBOARD_CHARS: u32 = 256;
    pub const MAX_MAX_TYPE_CLIPBOARD_CHARS: u32 = 65_536;

    pub fn clamped_max_text_kib(&self) -> u32 {
        self.max_text_kib
            .clamp(Self::MIN_MAX_TEXT_KIB, Self::MAX_MAX_TEXT_KIB)
    }

    pub fn clamped_max_image_mib(&self) -> u32 {
        self.max_image_mib
            .clamp(Self::MIN_MAX_IMAGE_MIB, Self::MAX_MAX_IMAGE_MIB)
    }

    pub fn clamped_max_file_count(&self) -> u32 {
        self.max_file_count
            .clamp(Self::MIN_MAX_FILE_COUNT, Self::MAX_MAX_FILE_COUNT)
    }

    pub fn clamped_max_file_total_mib(&self) -> u32 {
        self.max_file_total_mib
            .clamp(Self::MIN_MAX_FILE_TOTAL_MIB, Self::MAX_MAX_FILE_TOTAL_MIB)
    }

    pub fn clamped_max_type_clipboard_chars(&self) -> u32 {
        self.max_type_clipboard_chars.clamp(
            Self::MIN_MAX_TYPE_CLIPBOARD_CHARS,
            Self::MAX_MAX_TYPE_CLIPBOARD_CHARS,
        )
    }

    pub fn max_text_bytes(&self) -> usize {
        (self.clamped_max_text_kib() as usize) * 1024
    }

    pub fn max_image_bytes(&self) -> usize {
        (self.clamped_max_image_mib() as usize) * 1024 * 1024
    }

    pub fn max_file_total_bytes(&self) -> u64 {
        u64::from(self.clamped_max_file_total_mib()) * 1024 * 1024
    }

    pub fn sanitize(&mut self) {
        self.max_text_kib = self.clamped_max_text_kib();
        self.max_image_mib = self.clamped_max_image_mib();
        self.max_file_count = self.clamped_max_file_count();
        self.max_file_total_mib = self.clamped_max_file_total_mib();
        self.max_type_clipboard_chars = self.clamped_max_type_clipboard_chars();
    }
}

impl Default for RdpDefaultsSettings {
    fn default() -> Self {
        Self {
            default_clipboard_mode: RdpClipboardMode::Bidirectional,
            default_clipboard_file_transfer: RdpClipboardFileMode::Disabled,
            default_map_cmd_clipboard_shortcuts: false,
            max_text_kib: Self::DEFAULT_MAX_TEXT_KIB,
            max_image_mib: Self::DEFAULT_MAX_IMAGE_MIB,
            max_file_count: Self::DEFAULT_MAX_FILE_COUNT,
            max_file_total_mib: Self::DEFAULT_MAX_FILE_TOTAL_MIB,
            max_type_clipboard_chars: Self::DEFAULT_MAX_TYPE_CLIPBOARD_CHARS,
        }
    }
}

/// Vault security & idle-lock preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultSecuritySettings {
    /// Whether manual, idle, and sleep/wake workspace locking is enabled.
    /// The encrypted Vault is always required; when this is false the app
    /// silently unlocks the Vault from the OS credential store at launch.
    #[serde(alias = "enabled")]
    pub workspace_lock_enabled: bool,
    /// Minutes of inactivity before auto-locking the Vault (0 = never).
    pub auto_lock_minutes: u32,
    /// Lock on system sleep and wake without closing authenticated sessions.
    pub lock_on_sleep: bool,
}

impl Default for VaultSecuritySettings {
    fn default() -> Self {
        Self {
            workspace_lock_enabled: true,
            auto_lock_minutes: 15,
            lock_on_sleep: true,
        }
    }
}

/// Non-secret WebDAV sync metadata persisted in `settings.json`.
///
/// The WebDAV app password is encrypted in the local Vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebDavSyncMetadata {
    pub enabled: bool,
    pub endpoint_url: String,
    pub remote_filename: String,
    pub username: String,
    pub auto_sync_interval_secs: u64,
}

impl Default for WebDavSyncMetadata {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint_url: String::new(),
            remote_filename: "vault.pipit".to_string(),
            username: String::new(),
            auto_sync_interval_secs: 300,
        }
    }
}

/// Global terminal keyword highlighting configuration.
const CURRENT_HIGHLIGHT_RULES_VERSION: u32 = 6;

fn legacy_highlight_rules_version() -> u32 {
    0
}

fn previous_highlight_rules_v2() -> Vec<HighlightRule> {
    let mut rules = previous_highlight_rules_v5();
    let colors = [
        RgbColor::from_hex(0xB56D77),
        RgbColor::from_hex(0xD1B47D),
        RgbColor::from_hex(0x95A992),
        RgbColor::from_hex(0xC6C0B6),
        RgbColor::from_hex(0xCF825C),
        RgbColor::from_hex(0xA27E93),
        RgbColor::from_hex(0x8B9CAF),
        RgbColor::from_hex(0xB89B78),
    ];
    for (rule, color) in rules.iter_mut().zip(colors) {
        rule.fg = Some(color);
    }
    rules
}

fn previous_highlight_rules_v3() -> Vec<HighlightRule> {
    let mut rules = previous_highlight_rules_v5();
    let colors = [
        RgbColor::from_hex(0xC00057),
        RgbColor::from_hex(0xD97706),
        RgbColor::from_hex(0x008A5B),
        RgbColor::from_hex(0xD7DEE8),
        RgbColor::from_hex(0x1D66D5),
        RgbColor::from_hex(0x8C45C8),
        RgbColor::from_hex(0xE6472E),
        RgbColor::from_hex(0x007C91),
    ];
    for (rule, color) in rules.iter_mut().zip(colors) {
        rule.fg = Some(color);
    }
    rules
}

fn previous_highlight_rules_v4() -> Vec<HighlightRule> {
    let mut rules = previous_highlight_rules_v5();
    rules[3].fg = Some(RgbColor::from_hex(0xB400A8));
    rules
}

fn previous_highlight_rules_v5() -> Vec<HighlightRule> {
    let mut rules = HighlightRuleSet::default_logs_and_ops().rules;
    rules[7].pattern = LEGACY_NETWORK_ADDRESS_PATTERN.to_string();
    rules
}

fn matches_highlight_defaults(rules: &[HighlightRule], previous: Vec<HighlightRule>) -> bool {
    rules.len() == previous.len()
        && rules.iter().zip(previous).all(|(actual, expected)| {
            actual.name == expected.name
                && actual.pattern == expected.pattern
                && actual.fg == expected.fg
                && actual.bg == expected.bg
                && actual.bold == expected.bold
                && actual.underline == expected.underline
                && actual.enabled == expected.enabled
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightingSettings {
    pub enabled: bool,
    pub rules: Vec<HighlightRule>,
    #[serde(default = "legacy_highlight_rules_version")]
    pub rules_version: u32,
}

impl Default for HighlightingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            rules: HighlightRuleSet::default_logs_and_ops().rules,
            rules_version: CURRENT_HIGHLIGHT_RULES_VERSION,
        }
    }
}

/// ANSI 16-color + foreground/background/cursor palette for terminal rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPalette {
    pub background: RgbColor,
    pub foreground: RgbColor,
    pub cursor: RgbColor,
    pub selection_bg: RgbColor,
    pub search_match_bg: RgbColor,
    pub search_active_bg: RgbColor,
    /// Standard ANSI 0..15 colors (0..7 normal, 8..15 bright).
    pub ansi: [RgbColor; 16],
}

impl Default for TerminalPalette {
    fn default() -> Self {
        // Flagship Pipit Obsidian palette (harmonized with Obsidian x Warm Amber Pipit icon)
        Self {
            background: RgbColor::from_hex(0x111217),
            foreground: RgbColor::from_hex(0xEAECEF),
            cursor: RgbColor::from_hex(0xF59E0B),
            selection_bg: RgbColor::from_hex(0x363026),
            search_match_bg: RgbColor::from_hex(0x854D0E),
            search_active_bg: RgbColor::from_hex(0xEA580C),
            ansi: [
                RgbColor::from_hex(0x4A4E5E), // 0: Black
                RgbColor::from_hex(0xF87171), // 1: Red
                RgbColor::from_hex(0x4ADE80), // 2: Green
                RgbColor::from_hex(0xFBBF24), // 3: Yellow (Pipit Amber)
                RgbColor::from_hex(0x60A5FA), // 4: Blue
                RgbColor::from_hex(0xC084FC), // 5: Magenta
                RgbColor::from_hex(0x2DD4BF), // 6: Cyan
                RgbColor::from_hex(0xD4D7DF), // 7: White
                RgbColor::from_hex(0x6D7284), // 8: Bright Black
                RgbColor::from_hex(0xFCA5A5), // 9: Bright Red
                RgbColor::from_hex(0x86EFAC), // 10: Bright Green
                RgbColor::from_hex(0xFDE68A), // 11: Bright Yellow
                RgbColor::from_hex(0x93C5FD), // 12: Bright Blue
                RgbColor::from_hex(0xD8B4FE), // 13: Bright Magenta
                RgbColor::from_hex(0x5EEAD4), // 14: Bright Cyan
                RgbColor::from_hex(0xF8F9FB), // 15: Bright White
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteMonitoringSettings {
    pub metrics_secs: u64,
    pub containers_secs: u64,
    pub processes_secs: u64,
    pub accelerators_secs: u64,
}

impl Default for RemoteMonitoringSettings {
    fn default() -> Self {
        Self {
            metrics_secs: 3,
            containers_secs: 30,
            processes_secs: 5,
            accelerators_secs: 3,
        }
    }
}

impl RemoteMonitoringSettings {
    pub fn metrics_interval(&self) -> std::time::Duration {
        monitor_interval(self.metrics_secs)
    }
    pub fn containers_interval(&self) -> std::time::Duration {
        monitor_interval(self.containers_secs)
    }
    pub fn processes_interval(&self) -> std::time::Duration {
        monitor_interval(self.processes_secs)
    }
    pub fn accelerators_interval(&self) -> std::time::Duration {
        monitor_interval(self.accelerators_secs)
    }
}

fn monitor_interval(seconds: u64) -> std::time::Duration {
    std::time::Duration::from_secs(seconds.clamp(1, 300))
}

/// Complete application settings shared between core, renderer, and UI crates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SftpColumnsSettings {
    pub show_size: bool,
    pub show_permissions: bool,
    pub show_modified: bool,
}

impl Default for SftpColumnsSettings {
    fn default() -> Self {
        Self {
            show_size: true,
            show_permissions: false,
            show_modified: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostsTelemetrySettings {
    #[serde(deserialize_with = "enabled_host_metric")]
    pub enabled: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_rtt: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_cpu: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_memory: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_disk: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_load: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_network: bool,
    #[serde(deserialize_with = "enabled_host_metric")]
    pub show_accelerators: bool,
}

// Keep reading the old booleans so existing settings files retain their format.
fn enabled_host_metric<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    bool::deserialize(deserializer).map(|_| true)
}

impl Default for HostsTelemetrySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            show_rtt: true,
            show_cpu: true,
            show_memory: true,
            show_disk: true,
            show_load: true,
            show_network: true,
            show_accelerators: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoRecordingPreference {
    #[default]
    Inherit,
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionHistorySettings {
    pub save_commands: bool,
    pub show_suggestions: bool,
    pub auto_record: bool,
    pub recording_notice_accepted: bool,
    pub host_recording: BTreeMap<uuid::Uuid, AutoRecordingPreference>,
    pub command_max_count: usize,
    pub command_retention_days: u32,
    pub recording_retention_days: u32,
    pub recording_max_mib: u32,
}

impl Default for SessionHistorySettings {
    fn default() -> Self {
        Self {
            save_commands: false,
            show_suggestions: true,
            auto_record: false,
            recording_notice_accepted: false,
            host_recording: BTreeMap::new(),
            command_max_count: 5_000,
            command_retention_days: 180,
            recording_retention_days: 30,
            recording_max_mib: 2048,
        }
    }
}

impl SessionHistorySettings {
    pub fn auto_record_host(&self, host_id: Option<uuid::Uuid>) -> bool {
        self.recording_notice_accepted
            && match host_id.and_then(|id| self.host_recording.get(&id)) {
                Some(AutoRecordingPreference::On) => true,
                Some(AutoRecordingPreference::Off) => false,
                _ => self.auto_record,
            }
    }

    pub fn retention(&self) -> crate::command_history::HistoryRetention {
        crate::command_history::HistoryRetention {
            max_events_per_scope: self.command_max_count.clamp(1, 50_000),
            max_age_days: self.command_retention_days.min(3650),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub schema_version: u32,
    pub adb: crate::AdbSettings,
    // General & Layout
    pub language: AppLanguage,
    pub default_shell: String,
    pub sidebar_mode: SidebarMode,
    pub sidebar_width_px: f32,
    pub hosts_view_mode: HostsViewMode,
    #[serde(default)]
    pub host_manual_order: Vec<uuid::Uuid>,
    #[serde(default)]
    pub hosts_telemetry: HostsTelemetrySettings,
    pub auto_open_sftp_on_ssh: bool,
    pub sftp_width_px: f32,
    #[serde(default = "default_right_inspector_width")]
    pub right_inspector_width_px: f32,
    pub sftp_bookmarks: BTreeMap<String, Vec<String>>,
    pub sftp_columns: SftpColumnsSettings,
    pub file_workspace_columns: SftpColumnsSettings,
    pub show_terminal_status_bar: bool,
    pub ui_density: UiDensity,
    pub confirm_close_active_session: bool,
    pub minimize_to_tray_on_close: bool,
    // Appearance & Themes
    pub appearance_mode: AppearanceMode,
    #[serde(default)]
    pub corner_style: CornerStyle,
    #[serde(default)]
    pub ui_font_family: String,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f32,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default)]
    pub accent_color: Option<RgbColor>,
    pub dark_theme_id: String,
    pub light_theme_id: String,
    pub terminal_padding_px: f32,
    // Terminal Rendering
    pub font_family: String,
    pub font_size: f32,
    pub line_height_multiplier: f32,
    pub cell_width_multiplier: f32,
    pub font_ligatures: bool,
    pub terminal_timestamps: bool,
    pub terminal_zebra_stripes: bool,
    pub cursor_style: TerminalCursorStyle,
    pub cursor_blink: bool,
    pub scrollback_lines: usize,
    pub bell_mode: BellMode,
    // Terminal Interaction
    pub copy_on_select: bool,
    pub middle_click_action: MiddleClickAction,
    pub right_click_action: RightClickAction,
    pub multiline_paste_guard: bool,
    pub local_history_suggestions: bool,
    pub session_history: SessionHistorySettings,
    pub shell_command_blocks: bool,
    pub paste_local_images_as_paths: bool,
    pub paste_line_delay_ms: u64,
    pub option_as_meta: OptionAsMeta,
    pub allow_osc52_clipboard: bool,
    pub cmd_click_urls: bool,
    // Sub-sections
    pub ssh_defaults: SshDefaultsSettings,
    pub rdp_defaults: RdpDefaultsSettings,
    pub detected_host_os: BTreeMap<uuid::Uuid, crate::HostOs>,
    pub detected_host_os_versions: BTreeMap<uuid::Uuid, u8>,
    pub vault_security: VaultSecuritySettings,
    pub webdav_sync: WebDavSyncMetadata,
    pub highlighting: HighlightingSettings,
    pub ai: crate::ai_settings::AiSettings,
    pub mcp: crate::ai_settings::McpSettings,
    pub remote_monitoring: RemoteMonitoringSettings,
    /// Configured cloud sync destinations (supports multiple services simultaneously).
    #[serde(default)]
    pub cloud_destinations: Vec<crate::cloud::CloudDestination>,
    /// Legacy single-destination field migrated into `cloud_destinations` on load.
    #[serde(default, skip_serializing)]
    pub cloud_destination: Option<crate::cloud::CloudDestination>,
    #[serde(default)]
    pub cloud_auto_sync: crate::cloud::CloudAutoSyncSettings,
    #[serde(default)]
    pub cloud_sync_scope: crate::cloud::CloudSyncScope,
    pub update_auto_check: bool,
    pub update_auto_download: bool,
    pub update_prefer_mirror: bool,
    #[serde(default)]
    pub plugin_github_mirror: Option<String>,
    // Active resolved terminal palette
    pub palette: TerminalPalette,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            adb: crate::AdbSettings::default(),
            language: AppLanguage::System,
            default_shell: String::new(),
            sidebar_mode: SidebarMode::IconRail,
            sidebar_width_px: 256.0,
            hosts_view_mode: HostsViewMode::CardGrid,
            host_manual_order: Vec::new(),
            hosts_telemetry: HostsTelemetrySettings::default(),
            auto_open_sftp_on_ssh: true,
            sftp_width_px: 280.0,
            right_inspector_width_px: Self::DEFAULT_RIGHT_INSPECTOR_WIDTH,
            sftp_bookmarks: BTreeMap::new(),
            sftp_columns: SftpColumnsSettings::default(),
            file_workspace_columns: SftpColumnsSettings {
                show_size: true,
                show_permissions: true,
                show_modified: true,
            },
            show_terminal_status_bar: true,
            ui_density: UiDensity::Comfortable,
            confirm_close_active_session: false,
            minimize_to_tray_on_close: false,
            appearance_mode: AppearanceMode::Dark,
            corner_style: CornerStyle::Rounded,
            ui_font_family: String::new(),
            ui_font_size: Self::DEFAULT_UI_FONT_SIZE,
            reduce_motion: false,
            accent_color: None,
            dark_theme_id: "abyss".to_string(),
            light_theme_id: "pipit-light".to_string(),
            terminal_padding_px: 8.0,
            font_family: "JetBrains Mono".to_string(),
            font_size: Self::DEFAULT_FONT_SIZE,
            line_height_multiplier: Self::DEFAULT_LINE_HEIGHT,
            cell_width_multiplier: 1.0,
            font_ligatures: true,
            terminal_timestamps: false,
            terminal_zebra_stripes: false,
            cursor_style: TerminalCursorStyle::Block,
            cursor_blink: true,
            scrollback_lines: 10_000,
            bell_mode: BellMode::Visual,
            copy_on_select: false,
            middle_click_action: MiddleClickAction::Paste,
            right_click_action: RightClickAction::ContextMenu,
            multiline_paste_guard: true,
            local_history_suggestions: false,
            session_history: SessionHistorySettings::default(),
            shell_command_blocks: false,
            paste_local_images_as_paths: false,
            paste_line_delay_ms: 0,
            option_as_meta: OptionAsMeta::LeftOnly,
            allow_osc52_clipboard: true,
            cmd_click_urls: true,
            ssh_defaults: SshDefaultsSettings::default(),
            rdp_defaults: RdpDefaultsSettings::default(),
            detected_host_os: BTreeMap::new(),
            detected_host_os_versions: BTreeMap::new(),
            vault_security: VaultSecuritySettings::default(),
            webdav_sync: WebDavSyncMetadata::default(),
            highlighting: HighlightingSettings::default(),
            ai: crate::ai_settings::AiSettings::default(),
            mcp: crate::ai_settings::McpSettings::default(),
            remote_monitoring: RemoteMonitoringSettings::default(),
            cloud_destinations: Vec::new(),
            cloud_destination: None,
            cloud_auto_sync: crate::cloud::CloudAutoSyncSettings::default(),
            cloud_sync_scope: crate::cloud::CloudSyncScope::default(),
            update_auto_check: true,
            update_auto_download: true,
            update_prefer_mirror: false,
            plugin_github_mirror: None,
            palette: TerminalPalette::default(),
        }
    }
}

impl AppSettings {
    pub const MIN_FONT_SIZE: f32 = 9.0;
    pub const MAX_FONT_SIZE: f32 = 32.0;
    pub const DEFAULT_FONT_SIZE: f32 = 13.5;
    pub const MIN_UI_FONT_SIZE: f32 = 11.0;
    pub const MAX_UI_FONT_SIZE: f32 = 18.0;
    pub const DEFAULT_UI_FONT_SIZE: f32 = 13.0;
    pub const MIN_LINE_HEIGHT: f32 = 1.0;
    pub const MAX_LINE_HEIGHT: f32 = 2.5;
    pub const DEFAULT_LINE_HEIGHT: f32 = 1.25;
    pub const MIN_CELL_WIDTH: f32 = 0.75;
    pub const MAX_CELL_WIDTH: f32 = 1.5;
    pub const MAX_TERMINAL_PADDING: f32 = 32.0;
    pub const MIN_SIDEBAR_WIDTH: f32 = 200.0;
    pub const MAX_SIDEBAR_WIDTH: f32 = 380.0;
    pub const MIN_SFTP_WIDTH: f32 = 200.0;
    pub const MAX_SFTP_WIDTH: f32 = 600.0;
    pub const MIN_RIGHT_INSPECTOR_WIDTH: f32 = 240.0;
    pub const MAX_RIGHT_INSPECTOR_WIDTH: f32 = 560.0;
    pub const DEFAULT_RIGHT_INSPECTOR_WIDTH: f32 = 336.0;

    pub fn zoom_in(&mut self) {
        self.font_size = (self.font_size + 1.0).min(Self::MAX_FONT_SIZE);
    }

    pub fn zoom_out(&mut self) {
        self.font_size = (self.font_size - 1.0).max(Self::MIN_FONT_SIZE);
    }

    pub fn reset_zoom(&mut self) {
        self.font_size = Self::DEFAULT_FONT_SIZE;
    }

    pub fn ui_font_scale(&self) -> f32 {
        let size = if self.ui_font_size.is_finite() {
            self.ui_font_size
                .clamp(Self::MIN_UI_FONT_SIZE, Self::MAX_UI_FONT_SIZE)
        } else {
            Self::DEFAULT_UI_FONT_SIZE
        };
        size / Self::DEFAULT_UI_FONT_SIZE
    }

    pub fn reset_ui_appearance(&mut self) {
        self.ui_font_family.clear();
        self.ui_font_size = Self::DEFAULT_UI_FONT_SIZE;
        self.corner_style = CornerStyle::Rounded;
        self.ui_density = UiDensity::Comfortable;
    }

    pub fn reset_terminal_typography(&mut self) {
        self.font_family = "JetBrains Mono".to_owned();
        self.font_size = Self::DEFAULT_FONT_SIZE;
        self.line_height_multiplier = Self::DEFAULT_LINE_HEIGHT;
        self.cell_width_multiplier = 1.0;
        self.terminal_padding_px = 8.0;
        self.font_ligatures = true;
    }

    pub fn clamped_sidebar_width(&self) -> f32 {
        self.sidebar_width_px
            .clamp(Self::MIN_SIDEBAR_WIDTH, Self::MAX_SIDEBAR_WIDTH)
    }

    pub fn clamped_sftp_width(&self) -> f32 {
        self.sftp_width_px
            .clamp(Self::MIN_SFTP_WIDTH, Self::MAX_SFTP_WIDTH)
    }

    pub fn clamped_right_inspector_width(&self) -> f32 {
        self.right_inspector_width_px.clamp(
            Self::MIN_RIGHT_INSPECTOR_WIDTH,
            Self::MAX_RIGHT_INSPECTOR_WIDTH,
        )
    }

    /// Return the active theme id based on whether the resolved UI is currently dark.
    pub fn active_theme_id(&self, is_dark: bool) -> &str {
        if is_dark {
            &self.dark_theme_id
        } else {
            &self.light_theme_id
        }
    }
}

/// Default platform config path (`PipitTerm/settings.json` under `dirs::config_dir()`).
pub fn default_settings_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PipitTerm")
        .join("settings.json")
}

/// Default local custom themes directory (`PipitTerm/themes` under `dirs::config_dir()`).
pub fn default_themes_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PipitTerm")
        .join("themes")
}

/// Broadcast event emitted by `SettingsStore` on every mutation.
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    Updated(Arc<AppSettings>),
}

/// Thread-safe, UI-agnostic reactive settings persistence store.
pub struct SettingsStore {
    path: PathBuf,
    state: RwLock<Arc<AppSettings>>,
    persist_lock: Mutex<()>,
    events_tx: broadcast::Sender<SettingsEvent>,
}

fn default_ui_font_size() -> f32 {
    AppSettings::DEFAULT_UI_FONT_SIZE
}

fn default_right_inspector_width() -> f32 {
    AppSettings::DEFAULT_RIGHT_INSPECTOR_WIDTH
}

fn sanitize_settings(settings: &mut AppSettings) -> bool {
    let highlight_rules_migrated =
        settings.highlighting.rules_version < CURRENT_HIGHLIGHT_RULES_VERSION;
    if highlight_rules_migrated {
        let should_replace_rules = match settings.highlighting.rules_version {
            0 | 1 => true,
            2 => matches_highlight_defaults(
                &settings.highlighting.rules,
                previous_highlight_rules_v2(),
            ),
            3 => matches_highlight_defaults(
                &settings.highlighting.rules,
                previous_highlight_rules_v3(),
            ),
            4 => matches_highlight_defaults(
                &settings.highlighting.rules,
                previous_highlight_rules_v4(),
            ),
            _ => false,
        };
        if should_replace_rules {
            settings.highlighting.rules = HighlightRuleSet::default_logs_and_ops().rules;
        }
        for rule in &mut settings.highlighting.rules {
            if rule.pattern == LEGACY_NETWORK_ADDRESS_PATTERN {
                rule.pattern = NETWORK_ADDRESS_PATTERN.to_string();
            }
        }
        settings.highlighting.rules_version = CURRENT_HIGHLIGHT_RULES_VERSION;
    }
    settings.schema_version = SETTINGS_SCHEMA_VERSION;
    let mut seen_host_ids = std::collections::HashSet::new();
    settings
        .host_manual_order
        .retain(|id| !id.is_nil() && seen_host_ids.insert(*id));
    settings.ui_font_family = settings.ui_font_family.trim().to_owned();
    settings.ui_font_size = if settings.ui_font_size.is_finite() {
        let clamped = settings
            .ui_font_size
            .clamp(AppSettings::MIN_UI_FONT_SIZE, AppSettings::MAX_UI_FONT_SIZE);
        (clamped * 2.0).round() / 2.0
    } else {
        AppSettings::DEFAULT_UI_FONT_SIZE
    };
    settings.font_size = if settings.font_size.is_finite() {
        settings
            .font_size
            .clamp(AppSettings::MIN_FONT_SIZE, AppSettings::MAX_FONT_SIZE)
    } else {
        AppSettings::DEFAULT_FONT_SIZE
    };
    settings.sidebar_width_px = if settings.sidebar_width_px.is_finite() {
        settings.clamped_sidebar_width()
    } else {
        256.0
    };
    settings.sftp_width_px = if settings.sftp_width_px.is_finite() {
        settings.clamped_sftp_width()
    } else {
        280.0
    };
    settings.right_inspector_width_px = if settings.right_inspector_width_px.is_finite() {
        settings.clamped_right_inspector_width()
    } else {
        AppSettings::DEFAULT_RIGHT_INSPECTOR_WIDTH
    };
    settings.line_height_multiplier = if settings.line_height_multiplier.is_finite() {
        settings
            .line_height_multiplier
            .clamp(AppSettings::MIN_LINE_HEIGHT, AppSettings::MAX_LINE_HEIGHT)
    } else {
        AppSettings::DEFAULT_LINE_HEIGHT
    };
    settings.cell_width_multiplier = if settings.cell_width_multiplier.is_finite() {
        settings
            .cell_width_multiplier
            .clamp(AppSettings::MIN_CELL_WIDTH, AppSettings::MAX_CELL_WIDTH)
    } else {
        1.0
    };
    settings.terminal_padding_px = if settings.terminal_padding_px.is_finite() {
        settings
            .terminal_padding_px
            .clamp(0.0, AppSettings::MAX_TERMINAL_PADDING)
    } else {
        8.0
    };
    settings.scrollback_lines = settings.scrollback_lines.clamp(100, 500_000);
    settings.session_history.command_max_count =
        settings.session_history.command_max_count.clamp(1, 50_000);
    settings.session_history.command_retention_days =
        settings.session_history.command_retention_days.min(3650);
    settings.session_history.recording_retention_days =
        settings.session_history.recording_retention_days.min(3650);
    settings.session_history.recording_max_mib =
        settings.session_history.recording_max_mib.clamp(64, 65_536);
    settings.cloud_auto_sync.interval_secs =
        settings.cloud_auto_sync.interval_secs.clamp(60, 86_400);
    let mut cloud_migrated = false;
    if let Some(mut legacy) = settings.cloud_destination.take() {
        cloud_migrated = true;
        if settings.cloud_destinations.is_empty() {
            legacy.auto_sync = settings.cloud_auto_sync.clone();
            settings.cloud_destinations.push(legacy);
        } else if !settings
            .cloud_destinations
            .iter()
            .any(|d| d.id == legacy.id)
        {
            legacy.auto_sync = settings.cloud_auto_sync.clone();
            settings.cloud_destinations.push(legacy);
        }
    }
    let mut seen_cloud_ids = std::collections::HashSet::new();
    let before_len = settings.cloud_destinations.len();
    settings.cloud_destinations.retain_mut(|dest| {
        if !seen_cloud_ids.insert(dest.id) {
            return false;
        }
        dest.name = dest.name.trim().to_owned();
        dest.auto_sync.interval_secs = dest.auto_sync.interval_secs.clamp(60, 86_400);
        true
    });
    if settings.cloud_destinations.len() != before_len {
        cloud_migrated = true;
    }
    settings.ssh_defaults.sftp_max_concurrent_uploads =
        settings.ssh_defaults.clamped_max_concurrent_uploads();
    settings.rdp_defaults.sanitize();
    if !settings.update_auto_check {
        settings.update_auto_download = false;
    }
    settings.plugin_github_mirror = settings
        .plugin_github_mirror
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    highlight_rules_migrated || cloud_migrated
}

impl SettingsStore {
    /// Load settings from `path`, or initialize defaults if missing.
    ///
    /// If `path` exists but contains malformed JSON, backs it up to `<path>.bak`
    /// and recovers cleanly with defaults.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
        let path = path.into();
        let mut highlight_rules_migrated = false;
        let loaded = match std::fs::metadata(&path) {
            Ok(meta) if meta.len() > MAX_SETTINGS_BYTES => {
                let mut bak = path.clone().into_os_string();
                bak.push(".bak");
                let _ = std::fs::rename(&path, PathBuf::from(bak));
                AppSettings::default()
            }
            Ok(_) => match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<AppSettings>(&raw) {
                    Ok(mut parsed) => {
                        highlight_rules_migrated = sanitize_settings(&mut parsed);
                        parsed
                    }
                    Err(_) => {
                        let mut bak = path.clone().into_os_string();
                        bak.push(".bak");
                        let _ = std::fs::rename(&path, PathBuf::from(bak));
                        AppSettings::default()
                    }
                },
                Err(_) => AppSettings::default(),
            },
            Err(_) => AppSettings::default(),
        };

        let (events_tx, _) = broadcast::channel(64);
        let store = Self {
            path,
            state: RwLock::new(Arc::new(loaded)),
            persist_lock: Mutex::new(()),
            events_tx,
        };
        if highlight_rules_migrated {
            // Persist the migration marker immediately so later launches do not
            // replace rules the user adds after upgrading.
            let _ = store.save_now();
        }
        store
    }

    /// Open the default user settings file (`default_settings_path()`).
    pub fn load_or_default() -> Self {
        Self::open(default_settings_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return a cheap `Arc` snapshot of current settings.
    pub fn snapshot(&self) -> Arc<AppSettings> {
        Arc::clone(&self.state.read())
    }

    /// Subscribe to reactive settings changes for cross-window synchronization.
    pub fn subscribe(&self) -> broadcast::Receiver<SettingsEvent> {
        self.events_tx.subscribe()
    }

    /// Persist candidate settings atomically, then publish and broadcast `SettingsEvent::Updated`.
    pub fn update<F>(&self, f: F) -> CoreResult<Arc<AppSettings>>
    where
        F: FnOnce(&mut AppSettings),
    {
        // Serialize persistence and publication with other updates and explicit flushes.
        let _persist_guard = self.persist_lock.lock();
        let mut cloned = (*self.snapshot()).clone();
        f(&mut cloned);
        cloned.hosts_telemetry = HostsTelemetrySettings::default();
        let _ = sanitize_settings(&mut cloned);
        let next = Arc::new(cloned);

        self.write_atomic(&next)?;
        *self.state.write() = Arc::clone(&next);
        let _ = self
            .events_tx
            .send(SettingsEvent::Updated(Arc::clone(&next)));
        Ok(next)
    }

    /// Reset all settings back to factory defaults, persist, and broadcast.
    pub fn reset_defaults(&self) -> CoreResult<Arc<AppSettings>> {
        self.update(|s| {
            *s = AppSettings::default();
        })
    }

    /// Explicitly flush the current in-memory snapshot to disk atomically.
    pub fn save_now(&self) -> CoreResult<()> {
        let _persist_guard = self.persist_lock.lock();
        self.write_atomic(&self.snapshot())
    }

    /// Write the supplied snapshot while the caller holds `persist_lock`.
    fn write_atomic(&self, settings: &AppSettings) -> CoreResult<()> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Settings(format!("create settings dir failed: {e}")))?;
        }

        let json = serde_json::to_string_pretty(settings)
            .map_err(|e| CoreError::Settings(format!("serialize settings failed: {e}")))?;

        let mut tmp_os = self.path.clone().into_os_string();
        tmp_os.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let tmp_path = PathBuf::from(tmp_os);

        let write_result = (|| -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Settings(format!(
                "write temp settings failed: {e}"
            )));
        }

        if let Err(e) = std::fs::rename(&tmp_path, &self.path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Settings(format!(
                "rename settings file failed: {e}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_preferences_require_recording_notice_and_keep_host_overrides_independent() {
        let mut settings = super::SessionHistorySettings::default();
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        assert!(!settings.save_commands && !settings.auto_record);
        assert!(!settings.auto_record_host(Some(a)));
        settings
            .host_recording
            .insert(a, super::AutoRecordingPreference::On);
        assert!(!settings.auto_record_host(Some(a)));
        settings.recording_notice_accepted = true;
        assert!(settings.auto_record_host(Some(a)));
        assert!(!settings.auto_record_host(Some(b)));
        settings.auto_record = true;
        settings
            .host_recording
            .insert(b, super::AutoRecordingPreference::Off);
        assert!(!settings.auto_record_host(Some(b)));
        assert!(settings.auto_record_host(Some(a)));
        assert_eq!(settings.retention().max_events_per_scope, 5000);
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn update_preferences_default_to_automatic_and_preserve_explicit_choices() {
        let migrated: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(migrated.update_auto_check && migrated.update_auto_download);
        let opted_out: AppSettings =
            serde_json::from_str(r#"{"update_auto_check":false,"update_auto_download":false}"#)
                .unwrap();
        assert!(!opted_out.update_auto_check && !opted_out.update_auto_download);

        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"update_auto_check":false,"update_auto_download":true}"#,
        )
        .unwrap();
        let store = SettingsStore::open(&path);
        assert!(!store.snapshot().update_auto_check);
        assert!(!store.snapshot().update_auto_download);
        store
            .update(|settings| settings.update_auto_check = true)
            .unwrap();
        assert!(!store.snapshot().update_auto_download);
        store
            .update(|settings| settings.update_auto_download = true)
            .unwrap();
        assert!(store.snapshot().update_auto_download);
        store
            .update(|settings| settings.update_auto_check = false)
            .unwrap();
        assert!(!store.snapshot().update_auto_download);
    }

    #[test]
    fn close_to_tray_preference_migrates_persists_and_resets() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"font_size":16.5}"#).unwrap();
        let store = SettingsStore::open(&path);
        assert!(!store.snapshot().minimize_to_tray_on_close);
        let mut events = store.subscribe();
        store
            .update(|settings| settings.minimize_to_tray_on_close = true)
            .unwrap();
        let SettingsEvent::Updated(updated) = events.try_recv().unwrap();
        assert!(updated.minimize_to_tray_on_close);
        let reloaded = SettingsStore::open(&path);
        assert!(reloaded.snapshot().minimize_to_tray_on_close);
        assert_eq!(reloaded.snapshot().font_size, 16.5);
        reloaded
            .update(|settings| settings.minimize_to_tray_on_close = false)
            .unwrap();
        assert!(
            !SettingsStore::open(&path)
                .snapshot()
                .minimize_to_tray_on_close
        );
        reloaded
            .update(|settings| settings.minimize_to_tray_on_close = true)
            .unwrap();
        reloaded.reset_defaults().unwrap();
        assert!(
            !SettingsStore::open(&path)
                .snapshot()
                .minimize_to_tray_on_close
        );
    }

    #[test]
    fn typography_old_settings_and_invalid_values_remain_usable_after_reload() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"font_family":"Menlo","font_size":16.5}"#).unwrap();
        let store = SettingsStore::open(&path);
        assert_eq!(store.snapshot().cell_width_multiplier, 1.0);
        assert_eq!(store.snapshot().font_family, "Menlo");
        store
            .update(|settings| {
                settings.font_size = f32::NAN;
                settings.line_height_multiplier = f32::INFINITY;
                settings.cell_width_multiplier = f32::NEG_INFINITY;
                settings.terminal_padding_px = f32::NAN;
            })
            .unwrap();
        let reloaded = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded.font_size, AppSettings::DEFAULT_FONT_SIZE);
        assert_eq!(
            reloaded.line_height_multiplier,
            AppSettings::DEFAULT_LINE_HEIGHT
        );
        assert_eq!(reloaded.cell_width_multiplier, 1.0);
        assert_eq!(reloaded.terminal_padding_px, 8.0);
        store
            .update(|settings| {
                settings.cell_width_multiplier = 9.0;
                settings.line_height_multiplier = 0.5;
                settings.terminal_padding_px = 64.0;
            })
            .unwrap();
        let reloaded = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded.cell_width_multiplier, AppSettings::MAX_CELL_WIDTH);
        assert_eq!(
            reloaded.line_height_multiplier,
            AppSettings::MIN_LINE_HEIGHT
        );
        assert_eq!(
            reloaded.terminal_padding_px,
            AppSettings::MAX_TERMINAL_PADDING
        );
    }

    #[test]
    fn typography_reset_preserves_other_terminal_and_application_preferences() {
        let mut settings = AppSettings {
            font_family: "Custom font".into(),
            font_size: 24.0,
            line_height_multiplier: 1.8,
            cell_width_multiplier: 1.3,
            terminal_padding_px: 22.0,
            font_ligatures: false,
            language: AppLanguage::En,
            cursor_style: TerminalCursorStyle::Beam,
            terminal_timestamps: true,
            scrollback_lines: 50_000,
            default_shell: "/bin/bash".into(),
            ..AppSettings::default()
        };
        settings.reset_terminal_typography();
        assert_eq!(settings.font_family, AppSettings::default().font_family);
        assert_eq!(settings.font_size, AppSettings::DEFAULT_FONT_SIZE);
        assert_eq!(settings.cell_width_multiplier, 1.0);
        assert!(settings.font_ligatures);
        assert_eq!(settings.language, AppLanguage::En);
        assert_eq!(settings.cursor_style, TerminalCursorStyle::Beam);
        assert!(settings.terminal_timestamps);
        assert_eq!(settings.scrollback_lines, 50_000);
        assert_eq!(settings.default_shell, "/bin/bash");
    }

    #[test]
    fn failed_settings_write_preserves_snapshot_and_emits_no_event() {
        let dir = tempdir().unwrap();
        let parent = dir.path().join("config");
        let path = parent.join("settings.json");
        let store = SettingsStore::open(&path);
        store
            .update(|s| {
                s.font_size = 15.0;
                s.copy_on_select = true;
            })
            .unwrap();
        let before = store.snapshot();
        let mut rx = store.subscribe();

        // A file in place of the parent directory prevents writes even with elevated privileges.
        let saved_parent = dir.path().join("saved-config");
        std::fs::rename(&parent, &saved_parent).unwrap();
        std::fs::write(&parent, b"not a directory").unwrap();
        let result = store.update(|s| {
            s.font_size = 18.0;
            s.copy_on_select = false;
        });
        assert!(result.is_err());
        let after = store.snapshot();
        assert!(Arc::ptr_eq(&before, &after));
        assert_eq!(*after, *before);
        assert!(matches!(
            rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        std::fs::remove_file(&parent).unwrap();
        std::fs::rename(&saved_parent, &parent).unwrap();
        store.save_now().unwrap();
        assert_eq!(*SettingsStore::open(&path).snapshot(), *before);
        assert!(matches!(
            rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn accent_color_and_cloud_auto_sync_persist_and_sanitize() {
        let dir =
            std::env::temp_dir().join(format!("pipit-settings-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let store = SettingsStore::open(&path);
        store
            .update(|s| {
                s.accent_color = Some(RgbColor::from_hex(0x6EE7D0));
                s.cloud_auto_sync.enabled = true;
                s.cloud_auto_sync.interval_secs = 5; // below min 60s -> sanitized
            })
            .unwrap();
        let reloaded = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded.accent_color, Some(RgbColor::from_hex(0x6EE7D0)));
        assert!(reloaded.cloud_auto_sync.enabled);
        assert_eq!(reloaded.cloud_auto_sync.interval_secs, 60);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_single_cloud_destination_migrates_to_list_and_sanitizes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let id = uuid::Uuid::new_v4();
        let legacy_json = serde_json::json!({
            "cloud_destination": {
                "id": id,
                "provider": "WebDav",
                "endpoint": "https://dav.example.com/pipit",
                "filename": "vault.pipit",
                "username": "alice",
                "branch": "",
                "region": "us-east-1",
                "bucket": ""
            },
            "cloud_auto_sync": {
                "enabled": true,
                "interval_secs": 15
            }
        });
        std::fs::write(&path, serde_json::to_string(&legacy_json).unwrap()).unwrap();

        let store = SettingsStore::open(&path);
        let loaded = store.snapshot();
        assert!(loaded.cloud_destination.is_none());
        assert_eq!(loaded.cloud_destinations.len(), 1);
        let dest = &loaded.cloud_destinations[0];
        assert_eq!(dest.id, id);
        assert!(dest.enabled);
        assert!(dest.auto_sync.enabled);
        assert_eq!(dest.auto_sync.interval_secs, 60);

        // Migration should have persisted `cloud_destinations` and removed legacy key.
        let disk_raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(disk_raw.get("cloud_destination").is_none());
        assert_eq!(disk_raw["cloud_destinations"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn hosts_telemetry_loads_and_saves_as_all_enabled() {
        let enabled = HostsTelemetrySettings {
            enabled: true,
            show_rtt: true,
            show_cpu: true,
            show_memory: true,
            show_disk: true,
            show_load: true,
            show_network: true,
            show_accelerators: true,
        };
        assert_eq!(AppSettings::default().hosts_telemetry, enabled);
        assert_eq!(
            serde_json::from_str::<AppSettings>(r#"{"font_size":15}"#)
                .unwrap()
                .hosts_telemetry,
            enabled
        );

        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for telemetry in [
            serde_json::json!({ "show_cpu": false, "show_network": true }),
            serde_json::json!({
                "enabled": false,
                "show_rtt": false,
                "show_cpu": false,
                "show_memory": false,
                "show_disk": false,
                "show_load": false,
                "show_network": false,
                "show_accelerators": false
            }),
        ] {
            let mut legacy = AppSettings::default();
            legacy.hosts_view_mode = HostsViewMode::CompactList;
            legacy.dark_theme_id = "custom".into();
            legacy.remote_monitoring.metrics_secs = 19;
            let mut json = serde_json::to_value(&legacy).unwrap();
            json["hosts_telemetry"] = telemetry;
            std::fs::write(&path, json.to_string()).unwrap();

            let store = SettingsStore::open(&path);
            assert_eq!(*store.snapshot(), legacy);
            store.save_now().unwrap();
            let saved: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(
                saved["hosts_telemetry"],
                serde_json::to_value(enabled).unwrap()
            );
            assert_eq!(*SettingsStore::open(&path).snapshot(), legacy);
        }
    }

    #[test]
    fn settings_store_round_trip_and_broadcast() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");

        let store = SettingsStore::open(&path);
        let mut rx1 = store.subscribe();
        let mut rx2 = store.subscribe();

        store
            .update(|s| {
                s.font_size = 15.0;
                s.sidebar_mode = SidebarMode::IconRail;
                s.copy_on_select = true;
                s.dark_theme_id = "tokyo-night".to_string();
                s.webdav_sync.endpoint_url = "https://dav.example.com/pipit".to_string();
                s.webdav_sync.username = "alice".to_string();
            })
            .unwrap();

        let SettingsEvent::Updated(ev1) = rx1.try_recv().unwrap();
        let SettingsEvent::Updated(ev2) = rx2.try_recv().unwrap();
        assert_eq!(ev1.dark_theme_id, "tokyo-night");
        assert_eq!(ev2.font_size, 15.0);

        // Reload from disk in a fresh store instance.
        let reloaded = SettingsStore::open(&path);
        let snap = reloaded.snapshot();
        assert_eq!(snap.font_size, 15.0);
        assert_eq!(snap.sidebar_mode, SidebarMode::IconRail);
        assert!(snap.copy_on_select);
        assert_eq!(snap.dark_theme_id, "tokyo-night");
        assert_eq!(snap.webdav_sync.username, "alice");

        // Ensure no password field is serialized into settings.json.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("password"));
    }

    #[test]
    fn legacy_highlight_rules_are_replaced_and_later_edits_survive_reload() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut legacy_rules = HighlightRuleSet::default_logs_and_ops().rules;
        legacy_rules.truncate(4);
        legacy_rules.push(HighlightRule {
            id: uuid::Uuid::new_v4(),
            name: "User Custom Rule".to_string(),
            pattern: "CUSTOM_TOKEN".to_string(),
            fg: Some(RgbColor::from_hex(0x123456)),
            bg: None,
            bold: true,
            underline: false,
            enabled: true,
        });

        let mut legacy_json = serde_json::to_value(AppSettings::default()).unwrap();
        legacy_json["font_size"] = serde_json::json!(18.5);
        legacy_json["highlighting"]["enabled"] = serde_json::json!(false);
        legacy_json["highlighting"]["rules"] = serde_json::to_value(legacy_rules).unwrap();
        legacy_json["highlighting"]["rules_version"] = serde_json::json!(1);
        std::fs::write(&path, serde_json::to_vec_pretty(&legacy_json).unwrap()).unwrap();

        let store = SettingsStore::open(&path);
        let migrated = store.snapshot();
        assert_eq!(migrated.font_size, 18.5);
        assert!(!migrated.highlighting.enabled);
        assert_eq!(
            migrated.highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        let expanded_len = HighlightRuleSet::default_logs_and_ops().rules.len();
        assert_eq!(migrated.highlighting.rules.len(), expanded_len);
        assert!(
            migrated
                .highlighting
                .rules
                .iter()
                .all(|rule| rule.name != "User Custom Rule")
        );

        let persisted: AppSettings =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            persisted.highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        assert_eq!(persisted.highlighting.rules.len(), expanded_len);

        let post_migration_rule = HighlightRule {
            id: uuid::Uuid::new_v4(),
            name: "Post Upgrade Custom Rule".to_string(),
            pattern: "AFTER_UPGRADE".to_string(),
            fg: Some(RgbColor::from_hex(0x654321)),
            bg: None,
            bold: true,
            underline: false,
            enabled: true,
        };
        store
            .update(|settings| {
                settings
                    .highlighting
                    .rules
                    .push(post_migration_rule.clone());
            })
            .unwrap();
        let reloaded = SettingsStore::open(&path);
        assert_eq!(
            reloaded.snapshot().highlighting.rules.len(),
            expanded_len + 1
        );
        assert_eq!(
            reloaded.snapshot().highlighting.rules.last(),
            Some(&post_migration_rule)
        );
    }

    #[test]
    fn unversioned_highlight_settings_are_migrated_to_the_current_preset() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = serde_json::to_value(AppSettings::default()).unwrap();
        settings["highlighting"]["rules"] = serde_json::json!([]);
        settings["highlighting"]
            .as_object_mut()
            .unwrap()
            .remove("rules_version");
        std::fs::write(&path, serde_json::to_vec_pretty(&settings).unwrap()).unwrap();

        let loaded = SettingsStore::open(&path);
        assert_eq!(
            loaded.snapshot().highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        assert_eq!(
            loaded.snapshot().highlighting.rules.len(),
            HighlightRuleSet::default_logs_and_ops().rules.len()
        );
    }

    #[test]
    fn previous_builtin_palette_updates_without_replacing_user_modified_rules() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let previous_rules = previous_highlight_rules_v2();

        let mut previous_defaults = serde_json::to_value(AppSettings::default()).unwrap();
        previous_defaults["highlighting"]["rules_version"] = serde_json::json!(2);
        previous_defaults["highlighting"]["rules"] =
            serde_json::to_value(previous_rules.clone()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&previous_defaults).unwrap(),
        )
        .unwrap();

        let migrated = SettingsStore::open(&path);
        assert_eq!(
            migrated.snapshot().highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        assert_eq!(
            migrated.snapshot().highlighting.rules[0].fg,
            Some(RgbColor::from_hex(0xC00057))
        );

        let custom_path = dir.path().join("custom-settings.json");
        let mut customized = serde_json::to_value(AppSettings::default()).unwrap();
        customized["highlighting"]["rules_version"] = serde_json::json!(2);
        let mut custom_rules = previous_rules;
        custom_rules[0].fg = Some(RgbColor::from_hex(0x123456));
        custom_rules.push(HighlightRule {
            id: uuid::Uuid::new_v4(),
            name: "User Custom Rule".to_string(),
            pattern: "CUSTOM_TOKEN".to_string(),
            fg: Some(RgbColor::from_hex(0x654321)),
            bg: None,
            bold: true,
            underline: false,
            enabled: true,
        });
        customized["highlighting"]["rules"] = serde_json::to_value(&custom_rules).unwrap();
        std::fs::write(
            &custom_path,
            serde_json::to_vec_pretty(&customized).unwrap(),
        )
        .unwrap();

        let custom_store = SettingsStore::open(&custom_path);
        custom_rules[7].pattern = NETWORK_ADDRESS_PATTERN.to_string();
        assert_eq!(
            custom_store.snapshot().highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        assert_eq!(custom_store.snapshot().highlighting.rules, custom_rules);
    }

    #[test]
    fn previous_log_level_palette_updates_without_replacing_customized_rules() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings-v3.json");
        let previous_rules = previous_highlight_rules_v3();

        let mut previous_defaults = serde_json::to_value(AppSettings::default()).unwrap();
        previous_defaults["highlighting"]["rules_version"] = serde_json::json!(3);
        previous_defaults["highlighting"]["rules"] =
            serde_json::to_value(previous_rules.clone()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&previous_defaults).unwrap(),
        )
        .unwrap();

        let migrated = SettingsStore::open(&path);
        assert_eq!(
            migrated.snapshot().highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        assert_eq!(
            migrated.snapshot().highlighting.rules[3].fg,
            Some(RgbColor::from_hex(0x91B800))
        );

        let custom_path = dir.path().join("custom-settings-v3.json");
        let mut customized = serde_json::to_value(AppSettings::default()).unwrap();
        customized["highlighting"]["rules_version"] = serde_json::json!(3);
        let mut custom_rules = previous_rules;
        custom_rules[3].fg = Some(RgbColor::from_hex(0xC6C0B6));
        custom_rules[3].enabled = false;
        custom_rules.push(HighlightRule {
            id: uuid::Uuid::new_v4(),
            name: "User Custom Rule".to_string(),
            pattern: "CUSTOM_TOKEN".to_string(),
            fg: Some(RgbColor::from_hex(0x654321)),
            bg: None,
            bold: true,
            underline: false,
            enabled: true,
        });
        customized["highlighting"]["rules"] = serde_json::to_value(&custom_rules).unwrap();
        std::fs::write(
            &custom_path,
            serde_json::to_vec_pretty(&customized).unwrap(),
        )
        .unwrap();

        let custom_store = SettingsStore::open(&custom_path);
        custom_rules[7].pattern = NETWORK_ADDRESS_PATTERN.to_string();
        assert_eq!(
            custom_store.snapshot().highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        assert_eq!(custom_store.snapshot().highlighting.rules, custom_rules);
    }

    #[test]
    fn selected_log_level_color_migrates_only_untouched_v4_defaults() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings-v4.json");
        let previous_rules = previous_highlight_rules_v4();
        let mut settings = AppSettings::default();
        settings.highlighting.rules_version = 4;
        settings.highlighting.rules = previous_rules.clone();
        std::fs::write(&path, serde_json::to_vec_pretty(&settings).unwrap()).unwrap();

        let store = SettingsStore::open(&path);
        assert_eq!(
            store.snapshot().highlighting.rules[3].fg,
            Some(RgbColor::from_hex(0x91B800))
        );
        assert_eq!(
            store.snapshot().highlighting.rules_version,
            CURRENT_HIGHLIGHT_RULES_VERSION
        );
        let migrated = store.snapshot().highlighting.rules.clone();
        assert_eq!(
            SettingsStore::open(&path).snapshot().highlighting.rules,
            migrated
        );

        // Every editable field (and list order) counts as a customization.
        for field in 0..9 {
            let mut custom_rules = previous_rules.clone();
            match field {
                0 => custom_rules[3].name = "My log levels".into(),
                1 => custom_rules[3].pattern = "NOTICE".into(),
                2 => custom_rules[3].fg = Some(RgbColor::from_hex(0x123456)),
                3 => custom_rules[3].bg = Some(RgbColor::from_hex(0x101820)),
                4 => custom_rules[3].bold = true,
                5 => custom_rules[3].underline = true,
                6 => custom_rules[3].enabled = false,
                7 => custom_rules.swap(0, 3),
                _ => custom_rules.clear(),
            }
            settings.highlighting.rules = custom_rules.clone();
            std::fs::write(&path, serde_json::to_vec_pretty(&settings).unwrap()).unwrap();
            let customized = SettingsStore::open(&path);
            if let Some(rule) = custom_rules.get_mut(7) {
                rule.pattern = NETWORK_ADDRESS_PATTERN.to_string();
            }
            assert_eq!(customized.snapshot().highlighting.rules, custom_rules);
            assert_eq!(
                customized.snapshot().highlighting.rules_version,
                CURRENT_HIGHLIGHT_RULES_VERSION
            );
            assert_eq!(
                SettingsStore::open(&path).snapshot().highlighting.rules,
                custom_rules
            );
        }
    }

    #[test]
    fn network_path_boundary_migrates_existing_patterns_and_preserves_customizations() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("settings-v5.json");
        let mut settings = AppSettings::default();
        settings.highlighting.rules_version = 5;
        settings.highlighting.enabled = false;
        settings.highlighting.rules = previous_highlight_rules_v5();
        settings.highlighting.rules[7].fg = Some(RgbColor::from_hex(0x123456));
        settings.highlighting.rules[7].name = "My addresses".into();
        settings.highlighting.rules[7].enabled = false;
        let mut custom_rule = settings.highlighting.rules[7].clone();
        custom_rule.id = uuid::Uuid::new_v4();
        custom_rule.pattern = "CUSTOM_ADDRESS".into();
        settings.highlighting.rules.insert(0, custom_rule);
        std::fs::write(&path, serde_json::to_vec_pretty(&settings).unwrap()).unwrap();

        let migrated = SettingsStore::open(&path).snapshot();
        let mut expected = settings.highlighting;
        expected.rules_version = CURRENT_HIGHLIGHT_RULES_VERSION;
        expected.rules[8].pattern = NETWORK_ADDRESS_PATTERN.to_string();
        assert_eq!(migrated.highlighting, expected);
        assert_eq!(SettingsStore::open(&path).snapshot().highlighting, expected);
    }

    #[test]
    fn legacy_vault_settings_load_and_reduce_motion_round_trips() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"vault_security":{"auto_lock_minutes":7,"keychain_unlock_enabled":true}}"#,
        )
        .unwrap();

        let store = SettingsStore::open(&path);
        assert!(store.snapshot().vault_security.workspace_lock_enabled);
        assert_eq!(store.snapshot().vault_security.auto_lock_minutes, 7);
        assert!(!store.snapshot().reduce_motion);
        store
            .update(|settings| {
                settings.reduce_motion = true;
                settings.vault_security.workspace_lock_enabled = false;
            })
            .unwrap();

        let reloaded = SettingsStore::open(&path).snapshot();
        assert!(!reloaded.vault_security.workspace_lock_enabled);
        assert_eq!(reloaded.vault_security.auto_lock_minutes, 7);
        assert!(reloaded.reduce_motion);
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("keychain_unlock_enabled")
        );
    }

    #[test]
    fn legacy_vault_enabled_toggle_maps_to_workspace_lock() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"vault_security":{"enabled":false,"auto_lock_minutes":15}}"#,
        )
        .unwrap();
        let settings = SettingsStore::open(&path);
        assert!(!settings.snapshot().vault_security.workspace_lock_enabled);
    }

    #[test]
    fn settings_store_recovers_partial_and_corrupt_json() {
        let dir = tempdir().unwrap();
        let partial_path = dir.path().join("partial.json");
        std::fs::write(
            &partial_path,
            r#"{"font_size":16.5,"ssh_defaults":{"discover_openssh_config":true,"default_username":"deploy"}}"#,
        )
        .unwrap();

        let partial_store = SettingsStore::open(&partial_path);
        let snap = partial_store.snapshot();
        assert_eq!(snap.font_size, 16.5);
        assert_eq!(snap.font_family, "JetBrains Mono");
        assert!(snap.multiline_paste_guard);
        assert_eq!(snap.middle_click_action, MiddleClickAction::Paste);
        assert_eq!(snap.right_click_action, RightClickAction::ContextMenu);

        let corrupt_path = dir.path().join("corrupt.json");
        std::fs::write(&corrupt_path, "{ not valid json !!!").unwrap();
        let corrupt_store = SettingsStore::open(&corrupt_path);
        assert_eq!(
            corrupt_store.snapshot().font_size,
            AppSettings::DEFAULT_FONT_SIZE
        );
        assert!(dir.path().join("corrupt.json.bak").exists());
    }

    #[test]
    fn app_language_resolution_and_persistence() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("lang_settings.json");
        let store = SettingsStore::open(&path);
        assert_eq!(store.snapshot().language, AppLanguage::System);

        store.update(|s| s.language = AppLanguage::ZhCn).unwrap();
        let reloaded = SettingsStore::open(&path);
        assert_eq!(reloaded.snapshot().language, AppLanguage::ZhCn);
        assert_eq!(
            reloaded.snapshot().language.resolve(),
            ResolvedLanguage::ZhCn
        );
        assert_eq!(ResolvedLanguage::ZhCn.gpui_locale(), "zh-CN");
        assert_eq!(AppLanguage::En.resolve().gpui_locale(), "en");
    }

    #[test]
    fn apple_native_layout_defaults_and_legacy_deserialization() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("layout_settings.json");

        // Fresh defaults match Apple-native redesign spec.
        let store = SettingsStore::open(&path);
        let snap = store.snapshot();
        assert_eq!(snap.hosts_view_mode, HostsViewMode::CardGrid);
        assert_eq!(snap.sidebar_mode, SidebarMode::IconRail);
        assert!(snap.auto_open_sftp_on_ssh);
        assert!(snap.show_terminal_status_bar);
        assert_eq!(snap.dark_theme_id, "abyss");
        assert_eq!(snap.light_theme_id, "pipit-light");

        // Round-trip mutation + persistence.
        let mut rx = store.subscribe();
        store
            .update(|s| {
                s.hosts_view_mode = HostsViewMode::CompactList;
                s.auto_open_sftp_on_ssh = false;
                s.show_terminal_status_bar = false;
            })
            .unwrap();
        let SettingsEvent::Updated(ev) = rx.try_recv().unwrap();
        assert_eq!(ev.hosts_view_mode, HostsViewMode::CompactList);
        assert!(!ev.auto_open_sftp_on_ssh);
        assert!(!ev.show_terminal_status_bar);

        let reloaded = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded.hosts_view_mode, HostsViewMode::CompactList);
        assert!(!reloaded.auto_open_sftp_on_ssh);
        assert!(!reloaded.show_terminal_status_bar);

        // Legacy JSON lacking new fields deserializes cleanly with defaults.
        let legacy_path = dir.path().join("legacy.json");
        std::fs::write(
            &legacy_path,
            r#"{"dark_theme_id":"tokyo-night","light_theme_id":"catppuccin-latte"}"#,
        )
        .unwrap();
        let legacy = SettingsStore::open(&legacy_path).snapshot();
        assert_eq!(legacy.hosts_view_mode, HostsViewMode::CardGrid);
        assert!(legacy.auto_open_sftp_on_ssh);
        assert!(legacy.show_terminal_status_bar);
    }

    #[test]
    fn sftp_upload_concurrency_and_archive_mode_defaults_clamp_and_legacy() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("sftp_transfer_settings.json");

        let store = SettingsStore::open(&path);
        let snap = store.snapshot();
        assert_eq!(snap.ssh_defaults.sftp_max_concurrent_uploads, 3);
        assert_eq!(
            snap.ssh_defaults.sftp_directory_archive_mode,
            DirectoryArchiveMode::Auto
        );

        // Update + persist round-trip + clamping upper bound.
        store
            .update(|s| {
                s.ssh_defaults.sftp_max_concurrent_uploads = 99;
                s.ssh_defaults.sftp_directory_archive_mode = DirectoryArchiveMode::Always;
            })
            .unwrap();
        let reloaded = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded.ssh_defaults.sftp_max_concurrent_uploads, 8);
        assert_eq!(
            reloaded.ssh_defaults.sftp_directory_archive_mode,
            DirectoryArchiveMode::Always
        );

        // Clamping lower bound (0 -> 1) and Never mode.
        store
            .update(|s| {
                s.ssh_defaults.sftp_max_concurrent_uploads = 0;
                s.ssh_defaults.sftp_directory_archive_mode = DirectoryArchiveMode::Never;
            })
            .unwrap();
        let reloaded_low = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded_low.ssh_defaults.sftp_max_concurrent_uploads, 1);
        assert_eq!(
            reloaded_low.ssh_defaults.sftp_directory_archive_mode,
            DirectoryArchiveMode::Never
        );

        // Legacy JSON missing new ssh_defaults fields gets safe defaults.
        let legacy_path = dir.path().join("legacy_ssh_defaults.json");
        std::fs::write(
            &legacy_path,
            r#"{"ssh_defaults":{"default_keepalive_secs":45,"sftp_auto_upload_on_save":false}}"#,
        )
        .unwrap();
        let legacy = SettingsStore::open(&legacy_path).snapshot();
        assert_eq!(legacy.ssh_defaults.default_keepalive_secs, 45);
        assert!(!legacy.ssh_defaults.sftp_auto_upload_on_save);
        assert_eq!(legacy.ssh_defaults.sftp_max_concurrent_uploads, 3);
        assert_eq!(
            legacy.ssh_defaults.sftp_directory_archive_mode,
            DirectoryArchiveMode::Auto
        );
    }

    #[test]
    fn system_language_prefers_native_display_language_over_terminal_locale() {
        for locale in ["C.UTF-8", "en_US.UTF-8", "zh_CN.UTF-8"] {
            for language in [ResolvedLanguage::En, ResolvedLanguage::ZhCn] {
                assert_eq!(
                    resolve_system_language(Some(language), [locale.to_string()]),
                    language,
                    "{locale}"
                );
            }
        }
    }

    #[test]
    fn system_language_falls_back_to_ordered_environment_locales() {
        for (locales, expected) in [
            (vec!["C.UTF-8", "zh_CN.UTF-8"], ResolvedLanguage::ZhCn),
            (vec!["", "POSIX", " ZH_CN.UTF-8 "], ResolvedLanguage::ZhCn),
            (vec!["en_US.UTF-8", "zh_CN.UTF-8"], ResolvedLanguage::En),
            (vec!["zh_CN.UTF-8", "en_US.UTF-8"], ResolvedLanguage::ZhCn),
            (vec!["C", "POSIX", "C.UTF-8"], ResolvedLanguage::En),
            (vec![], ResolvedLanguage::En),
        ] {
            assert_eq!(
                resolve_system_language(None, locales.into_iter().map(str::to_string)),
                expected
            );
        }
    }

    #[test]
    fn apple_languages_uses_first_preferred_language() {
        for (text, expected) in [
            ("(\n    \"zh-Hans-CN\"\n)\n", Some(ResolvedLanguage::ZhCn)),
            (
                "(\n    \"en-US\",\n    \"zh-Hans-CN\"\n)\n",
                Some(ResolvedLanguage::En),
            ),
            (
                "(\n    \"zh-Hant-TW\",\n    en\n)\n",
                Some(ResolvedLanguage::ZhCn),
            ),
            ("(\n    ja,\n    en\n)\n", Some(ResolvedLanguage::En)),
            ("(\n)\n", None),
            ("", None),
        ] {
            assert_eq!(resolved_language_from_apple_languages(text), expected);
        }
    }

    #[test]
    fn win32_lang_id_maps_chinese_and_non_chinese() {
        assert_eq!(
            resolved_language_from_win32_lang_id(0x0804),
            ResolvedLanguage::ZhCn
        ); // zh-CN
        assert_eq!(
            resolved_language_from_win32_lang_id(0x0404),
            ResolvedLanguage::ZhCn
        ); // zh-TW
        assert_eq!(
            resolved_language_from_win32_lang_id(0x0409),
            ResolvedLanguage::En
        ); // en-US
        assert_eq!(
            resolved_language_from_win32_lang_id(0x0411),
            ResolvedLanguage::En
        ); // ja-JP
    }

    #[test]
    fn plugin_github_mirror_defaults_none_persists_and_sanitizes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("plugin_mirror_settings.json");

        // Legacy JSON without field defaults to None.
        std::fs::write(&path, r#"{"font_size":14.0}"#).unwrap();
        let store = SettingsStore::open(&path);
        assert_eq!(store.snapshot().plugin_github_mirror, None);

        // Persist valid mirror URL with surrounding whitespace trimmed.
        store
            .update(|s| s.plugin_github_mirror = Some("  https://gh-proxy.com/  ".into()))
            .unwrap();
        assert_eq!(
            SettingsStore::open(&path)
                .snapshot()
                .plugin_github_mirror
                .as_deref(),
            Some("https://gh-proxy.com/")
        );

        // Whitespace-only sanitizes to None.
        store
            .update(|s| s.plugin_github_mirror = Some("   ".into()))
            .unwrap();
        assert_eq!(
            SettingsStore::open(&path).snapshot().plugin_github_mirror,
            None
        );

        // Reset restores None.
        store
            .update(|s| {
                s.plugin_github_mirror = Some("https://mirror.example/registry.json".into())
            })
            .unwrap();
        store.reset_defaults().unwrap();
        assert_eq!(
            SettingsStore::open(&path).snapshot().plugin_github_mirror,
            None
        );
    }

    #[test]
    fn ui_appearance_settings_persist_sanitize_and_default_cleanly() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("appearance.json");
        std::fs::write(&path, r#"{"appearance_mode":"Light"}"#).unwrap();

        let store = SettingsStore::open(&path);
        let initial = store.snapshot();
        assert_eq!(initial.corner_style, CornerStyle::Rounded);
        assert_eq!(initial.ui_font_family, "");
        assert_eq!(initial.ui_font_size, AppSettings::DEFAULT_UI_FONT_SIZE);
        assert_eq!(initial.ui_density, UiDensity::Comfortable);
        assert!((initial.ui_font_scale() - 1.0).abs() < 1e-6);

        store
            .update(|s| {
                s.corner_style = CornerStyle::Sharp;
                s.ui_font_family = "  Inter  ".into();
                s.ui_font_size = 15.26;
                s.ui_density = UiDensity::Compact;
            })
            .unwrap();
        let reloaded = SettingsStore::open(&path).snapshot();
        assert_eq!(reloaded.corner_style, CornerStyle::Sharp);
        assert_eq!(reloaded.ui_font_family, "Inter");
        assert_eq!(reloaded.ui_font_size, 15.5);
        assert_eq!(reloaded.ui_density, UiDensity::Compact);

        store
            .update(|s| {
                s.corner_style = CornerStyle::Subtle;
                s.ui_font_size = f32::NAN;
            })
            .unwrap();
        let sanitized = SettingsStore::open(&path).snapshot();
        assert_eq!(sanitized.corner_style, CornerStyle::Subtle);
        assert_eq!(sanitized.ui_font_size, AppSettings::DEFAULT_UI_FONT_SIZE);

        store
            .update(|s| {
                s.ui_font_size = 99.0;
            })
            .unwrap();
        assert_eq!(store.snapshot().ui_font_size, AppSettings::MAX_UI_FONT_SIZE);

        store
            .update(|s| {
                s.reset_ui_appearance();
            })
            .unwrap();
        let reset = store.snapshot();
        assert_eq!(reset.corner_style, CornerStyle::Rounded);
        assert_eq!(reset.ui_font_family, "");
        assert_eq!(reset.ui_font_size, AppSettings::DEFAULT_UI_FONT_SIZE);
        assert_eq!(reset.ui_density, UiDensity::Comfortable);
    }

    #[test]
    fn rdp_defaults_legacy_load_round_trip_and_limit_clamping() {
        let dir = tempdir().unwrap();

        // Legacy settings JSON without `rdp_defaults` gets factory defaults.
        let legacy_path = dir.path().join("legacy_rdp.json");
        std::fs::write(&legacy_path, r#"{"font_size":14.0}"#).unwrap();
        let legacy = SettingsStore::open(&legacy_path).snapshot();
        assert_eq!(
            legacy.rdp_defaults.default_clipboard_mode,
            RdpClipboardMode::Bidirectional
        );
        assert_eq!(
            legacy.rdp_defaults.default_clipboard_file_transfer,
            RdpClipboardFileMode::Disabled
        );
        assert!(!legacy.rdp_defaults.default_map_cmd_clipboard_shortcuts);
        assert_eq!(legacy.rdp_defaults.max_text_kib, 2_048);
        assert_eq!(legacy.rdp_defaults.max_image_mib, 16);
        assert_eq!(legacy.rdp_defaults.max_file_count, 500);
        assert_eq!(legacy.rdp_defaults.max_file_total_mib, 256);
        assert_eq!(legacy.rdp_defaults.max_type_clipboard_chars, 4_096);

        // Low out-of-range values clamp to minimums on load.
        let low_path = dir.path().join("low_rdp.json");
        std::fs::write(
            &low_path,
            r#"{"rdp_defaults":{"max_text_kib":0,"max_image_mib":0,"max_file_count":0,"max_file_total_mib":0,"max_type_clipboard_chars":0}}"#,
        )
        .unwrap();
        let low = SettingsStore::open(&low_path)
            .snapshot()
            .rdp_defaults
            .clone();
        assert_eq!(low.max_text_kib, RdpDefaultsSettings::MIN_MAX_TEXT_KIB);
        assert_eq!(low.max_image_mib, RdpDefaultsSettings::MIN_MAX_IMAGE_MIB);
        assert_eq!(low.max_file_count, RdpDefaultsSettings::MIN_MAX_FILE_COUNT);
        assert_eq!(
            low.max_file_total_mib,
            RdpDefaultsSettings::MIN_MAX_FILE_TOTAL_MIB
        );
        assert_eq!(
            low.max_type_clipboard_chars,
            RdpDefaultsSettings::MIN_MAX_TYPE_CLIPBOARD_CHARS
        );
        assert_eq!(low.max_text_bytes(), 256 * 1024);
        assert_eq!(low.max_image_bytes(), 1024 * 1024);
        assert_eq!(low.max_file_total_bytes(), 10 * 1024 * 1024);

        // High out-of-range values clamp to maximums on load.
        let high_path = dir.path().join("high_rdp.json");
        std::fs::write(
            &high_path,
            format!(
                r#"{{"rdp_defaults":{{"max_text_kib":{0},"max_image_mib":{0},"max_file_count":{0},"max_file_total_mib":{0},"max_type_clipboard_chars":{0}}}}}"#,
                u32::MAX
            ),
        )
        .unwrap();
        let high = SettingsStore::open(&high_path)
            .snapshot()
            .rdp_defaults
            .clone();
        assert_eq!(high.max_text_kib, RdpDefaultsSettings::MAX_MAX_TEXT_KIB);
        assert_eq!(high.max_image_mib, RdpDefaultsSettings::MAX_MAX_IMAGE_MIB);
        assert_eq!(high.max_file_count, RdpDefaultsSettings::MAX_MAX_FILE_COUNT);
        assert_eq!(
            high.max_file_total_mib,
            RdpDefaultsSettings::MAX_MAX_FILE_TOTAL_MIB
        );
        assert_eq!(
            high.max_type_clipboard_chars,
            RdpDefaultsSettings::MAX_MAX_TYPE_CLIPBOARD_CHARS
        );
        assert_eq!(high.max_text_bytes(), 16 * 1024 * 1024);
        assert_eq!(high.max_image_bytes(), 64 * 1024 * 1024);
        assert_eq!(high.max_file_total_bytes(), 2048 * 1024 * 1024);

        // Persisting valid overrides and resetting defaults.
        let store = SettingsStore::open(&legacy_path);
        store
            .update(|s| {
                s.rdp_defaults.default_clipboard_mode = RdpClipboardMode::LocalToRemoteOnly;
                s.rdp_defaults.default_clipboard_file_transfer =
                    RdpClipboardFileMode::LocalToRemoteOnly;
                s.rdp_defaults.default_map_cmd_clipboard_shortcuts = true;
                s.rdp_defaults.max_file_total_mib = 512;
            })
            .unwrap();
        let reloaded = SettingsStore::open(&legacy_path)
            .snapshot()
            .rdp_defaults
            .clone();
        assert_eq!(
            reloaded.default_clipboard_mode,
            RdpClipboardMode::LocalToRemoteOnly
        );
        assert_eq!(
            reloaded.default_clipboard_file_transfer,
            RdpClipboardFileMode::LocalToRemoteOnly
        );
        assert!(reloaded.default_map_cmd_clipboard_shortcuts);
        assert_eq!(reloaded.max_file_total_mib, 512);

        store.reset_defaults().unwrap();
        assert_eq!(
            SettingsStore::open(&legacy_path).snapshot().rdp_defaults,
            RdpDefaultsSettings::default()
        );
    }
}
