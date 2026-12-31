//! Centralized layered Light & Dark semantic UI palette and `gpui-component` theme projection.
//!
//! Built-in palettes use coordinated surfaces and borders; imported themes retain their bounded
//! terminal-derived tint. Both share the existing accent and component projection paths.

use gpui_kit::component::highlighter::{FontStyle, SyntaxColors, ThemeStyle};
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::{App, Global, Hsla, Pixels, Rgba, hsla, px, rgb};
use pipit_core::{AppSettings, RgbColor, ThemeSpec};

use crate::design_tokens::{
    AMBER, DARK_CHROME_SAT_MAX, DARK_CHROME_SAT_MIN, DAYLIGHT_IRIS, DAYLIGHT_MINT, IRIS,
    LIGHT_CHROME_SAT_MAX, LIGHT_CHROME_SAT_MIN, MINT, SKY, UiStyle,
};

use crate::themes::{DARK_THEME_ID, LIGHT_THEME_ID, ThemeRegistry, contrast_ratio};

/// Layered semantic UI palette derived from the active polarity and terminal color scheme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiSemanticPalette {
    pub is_dark: bool,
    // Surface elevation tiers
    pub bg_0: Hsla,
    pub bg_1: Hsla,
    pub bg_2: Hsla,
    pub bg_3: Hsla,
    pub bg_4: Hsla,
    pub term_bg: Hsla,
    pub canvas: Hsla,
    pub sidebar: Hsla,
    pub title_bar: Hsla,
    pub status_bar: Hsla,
    pub tab_bar: Hsla,
    pub tab_active: Hsla,
    pub card: Hsla,
    pub card_hover: Hsla,
    pub popover: Hsla,
    pub hover: Hsla,
    pub active_pill: Hsla,
    pub active_pill_fg: Hsla,
    pub input_bg: Hsla,
    pub segmented_bg: Hsla,
    pub specular_top: Hsla,
    // Borders
    pub border_hairline: Hsla,
    pub border_subtle: Hsla,
    pub border_strong: Hsla,
    // Text hierarchy
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub text_faint: Hsla,
    // Accent / primary actions
    pub accent: Hsla,
    pub accent_secondary: Hsla,
    pub accent_soft: Hsla,
    pub accent_line: Hsla,
    pub accent_fg: Hsla,
    pub accent_hover: Hsla,
    pub accent_active: Hsla,
    // Semantic status colors (adaptive for Light & Dark)
    pub success_fg: Hsla,
    pub success_bg: Hsla,
    pub success_dot: Hsla,
    pub warning_fg: Hsla,
    pub warning_bg: Hsla,
    pub warning_dot: Hsla,
    pub danger_fg: Hsla,
    pub danger_bg: Hsla,
    pub danger_dot: Hsla,
    pub info_fg: Hsla,
    pub info_bg: Hsla,
    pub info_dot: Hsla,
    // Broadcast banner adaptive tokens
    pub broadcast_bg: Hsla,
    pub broadcast_fg: Hsla,
    pub broadcast_border: Hsla,
    pub broadcast_chip_bg: Hsla,
    pub broadcast_btn_bg: Hsla,
    pub broadcast_btn_fg: Hsla,
    // Global UI geometry, corners, typography scale, and density
    pub style: UiStyle,
}

impl Global for UiSemanticPalette {}

impl UiSemanticPalette {
    /// Retrieve the current global `UiSemanticPalette`, falling back to a default polarity palette
    /// derived from `cx.theme().is_dark()` if `apply_ui_theme` has not run yet.
    pub fn current(cx: &App) -> Self {
        if let Some(palette) = cx.try_global::<Self>() {
            return *palette;
        }
        Self::default_for_polarity(cx.theme().is_dark())
    }

    /// Default chrome before initialization follows the built-in light/dark pair.
    pub fn default_for_polarity(is_dark: bool) -> Self {
        Self::builtin_palette(if is_dark {
            DARK_THEME_ID
        } else {
            LIGHT_THEME_ID
        })
        .unwrap()
    }

    fn builtin_palette(id: &str) -> Option<Self> {
        let (
            is_dark,
            window,
            sidebar,
            card,
            terminal,
            text,
            secondary,
            muted,
            faint,
            accent,
            selection,
            hairline,
            subtle,
            strong,
            hover,
        ) = match id {
            "cloud" => (
                false, 0xF4F6F9, 0xEAEEF3, 0xFFFFFF, 0xF9FAFC, 0x121821, 0x374252, 0x515E70,
                0x5B687B, 0x1C66BE, 0xE1EEFC, 0xE4E8EE, 0xD3DAE3, 0x7D8898, 0xE6EAF0,
            ),
            "stone" => (
                false, 0xF4F3F1, 0xECEAE6, 0xFFFFFF, 0xFAFAF9, 0x181716, 0x3E3C39, 0x57544F,
                0x5E5B55, 0x423F3B, 0xE2DFD9, 0xE6E4E0, 0xD6D3CD, 0x7E7B74, 0xE8E5E0,
            ),
            "graphite" => (
                true, 0x181A1E, 0x1D2025, 0x262A31, 0x121417, 0xF0F2F5, 0xB8BFC9, 0xA2ABB8,
                0x9EA7B4, 0x79A7FF, 0x263B59, 0x2E323B, 0x363B45, 0x6F7B8E, 0x2D323A,
            ),
            "abyss" => (
                true, 0x111C26, 0x152330, 0x1D2F3E, 0x0D1720, 0xE8F1F6, 0xB4C8D7, 0xA0B8CA,
                0x96AEC0, 0x5DD6C0, 0x1D4145, 0x243A4B, 0x2D485B, 0x62829A, 0x233B4A,
            ),
            _ => return None,
        };
        let recessed = match id {
            "cloud" => 0xEEF1F5,
            "stone" => 0xEFECE8,
            "graphite" => 0x1F2329,
            "abyss" => 0x162634,
            _ => unreachable!(),
        };
        let color = |hex| Hsla::from(rgb(hex));
        let mut p = Self::derived_default_for_polarity(is_dark);
        [p.bg_0, p.bg_1, p.bg_2, p.bg_3, p.bg_4] =
            [sidebar, window, recessed, card, hover].map(color);
        p.canvas = color(window);
        p.sidebar = color(sidebar);
        p.title_bar = p.canvas;
        p.status_bar = p.sidebar;
        p.tab_bar = p.sidebar;
        p.card = color(card);
        p.tab_active = p.card;
        p.card_hover = color(hover);
        p.popover = p.card;
        p.hover = p.card_hover;
        p.input_bg = p.card;
        p.segmented_bg = p.sidebar;
        p.term_bg = color(terminal);
        p.text_primary = color(text);
        // Four distinct ink tiers: descriptions, metadata and hints stay readable on every
        // resting and selected surface instead of collapsing onto one grey.
        p.text_secondary = color(secondary);
        p.text_muted = color(muted);
        p.text_faint = color(faint);
        // Three distinct edge tiers: hairlines separate rows, subtle borders outline controls,
        // and strong edges carry checkboxes and focus rings.
        p.border_hairline = color(hairline);
        p.border_subtle = color(subtle);
        p.border_strong = color(strong);
        p.accent_secondary = color(accent);
        let [
            success,
            success_bg,
            warning,
            warning_bg,
            danger,
            danger_bg,
            danger_dot,
            info,
            info_bg,
        ] = match id {
            "cloud" => [
                0x15734E, 0xE3F5ED, 0x98570A, 0xFEF1D6, 0xC2273E, 0xFDE8EB, 0xD8354C, 0x1B60B3,
                0xE2EEFC,
            ],
            "stone" => [
                0x1A704B, 0xE5F3EC, 0x97590B, 0xFCF0D7, 0xBE293E, 0xFCE8EB, 0xD4384E, 0x265C9E,
                0xE4EEF9,
            ],
            "graphite" => [
                0x81CE9C, 0x20372A, 0xE9BA76, 0x3D3323, 0xF87171, 0x3B181B, 0xF87171, 0x79A7FF,
                0x263B59,
            ],
            "abyss" => [
                0x94D89B, 0x1B372D, 0xEBC586, 0x3A3224, 0xF87171, 0x3B181B, 0xF87171, 0x5DD6C0,
                0x1D4145,
            ],
            _ => unreachable!(),
        }
        .map(color);
        p.success_fg = success;
        p.success_bg = success_bg;
        p.success_dot = success;
        p.warning_fg = warning;
        p.warning_bg = warning_bg;
        p.warning_dot = warning;
        p.danger_fg = danger;
        p.danger_bg = danger_bg;
        p.danger_dot = danger_dot;
        p.info_fg = info;
        p.info_bg = info_bg;
        p.info_dot = info;
        p = p.with_accent_override(color(accent));
        p.active_pill = color(selection);
        p.active_pill_fg = p.text_primary;
        Some(p)
    }

    /// Keep the established derivation base for custom/imported themes.
    fn derived_default_for_polarity(is_dark: bool) -> Self {
        let (surfaces, terminal, ink, text, accents) = if is_dark {
            (
                [0x08090C, 0x0D0F14, 0x12151B, 0x181C24, 0x1F242E],
                0x0A0C10,
                0xFFFFFF,
                [0xF2F4F8, 0xB8BFCC, 0x7D8696, 0x525A69],
                [IRIS, MINT],
            )
        } else {
            (
                [0xECEEF3, 0xF4F5F8, 0xFBFBFD, 0xFFFFFF, 0xEEF0F5],
                0x12151C,
                0x0F1428,
                [0x0F1420, 0x444C5E, 0x7A8294, 0xA4ABBA],
                [DAYLIGHT_IRIS, DAYLIGHT_MINT],
            )
        };
        let color = |hex| Hsla::from(rgb(hex));
        let [bg_0, bg_1, bg_2, bg_3, bg_4] = surfaces.map(color);
        let [text_primary, text_secondary, text_muted, text_faint] = text.map(color);
        let [accent, accent_secondary] = accents.map(color);
        let line = color(ink);
        let [border_hairline, border_subtle, border_strong] = if is_dark {
            [0.06, 0.10, 0.16]
        } else {
            [0.07, 0.11, 0.18]
        }
        .map(|alpha| line.opacity(alpha));
        let [
            success_fg,
            success_bg,
            success_dot,
            warning_fg,
            warning_bg,
            warning_dot,
            danger_fg,
            danger_bg,
            danger_dot,
            info_fg,
            info_bg,
            info_dot,
        ] = if is_dark {
            [
                0x4ADE80, 0x143222, 0x4ADE80, AMBER, 0x392908, AMBER, 0xF87171, 0x3B181B, 0xF87171,
                SKY, 0x182B44, SKY,
            ]
        } else {
            [
                0x166534, 0xDCFCE7, 0x16A34A, 0x92400E, 0xFEF3C7, 0xD97706, 0xB91C1C, 0xFEE2E2,
                0xDC2626, 0x1E40AF, 0xDBEAFE, 0x2563EB,
            ]
        }
        .map(color);
        let [
            broadcast_bg,
            broadcast_fg,
            broadcast_border,
            broadcast_chip_bg,
            broadcast_btn_bg,
        ] = if is_dark {
            [0x451A03, 0xFEF3C7, 0xB45309, 0x78350F, 0x92400E]
        } else {
            [0xFEF3C7, 0x78350F, 0xD97706, 0xFDE68A, 0x92400E]
        }
        .map(color);

        Self {
            is_dark,
            bg_0,
            bg_1,
            bg_2,
            bg_3,
            bg_4,
            term_bg: color(terminal),
            canvas: bg_1,
            sidebar: bg_1,
            title_bar: bg_1,
            status_bar: bg_1,
            tab_bar: bg_1,
            tab_active: bg_3,
            card: bg_3,
            card_hover: bg_4,
            popover: bg_2,
            hover: bg_4,
            active_pill: bg_4,
            active_pill_fg: text_primary,
            input_bg: bg_2,
            segmented_bg: bg_4,
            specular_top: color(0xFFFFFF).opacity(if is_dark { 0.04 } else { 0.90 }),
            border_hairline,
            border_subtle,
            border_strong,
            text_primary,
            text_secondary,
            text_muted,
            text_faint,
            accent,
            accent_secondary,
            accent_soft: accent,
            accent_line: accent,
            accent_fg: text_primary,
            accent_hover: accent,
            accent_active: accent,
            success_fg,
            success_bg,
            success_dot,
            warning_fg,
            warning_bg,
            warning_dot,
            danger_fg,
            danger_bg,
            danger_dot,
            info_fg,
            info_bg,
            info_dot,
            broadcast_bg,
            broadcast_fg,
            broadcast_border,
            broadcast_chip_bg,
            broadcast_btn_bg,
            broadcast_btn_fg: color(0xFFFFFF),
            style: UiStyle::default(),
        }
        .with_accent_override(accent)
    }

    /// Use explicit built-in chrome and the existing derivation for custom themes.
    pub fn from_theme(is_dark: bool, terminal_theme: &ThemeSpec) -> Self {
        if is_dark == terminal_theme.is_dark && ThemeRegistry::is_builtin(terminal_theme) {
            return Self::builtin_palette(&terminal_theme.id).unwrap();
        }
        let mut palette = Self::derived_default_for_polarity(is_dark);

        let color = |value: RgbColor| Hsla::from(rgb(value.to_u32()));
        let base = color(terminal_theme.palette.background);
        let accent = color(terminal_theme.palette.cursor);
        // Grayscale terminal backgrounds borrow the accent hue for their chrome tint.
        let hue = if base.s > 0.001 { base.h } else { accent.h };
        let (saturation, lightness) = if is_dark {
            let floor = base.l.clamp(0.025, 0.065);
            (
                (base.s * 0.24).clamp(DARK_CHROME_SAT_MIN, DARK_CHROME_SAT_MAX),
                [
                    floor,
                    floor + 0.018,
                    floor + 0.036,
                    floor + 0.060,
                    floor + 0.087,
                ],
            )
        } else {
            let floor = base.l.clamp(0.86, 0.91);
            (
                (base.s * 0.18).clamp(LIGHT_CHROME_SAT_MIN, LIGHT_CHROME_SAT_MAX),
                [
                    floor,
                    floor + 0.035,
                    floor + 0.06,
                    floor + 0.082,
                    floor + 0.015,
                ],
            )
        };
        [
            palette.bg_0,
            palette.bg_1,
            palette.bg_2,
            palette.bg_3,
            palette.bg_4,
        ] = lightness.map(|l| hsla(hue, saturation, l, 1.0));
        palette.canvas = palette.bg_1;
        palette.sidebar = palette.bg_1;
        palette.title_bar = palette.bg_1;
        palette.status_bar = palette.bg_1;
        palette.tab_bar = palette.bg_1;
        palette.tab_active = palette.bg_3;
        palette.card = palette.bg_3;
        palette.card_hover = palette.bg_4;
        palette.popover = palette.bg_2;
        palette.hover = palette.bg_4;
        palette.input_bg = palette.bg_2;
        palette.segmented_bg = palette.bg_4;
        palette.term_bg = base;

        if let Some(ui) = &terminal_theme.ui {
            // Preserve explicit UI colors in saved or imported themes while retaining surface depth.
            palette.canvas = color(ui.background);
            palette.sidebar = color(ui.panel);
            palette.title_bar = palette.sidebar;
            palette.status_bar = palette.sidebar;
            palette.tab_bar = palette.sidebar;
            palette.card = palette.sidebar;
            palette.popover = palette.sidebar;
            palette.input_bg = palette.sidebar;
            let shift_tint = if is_dark {
                rgb(0xFFFFFF)
            } else {
                rgb(0x000000)
            };
            palette.bg_2 = palette.card.blend(Hsla::from(shift_tint).opacity(0.04));
            palette.hover = palette.card.blend(Hsla::from(shift_tint).opacity(0.07));
            palette.card_hover = palette.hover;
            palette.tab_active = palette.card.blend(Hsla::from(shift_tint).opacity(0.05));
            let border = color(ui.border);
            palette.border_hairline = border.opacity(0.35);
            palette.border_subtle = border.opacity(0.60);
            palette.border_strong = border.opacity(0.88);
            palette.text_primary = color(ui.text);
            palette.text_secondary = palette.text_primary.opacity(0.85);
            palette.text_muted = palette.text_primary.opacity(0.72);
            palette.text_faint = palette.text_primary.opacity(0.55);
            palette.danger_fg = color(ui.danger);
            palette.danger_bg = palette.danger_fg.opacity(if is_dark { 0.16 } else { 0.12 });
            palette.danger_dot = palette.danger_fg;
            palette.warning_fg = color(ui.warning);
            palette.warning_bg = palette
                .warning_fg
                .opacity(if is_dark { 0.16 } else { 0.12 });
            palette.warning_dot = palette.warning_fg;
            return palette.with_accent_override(color(ui.accent));
        }

        palette.with_accent_override(accent)
    }

    /// Change the chrome accent while keeping the terminal colors and depth ladder intact.
    pub fn with_accent_override(mut self, accent: impl Into<Hsla>) -> Self {
        let accent = Hsla {
            a: 1.0,
            ..accent.into()
        };
        self.accent = accent;
        self.accent_soft = accent.opacity(if self.is_dark { 0.14 } else { 0.09 });
        self.accent_line = accent.opacity(if self.is_dark { 0.38 } else { 0.32 });
        self.accent_fg = on_fill(accent);
        // Move hover away from the ink in luminance, so it preserves the resting contrast.
        let hover_tint = if self.accent_fg == Hsla::from(rgb(0xFFFFFF)) {
            rgb(0x000000)
        } else {
            rgb(0xFFFFFF)
        };
        self.accent_hover = accent.blend(Hsla::from(hover_tint).opacity(0.10));
        self.accent_active = accent.blend(Hsla::from(hover_tint).opacity(0.18));
        self.active_pill = self.accent_soft;
        self.active_pill_fg = self.text_primary;
        self
    }

    /// Polarity-adaptive modal backdrop scrim.
    #[inline]
    pub fn scrim(&self) -> Hsla {
        Hsla::from(rgb(0x000000)).opacity(if self.is_dark { 0.56 } else { 0.30 })
    }

    /// The custom accent when it is readable as ink, otherwise the regular foreground.
    pub fn accent_ink(&self, surface: Hsla) -> Hsla {
        if contrast_ratio(color_hex(self.accent), color_hex(surface)) >= 4.5 {
            self.accent
        } else {
            self.text_primary
        }
    }

    #[inline]
    pub fn radius_badge(&self) -> Pixels {
        self.style.radius_badge()
    }

    #[inline]
    pub fn radius_control(&self) -> Pixels {
        self.style.radius_control()
    }

    #[inline]
    pub fn radius_control_inner(&self) -> Pixels {
        self.style.radius_control_inner()
    }

    #[inline]
    pub fn radius_card(&self) -> Pixels {
        self.style.radius_card()
    }

    #[inline]
    pub fn radius_sheet(&self) -> Pixels {
        self.style.radius_sheet()
    }

    #[inline]
    pub fn radius_pill(&self) -> Pixels {
        self.style.radius_pill()
    }

    #[inline]
    pub fn radius_indicator(&self) -> Pixels {
        self.style.radius_indicator()
    }

    #[inline]
    pub fn font_px(&self, base_px: f32) -> Pixels {
        self.style.font_px(base_px)
    }

    #[inline]
    pub fn font_micro(&self) -> Pixels {
        self.style.font_micro()
    }

    #[inline]
    pub fn font_caption(&self) -> Pixels {
        self.style.font_caption()
    }

    #[inline]
    pub fn font_item(&self) -> Pixels {
        self.style.font_item()
    }

    #[inline]
    pub fn font_body(&self) -> Pixels {
        self.style.font_body()
    }

    #[inline]
    pub fn font_subtitle(&self) -> Pixels {
        self.style.font_subtitle()
    }

    #[inline]
    pub fn font_title(&self) -> Pixels {
        self.style.font_title()
    }

    #[inline]
    pub fn font_page_title(&self) -> Pixels {
        self.style.font_page_title()
    }

    #[inline]
    pub fn font_hero(&self) -> Pixels {
        self.style.font_hero()
    }
}

fn color_hex(color: Hsla) -> u32 {
    let Rgba { r, g, b, .. } = color.into();
    RgbColor::new(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
    .to_u32()
}

pub(crate) fn on_fill(fill: Hsla) -> Hsla {
    let hex = color_hex(fill);
    let white_ratio = contrast_ratio(0xFFFFFF, hex);
    let graphite_ratio = contrast_ratio(0x0B0A14, hex);
    let ink = if graphite_ratio >= white_ratio && graphite_ratio >= 4.5 {
        0x0B0A14
    } else if white_ratio >= 4.5 {
        0xFFFFFF
    } else {
        0x000000
    };
    rgb(ink).into()
}

/// Apply the layered semantic UI palette derived from `terminal_theme` onto `gpui_component::Theme`.
///
/// Uses the two-step `Theme::change(mode, None, cx)` -> `Theme::update(cx, ...)` projection so
/// `gpui-component`'s internal `apply_config` never overwrites the customized layered colors.
pub fn apply_ui_theme(mode: ThemeMode, terminal_theme: &ThemeSpec, cx: &mut App) {
    apply_ui_theme_with_accent(mode, terminal_theme, None, cx);
}

/// Apply the semantic palette with an optional chrome-only accent override.
pub fn apply_ui_theme_with_accent(
    mode: ThemeMode,
    terminal_theme: &ThemeSpec,
    accent: Option<RgbColor>,
    cx: &mut App,
) {
    apply_ui_theme_with_style(mode, terminal_theme, accent, UiStyle::default(), "", cx);
}

/// Apply the semantic palette and full global UI appearance preferences from `AppSettings`.
pub fn apply_ui_theme_from_settings(
    mode: ThemeMode,
    terminal_theme: &ThemeSpec,
    settings: &AppSettings,
    cx: &mut App,
) {
    crate::smooth_scroll::set_reduced_motion(settings.reduce_motion, cx);
    apply_ui_theme_with_style(
        mode,
        terminal_theme,
        settings.accent_color,
        UiStyle::from_settings(settings),
        &settings.ui_font_family,
        cx,
    );
}

struct DefaultUiFontFamily(gpui_kit::SharedString);

impl Global for DefaultUiFontFamily {}

/// Apply the semantic palette with explicit accent, corner/typography/density `UiStyle`, and optional UI font family.
pub fn apply_ui_theme_with_style(
    mode: ThemeMode,
    terminal_theme: &ThemeSpec,
    accent: Option<RgbColor>,
    style: UiStyle,
    ui_font_family: &str,
    cx: &mut App,
) {
    let mut palette = UiSemanticPalette::from_theme(mode.is_dark(), terminal_theme);
    let is_builtin = ThemeRegistry::is_builtin(terminal_theme);
    if let Some(accent) = accent {
        palette = palette.with_accent_override(rgb(accent.to_u32()));
    }
    palette.style = style;
    cx.set_global(palette);
    cx.set_global(pipit_ui_controls::ButtonMetrics {
        height: style.control_h_sm(),
        radius: style.radius_control(),
        font_size: style.font_item(),
    });

    // Step 1: Switch mode cleanly so gpui-component loads its baseline mode config and system font.
    Theme::change(mode, None, cx);
    let default_font = if let Some(saved) = cx.try_global::<DefaultUiFontFamily>() {
        saved.0.clone()
    } else {
        let initial = cx.theme().font_family.clone();
        cx.set_global(DefaultUiFontFamily(initial.clone()));
        initial
    };

    // Step 2: Project our layered palette tokens, corners, typography, and font while `mode_changed == false`.
    let custom_font = ui_font_family.trim().to_owned();
    Theme::update(cx, |theme| {
        if custom_font.is_empty() {
            theme.font_family = default_font;
        } else {
            theme.font_family = custom_font.into();
        }
        theme.font_size = px((16.0 * style.font_scale).round());
        theme.radius = style.radius_control();
        theme.radius_lg = style.radius_card();
        let c = &mut theme.colors;

        // Core surfaces & text
        c.background = palette.canvas;
        c.foreground = palette.text_primary;
        c.muted = palette.sidebar;
        c.muted_foreground = palette.text_muted;
        c.border = palette.border_hairline;
        c.input = palette.border_strong;
        c.ring = palette.accent;
        c.selection = palette.accent_line;
        c.progress_bar = palette.accent;

        // Sidebar & group boxes
        c.sidebar = palette.sidebar;
        c.sidebar_foreground = palette.text_primary;
        c.sidebar_border = palette.border_hairline;
        c.sidebar_accent = palette.hover;
        c.sidebar_accent_foreground = palette.text_primary;
        c.sidebar_primary = palette.active_pill;
        c.sidebar_primary_foreground = palette.active_pill_fg;
        c.group_box = palette.card;
        c.group_box_foreground = palette.text_primary;

        // Popovers & lists
        c.popover = palette.popover;
        c.popover_foreground = palette.text_primary;
        c.list = palette.card;
        c.list_even = palette.sidebar;
        c.list_head = palette.sidebar;
        c.list_hover = palette.hover;
        c.list_active = palette.active_pill;
        c.list_active_border = palette.accent_line;

        // Secondary & hover accent surfaces
        c.secondary = palette.bg_2;
        c.secondary_hover = palette.hover;
        c.secondary_active = palette.active_pill;
        c.secondary_foreground = palette.text_primary;

        c.accent = palette.accent_soft;
        c.accent_foreground = palette.text_primary;

        // Primary action surfaces
        c.primary = palette.accent;
        c.primary_hover = palette.accent_hover;
        c.primary_active = palette.accent_active;
        c.primary_foreground = palette.accent_fg;

        // Button variants (synchronized with surface tiers)
        c.button = palette.card;
        c.button_hover = palette.hover;
        c.button_active = palette.active_pill;
        c.button_foreground = palette.text_primary;

        c.button_secondary = palette.card;
        c.button_secondary_hover = palette.hover;
        c.button_secondary_active = palette.active_pill;
        c.button_secondary_foreground = palette.text_primary;

        c.button_primary = palette.accent;
        c.button_primary_hover = palette.accent_hover;
        c.button_primary_active = palette.accent_active;
        c.button_primary_foreground = palette.accent_fg;

        c.button_danger = palette.danger_bg;
        c.button_danger_foreground = palette.danger_fg;
        c.button_danger_hover = palette.danger_bg.blend(palette.danger_fg.opacity(0.08));
        c.button_danger_active = palette.danger_bg.blend(palette.danger_fg.opacity(0.12));

        // Chrome bars
        c.title_bar = palette.title_bar;
        c.title_bar_border = palette.border_hairline;
        c.status_bar = palette.status_bar;
        c.status_bar_border = palette.border_hairline;
        c.tab_bar = palette.tab_bar;
        c.tab_bar_segmented = palette.sidebar;
        c.tab = palette.tab_bar;
        c.tab_foreground = palette.text_secondary;
        c.tab_active = palette.tab_active;
        c.tab_active_foreground = palette.text_primary;

        // Semantic statuses
        c.success = palette.success_dot;
        c.success_foreground = on_fill(palette.success_dot);
        c.warning = palette.warning_dot;
        c.warning_foreground = on_fill(palette.warning_dot);
        c.danger = palette.danger_dot;
        c.danger_foreground = on_fill(palette.danger_dot);
        c.info = palette.info_dot;
        c.info_foreground = on_fill(palette.info_dot);

        // Switches, scrollbars & sliders (projected uniformly across built-in and custom themes)
        c.switch = palette.border_strong;
        c.switch_thumb = rgb(0xFFFFFF).into();
        c.scrollbar = palette.canvas.opacity(0.0);
        c.scrollbar_thumb = palette.border_strong;
        c.scrollbar_thumb_hover = palette.text_secondary;
        c.slider_bar = palette.accent;
        c.slider_thumb = rgb(0xFFFFFF).into();
        if is_builtin {
            c.selection = palette.active_pill;
        }

        // Code-editor sizing and colors follow the Pipit palette instead of
        // gpui-component's stock editor colors. The mono family stays on the
        // Editor itself so gpui-component's installed-font probe still applies.
        theme.mono_font_size = palette.font_body();
        let highlight = std::sync::Arc::make_mut(&mut theme.highlight_theme);
        highlight.style.editor_background = Some(palette.card);
        highlight.style.editor_foreground = Some(palette.text_primary);
        highlight.style.editor_active_line =
            Some(
                palette
                    .hover
                    .opacity(if palette.is_dark { 0.55 } else { 0.75 }),
            );
        highlight.style.editor_line_number = Some(palette.text_faint);
        highlight.style.editor_active_line_number = Some(palette.text_muted);
        highlight.style.editor_gutter_background = Some(palette.card);
        highlight.style.editor_invisible = Some(palette.text_faint.opacity(0.55));
        tint_syntax_colors(&mut highlight.style.syntax, &palette);
    });
}

fn tint_syntax_colors(syntax: &mut SyntaxColors, palette: &UiSemanticPalette) {
    fn paint(style: &mut Option<ThemeStyle>, color: Hsla) {
        if let Some(style) = style.as_mut() {
            style.color = Some(color);
        }
    }

    let comment = palette.text_muted;
    paint(&mut syntax.comment, comment);
    paint(&mut syntax.comment_doc, comment);
    if let Some(style) = syntax.comment.as_mut() {
        style.font_style = Some(FontStyle::Italic);
    }
    if let Some(style) = syntax.comment_doc.as_mut() {
        style.font_style = Some(FontStyle::Italic);
    }

    let keyword_ink = palette.accent_ink(palette.card);
    let accent_secondary_ink =
        if contrast_ratio(color_hex(palette.accent_secondary), color_hex(palette.card)) >= 4.5 {
            palette.accent_secondary
        } else {
            keyword_ink
        };
    paint(&mut syntax.keyword, keyword_ink);
    paint(&mut syntax.preproc, keyword_ink);
    paint(&mut syntax.tag, keyword_ink);
    paint(&mut syntax.variable_special, keyword_ink);
    paint(&mut syntax.operator, palette.text_secondary);

    paint(&mut syntax.string, palette.success_fg);
    paint(&mut syntax.string_special, palette.success_fg);
    paint(&mut syntax.string_special_symbol, palette.success_fg);
    paint(&mut syntax.string_escape, accent_secondary_ink);
    paint(&mut syntax.string_regex, accent_secondary_ink);
    paint(&mut syntax.number, palette.warning_fg);
    paint(&mut syntax.boolean, keyword_ink);
    paint(&mut syntax.constant, palette.warning_fg);

    paint(&mut syntax.function, palette.info_fg);
    paint(&mut syntax.attribute, palette.info_fg);
    paint(&mut syntax.label, palette.info_fg);
    paint(&mut syntax.type_, accent_secondary_ink);
    paint(&mut syntax.constructor, accent_secondary_ink);
    paint(&mut syntax.enum_, accent_secondary_ink);
    paint(&mut syntax.variant, accent_secondary_ink);
    paint(&mut syntax.property, palette.text_primary);
    paint(&mut syntax.variable, palette.text_primary);
    paint(&mut syntax.title, palette.text_primary);
    paint(&mut syntax.emphasis_strong, palette.text_primary);
    paint(&mut syntax.link_text, palette.info_fg);
    paint(&mut syntax.link_uri, palette.info_fg);

    paint(&mut syntax.punctuation, palette.text_secondary);
    paint(&mut syntax.punctuation_bracket, palette.text_secondary);
    paint(&mut syntax.punctuation_delimiter, palette.text_secondary);
    paint(&mut syntax.punctuation_special, palette.text_secondary);
    paint(&mut syntax.punctuation_list_marker, palette.text_muted);
    paint(&mut syntax.hint, palette.text_muted);
    paint(&mut syntax.predictive, palette.text_faint);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::design_tokens::{ACCENT_PRESETS, environment_colors, protocol_badge_colors};
    use crate::themes::ThemeRegistry;

    fn assert_readable(fg: Hsla, bg: Hsla) {
        let ratio = contrast_ratio(color_hex(bg.blend(fg)), color_hex(bg));
        assert!(
            ratio >= 4.5,
            "contrast {ratio:.2} for #{:06X} on #{:06X}",
            color_hex(fg),
            color_hex(bg)
        );
    }

    fn surface_tiers(p: UiSemanticPalette) -> [Hsla; 5] {
        [p.bg_0, p.bg_1, p.bg_2, p.bg_3, p.bg_4]
    }

    fn assert_depth(p: UiSemanticPalette) {
        let ascending = if p.is_dark {
            surface_tiers(p)
        } else {
            // Imported light themes retain the existing nested-surface ladder.
            [p.bg_0, p.bg_4, p.bg_1, p.bg_2, p.bg_3]
        };
        assert!(ascending.windows(2).all(|pair| pair[0].l < pair[1].l));
        assert_eq!(p.canvas, p.bg_1);
        assert_eq!(p.sidebar, p.bg_1);
        assert_eq!(p.title_bar, p.bg_1);
        assert_eq!(p.popover, p.bg_2);
        assert_eq!(p.input_bg, p.bg_2);
        assert_eq!(p.card, p.bg_3);
        assert_eq!(p.tab_active, p.bg_3);
        assert_eq!(p.hover, p.bg_4);
        assert_eq!(p.segmented_bg, p.bg_4);
    }

    #[test]
    fn four_builtin_palettes_match_the_application_and_terminal_reference() {
        let registry = ThemeRegistry::with_builtins();
        for (id, expected) in [
            (
                "cloud",
                [
                    0xF4F6F9, 0xEAEEF3, 0xFFFFFF, 0xF9FAFC, 0x121821, 0x1C66BE, 0xE1EEFC, 0xE4E8EE,
                ],
            ),
            (
                "stone",
                [
                    0xF4F3F1, 0xECEAE6, 0xFFFFFF, 0xFAFAF9, 0x181716, 0x423F3B, 0xE2DFD9, 0xE6E4E0,
                ],
            ),
            (
                "graphite",
                [
                    0x181A1E, 0x1D2025, 0x262A31, 0x121417, 0xF0F2F5, 0x79A7FF, 0x263B59, 0x2E323B,
                ],
            ),
            (
                "abyss",
                [
                    0x111C26, 0x152330, 0x1D2F3E, 0x0D1720, 0xE8F1F6, 0x5DD6C0, 0x1D4145, 0x243A4B,
                ],
            ),
        ] {
            let theme = registry.find_by_id(id).unwrap();
            let p = UiSemanticPalette::from_theme(theme.is_dark, theme);
            assert_eq!(
                [
                    p.canvas,
                    p.sidebar,
                    p.card,
                    p.term_bg,
                    p.text_primary,
                    p.accent,
                    p.active_pill,
                    p.border_hairline,
                ]
                .map(color_hex),
                expected,
            );
            assert_eq!(color_hex(p.term_bg), theme.palette.background.to_u32());
            assert_eq!(p.canvas, p.title_bar);
            assert_eq!(p.sidebar, p.tab_bar);
            assert_eq!(p.card, p.popover);
            assert_eq!(p.card, p.input_bg);
            assert_eq!(p.card, p.tab_active);
            assert_ne!(p.border_hairline, p.card);
            // Four ink tiers and three edge tiers must stay distinct, and a card must separate
            // from the canvas on its own rather than relying on a border.
            let inks =
                [p.text_primary, p.text_secondary, p.text_muted, p.text_faint].map(color_hex);
            assert!(
                inks.windows(2).all(|pair| pair[0] != pair[1]),
                "{id}: ink tiers collapsed: {inks:06X?}"
            );
            let edges = [p.border_hairline, p.border_subtle, p.border_strong].map(color_hex);
            assert!(
                edges.windows(2).all(|pair| pair[0] != pair[1]),
                "{id}: edge tiers collapsed: {edges:06X?}"
            );
            assert!(
                contrast_ratio(color_hex(p.card), color_hex(p.canvas)) >= 1.07,
                "{id}: card must separate from the canvas"
            );
        }
    }

    #[test]
    fn builtin_surfaces_selected_states_statuses_and_focus_have_readable_ink() {
        let registry = ThemeRegistry::with_builtins();
        for theme in registry.list() {
            let p = UiSemanticPalette::from_theme(theme.is_dark, theme);
            for surface in [
                p.canvas,
                p.sidebar,
                p.card,
                p.popover,
                p.input_bg,
                p.hover,
                p.active_pill,
            ] {
                assert_readable(p.text_primary, surface);
                assert_readable(p.text_secondary, surface);
                assert_readable(p.text_muted, surface);
                assert_readable(p.text_faint, surface);
                assert_readable(p.active_pill_fg, surface.blend(p.active_pill));
                assert_readable(p.accent_ink(surface), surface);
                assert!(contrast_ratio(color_hex(p.accent), color_hex(surface)) >= 3.0);
            }
            // Count chips put secondary ink on the hairline tint, which is darker than a card in
            // dark themes, so that pair needs its own floor.
            assert_readable(p.text_secondary, p.border_hairline);
            for (fg, bg) in [
                (p.success_fg, p.success_bg),
                (p.warning_fg, p.warning_bg),
                (p.danger_fg, p.danger_bg),
                (p.info_fg, p.info_bg),
                (p.broadcast_fg, p.broadcast_bg),
                (p.broadcast_fg, p.broadcast_chip_bg),
                (p.broadcast_btn_fg, p.broadcast_btn_bg),
                (p.accent_fg, p.accent),
                (p.accent_fg, p.accent_hover),
            ] {
                assert_readable(fg, bg);
            }
        }
    }

    fn assert_atmospheric_tint(p: UiSemanticPalette) {
        let (min, max) = if p.is_dark {
            (DARK_CHROME_SAT_MIN, DARK_CHROME_SAT_MAX)
        } else {
            (LIGHT_CHROME_SAT_MIN, LIGHT_CHROME_SAT_MAX)
        };
        for surface in surface_tiers(p) {
            assert!((min..=max).contains(&surface.s));
        }
    }

    #[test]
    fn imported_terminal_palettes_have_bounded_tints() {
        let registry = ThemeRegistry::with_builtins();
        for (id, bg) in [(DARK_THEME_ID, 0x0000FF), (LIGHT_THEME_ID, 0xFFFF00)] {
            let mut imported = registry.find_by_id(id).unwrap().clone();
            imported.id = "imported".to_owned();
            imported.palette.background = RgbColor::from_hex(bg);
            let p = UiSemanticPalette::from_theme(imported.is_dark, &imported);
            assert_depth(p);
            assert_atmospheric_tint(p);
            assert_eq!(color_hex(p.term_bg), bg);
        }
    }

    #[test]
    fn custom_replacements_of_builtin_ids_keep_the_imported_projection() {
        let registry = ThemeRegistry::new();
        for theme in registry.list() {
            let mut custom = theme.clone();
            custom.name = "User-edited theme".into();
            custom.palette.background =
                RgbColor::from_hex(if custom.is_dark { 0x21243A } else { 0xE9F7EF });
            let p = UiSemanticPalette::from_theme(custom.is_dark, &custom);
            assert_depth(p);
            assert_atmospheric_tint(p);
            assert_eq!(color_hex(p.term_bg), custom.palette.background.to_u32());
            assert_eq!(color_hex(p.accent), custom.palette.cursor.to_u32());
        }
    }

    #[test]
    fn accent_overrides_update_focus_and_button_colors_in_both_modes() {
        for is_dark in [true, false] {
            let base = UiSemanticPalette::default_for_polarity(is_dark);
            for (_, hex) in ACCENT_PRESETS {
                let p = base.with_accent_override(rgb(hex));
                assert_eq!(surface_tiers(p), surface_tiers(base));
                assert_eq!(p.accent_secondary, base.accent_secondary);
                assert_eq!(p.term_bg, base.term_bg);
                assert_eq!(color_hex(p.accent), hex);
                assert_eq!(color_hex(p.accent_soft), hex);
                assert_eq!(color_hex(p.accent_line), hex);
                assert_eq!(p.accent_soft.a, if is_dark { 0.14 } else { 0.09 });
                assert_eq!(p.accent_line.a, if is_dark { 0.38 } else { 0.32 });
                assert_eq!(p.active_pill, p.accent_soft);
                assert_readable(p.accent_fg, p.accent);
                assert_readable(p.accent_fg, p.accent_hover);
                assert_readable(p.active_pill_fg, p.bg_3.blend(p.active_pill));
            }
        }
    }

    #[test]
    fn protocol_and_environment_badges_are_readable_on_cards() {
        for theme in ThemeRegistry::new().list() {
            let is_dark = theme.is_dark;
            let p = UiSemanticPalette::from_theme(is_dark, theme);
            for surface in [p.canvas, p.sidebar, p.card, p.hover, p.active_pill] {
                for label in ["SSH", "ADB", "Mosh", "Serial", "Telnet", "RDP", "VNC"] {
                    let badge = protocol_badge_colors(label, is_dark);
                    assert_readable(badge.fg, surface.blend(badge.bg));
                }
                for label in ["prod", "staging", "dev", "lab"] {
                    let env = environment_colors(label, is_dark).unwrap();
                    assert_readable(env.foreground, surface.blend(env.edge.opacity(0.12)));
                }
            }
        }
    }

    #[gpui_kit::test]
    fn switching_four_palettes_refreshes_component_colors_and_accent_overrides(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        for theme in ThemeRegistry::new().list() {
            cx.update(|cx| {
                let mode = if theme.is_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
                apply_ui_theme(mode, theme, cx);
                let p = UiSemanticPalette::current(cx);
                let colors = &cx.theme().colors;
                assert_eq!(colors.sidebar, p.sidebar);
                assert_eq!(colors.list_active, p.active_pill);
                assert_eq!(colors.selection, p.active_pill);
                assert_eq!(colors.scrollbar_thumb, p.border_strong);
                assert_eq!(colors.scrollbar_thumb_hover, p.text_secondary);
                assert_eq!(cx.theme().mono_font_size, p.font_body());
                let highlight = &cx.theme().highlight_theme;
                assert_eq!(highlight.style.editor_background, Some(p.card));
                assert_eq!(highlight.style.editor_line_number, Some(p.text_faint));
                assert_eq!(
                    highlight.style.editor_active_line_number,
                    Some(p.text_muted)
                );
                assert_eq!(highlight.style.editor_gutter_background, Some(p.card));
                assert_eq!(
                    highlight
                        .style
                        .syntax
                        .keyword
                        .as_ref()
                        .and_then(|style| style.color),
                    Some(p.accent_ink(p.card))
                );
                assert_eq!(
                    highlight
                        .style
                        .syntax
                        .string
                        .as_ref()
                        .and_then(|style| style.color),
                    Some(p.success_fg)
                );
                assert_readable(colors.button_primary_foreground, colors.button_primary);
                assert_readable(
                    colors.button_primary_foreground,
                    colors.button_primary_hover,
                );
                let terminal = p.term_bg;
                apply_ui_theme_with_accent(mode, theme, Some(RgbColor::from_hex(0xFBBF24)), cx);
                let overridden = UiSemanticPalette::current(cx);
                assert_eq!(overridden.term_bg, terminal);
                assert_eq!(color_hex(cx.theme().colors.ring), 0xFBBF24);
                assert_eq!(
                    cx.theme().colors.button_primary_foreground,
                    overridden.accent_fg
                );
                assert_eq!(
                    cx.theme()
                        .highlight_theme
                        .style
                        .syntax
                        .keyword
                        .as_ref()
                        .and_then(|style| style.color),
                    Some(overridden.accent_ink(overridden.card))
                );
            });
        }
    }

    #[gpui_kit::test]
    fn appearance_settings_project_corner_style_font_and_density_onto_theme(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use pipit_core::{AppSettings, CornerStyle, UiDensity};

        cx.update(gpui_kit::init);
        let registry = ThemeRegistry::with_builtins();
        let dark = registry.find_by_id(DARK_THEME_ID).unwrap();
        cx.update(|cx| {
            let mut settings = AppSettings::default();
            settings.corner_style = CornerStyle::Sharp;
            settings.ui_font_family = "Inter".into();
            settings.ui_font_size = 16.0;
            settings.ui_density = UiDensity::Compact;
            apply_ui_theme_from_settings(ThemeMode::Dark, dark, &settings, cx);

            let p = UiSemanticPalette::current(cx);
            assert_eq!(p.style.corner_style, CornerStyle::Sharp);
            assert_eq!(p.style.density, UiDensity::Compact);
            assert_eq!(p.radius_badge(), px(0.0));
            assert_eq!(p.radius_control(), px(0.0));
            assert_eq!(p.radius_card(), px(0.0));
            assert_eq!(p.radius_sheet(), px(0.0));
            assert_eq!(cx.theme().radius, px(0.0));
            assert_eq!(cx.theme().radius_lg, px(0.0));
            assert_eq!(cx.theme().font_family.as_ref(), "Inter");
            assert!(cx.theme().font_size > px(16.0));
            assert!(p.font_body() > px(13.0));
            let buttons = cx.global::<pipit_ui_controls::ButtonMetrics>();
            assert_eq!(buttons.height, p.style.control_h_sm());
            assert_eq!(buttons.radius, p.radius_control());
            assert_eq!(buttons.font_size, p.font_item());

            settings.corner_style = CornerStyle::Subtle;
            settings.ui_font_family.clear();
            settings.ui_font_size = AppSettings::DEFAULT_UI_FONT_SIZE;
            settings.ui_density = UiDensity::Comfortable;
            apply_ui_theme_from_settings(ThemeMode::Dark, dark, &settings, cx);

            let subtle = UiSemanticPalette::current(cx);
            assert_eq!(subtle.radius_control(), px(4.0));
            let buttons = cx.global::<pipit_ui_controls::ButtonMetrics>();
            assert_eq!(buttons.height, px(28.0));
            assert_eq!(buttons.radius, subtle.radius_control());
            assert_eq!(buttons.font_size, subtle.font_item());
            assert_eq!(subtle.radius_card(), px(6.0));
            assert_eq!(cx.theme().radius, px(4.0));
            assert_eq!(cx.theme().radius_lg, px(6.0));
            assert_eq!(cx.theme().font_size, px(16.0));
            assert_ne!(cx.theme().font_family.as_ref(), "Inter");
        });
    }
}
