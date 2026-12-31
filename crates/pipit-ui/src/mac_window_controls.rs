//! Custom macOS window controls for the app's transparent, full-size title bars.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;
use pipit_core::ResolvedLanguage;

use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

pub(crate) const CONTROLS_WIDTH_PX: f32 = 72.0;
const FULLSCREEN_LEFT_SPACER_PX: f32 = 12.0;
const GROUP_PADDING_LEFT_PX: f32 = 10.0;
const GROUP_PADDING_RIGHT_PX: f32 = 8.0;
const BUTTON_SIZE_PX: f32 = 18.0;
const DOT_SIZE_PX: f32 = 12.0;
const GLYPH_SIZE_PX: f32 = 8.0;
const FULLSCREEN_GLYPH_SIZE_PX: f32 = 7.0;
const FULLSCREEN_GLYPH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14"><path d="M1 1h8L1 9zM13 13H5l8-8z"/></svg>"#;

#[derive(Clone, Copy)]
pub(crate) struct WindowChromeState {
    active: bool,
    fullscreen: bool,
}

impl WindowChromeState {
    pub(crate) fn current(window: &Window, _dark: bool) -> Self {
        Self {
            active: window.is_window_active(),
            fullscreen: window.is_fullscreen(),
        }
    }
}

struct DotColors {
    fill: u32,
    border: u32,
    glyph: u32,
}

struct DotStyle {
    fill: Hsla,
    border: Hsla,
    glyph: Option<Hsla>,
}

#[derive(Clone, Copy)]
enum ControlGlyph {
    Icon(LucideIcon),
    Fullscreen,
}

#[derive(Default)]
struct ControlsHoverState {
    hovered_buttons: [bool; 3],
    pressed_button: Option<usize>,
}

impl ControlsHoverState {
    fn is_hovered(&self) -> bool {
        self.hovered_buttons.iter().any(|&hovered| hovered)
    }
}

const CLOSE_COLORS: DotColors = DotColors {
    fill: 0xFD5F57,
    border: 0xE0453C,
    glyph: 0x5B0000,
};

const MINIMIZE_COLORS: DotColors = DotColors {
    fill: 0xFDBB2D,
    border: 0xDF9C22,
    glyph: 0x744400,
};

const FULLSCREEN_COLORS: DotColors = DotColors {
    fill: 0x28C840,
    border: 0x24AB2B,
    glyph: 0x004D00,
};

pub(crate) fn install(window: &mut Window) {
    window.set_native_titlebar_visibility(false);
}

pub(crate) fn render(
    lang: ResolvedLanguage,
    state: WindowChromeState,
    window: &mut Window,
    cx: &mut App,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    if state.fullscreen {
        return h_flex()
            .w(px(FULLSCREEN_LEFT_SPACER_PX))
            .h_full()
            .flex_shrink_0();
    }

    let group = h_flex()
        .w(px(CONTROLS_WIDTH_PX))
        .h_full()
        .flex_shrink_0()
        .items_center()
        .pl(px(GROUP_PADDING_LEFT_PX))
        .pr(px(GROUP_PADDING_RIGHT_PX));

    let palette = UiSemanticPalette::current(cx);
    let hover_state = window.use_state(cx, |_, _| ControlsHoverState::default());
    let (hovered, pressed_button) = {
        let hover = hover_state.read(cx);
        (hover.is_hovered(), hover.pressed_button)
    };
    let show_active = state.active || hovered;
    let glyphs_visible = hovered;

    group
        .child(window_control_button(
            0,
            "mac-window-close",
            tr(lang, "Close Window", "关闭窗口"),
            dot_style(
                show_active,
                palette,
                CLOSE_COLORS,
                pressed_button == Some(0),
            ),
            ControlGlyph::Icon(LucideIcon::X),
            glyphs_visible,
            hover_state.clone(),
            on_close,
        ))
        .child(window_control_button(
            1,
            "mac-window-minimize",
            tr(lang, "Minimize", "最小化"),
            dot_style(
                show_active,
                palette,
                MINIMIZE_COLORS,
                pressed_button == Some(1),
            ),
            ControlGlyph::Icon(LucideIcon::Minus),
            glyphs_visible,
            hover_state.clone(),
            move |_, window, _| window.minimize_window(),
        ))
        .child(window_control_button(
            2,
            "mac-window-zoom",
            tr(lang, "Enter Full Screen", "进入全屏"),
            dot_style(
                show_active,
                palette,
                FULLSCREEN_COLORS,
                pressed_button == Some(2),
            ),
            ControlGlyph::Fullscreen,
            glyphs_visible,
            hover_state,
            move |event, window, _| {
                if event.modifiers().alt {
                    window.zoom_window();
                } else {
                    window.toggle_fullscreen();
                }
            },
        ))
}

fn dot_style(
    show_active: bool,
    palette: UiSemanticPalette,
    colors: DotColors,
    pressed: bool,
) -> DotStyle {
    if show_active {
        let base_fill: Hsla = rgb(colors.fill).into();
        let base_border: Hsla = rgb(colors.border).into();
        let shade = Hsla::from(rgb(0x000000)).opacity(0.16);
        DotStyle {
            fill: if pressed {
                base_fill.blend(shade)
            } else {
                base_fill
            },
            border: if pressed {
                base_border.blend(shade)
            } else {
                base_border
            },
            glyph: Some(rgb(colors.glyph).into()),
        }
    } else {
        DotStyle {
            fill: palette.border_subtle,
            border: palette.border_strong,
            glyph: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn window_control_button(
    index: usize,
    id: &'static str,
    label: &'static str,
    dot: DotStyle,
    glyph: ControlGlyph,
    glyphs_visible: bool,
    hover_state: Entity<ControlsHoverState>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let glyph_color = dot.glyph;
    let dot = div()
        .size(px(DOT_SIZE_PX))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(dot.fill)
        .border_1()
        .border_color(dot.border);
    let dot = if let Some(glyph_color) = glyph_color.filter(|_| glyphs_visible) {
        dot.child(
            div()
                .id(SharedString::from(format!("{id}-glyph")))
                .flex()
                .items_center()
                .justify_center()
                .test_support()
                .child(match glyph {
                    ControlGlyph::Icon(icon) => Icon::new(icon)
                        .size(px(GLYPH_SIZE_PX))
                        .text_color(glyph_color)
                        .into_any_element(),
                    ControlGlyph::Fullscreen => svg()
                        .data(FULLSCREEN_GLYPH_SVG)
                        .size(px(FULLSCREEN_GLYPH_SIZE_PX))
                        .text_color(glyph_color)
                        .into_any_element(),
                }),
        )
    } else {
        dot
    };

    let press_state = hover_state.clone();
    let click_state = hover_state.clone();
    Button::new(id)
        .text()
        .size(px(BUTTON_SIZE_PX))
        .flex_shrink_0()
        .p_0()
        .rounded_full()
        .tab_stop(false)
        .occlude()
        .accessibility_label(label)
        .on_hover(move |hovered, _, cx| {
            let hovered = *hovered;
            hover_state.update(cx, |state, cx| {
                let mut changed = false;
                if state.hovered_buttons[index] != hovered {
                    state.hovered_buttons[index] = hovered;
                    changed = true;
                }
                if !hovered && state.pressed_button == Some(index) {
                    state.pressed_button = None;
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            press_state.update(cx, |state, cx| {
                if state.pressed_button != Some(index) {
                    state.pressed_button = Some(index);
                    cx.notify();
                }
            });
        })
        .on_click(move |event, window, cx| {
            click_state.update(cx, |state, cx| {
                if state.pressed_button.take().is_some() {
                    cx.notify();
                }
            });
            on_click(event, window, cx);
        })
        .child(dot)
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::{TestSupportExt as _, TestWindowExt};
    use gpui_kit::{
        AppContext, Bounds, Context, InteractiveElement, IntoElement, ParentElement, Render,
        Styled, Subscription, TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
    };
    use pipit_core::ResolvedLanguage;

    use super::{CONTROLS_WIDTH_PX, WindowChromeState, render};

    struct ControlsFixture {
        _bounds: Subscription,
        force_fullscreen: bool,
    }

    impl ControlsFixture {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            Self {
                _bounds: cx.observe_window_bounds(window, |_, _, cx| cx.notify()),
                force_fullscreen: false,
            }
        }

        fn fullscreen(window: &mut Window, cx: &mut Context<Self>) -> Self {
            Self {
                _bounds: cx.observe_window_bounds(window, |_, _, cx| cx.notify()),
                force_fullscreen: true,
            }
        }
    }

    impl Render for ControlsFixture {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let mut state = WindowChromeState::current(window, false);
            state.active = true;
            state.fullscreen |= self.force_fullscreen;
            div()
                .id("controls-fixture")
                .size_full()
                .test_support()
                .child(render(
                    ResolvedLanguage::ZhCn,
                    state,
                    window,
                    cx,
                    |_, window, _| window.remove_window(),
                ))
        }
    }

    #[gpui_kit::test]
    fn renders_accessible_compact_controls_and_hides_them_in_fullscreen(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let handle = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(420.0), px(320.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| ControlsFixture::new(window, cx))
            })
            .unwrap()
            .0
        });

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let close = window.find("mac-window-close");
            let minimize = window.find("mac-window-minimize");
            let zoom = window.find("mac-window-zoom");
            assert!(close.visible());
            assert!(minimize.visible());
            assert!(zoom.visible());
            assert_eq!(close.label(), Some("关闭窗口"));
            assert_eq!(minimize.label(), Some("最小化"));
            assert_eq!(zoom.label(), Some("进入全屏"));
            assert!(close.bounds().right() <= minimize.bounds().left());
            assert!(minimize.bounds().right() <= zoom.bounds().left());
            assert!(zoom.bounds().right() <= px(CONTROLS_WIDTH_PX));
            for glyph in [
                "mac-window-close-glyph",
                "mac-window-minimize-glyph",
                "mac-window-zoom-glyph",
            ] {
                assert!(window.try_find(glyph).is_none());
            }

            window.hover("mac-window-close", cx);
            window.render_frame(cx);
            for glyph in [
                "mac-window-close-glyph",
                "mac-window-minimize-glyph",
                "mac-window-zoom-glyph",
            ] {
                assert!(
                    window.try_find(glyph).is_some_and(|glyph| glyph.visible()),
                    "hovering one control must reveal all control glyphs"
                );
            }

            window.hover("controls-fixture", cx);
            window.render_frame(cx);
            for glyph in [
                "mac-window-close-glyph",
                "mac-window-minimize-glyph",
                "mac-window-zoom-glyph",
            ] {
                assert!(window.try_find(glyph).is_none());
            }

            window.click("mac-window-zoom", cx);
            assert!(window.is_fullscreen());
            window.remove_window();
        })
        .unwrap();

        let fullscreen_handle = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(420.0), px(320.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| ControlsFixture::fullscreen(window, cx))
            })
            .unwrap()
            .0
        });
        cx.update_window(fullscreen_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("mac-window-close").is_none());
            assert!(window.try_find("mac-window-minimize").is_none());
            assert!(window.try_find("mac-window-zoom").is_none());
            window.remove_window();
        })
        .unwrap();
    }
}
