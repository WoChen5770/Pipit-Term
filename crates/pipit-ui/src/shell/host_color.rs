use gpui_kit::base::Disableable;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, RgbColor};
use pipit_ui_controls::Button;

use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

pub(super) fn resolved_host_color(color: Option<RgbColor>, accent: Hsla) -> Hsla {
    color.map_or(accent, hsla_from_rgb)
}

pub(super) fn host_color_dot(
    id_prefix: &'static str,
    color: Option<RgbColor>,
    picker: &Entity<ColorPickerState>,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
    cx: &mut Context<AppShell>,
) -> Div {
    let open = picker.read(cx).is_open();
    let label = tr(
        lang,
        "Host color (unset follows theme)",
        "主机颜色（未设置时跟随主题）",
    );
    let toggle = picker.clone();
    let focus_handle = picker.read(cx).focus_handle(cx);
    let accent = palette.accent;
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
        } else if color.is_some() {
            palette.border_strong
        } else {
            palette.border_subtle
        })
        .bg(resolved_host_color(color, palette.accent))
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

    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .relative()
        .flex_shrink_0()
        .child(dot)
        .child(
            Button::new("host-editor-color-theme")
                .ghost()
                .xsmall()
                .label(tr(lang, "Follow theme", "跟随主题"))
                .disabled(color.is_none())
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(ActiveModal::HostEditor(editor)) = this.active_modal.as_mut() {
                        editor.reset_color(window, cx);
                    }
                })),
        )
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
    fn unset_host_colors_follow_the_current_accent_without_changing_custom_colors() {
        let custom = RgbColor::new(17, 34, 51);
        for accent in [rgb(0x2F80ED).into(), rgb(0xE64A86).into()] {
            assert_eq!(resolved_host_color(None, accent), accent);
            assert_eq!(
                resolved_host_color(Some(custom), accent),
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
