use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::color_picker::{ColorPickerState, ColorSelect};
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, RgbColor};
use uuid::Uuid;

use crate::i18n::tr;
use crate::ui_kit::inset_group_divider;
use crate::ui_theme::UiSemanticPalette;

use super::AppShell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HostColorAction {
    Clear,
    Set(RgbColor),
}

pub(super) struct HostColorPickerSpec<'a> {
    pub id_prefix: &'static str,
    pub selection: Option<HostColorAction>,
    pub picker: &'a Entity<ColorPickerState>,
}

pub(super) fn host_color_picker(
    spec: HostColorPickerSpec<'_>,
    palette: &UiSemanticPalette,
    lang: ResolvedLanguage,
    cx: &mut Context<AppShell>,
    on_change: impl Fn(&mut AppShell, HostColorAction, &mut Window, &mut Context<AppShell>) + 'static,
) -> Div {
    let HostColorPickerSpec {
        id_prefix,
        selection,
        picker,
    } = spec;
    let handler: Rc<dyn Fn(&mut AppShell, HostColorAction, &mut Window, &mut Context<AppShell>)> =
        Rc::new(on_change);
    let preset_colors = [
        ("red", RgbColor::new(214, 63, 75), "Red", "红色", 0xD63F4B),
        (
            "blue",
            RgbColor::new(56, 126, 215),
            "Blue",
            "蓝色",
            0x387ED7,
        ),
        (
            "green",
            RgbColor::new(38, 147, 95),
            "Green",
            "绿色",
            0x26935F,
        ),
        (
            "amber",
            RgbColor::new(219, 150, 41),
            "Amber",
            "琥珀色",
            0xDB9629,
        ),
    ];

    let mut presets = h_flex().flex_wrap().gap(px(6.0));
    let mut options: Vec<(HostColorAction, &'static str, Option<u32>, SharedString)> = Vec::new();
    options.push((
        HostColorAction::Clear,
        tr(lang, "No Color", "无颜色"),
        None,
        format!("{id_prefix}-color-none").into(),
    ));
    for (key, color, english, chinese, swatch) in preset_colors {
        options.push((
            HostColorAction::Set(color),
            tr(lang, english, chinese),
            Some(swatch),
            format!("{id_prefix}-color-{key}").into(),
        ));
    }
    for (action, label, swatch, id) in options {
        let button = Button::new(id)
            .small()
            .h(px(30.0))
            .rounded(palette.radius_control())
            .accessibility_label(label);
        let button = if selection == Some(action) {
            button.primary()
        } else {
            button.outline()
        };
        let picker = picker.clone();
        let handler = handler.clone();
        presets = presets.child(
            button
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.0))
                        .when_some(swatch, |row, swatch| {
                            row.child(
                                div()
                                    .size(px(10.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(rgb(swatch)),
                            )
                        })
                        .child(label),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    match action {
                        HostColorAction::Clear => {
                            picker.update(cx, |picker, cx| picker.clear_value(window, cx))
                        }
                        HostColorAction::Set(color) => picker.update(cx, |picker, cx| {
                            picker.set_value(hsla_from_rgb(color), window, cx)
                        }),
                    }
                    handler(this, action, window, cx);
                    cx.notify();
                })),
        );
    }

    let random_picker = picker.clone();
    let random_handler = handler.clone();
    let featured_colors = preset_colors
        .iter()
        .map(|(_, color, _, _, _)| hsla_from_rgb(*color))
        .collect();
    let color_select = ColorSelect::new(picker)
        .small()
        .featured_colors(featured_colors)
        .placeholder(tr(lang, "Choose a color", "选择颜色"))
        .accessibility_label(tr(lang, "Choose a color", "选择颜色"));
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .child(presets)
        .child(inset_group_divider(palette))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-color-picker")))
                        .flex_1()
                        .min_w_0()
                        .child(color_select)
                        .test_support(),
                )
                .child(
                    Button::new(SharedString::from(format!("{id_prefix}-color-random")))
                        .outline()
                        .small()
                        .h(px(28.0))
                        .rounded(palette.radius_control())
                        .icon(LucideIcon::Dices)
                        .label(tr(lang, "Random", "随机"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let color = random_host_color();
                            random_picker.update(cx, |picker, cx| {
                                picker.set_value(hsla_from_rgb(color), window, cx)
                            });
                            random_handler(this, HostColorAction::Set(color), window, cx);
                            cx.notify();
                        })),
                ),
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
