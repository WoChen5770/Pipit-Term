//! Centralized workspace geometry, accent presets and semantic badge colors for PipitTerm.
//!
//! All workspace chrome, Hosts Home Page surfaces, SFTP browser, Right Utility Rail,
//! modals/sheets, and standalone Preferences panes MUST reference these constants
//! rather than ad-hoc magic pixel values or arbitrary hex literals.

use gpui_kit::{Hsla, Pixels, px, rgb};
use pipit_core::{AppSettings, CornerStyle, UiDensity};

// --- Typography Ramp (px) ---
pub const FONT_HERO_PX: f32 = 26.0;
pub const FONT_PAGE_TITLE_PX: f32 = 24.0;
pub const FONT_TITLE_PX: f32 = 18.0;
pub const FONT_SUBTITLE_PX: f32 = 14.0;
pub const FONT_HEADING_PX: f32 = FONT_TITLE_PX;
pub const FONT_BODY_PX: f32 = 13.0;
pub const FONT_ITEM_PX: f32 = 12.0;
pub const FONT_CAPTION_PX: f32 = 12.0;
pub const FONT_MICRO_PX: f32 = 11.0;

pub const PROGRESS_BAR_HEIGHT_PX: f32 = 5.0;
pub const MODAL_WIDTH_SM_PX: f32 = 400.0;
pub const MODAL_WIDTH_MD_PX: f32 = 480.0;
pub const MODAL_WIDTH_LG_PX: f32 = 560.0;

// --- 4-tier Concentric Corner Radii (px) ---
pub const RADIUS_BADGE: f32 = 5.0;
pub const RADIUS_CONTROL: f32 = 8.0;
pub const RADIUS_CARD: f32 = 14.0;
pub const RADIUS_SHEET: f32 = 18.0;

pub const SUBTLE_RADIUS_BADGE: f32 = 2.0;
pub const SUBTLE_RADIUS_CONTROL: f32 = 4.0;
pub const SUBTLE_RADIUS_CARD: f32 = 6.0;
pub const SUBTLE_RADIUS_SHEET: f32 = 8.0;

/// Resolved global UI corner radii, typography scale, and spacing density.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiStyle {
    pub corner_style: CornerStyle,
    pub density: UiDensity,
    pub ui_font_size: f32,
    pub font_scale: f32,
    pub radius_badge: f32,
    pub radius_control: f32,
    pub radius_card: f32,
    pub radius_sheet: f32,
}

impl Default for UiStyle {
    fn default() -> Self {
        Self::new(
            CornerStyle::Rounded,
            UiDensity::Comfortable,
            AppSettings::DEFAULT_UI_FONT_SIZE,
        )
    }
}

impl UiStyle {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self::new(
            settings.corner_style,
            settings.ui_density,
            settings.ui_font_size,
        )
    }

    pub fn new(corner_style: CornerStyle, density: UiDensity, ui_font_size: f32) -> Self {
        let clamped_font = if ui_font_size.is_finite() {
            ui_font_size.clamp(AppSettings::MIN_UI_FONT_SIZE, AppSettings::MAX_UI_FONT_SIZE)
        } else {
            AppSettings::DEFAULT_UI_FONT_SIZE
        };
        let font_scale = clamped_font / AppSettings::DEFAULT_UI_FONT_SIZE;
        let (radius_badge, radius_control, radius_card, radius_sheet) = match corner_style {
            CornerStyle::Sharp => (0.0, 0.0, 0.0, 0.0),
            CornerStyle::Subtle => (
                SUBTLE_RADIUS_BADGE,
                SUBTLE_RADIUS_CONTROL,
                SUBTLE_RADIUS_CARD,
                SUBTLE_RADIUS_SHEET,
            ),
            CornerStyle::Rounded => (RADIUS_BADGE, RADIUS_CONTROL, RADIUS_CARD, RADIUS_SHEET),
        };
        Self {
            corner_style,
            density,
            ui_font_size: clamped_font,
            font_scale,
            radius_badge,
            radius_control,
            radius_card,
            radius_sheet,
        }
    }

    #[inline]
    pub fn is_compact(self) -> bool {
        matches!(self.density, UiDensity::Compact)
    }

    #[inline]
    pub fn radius_badge(self) -> Pixels {
        px(self.radius_badge)
    }

    #[inline]
    pub fn radius_control(self) -> Pixels {
        px(self.radius_control)
    }

    #[inline]
    pub fn radius_control_inner(self) -> Pixels {
        px((self.radius_control - 2.0).max(0.0))
    }

    #[inline]
    pub fn radius_card(self) -> Pixels {
        px(self.radius_card)
    }

    #[inline]
    pub fn radius_sheet(self) -> Pixels {
        px(self.radius_sheet)
    }

    #[inline]
    pub fn radius_pill(self) -> Pixels {
        match self.corner_style {
            CornerStyle::Sharp => px(0.0),
            CornerStyle::Subtle => px(SUBTLE_RADIUS_CONTROL),
            CornerStyle::Rounded => px(9999.0),
        }
    }

    #[inline]
    pub fn radius_indicator(self) -> Pixels {
        match self.corner_style {
            CornerStyle::Sharp => px(0.0),
            CornerStyle::Subtle => px(2.0),
            CornerStyle::Rounded => px(3.0),
        }
    }

    #[inline]
    pub fn font_px(self, base_px: f32) -> Pixels {
        px((base_px * self.font_scale * 2.0).round() / 2.0)
    }

    #[inline]
    pub fn font_micro(self) -> Pixels {
        self.font_px(FONT_MICRO_PX)
    }

    #[inline]
    pub fn font_caption(self) -> Pixels {
        self.font_px(FONT_CAPTION_PX)
    }

    #[inline]
    pub fn font_item(self) -> Pixels {
        self.font_px(FONT_ITEM_PX)
    }

    #[inline]
    pub fn font_body(self) -> Pixels {
        self.font_px(FONT_BODY_PX)
    }

    #[inline]
    pub fn font_subtitle(self) -> Pixels {
        self.font_px(FONT_SUBTITLE_PX)
    }

    #[inline]
    pub fn font_title(self) -> Pixels {
        self.font_px(FONT_TITLE_PX)
    }

    #[inline]
    pub fn font_page_title(self) -> Pixels {
        self.font_px(FONT_PAGE_TITLE_PX)
    }

    #[inline]
    pub fn font_hero(self) -> Pixels {
        self.font_px(FONT_HERO_PX)
    }

    #[inline]
    pub fn line_height(self, base_px: f32) -> Pixels {
        px((base_px * self.font_scale * 2.0).round() / 2.0)
    }

    #[inline]
    pub fn row_height(self, comfortable: f32, compact: f32) -> Pixels {
        let base = if self.is_compact() {
            compact
        } else {
            comfortable
        };
        px((base * self.font_scale.max(1.0)).round())
    }

    #[inline]
    pub fn sidebar_row_h(self) -> Pixels {
        self.row_height(HOST_SOURCE_ROW_HEIGHT_PX, 31.0)
    }

    #[inline]
    pub fn rail_row_h(self) -> Pixels {
        self.row_height(38.0, 33.0)
    }

    #[inline]
    pub fn control_h_sm(self) -> Pixels {
        self.row_height(CONTROL_HEIGHT_SMALL_PX, 26.0)
    }

    #[inline]
    pub fn control_h_primary(self) -> Pixels {
        self.row_height(CONTROL_HEIGHT_PRIMARY_PX, 30.0)
    }

    #[inline]
    pub fn omnibox_h(self) -> Pixels {
        self.row_height(HOST_OMNIBOX_HEIGHT_PX, 31.0)
    }

    #[inline]
    pub fn inset_row_py(self) -> Pixels {
        px(if self.is_compact() { 8.0 } else { 11.0 })
    }

    #[inline]
    pub fn inset_row_px(self) -> Pixels {
        px(if self.is_compact() { 12.0 } else { 14.0 })
    }

    #[inline]
    pub fn card_pad(self) -> Pixels {
        px(if self.is_compact() {
            10.0
        } else {
            HOST_CARD_PADDING_PX
        })
    }

    #[inline]
    pub fn section_gap(self) -> Pixels {
        px(if self.is_compact() { 12.0 } else { 16.0 })
    }

    #[inline]
    pub fn page_pad(self, narrow: bool) -> f32 {
        if narrow {
            if self.is_compact() { 12.0 } else { SPACE_4 }
        } else if self.is_compact() {
            24.0
        } else {
            SPACE_8
        }
    }

    #[inline]
    pub fn list_item_py(self) -> Pixels {
        px(if self.is_compact() { 8.0 } else { 11.0 })
    }
}

// --- 4px Spatial Rhythm ---
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;
pub const SPACE_5: f32 = 20.0;
pub const SPACE_6: f32 = 24.0;
pub const SPACE_8: f32 = 32.0;

// --- Chrome & Layout Metrics (px) ---
pub const TOP_TAB_BAR_HEIGHT_PX: f32 = 42.0;
pub const ICON_RAIL_WIDTH_PX: f32 = 56.0;
pub const EXPANDED_NAV_RAIL_WIDTH_PX: f32 = 176.0;
pub const HOSTS_HUB_NAV_WIDTH_PX: f32 = 212.0;
pub const HOSTS_HUB_ACCENT_WIDTH_PX: f32 = 2.0;
pub const HOST_ENVIRONMENT_EDGE_PX: f32 = 3.0;
pub const HOST_GROUP_GUIDE_PX: f32 = 1.0;
pub const HOST_GROUP_INDENT_PX: f32 = 16.0;
pub const HOST_LIST_TREE_GUTTER_PX: f32 = 24.0;
pub const LEFT_SFTP_DEFAULT_WIDTH_PX: f32 = 248.0;
pub const LEFT_SFTP_COLLAPSED_WIDTH_PX: f32 = 36.0;
pub const RIGHT_UTILITY_RAIL_WIDTH_PX: f32 = 38.0;
pub const RIGHT_INSPECTOR_DEFAULT_WIDTH_PX: f32 = 292.0;
pub const RIGHT_INSPECTOR_MIN_WIDTH_PX: f32 = 240.0;
pub const RIGHT_INSPECTOR_MAX_WIDTH_PX: f32 = 560.0;
pub const HOST_SOURCE_ROW_HEIGHT_PX: f32 = 36.0;
pub const HOST_GALLERY_NARROW_PX: f32 = 650.0;
// Confirmed host-inventory handoff; these dimensions are local to the host page.
pub const HOST_OMNIBOX_HEIGHT_PX: f32 = 36.0;
// Card height includes 1px borders, body padding, 40px keycap identity, 76px instrument deck, and 43px footer.
pub const HOST_CARD_HEIGHT_PX: f32 = 198.0;
pub const HOST_CARD_MIN_WIDTH_PX: f32 = 280.0;
pub const HOST_CARD_GAP_PX: f32 = 12.0;
pub const HOST_CARD_ICON_PX: f32 = 40.0;
pub const HOST_CARD_PADDING_PX: f32 = 15.0;
pub const HOST_CARD_METRICS_HEIGHT_PX: f32 = 76.0;
pub const HOST_CARD_METER_HEIGHT_PX: f32 = 5.0;
pub const HOST_CARD_FOOTER_HEIGHT_PX: f32 = 43.0;
pub const HOST_LIST_HEADER_HEIGHT_PX: f32 = 36.0;
pub const HOST_GROUP_HEADER_HEIGHT_PX: f32 = 36.0;
pub const HOST_LIST_INDENT_PX: f32 = 16.0;
pub const HOST_LIST_CHECK_TRACK_PX: f32 = 26.0;
pub const HOST_LIST_METER_SEGMENT_WIDTH_PX: f32 = 4.0;
pub const HOST_LIST_METER_SEGMENT_HEIGHT_PX: f32 = 8.0;
pub const HOST_TITLE_PX: f32 = 14.0;
pub const HOST_ENDPOINT_PX: f32 = 11.5;
pub const HOST_LIST_ROW_HEIGHT_PX: f32 = 54.0;
pub const COMPACT_HOST_ROW_HEIGHT_PX: f32 = 44.0;
pub const HOST_LIST_ROW_GAP_PX: f32 = 6.0;
pub const HOST_LIST_ROW_RADIUS_PX: f32 = 13.0;
pub const HOST_LIST_ICON_PX: f32 = 30.0;
pub const HOST_LIST_TREND_HEIGHT_PX: f32 = 22.0;
pub const HOST_LIST_TREND_WIDTH_PX: f32 = 52.0;
pub const HOST_LIST_BADGES_WIDTH_PX: f32 = 88.0;
pub const HOST_LIST_ACTIONS_WIDTH_PX: f32 = 100.0;
pub const HOST_LIST_STATUS_WIDTH_PX: f32 = 115.0;
pub const HOST_LIST_IDENTITY_MIN_PX: f32 = 350.0;
pub const HOST_LIST_PADDING_PX: f32 = 14.0;
pub const HOST_LIST_NARROW_STATUS_PX: f32 = 82.0;
pub const HOST_LIST_NARROW_IDENTITY_PX: f32 = 300.0;
pub const HOST_METRIC_LINE_HEIGHT_PX: f32 = 18.0;
pub const HOST_METRIC_COLUMN_WIDTHS_PX: [f32; 6] = [66.0, 48.0, 48.0, 48.0, 44.0, 82.0];
pub const TERMINAL_STATUS_BAR_HEIGHT_PX: f32 = 26.0;
pub const CONTROL_HEIGHT_SMALL_PX: f32 = 28.0;
pub const CONTROL_HEIGHT_PRIMARY_PX: f32 = 34.0;
pub const PREFS_SIDEBAR_WIDTH_PX: f32 = 236.0;

pub const IRIS: u32 = 0x8B7CFF;
pub const MINT: u32 = 0x6EE7D0;
pub const SKY: u32 = 0x7CB4FF;
pub const AMBER: u32 = 0xFBBF24;
pub const ROSE: u32 = 0xF472B6;
pub const DAYLIGHT_IRIS: u32 = 0x5B4BF0;
pub const DAYLIGHT_MINT: u32 = 0x0D9E86;
pub const DAYLIGHT_SKY: u32 = 0x1D6CE0;
pub const DAYLIGHT_AMBER: u32 = 0xB45309;
pub const DAYLIGHT_ROSE: u32 = 0xBE185D;

/// Resolve a polarity-safe accent preset hex so light themes never get illegible pastel accents.
pub fn accent_preset_for_polarity(hex: u32, is_dark: bool) -> u32 {
    if is_dark {
        return hex;
    }
    match hex {
        IRIS => DAYLIGHT_IRIS,
        MINT => DAYLIGHT_MINT,
        SKY => DAYLIGHT_SKY,
        AMBER => DAYLIGHT_AMBER,
        ROSE => DAYLIGHT_ROSE,
        other => other,
    }
}
// Neutral, fixed primary actions that remain independent of the configurable theme accent.
pub const LIGHT_LIBRARY_ACTION_BG: u32 = 0x334155;
pub const LIGHT_LIBRARY_ACTION_HOVER: u32 = 0x3D4C61;
pub const LIGHT_LIBRARY_ACTION_ACTIVE: u32 = 0x273241;
pub const DARK_LIBRARY_ACTION_BG: u32 = 0xDCE3EC;
pub const DARK_LIBRARY_ACTION_HOVER: u32 = 0xEEF2F7;
pub const DARK_LIBRARY_ACTION_ACTIVE: u32 = 0xC4CDD8;
pub const LIBRARY_ACTION_LIGHT_FG: u32 = 0xFFFFFF;
pub const LIBRARY_ACTION_DARK_FG: u32 = 0x151A22;
pub const ACCENT_PRESETS: [(&str, u32); 5] = [
    ("Iris", IRIS),
    ("Mint", MINT),
    ("Sky", SKY),
    ("Amber", AMBER),
    ("Rose", ROSE),
];

// --- Atmospheric Chrome Tinting Saturation Ceilings ---
pub const DARK_CHROME_SAT_MIN: f32 = 0.04;
pub const DARK_CHROME_SAT_MAX: f32 = 0.10;
pub const LIGHT_CHROME_SAT_MIN: f32 = 0.02;
pub const LIGHT_CHROME_SAT_MAX: f32 = 0.05;

/// Semantic protocol badge color triple `(bg, fg, dot)` adapted for Dark and Light polarity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProtocolBadgeColors {
    pub bg: Hsla,
    pub fg: Hsla,
    pub dot: Hsla,
}

/// Environment edge and readable badge inks. The edge uses the same hue in both modes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnvironmentColors {
    pub edge: Hsla,
    pub foreground: Hsla,
    pub(crate) priority: u8,
}

pub fn environment_colors(label: &str, is_dark: bool) -> Option<EnvironmentColors> {
    let (edge, light_ink, priority) = match label.trim().to_ascii_lowercase().as_str() {
        "prod" | "production" | "生产" => (0xF87171, 0x991B1B, 0),
        "staging" | "stage" | "预发" => (AMBER, 0x92400E, 1),
        "dev" | "development" | "test" | "开发" | "测试" => (SKY, 0x1E40AF, 2),
        "lab" | "实验" | "实验室" => (MINT, 0x115E59, 3),
        _ => return None,
    };
    Some(EnvironmentColors {
        edge: rgb(edge).into(),
        foreground: rgb(if is_dark {
            match edge {
                0xF87171 => 0xFFA1A8,
                SKY => 0xA7CFFF,
                _ => edge,
            }
        } else {
            light_ink
        })
        .into(),
        priority,
    })
}

pub fn environment_accent_color(label: &str, is_dark: bool) -> Option<Hsla> {
    environment_colors(label, is_dark).map(|colors| colors.edge)
}

/// Resolve the six protocol hues and their readable light-mode inks.
pub fn protocol_badge_colors(protocol_label: &str, is_dark: bool) -> ProtocolBadgeColors {
    let (dark_tint, dark_fg, light_bg, light_fg) =
        match protocol_label.to_ascii_uppercase().as_str() {
            "SSH" => (SKY, 0xA7CFFF, 0xDBEAFE, 0x1E40AF),
            "ADB" => (0x4ADE80, 0x86EFAC, 0xDCFCE7, 0x166534),
            "MOSH" => (0x2DD4BF, 0x75E5D7, 0xCCFBF1, 0x115E59),
            "SERIAL" => (AMBER, AMBER, 0xFEF3C7, 0x92400E),
            "RDP" => (0xC084FC, 0xDEC6FF, 0xF3E8FF, 0x7E22CE),
            "VNC" => (0x818CF8, 0xC0C8FF, 0xE0E7FF, 0x4338CA),
            // Telnet, local PTY and unrecognized protocols use the neutral slate tint.
            _ => (0x94A3B8, 0xCBD5E1, 0xE2E8F0, 0x334155),
        };
    if is_dark {
        let tint: Hsla = rgb(dark_tint).into();
        ProtocolBadgeColors {
            bg: tint.opacity(if dark_tint == 0x94A3B8 { 0.18 } else { 0.16 }),
            fg: rgb(dark_fg).into(),
            dot: tint,
        }
    } else {
        ProtocolBadgeColors {
            bg: rgb(light_bg).into(),
            fg: rgb(light_fg).into(),
            dot: rgb(light_fg).into(),
        }
    }
}
