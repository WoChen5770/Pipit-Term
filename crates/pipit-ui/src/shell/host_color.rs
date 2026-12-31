use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerState};
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{HostColor, ResolvedLanguage, RgbColor};

use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

pub(super) fn resolved_host_tint(color: HostColor, accent: Hsla) -> Option<Hsla> {
    match color {
        HostColor::None => None,
        HostColor::Theme => Some(accent),
        HostColor::Custom(rgb) => Some(hsla_from_rgb(rgb)),
    }
}

pub(super) fn resolved_host_icon_color(color: HostColor, accent: Hsla, neutral: Hsla) -> Hsla {
    match color {
        HostColor::None => neutral,
        HostColor::Theme => accent,
        HostColor::Custom(rgb) => hsla_from_rgb(rgb),
    }
}

pub(super) fn no_color_swatch(size_px: f32, dash_px: f32, palette: &UiSemanticPalette) -> Div {
    div()
        .size(px(size_px))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .rounded_full()
        .bg(palette.input_bg)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .w(px(dash_px))
                .h(px(1.5))
                .rounded_full()
                .bg(palette.text_muted),
        )
}

pub(super) fn host_color_dot(
    id_prefix: &'static str,
    color: HostColor,
    picker: &Entity<ColorPickerState>,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
    cx: &mut Context<AppShell>,
) -> Div {
    let open = picker.read(cx).is_open();
    let label = match color {
        HostColor::None => tr(
            lang,
            "Host color: No color (click to choose custom color)",
            "主机颜色：无颜色（点击选择自定义颜色）",
        ),
        HostColor::Theme => tr(
            lang,
            "Host color: Follow theme (click to choose custom color)",
            "主机颜色：跟随主题（点击选择自定义颜色）",
        ),
        HostColor::Custom(_) => tr(
            lang,
            "Host color: Custom (click to change)",
            "主机颜色：自定义（点击修改）",
        ),
    };
    let toggle = picker.clone();
    let focus_handle = picker.read(cx).focus_handle(cx);
    let accent = palette.accent;
    let tint = resolved_host_tint(color, palette.accent);
    let dot = div()
        .id(SharedString::from(format!("{id_prefix}-color-dot")))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(22.0))
        .rounded_full()
        .border_1()
        .border_color(if open {
            palette.accent
        } else if tint.is_some() {
            palette.border_strong
        } else {
            palette.border_subtle
        })
        .bg(tint.unwrap_or(palette.input_bg))
        .when(tint.is_none(), |el| {
            el.child(
                div()
                    .w(px(8.0))
                    .h(px(1.5))
                    .rounded_full()
                    .bg(palette.text_muted),
            )
        })
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .hover(move |el| el.border_color(accent))
        .focus_visible(move |el| el.border_color(accent))
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
        .role(Role::Button)
        .aria_label(label.to_owned())
        .aria_expanded(open)
        .on_click(cx.listener(move |_this, _, window, cx| {
            let opened = toggle.update(cx, |picker, cx| {
                picker.toggle_open(cx);
                picker.is_open()
            });
            if opened {
                window.focus(&focus_handle, cx);
            }
            cx.notify();
        }))
        .test_support();

    let mode_chip = |id: &'static str,
                     chip_label: &'static str,
                     target: HostColor,
                     active: bool,
                     cx: &mut Context<AppShell>| {
        let hover_bg = palette.hover;
        let active_bg = if target.is_theme() {
            palette.accent_soft
        } else {
            palette.active_pill
        };
        let active_border = if target.is_theme() {
            palette.accent_line
        } else {
            palette.border_strong
        };
        let active_fg = if target.is_theme() {
            palette.accent_ink(palette.card.blend(palette.accent_soft))
        } else {
            palette.active_pill_fg
        };
        h_flex()
            .id(id)
            .role(Role::Button)
            .tab_stop(true)
            .focusable()
            .aria_label(chip_label)
            .h(px(24.0))
            .px(px(8.0))
            .gap(px(5.0))
            .items_center()
            .rounded(palette.radius_control())
            .cursor_pointer()
            .border_1()
            .border_color(if active {
                active_border
            } else {
                transparent_black()
            })
            .bg(if active { active_bg } else { palette.bg_2 })
            .hover(move |style| if active { style } else { style.bg(hover_bg) })
            .focus_visible(move |style| style.border_color(accent))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                    editor.set_color(target, window, cx);
                }
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                        editor.set_color(target, window, cx);
                    }
                }
            }))
            .when(target.is_theme(), |chip| {
                chip.child(
                    div()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(accent)
                        .flex_shrink_0(),
                )
            })
            .child(
                div()
                    .text_size(palette.font_caption())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        active_fg
                    } else {
                        palette.text_secondary
                    })
                    .child(chip_label),
            )
            .test_support()
    };

    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .relative()
        .min_w_0()
        .child(dot)
        .child(mode_chip(
            "host-editor-color-none",
            tr(lang, "No color", "无颜色"),
            HostColor::None,
            color == HostColor::None,
            cx,
        ))
        .child(mode_chip(
            "host-editor-color-theme",
            tr(lang, "Follow theme", "跟随主题"),
            HostColor::Theme,
            color == HostColor::Theme,
            cx,
        ))
        .child(
            div()
                .absolute()
                .top(px(26.0))
                .left(px(0.0))
                .w(px(0.0))
                .h(px(0.0))
                .overflow_hidden()
                .child(ColorPicker::new(picker).anchor(Anchor::TopLeft)),
        )
}

pub(super) fn hsla_from_rgb(color: RgbColor) -> Hsla {
    rgb(color.to_u32()).into()
}

pub(super) fn rgb_color_from_hsla(color: Hsla) -> RgbColor {
    let rgba: Rgba = color.into();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    RgbColor::new(channel(rgba.r), channel(rgba.g), channel(rgba.b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn host_color_modes_resolve_none_theme_and_custom_tints() {
        let custom = RgbColor::new(17, 34, 51);
        let neutral: Hsla = rgb(0x555555).into();
        for accent in [rgb(0x1C66BE).into(), rgb(0x423F3B).into()] {
            assert_eq!(resolved_host_tint(HostColor::None, accent), None);
            assert_eq!(resolved_host_tint(HostColor::Theme, accent), Some(accent));
            assert_eq!(
                resolved_host_tint(HostColor::Custom(custom), accent),
                Some(hsla_from_rgb(custom))
            );
            assert_eq!(
                resolved_host_icon_color(HostColor::None, accent, neutral),
                neutral
            );
            assert_eq!(
                resolved_host_icon_color(HostColor::Theme, accent, neutral),
                accent
            );
            assert_eq!(
                resolved_host_icon_color(HostColor::Custom(custom), accent, neutral),
                hsla_from_rgb(custom)
            );
        }
    }

    #[::core::prelude::v1::test]
    fn hsla_round_trip_preserves_rgb_channels() {
        for color in [
            RgbColor::new(214, 63, 75),
            RgbColor::new(56, 126, 215),
            RgbColor::new(38, 147, 95),
            RgbColor::new(219, 150, 41),
            RgbColor::new(17, 34, 51),
        ] {
            assert_eq!(rgb_color_from_hsla(hsla_from_rgb(color)), color);
        }
    }
}
