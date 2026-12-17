//! Shared pure-Rust UI safety utilities and consistent GPUI layout primitives.

use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::*;

use crate::actions::ui_mono_font;
use crate::design_tokens::{
    CONTROL_HEIGHT_PRIMARY_PX, DARK_LIBRARY_ACTION_ACTIVE, DARK_LIBRARY_ACTION_BG,
    DARK_LIBRARY_ACTION_HOVER, LIBRARY_ACTION_DARK_FG, LIBRARY_ACTION_LIGHT_FG,
    LIGHT_LIBRARY_ACTION_ACTIVE, LIGHT_LIBRARY_ACTION_BG, LIGHT_LIBRARY_ACTION_HOVER, RADIUS_BADGE,
    SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_8, environment_colors, protocol_badge_colors,
};
use crate::ui_theme::UiSemanticPalette;

/// Start a fresh secret entry, discarding its mask, preedit and edit history too.
pub(crate) fn reset_secret_input(
    input: &Entity<InputState>,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    input.update(cx, |state, cx| {
        *state = InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(true);
    });
}

/// Strip ANSI / VT100 escape sequences (CSI, OSC, DCS/APC/PM/SOS, and 2-byte ESC sequences)
/// while preserving UTF-8 text, `\n`, and `\t`.
pub fn strip_ansi_escapes(input: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Ground,
        Esc,
        Csi,
        Osc,
        OscEsc,
        StringSeq,
        StringSeqEsc,
        Charset,
    }

    let mut out = String::with_capacity(input.len());
    let mut state = State::Ground;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match state {
            State::Ground => match ch {
                '\x1b' => state = State::Esc,
                '\r' => {
                    // Normalize CRLF -> LF and drop standalone CR overwrites.
                    if chars.peek() != Some(&'\n') {
                        // Ignore bare carriage returns used by terminal progress redraws.
                    }
                }
                '\n' | '\t' => out.push(ch),
                c if c.is_control() => {
                    // Drop stray non-printable control characters (BEL, BS, etc.).
                }
                c => out.push(c),
            },
            State::Esc => match ch {
                '[' => state = State::Csi,
                ']' => state = State::Osc,
                'P' | '_' | '^' | 'X' => state = State::StringSeq,
                '(' | ')' | '*' | '+' | '-' | '.' | '/' => state = State::Charset,
                _ => state = State::Ground,
            },
            State::Csi => {
                // CSI parameter/intermediate bytes are 0x20..=0x3F; final byte is 0x40..=0x7E.
                if ('\x40'..='\x7e').contains(&ch) {
                    state = State::Ground;
                }
            }
            State::Osc => match ch {
                '\x07' => state = State::Ground,
                '\x1b' => state = State::OscEsc,
                _ => {}
            },
            State::OscEsc => {
                if ch == '\\' {
                    state = State::Ground;
                } else if ch != '\x1b' {
                    state = State::Osc;
                }
            }
            State::StringSeq => {
                if ch == '\x1b' {
                    state = State::StringSeqEsc;
                }
            }
            State::StringSeqEsc => {
                if ch == '\\' {
                    state = State::Ground;
                } else if ch != '\x1b' {
                    state = State::StringSeq;
                }
            }
            State::Charset => {
                state = State::Ground;
            }
        }
    }

    out
}

/// Clamp a floating popup / context-menu origin `(x, y)` inside `(viewport_w, viewport_h)`
/// with a uniform edge `margin`. If the popup is larger than the viewport minus margins,
/// falls back cleanly to `margin`.
pub fn clamp_popup_origin(
    click: (f32, f32),
    popup: (f32, f32),
    viewport: (f32, f32),
    margin: f32,
) -> (f32, f32) {
    let m = margin.max(0.0);
    let max_x = (viewport.0 - popup.0 - m).max(m);
    let max_y = (viewport.1 - popup.1 - m).max(m);
    (click.0.clamp(m, max_x), click.1.clamp(m, max_y))
}

/// Flex-safe single-line truncating text container (`flex_1().min_w_0().overflow_hidden().whitespace_nowrap().truncate()`).
pub fn truncate_text(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .child(text.into())
}

/// Standardized modal dialog shell with bounded height, pinned header/footer, and scrollable body.
#[allow(clippy::too_many_arguments)]
pub fn modal_shell(
    scroll_id: impl Into<ElementId>,
    width: Pixels,
    viewport: Size<Pixels>,
    palette: &UiSemanticPalette,
    header: impl IntoElement,
    body: impl IntoElement,
    footer: Option<AnyElement>,
) -> Div {
    let max_w = px((f32::from(viewport.width) - SPACE_8).max(280.0));
    let max_h = px((f32::from(viewport.height) - SPACE_4 * 3.0).max(220.0));

    let mut shell = v_flex()
        .w(width)
        .max_w(max_w)
        .max_h(max_h)
        .overflow_hidden()
        .rounded(palette.radius_sheet())
        .bg(palette.popover)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .px(px(SPACE_4))
                .py(px(SPACE_3))
                .border_b_1()
                .border_color(palette.border_hairline)
                .child(header),
        )
        .child(
            v_flex()
                .id(scroll_id)
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .px(px(SPACE_4))
                .py(px(SPACE_3))
                .gap(px(SPACE_3))
                .child(body),
        );

    if let Some(footer_el) = footer {
        shell = shell.child(
            div()
                .flex_shrink_0()
                .w_full()
                .px(px(SPACE_4))
                .py(px(SPACE_3))
                .border_t_1()
                .border_color(palette.border_hairline)
                .child(footer_el),
        );
    }

    shell
}

/// Elevated setting card styled from `UiSemanticPalette`.
pub fn setting_card(palette: &UiSemanticPalette) -> Div {
    surface_card(palette)
        .w_full()
        .p(px(SPACE_4))
        .gap(px(SPACE_3))
}

/// Inset grouped card with flush rows and hairline dividers.
pub fn inset_group_card(palette: &UiSemanticPalette) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(palette.radius_card())
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
}

/// Hairline `1px` internal horizontal divider between rows inside an `inset_group_card`.
pub fn inset_group_divider(palette: &UiSemanticPalette) -> Div {
    div().w_full().h(px(1.0)).bg(palette.border_hairline)
}

/// Compact segmented control container.
pub fn segmented_shell(palette: &UiSemanticPalette) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(palette.radius_control())
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
}

/// Interactive option inside a `segmented_shell`, visually distinct from primary action buttons.
pub fn segmented_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &UiSemanticPalette,
) -> Stateful<Div> {
    let hover_bg = palette.hover;
    h_flex()
        .id(id)
        .h(palette.style.control_h_sm() - px(SPACE_1))
        .px(px(SPACE_2))
        .rounded(palette.radius_control_inner())
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(palette.font_item())
        .whitespace_nowrap()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .bg(if active {
            palette.segmented_bg
        } else {
            transparent_black()
        })
        .border_1()
        .border_color(if active {
            palette.border_subtle
        } else {
            transparent_black()
        })
        .text_color(if active {
            palette.text_primary
        } else {
            palette.text_secondary
        })
        .hover(move |s| if active { s } else { s.bg(hover_bg) })
        .child(label.into())
}

/// Subtle uppercase/section group header placed directly above an `inset_group_card`.
pub fn setting_group_title(title: &str, palette: &UiSemanticPalette) -> Div {
    div()
        .w_full()
        .px(px(SPACE_1))
        .pb(px(SPACE_1))
        .text_size(palette.font_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_secondary)
        .child(title.to_string())
}

/// A protocol label with its semantic tint and polarity-specific ink.
pub fn protocol_badge(protocol_label: &str, palette: &UiSemanticPalette) -> Div {
    let colors = protocol_badge_colors(protocol_label, palette.is_dark);
    badge_label(protocol_label.to_ascii_uppercase(), palette)
        .bg(colors.bg)
        .text_color(colors.fg)
        .font_family(ui_mono_font())
        .font_weight(FontWeight::SEMIBOLD)
}

/// Elevated card surface. Callers can provide their own padding and interaction.
pub fn surface_card(palette: &UiSemanticPalette) -> Div {
    v_flex()
        .min_w_0()
        .overflow_hidden()
        .rounded(palette.radius_card())
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
        .shadow_sm()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusChip {
    Neutral,
    Ok,
    Warn,
    Error,
    Accent,
}

pub fn status_chip(
    label: impl Into<SharedString>,
    status: StatusChip,
    p: &UiSemanticPalette,
) -> Div {
    let (fill, ink) = match status {
        StatusChip::Neutral => (p.bg_4, p.text_secondary),
        StatusChip::Ok => (p.success_bg, p.success_fg),
        StatusChip::Warn => (p.warning_bg, p.warning_fg),
        StatusChip::Error => (p.danger_bg, p.danger_fg),
        StatusChip::Accent => (p.accent_soft, p.accent_ink(p.bg_4.blend(p.accent_soft))),
    };
    badge_label(label, p)
        .px(px(SPACE_2))
        .py(px(SPACE_1))
        .text_size(p.font_caption())
        .bg(fill)
        .text_color(ink)
        .border_1()
        .border_color(p.border_hairline)
}

pub fn env_badge(label: &str, p: &UiSemanticPalette) -> Div {
    let Some(colors) = environment_colors(label, p.is_dark) else {
        return status_chip(label.to_owned(), StatusChip::Neutral, p);
    };
    badge_label(label.to_owned(), p)
        .bg(colors.edge.opacity(0.12))
        .text_color(colors.foreground)
}

pub fn kbd_cap(label: impl Into<SharedString>, on_primary: bool, p: &UiSemanticPalette) -> Div {
    let (fill, ink, border) = if on_primary {
        (p.accent_hover, p.accent_fg, p.accent_fg.opacity(0.40))
    } else {
        (p.bg_4, p.text_secondary, p.border_hairline)
    };
    badge_label(label, p)
        .font_family(ui_mono_font())
        .bg(fill)
        .text_color(ink)
        .border_1()
        .border_color(border)
}

fn badge_label(label: impl Into<SharedString>, p: &UiSemanticPalette) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .px(px(SPACE_1))
        .py(px(2.0))
        .rounded(p.radius_badge())
        .text_size(p.font_micro())
        .whitespace_nowrap()
        .child(label.into())
}

pub fn filter_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &UiSemanticPalette,
) -> Stateful<Div> {
    let hover_edge = palette.border_strong;
    h_flex()
        .id(id)
        .h(palette.style.control_h_sm())
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .px(px(SPACE_3))
        .rounded(palette.radius_pill())
        .border_1()
        .border_color(if active {
            transparent_black()
        } else {
            palette.border_subtle
        })
        .bg(if active {
            palette.text_primary
        } else {
            transparent_black()
        })
        .text_color(if active {
            palette.bg_0
        } else {
            palette.text_secondary
        })
        .text_size(palette.font_item())
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |style| {
            if active {
                style
            } else {
                style.border_color(hover_edge)
            }
        })
        .child(label.into())
}

pub fn section_header_rule(label: &str, count: usize, p: &UiSemanticPalette) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(SPACE_2))
        .text_size(p.font_caption())
        .text_color(p.text_secondary)
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(label.to_uppercase()),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_family(ui_mono_font())
                .child(count.to_string()),
        )
        .child(div().flex_1().min_w_0().h(px(1.0)).bg(p.border_hairline))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressTone {
    Default,
    Ok,
    Error,
}

pub fn progress_bar(fraction: f32, tone: ProgressTone, p: &UiSemanticPalette) -> Div {
    let fill = match tone {
        ProgressTone::Default => linear_gradient(
            90.0,
            linear_color_stop(p.accent, 0.0),
            linear_color_stop(p.accent_secondary, 1.0),
        ),
        ProgressTone::Ok => p.success_dot.into(),
        ProgressTone::Error => p.danger_dot.into(),
    };
    let fraction = if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, 1.0)
    };
    div()
        .w_full()
        .h(px(RADIUS_BADGE))
        .rounded(p.radius_badge())
        .bg(p.bg_4)
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(p.radius_badge())
                .bg(fill),
        )
}

pub fn avatar_badge(initials: impl Into<SharedString>, size: Pixels, p: &UiSemanticPalette) -> Div {
    h_flex()
        .items_center()
        .justify_center()
        .size(size)
        .flex_shrink_0()
        .rounded(p.radius_control())
        .bg(p.bg_4)
        .border_1()
        .border_color(p.border_subtle)
        .font_family(ui_mono_font())
        .font_weight(FontWeight::BOLD)
        .text_size(p.font_item())
        .text_color(p.text_secondary)
        .child(div().truncate().whitespace_nowrap().child(initials.into()))
}

/// Standard action geometry with GPUI button semantics and theme-backed variants.
pub fn action_button(id: impl Into<ElementId>, variant: ButtonVariant) -> Button {
    Button::new(id)
        .with_variant(variant)
        .with_size(px(CONTROL_HEIGHT_PRIMARY_PX))
}

/// Code toolbars use a dark surface in either application theme.
pub fn code_action_style(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(rgb(0x45465a).into())
        .foreground(rgb(0xdce0ee).into())
        .hover(rgb(0x303244).into())
        .active(rgb(0x45415f).into())
}

/// Shared neutral primary action colors `[bg, hover, active, fg]` for Hosts, Notes, and Snippets.
pub fn library_action_colors(is_dark: bool) -> [Hsla; 4] {
    if is_dark {
        [
            DARK_LIBRARY_ACTION_BG,
            DARK_LIBRARY_ACTION_HOVER,
            DARK_LIBRARY_ACTION_ACTIVE,
            LIBRARY_ACTION_DARK_FG,
        ]
    } else {
        [
            LIGHT_LIBRARY_ACTION_BG,
            LIGHT_LIBRARY_ACTION_HOVER,
            LIGHT_LIBRARY_ACTION_ACTIVE,
            LIBRARY_ACTION_LIGHT_FG,
        ]
    }
    .map(rgb)
    .map(Hsla::from)
}

/// Compact create action used by Hosts, Notes and Snippets with fixed neutral colors.
pub fn library_create_button(
    id: impl Into<ElementId>,
    palette: &UiSemanticPalette,
    cx: &App,
) -> Button {
    let [bg, hover, active, fg] = library_action_colors(palette.is_dark);
    let variant = ButtonCustomVariant::new(cx)
        .color(bg)
        .foreground(fg)
        .hover_foreground(fg)
        .hover(hover)
        .active(active);
    Button::new(id)
        .custom(variant)
        .small()
        .rounded(palette.radius_control())
        .bg(bg)
        .border_color(bg)
        .text_color(fg)
}

/// Responsive setting row: renders label/description + compact control inline when `stacked == false`,
/// or stacks label above wide/multi-button controls when `stacked == true` so controls never clip at 720px.
pub fn setting_row(
    label: &str,
    desc: &str,
    palette: &UiSemanticPalette,
    stacked: bool,
    control: impl IntoElement,
) -> AnyElement {
    let mut label_col = v_flex().min_w_0().gap(px(2.0)).child(
        truncate_text(label.to_string())
            .text_size(palette.font_item())
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_primary),
    );
    if !desc.is_empty() {
        label_col = label_col.child(
            truncate_text(desc.to_string())
                .text_size(palette.font_caption())
                .text_color(palette.text_muted),
        );
    }

    if stacked {
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(8.0))
            .child(label_col)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(control),
            )
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            .child(label_col.flex_1())
            .child(div().flex_shrink_0().child(control))
            .into_any_element()
    }
}

/// Uniform centered numeric stepper control (`-` | centered value | `+`).
pub fn stepper<F1, F2>(
    id_prefix: &'static str,
    value_text: impl Into<SharedString>,
    palette: &UiSemanticPalette,
    on_dec: F1,
    on_inc: F2,
) -> Div
where
    F1: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    F2: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(4.0))
        .child(
            Button::new((id_prefix, 0usize))
                .xsmall()
                .outline()
                .label("−")
                .on_click(on_dec),
        )
        .child(
            div()
                .min_w(px(52.0))
                .px(px(SPACE_1))
                .text_size(palette.font_item())
                .font_family(ui_mono_font())
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .whitespace_nowrap()
                .text_color(palette.text_primary)
                .child(value_text.into()),
        )
        .child(
            Button::new((id_prefix, 1usize))
                .xsmall()
                .outline()
                .label("+")
                .on_click(on_inc),
        )
}

/// Uniform `Size::Small` (24px) form input so `.mask_toggle()` and labels align cleanly.
pub fn small_input(state: &Entity<InputState>) -> Input {
    Input::new(state).small()
}

/// Uniform `Size::Small` compact toggle switch for settings and modal forms.
pub fn small_switch(id: impl Into<ElementId>) -> Switch {
    Switch::new(id).small()
}

#[cfg(test)]
mod tests {
    use super::{clamp_popup_origin, strip_ansi_escapes};

    #[test]
    fn strip_ansi_escapes_handles_csi_osc_and_utf8() {
        let raw = "\x1b[2J\x1b[H\x1b]0;shell title\x07\x1b[32mOK\x1b[0m: 连接成功\r\n\x1b]8;;https://example.com\x1b\\Link\x1b]8;;\x1b\\\n\tTab\x1b(B!";
        let cleaned = strip_ansi_escapes(raw);
        assert_eq!(cleaned, "OK: 连接成功\nLink\n\tTab!");
        assert!(!cleaned.contains('\x1b'));
        assert!(!cleaned.contains('\x07'));
    }

    #[test]
    fn strip_ansi_escapes_handles_dcs_and_plain_text() {
        let plain = "Hello, 世界 🚀\nLine 2";
        assert_eq!(strip_ansi_escapes(plain), plain);

        let dcs = "before\x1bP1$r0m\x1b\\after";
        assert_eq!(strip_ansi_escapes(dcs), "beforeafter");
    }

    #[test]
    fn clamp_popup_origin_respects_all_four_edges() {
        let viewport = (720.0, 480.0);
        let popup = (200.0, 180.0);
        let margin = 8.0;

        // Bottom-right overflow
        let (x, y) = clamp_popup_origin((690.0, 450.0), popup, viewport, margin);
        assert!(x >= margin && x + popup.0 <= viewport.0 - margin);
        assert!(y >= margin && y + popup.1 <= viewport.1 - margin);
        assert_eq!((x, y), (512.0, 292.0));

        // Top-left underflow
        let (x, y) = clamp_popup_origin((-10.0, 2.0), popup, viewport, margin);
        assert_eq!((x, y), (8.0, 8.0));

        // Interior pass-through
        let (x, y) = clamp_popup_origin((120.0, 90.0), popup, viewport, margin);
        assert_eq!((x, y), (120.0, 90.0));

        // Right-only overflow
        let (x, y) = clamp_popup_origin((650.0, 100.0), popup, viewport, margin);
        assert_eq!((x, y), (512.0, 100.0));

        // Bottom-only overflow
        let (x, y) = clamp_popup_origin((100.0, 420.0), popup, viewport, margin);
        assert_eq!((x, y), (100.0, 292.0));

        // Oversized popup falls back to margin
        let (x, y) = clamp_popup_origin((300.0, 300.0), (900.0, 700.0), viewport, margin);
        assert_eq!((x, y), (8.0, 8.0));
    }
}
