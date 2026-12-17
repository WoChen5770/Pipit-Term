use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, RgbColor};
use uuid::Uuid;

use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

use super::AppShell;

pub(super) fn host_color_dot(
    id_prefix: &'static str,
    color: Option<RgbColor>,
    picker: &Entity<ColorPickerState>,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
    cx: &mut Context<AppShell>,
) -> Div {
    let open = picker.read(cx).is_open();
    let label = tr(lang, "Choose a color", "选择颜色");
    let toggle = picker.clone();
    let focus_handle = picker.read(cx).focus_handle(cx);
    let dot = div()
        .id(SharedString::from(format!("{id_prefix}-color-dot")))
        .flex_shrink_0()
        .size(px(16.0))
        .rounded_full()
        .border_1()
        .border_color(if open {
            palette.accent
        } else {
            palette.border_strong
        })
        .when_some(color, |el, color| el.bg(hsla_from_rgb(color)))
        .when(color.is_none(), |el| el.bg(palette.card))
        .cursor_pointer()
        .hover(|el| el.border_color(palette.accent))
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

    div().relative().flex_shrink_0().child(dot).child(
        div()
            .absolute()
            .top(px(0.0))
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

pub(super) fn random_host_color() -> RgbColor {
    let bytes = Uuid::new_v4().into_bytes();
    let seed = u64::from_le_bytes(bytes[..8].try_into().expect("UUID has 16 bytes"));
    random_host_color_from(seed)
}

fn random_host_color_from(seed: u64) -> RgbColor {
    let hue = (seed % 360) as f32;
    let saturation = 0.62 + ((seed >> 16) % 18) as f32 / 100.0;
    let lightness = 0.44 + ((seed >> 32) % 10) as f32 / 100.0;
    hsl_to_rgb(hue, saturation, lightness)
}

fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> RgbColor {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let segment = (hue.rem_euclid(360.0) / 60.0) as u8;
    let x = chroma * (1.0 - ((hue.rem_euclid(360.0) / 60.0) % 2.0 - 1.0).abs());
    let (red, green, blue) = match segment {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let match_lightness = lightness - chroma / 2.0;
    RgbColor::new(
        ((red + match_lightness) * 255.0).round() as u8,
        ((green + match_lightness) * 255.0).round() as u8,
        ((blue + match_lightness) * 255.0).round() as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn random_host_colors_are_saturated_and_seeded() {
        let first = random_host_color_from(42);
        assert_eq!(first, random_host_color_from(42));
        for seed in 0..64 {
            let color = random_host_color_from(seed);
            let channels = [color.r, color.g, color.b];
            assert!(channels.iter().max().unwrap() - channels.iter().min().unwrap() > 40);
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
