//! Custom macOS window controls for the app's transparent, full-size title bars.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::ResolvedLanguage;

use crate::i18n::tr;

pub(crate) const CONTROLS_WIDTH_PX: f32 = 68.0;
const GROUP_PADDING_LEFT_PX: f32 = 5.0;
const GROUP_PADDING_RIGHT_PX: f32 = 9.0;
const BUTTON_SIZE_PX: f32 = 18.0;
const DOT_SIZE_PX: f32 = 12.0;
const GLYPH_SIZE_PX: f32 = 8.0;
const FULLSCREEN_GLYPH_SIZE_PX: f32 = 7.0;
const FULLSCREEN_GLYPH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14"><path d="M1 1h8L1 9zM13 13H5l8-8z"/></svg>"#;

#[derive(Clone, Copy)]
pub(crate) struct WindowChromeState {
    active: bool,
    dark: bool,
    fullscreen: bool,
}

impl WindowChromeState {
    pub(crate) fn current(window: &Window, dark: bool) -> Self {
        Self {
            active: window.is_window_active(),
            dark,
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
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let group = h_flex()
        .w(px(CONTROLS_WIDTH_PX))
        .h_full()
        .flex_shrink_0()
        .items_center()
        .pl(px(GROUP_PADDING_LEFT_PX))
        .pr(px(GROUP_PADDING_RIGHT_PX));

    if state.fullscreen {
        return group;
    }

    group
        .child(window_control_button(
            "mac-window-close",
            tr(lang, "Close Window", "关闭窗口"),
            dot_style(state, CLOSE_COLORS),
            ControlGlyph::Icon(LucideIcon::X),
            on_close,
        ))
        .child(window_control_button(
            "mac-window-minimize",
            tr(lang, "Minimize", "最小化"),
            dot_style(state, MINIMIZE_COLORS),
            ControlGlyph::Icon(LucideIcon::Minus),
            move |_, window, _| window.minimize_window(),
        ))
        .child(window_control_button(
            "mac-window-zoom",
            tr(lang, "Enter Full Screen", "进入全屏"),
            dot_style(state, FULLSCREEN_COLORS),
            ControlGlyph::Fullscreen,
            move |event, window, _| {
                if event.modifiers().alt {
                    window.zoom_window();
                } else {
                    window.toggle_fullscreen();
                }
            },
        ))
}

fn dot_style(state: WindowChromeState, colors: DotColors) -> DotStyle {
    if state.active {
        DotStyle {
            fill: rgb(colors.fill).into(),
            border: rgb(colors.border).into(),
            glyph: Some(rgb(colors.glyph).into()),
        }
    } else {
        DotStyle {
            fill: rgb(if state.dark { 0x555961 } else { 0xD2D5DA }).into(),
            border: rgb(if state.dark { 0x6F747C } else { 0xB4B8BE }).into(),
            glyph: None,
        }
    }
}

fn window_control_button(
    id: &'static str,
    label: &'static str,
    dot: DotStyle,
    glyph: ControlGlyph,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover_group = SharedString::from(format!("{id}-hover"));
    let dot = div()
        .size(px(DOT_SIZE_PX))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(dot.fill)
        .border_1()
        .border_color(dot.border)
        .group_hover(hover_group.clone(), |style| style.opacity(0.9))
        .when_some(dot.glyph, |dot, glyph_color| {
            dot.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.0)
                    .group_hover(hover_group.clone(), |style| style.opacity(1.0))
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
        });

    Button::new(id)
        .text()
        .size(px(BUTTON_SIZE_PX))
        .flex_shrink_0()
        .p_0()
        .rounded_full()
        .tab_stop(false)
        .occlude()
        .accessibility_label(label)
        .group(hover_group)
        .on_click(on_click)
        .child(dot)
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Context, IntoElement, Render, Subscription, TestAppContext, Window,
        WindowBounds, WindowOptions, px, size,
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
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut state = WindowChromeState::current(window, false);
            state.fullscreen |= self.force_fullscreen;
            render(ResolvedLanguage::ZhCn, state, |_, window, _| {
                window.remove_window()
            })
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
