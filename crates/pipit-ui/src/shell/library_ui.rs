//! Resources-library geometry with colors and global style tokens from the active application palette.
use crate::design_tokens::UiStyle;
use crate::ui_theme::UiSemanticPalette;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

#[derive(Clone, Copy)]
pub(super) struct LibraryPalette {
    pub dark: bool,
    pub style: UiStyle,
    pub bg: Hsla,
    pub side: Hsla,
    pub panel: Hsla,
    pub raised: Hsla,
    pub hover: Hsla,
    pub text: Hsla,
    pub text2: Hsla,
    pub muted: Hsla,
    pub dim: Hsla,
    pub line: Hsla,
    pub line2: Hsla,
    pub accent: Hsla,
    pub primary: Hsla,
    pub primary_hover: Hsla,
    pub primary_fg: Hsla,
    pub soft: Hsla,
    pub accent_line: Hsla,
    pub mint: Hsla,
    pub mint_soft: Hsla,
    pub amber: Hsla,
    pub red: Hsla,
    pub code: Hsla,
    pub code_text: Hsla,
    pub code_accent: Hsla,
}
impl LibraryPalette {
    pub fn current(cx: &App) -> Self {
        Self::from_semantic(UiSemanticPalette::current(cx))
    }
    fn from_semantic(p: UiSemanticPalette) -> Self {
        Self {
            dark: p.is_dark,
            style: p.style,
            bg: p.canvas,
            side: p.sidebar,
            panel: p.card,
            raised: p.card_hover,
            hover: p.hover,
            text: p.text_primary,
            text2: p.text_secondary,
            muted: p.text_muted,
            dim: p.text_faint,
            line: p.border_hairline,
            line2: p.border_subtle,
            accent: p.accent_ink(p.canvas.blend(p.active_pill)),
            primary: p.accent,
            primary_hover: p.accent_hover,
            primary_fg: p.accent_fg,
            soft: p.active_pill,
            accent_line: p.accent_line,
            mint: p.success_fg,
            mint_soft: p.success_bg,
            amber: p.warning_fg,
            red: p.danger_fg,
            code: p.term_bg,
            code_text: p.text_primary,
            code_accent: p.accent_ink(p.term_bg),
        }
    }
    pub fn semantic(self, cx: &App) -> UiSemanticPalette {
        UiSemanticPalette::current(cx)
    }
}
#[derive(Clone, Copy)]
pub(super) struct LibraryMetrics {
    pub sidebar: f32,
    pub list: f32,
    pub detail_x: f32,
    pub detail_y: f32,
    pub note_x: f32,
    pub note_y: f32,
    pub title: f32,
    pub header_pad: f32,
    pub header_min: f32,
}
impl LibraryMetrics {
    pub fn new(width: f32) -> Self {
        if width >= 1550. {
            Self {
                sidebar: 212.,
                list: 304.,
                detail_x: 43.,
                detail_y: 33.,
                note_x: 48.,
                note_y: 30.,
                title: 27.,
                header_pad: 27.,
                header_min: 91.,
            }
        } else if width <= 980. {
            Self {
                sidebar: 0.,
                list: 260.,
                detail_x: 23.,
                detail_y: 23.,
                note_x: 23.,
                note_y: 23.,
                title: 22.,
                header_pad: 21.,
                header_min: 80.,
            }
        } else if width <= 1190. {
            Self {
                sidebar: 190.,
                list: 252.,
                detail_x: 23.,
                detail_y: 25.,
                note_x: 23.,
                note_y: 23.,
                title: 22.,
                header_pad: 21.,
                header_min: 91.,
            }
        } else {
            Self {
                sidebar: 212.,
                list: 286.,
                detail_x: 31.,
                detail_y: 28.,
                note_x: 35.,
                note_y: 25.,
                title: 25.,
                header_pad: 27.,
                header_min: 91.,
            }
        }
    }
}
pub(super) fn mono() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Menlo"
    }
    #[cfg(target_os = "windows")]
    {
        "Consolas"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "monospace"
    }
}
pub(super) fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    let data = match name {
        "host" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="7" rx="2"/><rect x="3" y="13" width="18" height="7" rx="2"/><path d="M7 7.5h.01M7 16.5h.01"/></svg>"#
        }
        "folder" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2z"/></svg>"#
        }
        "code" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M8 7l-5 5 5 5M16 7l5 5-5 5M14 4l-4 16"/></svg>"#
        }
        "note" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3h9l4 4v14H6zM14 3v5h5M9 13h7M9 17h5"/></svg>"#
        }
        "transfer" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M7 4v14m0 0l-3-3m3 3l3-3M17 20V6m0 0l-3 3m3-3l3 3"/></svg>"#
        }
        "lock" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="10" width="16" height="11" rx="2.5"/><path d="M8 10V7a4 4 0 118 0v3"/></svg>"#
        }
        "gear" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M4.9 19.1L7 17M17 7l2.1-2.1"/></svg>"#
        }
        "search" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><path d="M20 20l-4-4"/></svg>"#
        }
        "plus" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5v14M5 12h14"/></svg>"#
        }
        "x" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M6 6l12 12M18 6L6 18"/></svg>"#
        }
        "star" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l2.7 5.8 6.3.7-4.7 4.3 1.3 6.2L12 17l-5.6 3 1.3-6.2L3 9.5l6.3-.7z"/></svg>"#
        }
        "pin" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M9 3h6l-1 6 4 4v2H6v-2l4-4zM12 15v7"/></svg>"#
        }
        "clock" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>"#
        }
        "chevron" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M9 6l6 6-6 6"/></svg>"#
        }
        "down" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M6 9l6 6 6-6"/></svg>"#
        }
        "arrow" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14M13 6l6 6-6 6"/></svg>"#
        }
        "info" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/></svg>"#
        }
        "sun" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.5 1.5M17.5 17.5L19 19M5 19l1.5-1.5M17.5 6.5L19 5"/></svg>"#
        }
        "moon" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M20 14.5A8 8 0 019.5 4 8 8 0 1020 14.5z"/></svg>"#
        }
        "copy" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 00-2-2H6a2 2 0 00-2 2v8a2 2 0 002 2h2"/></svg>"#
        }
        "edit" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4"/></svg>"#
        }
        "more" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><circle cx="5" cy="12" r=".7"/><circle cx="12" cy="12" r=".7"/><circle cx="19" cy="12" r=".7"/></svg>"#
        }
        "term" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M5 8l5 4-5 4M12 17h7"/></svg>"#
        }
        "check" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12.5l4.5 4.5L19 7"/></svg>"#
        }
        "link" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M10 14a4 4 0 005.7 0l3-3a4 4 0 00-5.7-5.7l-1 1M14 10a4 4 0 00-5.7 0l-3 3a4 4 0 005.7 5.7l1-1"/></svg>"#
        }
        "unlink" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M8 16l-1 1a3.5 3.5 0 01-5-5l3-3a3.5 3.5 0 015 0M16 8l1-1a3.5 3.5 0 015 5l-3 3a3.5 3.5 0 01-5 0M3 3l18 18"/></svg>"#
        }
        "all" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="4" width="6" height="6" rx="1"/><rect x="14" y="4" width="6" height="6" rx="1"/><rect x="4" y="14" width="6" height="6" rx="1"/><rect x="14" y="14" width="6" height="6" rx="1"/></svg>"#
        }
        "sort" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M4 6h16M4 12h11M4 18h6"/></svg>"#
        }
        "eye" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>"#
        }
        "braces" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M9 3H7v6l-2 3 2 3v6h2M15 3h2v6l2 3-2 3v6h-2"/></svg>"#
        }
        "export" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M12 16V3M7 8l5-5 5 5M5 13v7h14v-7"/></svg>"#
        }
        "trash" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/></svg>"#
        }
        "document" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3h9l4 4v14H6zM14 3v5h5"/></svg>"#
        }
        "shield" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"/></svg>"#
        }
        "save" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><path d="M4 3h13l4 4v14H3V3zM8 3v6h8V3M7 21v-8h10v8"/></svg>"#
        }
        _ => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65"><path d="M6 3h9l4 4v14H6zM14 3v5h5"/></svg>"#
        }
    };
    svg()
        .data(data.as_bytes())
        .size(px(size))
        .text_color(color)
        .flex_shrink_0()
}
#[derive(Clone, Copy)]
pub(super) enum ButtonKind {
    Normal,
    Primary,
    Ghost,
    Selected,
    Danger,
}
pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    name: Option<&str>,
    kind: ButtonKind,
    small: bool,
    p: LibraryPalette,
    cx: &App,
) -> Button {
    let label = label.into();
    let (bg, fg, border) = match kind {
        ButtonKind::Normal => (p.panel, p.text, p.line2),
        ButtonKind::Primary => (p.primary, p.primary_fg, p.primary),
        ButtonKind::Ghost => (hsla(0., 0., 0., 0.), p.muted, hsla(0., 0., 0., 0.)),
        ButtonKind::Selected => (p.panel, p.text, hsla(0., 0., 0., 0.)),
        ButtonKind::Danger => (p.red, crate::ui_theme::on_fill(p.red), p.red),
    };
    let hover = match kind {
        ButtonKind::Primary => p.primary_hover,
        ButtonKind::Danger => bg.blend(fg.opacity(0.1)),
        _ => p.raised,
    };
    let active = match kind {
        ButtonKind::Primary | ButtonKind::Danger => hover,
        _ => p.hover,
    };
    let mut content = h_flex()
        .text_size(if small {
            p.style.font_caption()
        } else {
            p.style.font_item()
        })
        .line_height(p.style.line_height(16.))
        .items_center()
        .justify_center()
        .gap(px(7.));
    if let Some(name) = name {
        content = content.child(icon(name, 14., fg));
    }
    content = content.child(label.clone());
    let btn_h = if small {
        p.style.control_h_sm()
    } else {
        p.style.control_h_primary()
    };
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(bg)
                .foreground(fg)
                .hover_foreground(fg)
                .hover(hover)
                .active(active),
        )
        .with_size(btn_h)
        .h(btn_h)
        .p_0()
        .px(px(if small { 9. } else { 12. }))
        .bg(bg)
        .text_color(fg)
        .rounded(p.style.radius_control())
        .border_1()
        .border_color(border)
        .text_size(if small {
            p.style.font_caption()
        } else {
            p.style.font_item()
        })
        .font_weight(if matches!(kind, ButtonKind::Primary) {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .accessibility_label(label)
        .child(content)
}
pub(super) fn icon_button(
    id: impl Into<ElementId>,
    name: &str,
    label: impl Into<SharedString>,
    active: bool,
    p: LibraryPalette,
    cx: &App,
) -> Button {
    let fg = if active && matches!(name, "star" | "pin") {
        p.amber
    } else if active {
        p.accent
    } else {
        p.muted
    };
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(if active { p.soft } else { hsla(0., 0., 0., 0.) })
                .foreground(fg)
                .hover(p.hover)
                .active(p.raised),
        )
        .with_size(px(30.))
        .size(px(30.))
        .p_0()
        .rounded(p.style.radius_control())
        .accessibility_label(label)
        .child(icon(name, 17., fg))
}
pub(super) fn item_toggle(
    id: SharedString,
    name: &str,
    label: &'static str,
    set: bool,
    selected: bool,
    p: LibraryPalette,
    callback: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .size(px(23.))
        .mt(px(-3.))
        .mb(px(-3.))
        .mr(px(-3.))
        .when(!set && !selected, |d| {
            d.opacity(0.).group_hover("library-item", |s| s.opacity(1.))
        })
        .child(
            Button::new(id)
                .ghost()
                .on_click(callback)
                .size(px(23.))
                .p_0()
                .rounded(p.style.radius_badge())
                .accessibility_label(label)
                .child(icon(name, 12., if set { p.amber } else { p.muted })),
        )
}
pub(super) fn input(state: &Entity<InputState>, p: LibraryPalette) -> Input {
    Input::new(state)
        .appearance(false)
        .bordered(false)
        .h(p.style.omnibox_h())
        .px(px(10.))
        .py_0()
        .text_size(p.style.font_item())
        .text_color(p.text)
        .bg(p.panel)
        .border_1()
        .border_color(p.line2)
        .rounded(p.style.radius_control())
}
pub(super) fn badge(label: impl Into<SharedString>, tone: &str, p: LibraryPalette) -> Div {
    let (bg, fg) = match tone {
        "accent" => (p.soft, p.accent),
        "mint" => (p.mint_soft, p.mint),
        "red" => (p.red.opacity(0.1), p.red),
        _ => (p.raised, p.muted),
    };
    div()
        .px(px(7.))
        .py(px(2.))
        .rounded(p.style.radius_badge())
        .text_size(p.style.font_micro())
        .line_height(p.style.line_height(15.))
        .text_color(fg)
        .bg(bg)
        .whitespace_nowrap()
        .child(label.into())
}
pub(super) fn key(label: impl Into<SharedString>, p: LibraryPalette) -> Div {
    div()
        .px(px(4.))
        .py(px(2.))
        .rounded(p.style.radius_badge())
        .border_1()
        .border_color(p.line2)
        .font_family(mono())
        .text_size(p.style.font_micro())
        .line_height(p.style.line_height(12.))
        .text_color(p.muted)
        .whitespace_nowrap()
        .child(label.into())
}
pub(super) fn section_header(
    title: &str,
    description: &str,
    count: usize,
    actions: AnyElement,
    p: LibraryPalette,
    m: LibraryMetrics,
) -> impl IntoElement {
    let heading = h_flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .text_size(p.style.font_page_title())
                .line_height(p.style.line_height(29.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title.to_owned()),
        )
        .child(
            div()
                .px(px(7.))
                .py(px(2.))
                .rounded(p.style.radius_badge())
                .border_1()
                .border_color(p.line)
                .bg(p.raised)
                .font_family(mono())
                .text_size(p.style.font_item())
                .line_height(p.style.line_height(16.))
                .text_color(p.muted)
                .child(count.to_string()),
        );
    h_flex()
        .id("library-section-header")
        .w_full()
        .min_h(px(m.header_min))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(m.header_pad))
        .pt(px(if m.header_pad == 27. { 23. } else { 21. }))
        .pb(px(if m.header_pad == 27. { 20. } else { 21. }))
        .border_b_1()
        .border_color(p.line)
        .child(
            v_flex().min_w_0().flex_1().child(heading).child(
                div()
                    .mt(px(6.))
                    .text_size(p.style.font_item())
                    .line_height(p.style.line_height(17.))
                    .text_color(p.muted)
                    .child(description.to_owned()),
            ),
        )
        .child(actions)
        .test_support()
}
pub(super) fn nav_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    name: &str,
    count: usize,
    active: bool,
    p: LibraryPalette,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .relative()
        .w_full()
        .h(p.style.sidebar_row_h())
        .my(px(1.))
        .px(px(10.))
        .gap(px(9.))
        .items_center()
        .rounded(p.style.radius_control())
        .cursor_pointer()
        .text_size(p.style.font_item())
        .when(active, |row| row.font_weight(FontWeight::SEMIBOLD))
        .text_color(if active { p.accent } else { p.text2 })
        .bg(if active { p.soft } else { hsla(0., 0., 0., 0.) })
        .hover(move |s| s.bg(if active { p.soft } else { p.raised }))
        .when(active, |row| {
            row.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(10.))
                    .bottom(px(10.))
                    .w(px(2.))
                    .rounded(p.style.radius_indicator())
                    .bg(p.accent),
            )
        })
        .child(if name == "hash" {
            div()
                .w(px(14.))
                .text_center()
                .text_size(p.style.font_body())
                .text_color(p.dim)
                .child("#")
                .into_any_element()
        } else {
            icon(name, 14., if active { p.accent } else { p.muted }).into_any_element()
        })
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .child(
            div()
                .font_family(mono())
                .text_size(p.style.font_caption())
                .text_color(if active {
                    p.accent.opacity(0.85)
                } else {
                    p.dim
                })
                .child(count.to_string()),
        )
}
pub(super) fn nav_label(label: &str, action: AnyElement, p: LibraryPalette) -> Div {
    h_flex()
        .w_full()
        .h(px(25.))
        .px(px(9.))
        .items_center()
        .justify_between()
        .text_size(p.style.font_micro())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.muted)
        .child(label.to_owned())
        .child(action)
}
pub(super) fn sidebar_bottom(notes: bool, p: LibraryPalette) -> Div {
    v_flex()
        .mt_auto()
        .pt(px(12.))
        .px(px(9.))
        .pb(px(1.))
        .border_t_1()
        .border_color(p.line)
        .child(
            h_flex()
                .gap(px(7.))
                .items_center()
                .text_size(p.style.font_caption())
                .text_color(p.text2)
                .child(div().size(px(5.)).rounded_full().bg(p.mint))
                .child("个人资源库"),
        )
        .child(
            div()
                .mt(px(5.))
                .pl(px(12.))
                .text_size(p.style.font_micro())
                .text_color(p.dim)
                .child(if notes {
                    "让每次经验都有迹可循"
                } else {
                    "整理命令，随时取用"
                }),
        )
}
pub(super) fn crumb(parts: &[String], p: LibraryPalette) -> Div {
    let mut row = h_flex()
        .items_center()
        .gap(px(7.))
        .text_size(p.style.font_caption())
        .text_color(p.dim)
        .child(icon("folder", 12., p.dim));
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            row = row.child(icon("chevron", 12., p.dim));
        }
        row = row.child(
            div()
                .text_color(if index + 1 == parts.len() {
                    p.muted
                } else {
                    p.dim
                })
                .child(part.clone()),
        );
    }
    row
}
pub(super) fn block_label(name: &str, label: &str, hint: &str, p: LibraryPalette) -> Div {
    h_flex()
        .w_full()
        .items_center()
        .gap(px(7.))
        .mb(px(11.))
        .text_size(p.style.font_item())
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text2)
        .child(icon(name, 14., p.muted))
        .child(label.to_owned())
        .child(div().flex_1())
        .child(
            div()
                .text_size(p.style.font_micro())
                .font_weight(FontWeight::NORMAL)
                .text_color(p.dim)
                .child(hint.to_owned()),
        )
}
pub(super) fn code_lines(
    id: impl Into<ElementId>,
    body: &str,
    notes: bool,
    p: LibraryPalette,
) -> Stateful<Div> {
    let mut lines = v_flex()
        .id(id)
        .w_full()
        .flex_shrink_0()
        .min_w_0()
        .overflow_x_scroll()
        .pt(px(if notes { 13. } else { 19. }))
        .pb(px(if notes { 14. } else { 20. }))
        .font_family(mono())
        .text_size(if notes {
            p.style.font_caption()
        } else {
            p.style.font_item()
        })
        .line_height(p.style.line_height(22.))
        .text_color(p.code_text);
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let normalized = if notes {
        normalized.strip_suffix('\n').unwrap_or(&normalized)
    } else {
        normalized.as_str()
    };
    for (index, line) in normalized.split('\n').enumerate() {
        static TOKENS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let tokens=TOKENS.get_or_init(||regex::Regex::new(r#"(\{\{[^}]*\}\}|"[^"\n]*"|'[^'\n]*'|#[^\n]*|--?[a-zA-Z][\w-]*|\b(?:docker|sudo|nginx|systemctl|journalctl|curl|grep|lsof|df|free|uptime|du|sort|ls|stat)\b)"#).unwrap());
        let mut text = h_flex().min_w(px(1.)).flex_shrink_0().whitespace_nowrap();
        let mut cursor = 0;
        for token in tokens.find_iter(line) {
            if token.start() > cursor {
                text = text.child(line[cursor..token.start()].to_owned());
            }
            let value = token.as_str();
            let color: Hsla = if value.starts_with('#') {
                p.muted
            } else if value.starts_with("{{") {
                p.text
            } else if value.starts_with(['"', '\'']) {
                p.mint
            } else {
                p.code_accent
            };
            text = text.child(
                div()
                    .text_color(color)
                    .when(value.starts_with("{{"), |d| {
                        d.px(px(4.))
                            .mx(px(1.))
                            .rounded(p.style.radius_badge())
                            .bg(p.soft)
                            .border_1()
                            .border_color(p.accent_line)
                            .text_size(p.style.font_caption())
                            .line_height(p.style.line_height(15.))
                            .py(px(2.))
                    })
                    .child(value.to_owned()),
            );
            cursor = token.end();
        }
        if cursor < line.len() {
            text = text.child(line[cursor..].to_owned());
        }
        if line.is_empty() {
            text = text.child(" ");
        }
        lines = lines.child(
            h_flex()
                .min_w_full()
                .flex_shrink_0()
                .h(p.style.line_height(22.))
                .pr(px(24.))
                .items_center()
                .child(
                    div()
                        .w(px(38.))
                        .pr(px(16.))
                        .flex_shrink_0()
                        .text_right()
                        .text_size(p.style.font_micro())
                        .text_color(p.muted)
                        .child((index + 1).to_string()),
                )
                .child(text),
        );
    }
    lines
}

#[cfg(test)]
mod theme_tests {
    use super::{LibraryPalette, UiSemanticPalette};
    use crate::themes::{ThemeRegistry, contrast_ratio_rgb};
    use gpui_kit::{Hsla, Rgba};
    use pipit_core::RgbColor;

    fn rgb_color(color: Hsla) -> RgbColor {
        let rgba: Rgba = color.into();
        RgbColor::new(
            (rgba.r * 255.).round() as u8,
            (rgba.g * 255.).round() as u8,
            (rgba.b * 255.).round() as u8,
        )
    }

    #[test]
    fn libraries_follow_each_active_theme_including_code_and_selected_rows() {
        for theme in ThemeRegistry::new().list() {
            let semantic = UiSemanticPalette::from_theme(theme.is_dark, theme);
            let p = LibraryPalette::from_semantic(semantic);
            assert_eq!(p.bg, semantic.canvas);
            assert_eq!(p.side, semantic.sidebar);
            assert_eq!(p.panel, semantic.card);
            assert_eq!(p.primary, semantic.accent);
            assert_eq!(p.primary_hover, semantic.accent_hover);
            assert_eq!(p.primary_fg, semantic.accent_fg);
            assert_eq!(p.soft, semantic.active_pill);
            assert_eq!(rgb_color(p.code), theme.palette.background);
            for (fg, bg) in [
                (p.text, p.soft),
                (p.muted, p.panel),
                (p.muted, p.code),
                (p.mint, p.code),
                (p.amber, p.code),
                (p.accent, p.bg),
                (p.accent, p.bg.blend(p.soft)),
                (p.code_text, p.code),
                (p.code_accent, p.code),
                (p.primary_fg, p.primary),
                (p.primary_fg, p.primary_hover),
            ] {
                assert!(
                    contrast_ratio_rgb(rgb_color(fg), rgb_color(bg)) >= 4.5,
                    "{}",
                    theme.id
                );
            }
        }
    }

    #[gpui_kit::test]
    fn library_actions_and_text_refresh_when_theme_or_accent_changes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::ui_theme::apply_ui_theme_with_accent;
        use gpui_kit::component::ThemeMode;

        cx.update(gpui_kit::init);
        for theme in ThemeRegistry::new().list() {
            for accent in [None, Some(RgbColor::from_hex(0xFBBF24))] {
                cx.update(|cx| {
                    let mode = if theme.is_dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    };
                    apply_ui_theme_with_accent(mode, theme, accent, cx);
                    let p = LibraryPalette::current(cx);
                    assert_eq!(p.text, UiSemanticPalette::current(cx).text_primary);
                    if let Some(accent) = accent {
                        assert_eq!(rgb_color(p.primary), accent);
                    }
                    for bg in [p.primary, p.primary_hover] {
                        assert!(contrast_ratio_rgb(rgb_color(p.primary_fg), rgb_color(bg)) >= 4.5);
                    }
                    assert!(
                        contrast_ratio_rgb(rgb_color(p.accent), rgb_color(p.bg.blend(p.soft)))
                            >= 4.5
                    );
                    assert!(contrast_ratio_rgb(rgb_color(p.code_accent), rgb_color(p.code)) >= 4.5);
                });
            }
        }
    }
}
pub(super) fn code_card(header: AnyElement, lines: AnyElement, p: LibraryPalette) -> Div {
    v_flex()
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .rounded(p.style.radius_card())
        .border_1()
        .border_color(p.line2)
        .bg(p.code)
        .overflow_hidden()
        .child(header)
        .child(lines)
}
pub(super) fn code_header(
    language: &str,
    line_count: Option<usize>,
    actions: AnyElement,
    p: LibraryPalette,
) -> Div {
    h_flex()
        .w_full()
        .h(p.style.control_h_primary())
        .flex_shrink_0()
        .px(px(12.))
        .gap(px(7.))
        .items_center()
        .border_b_1()
        .border_color(p.line)
        .font_family(mono())
        .text_size(p.style.font_micro())
        .text_color(p.muted)
        .child(div().size(px(5.)).rounded_full().bg(p.mint))
        .child(language.to_uppercase())
        .when_some(line_count, |row, n| {
            row.child(div().opacity(0.45).child(format!("/ {n} LINES")))
        })
        .child(div().flex_1())
        .child(actions)
}
pub(super) fn code_button(id: impl Into<ElementId>, label: &str, name: &str, cx: &App) -> Button {
    let p = LibraryPalette::current(cx);
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(hsla(0., 0., 0., 0.))
                .foreground(p.muted)
                .hover(p.hover)
                .active(p.soft),
        )
        .with_size(px(24.))
        .h(px(24.))
        .p_0()
        .px(px(5.))
        .rounded(p.style.radius_badge())
        .accessibility_label(label.to_owned())
        .child(
            h_flex()
                .gap(px(7.))
                .items_center()
                .text_size(p.style.font_micro())
                .text_color(p.muted)
                .child(icon(name, 11., p.muted))
                .child(label.to_owned()),
        )
}

pub(super) fn timestamp(time: i64) -> String {
    chrono::DateTime::from_timestamp_millis(time)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

#[derive(IntoElement)]
pub(super) struct ExactSwitch {
    id: &'static str,
    checked: bool,
    p: LibraryPalette,
    handler: Option<std::rc::Rc<dyn Fn(&bool, &mut Window, &mut App)>>,
}
impl ExactSwitch {
    pub fn new(id: &'static str, checked: bool, p: LibraryPalette) -> Self {
        Self {
            id,
            checked,
            p,
            handler: None,
        }
    }
    pub fn on_click(mut self, f: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.handler = Some(std::rc::Rc::new(f));
        self
    }
}
impl RenderOnce for ExactSwitch {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        use gpui_kit::base::{Switch as NativeSwitch, SwitchThumb, SwitchTrack};
        let p = self.p;
        let checked = self.checked;
        NativeSwitch::new(self.id)
            .checked(checked)
            .accessibility_label("逐行发送")
            .tab_stop(true)
            .when_some(self.handler, |s, f| {
                s.on_change(move |next, _, window, cx| f(&next, window, cx))
            })
            .child(
                SwitchTrack::new((ElementId::from(self.id), "track"))
                    .checked(checked)
                    .w(px(32.))
                    .h(px(18.))
                    .flex_shrink_0()
                    .rounded(p.style.radius_pill())
                    .border_1()
                    .border_color(if checked { p.primary } else { p.line2 })
                    .bg(if checked { p.primary } else { p.raised })
                    .p(px(1.))
                    .items_center()
                    .child(
                        SwitchThumb::new(checked)
                            .size(px(12.))
                            .rounded_full()
                            .left(px(if checked { 14. } else { 0. }))
                            .bg(if checked {
                                crate::ui_theme::on_fill(p.primary)
                            } else {
                                p.muted
                            }),
                    ),
            )
    }
}
pub(super) fn line_send_row(lines: usize, control: ExactSwitch, p: LibraryPalette) -> Div {
    h_flex()
        .w_full()
        .items_center()
        .gap(px(15.))
        .px(px(13.))
        .py(p.style.inset_row_py())
        .mt(px(14.))
        .rounded(p.style.radius_control())
        .border_1()
        .border_color(p.line2)
        .bg(p.panel)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(p.style.font_item())
                        .line_height(p.style.line_height(17.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text2)
                        .child("逐行发送"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(p.style.font_caption())
                        .line_height(p.style.line_height(16.))
                        .text_color(p.dim)
                        .child(format!("{lines} 行命令 · 每行单独发送")),
                ),
        )
        .child(control)
}

pub(super) fn field(label: &str, control: impl IntoElement, p: LibraryPalette) -> Div {
    v_flex()
        .flex_grow(1.)
        .flex_shrink_0()
        .min_w_0()
        .gap(px(7.))
        .text_size(p.style.font_item())
        .text_color(p.text2)
        .child(label.to_owned())
        .child(control)
}
pub(super) fn hint(label: &str, p: LibraryPalette) -> Div {
    div()
        .text_size(p.style.font_caption())
        .line_height(p.style.line_height(16.))
        .text_color(p.muted)
        .child(label.to_owned())
}
use super::AppShell;
use crate::i18n::tr;
use crate::motion;
impl AppShell {
    pub(super) fn library_dialog(
        &self,
        name: &str,
        title: &str,
        description: &str,
        body: Div,
        submit: Button,
        error: Option<&String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = LibraryPalette::current(cx);
        let lang = self.lang();
        let reduced = motion::reduced_motion(self.settings.reduce_motion, cx);
        let progress = motion::presence(
            "library-dialog-motion",
            true,
            motion::PresenceKind::Overlay,
            reduced,
            window,
            cx,
        )
        .progress;
        let cancel = cx.listener(|this, _, window, cx| this.close_library_dialog(window, cx));
        let header = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.))
            .px(px(23.))
            .pt(px(21.))
            .pb(px(18.))
            .border_b_1()
            .border_color(p.line)
            .child(
                h_flex()
                    .size(px(34.))
                    .rounded(p.style.radius_control())
                    .items_center()
                    .justify_center()
                    .bg(p.soft)
                    .child(icon(name, 18., p.accent)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(p.style.font_px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .child(hint(description, p)),
            )
            .child(
                icon_button(
                    "library-close",
                    "x",
                    tr(lang, "Close", "关闭"),
                    false,
                    p,
                    cx,
                )
                .on_click(cancel),
            );
        let footer = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(8.))
            .px(px(24.))
            .py(px(15.))
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_1()
                    .text_size(p.style.font_caption())
                    .text_color(p.red)
                    .children(error.cloned()),
            )
            .child(
                button(
                    if self.snippets.library {
                        "snippet-dialog-cancel"
                    } else {
                        "note-draft-cancel"
                    },
                    tr(lang, "Cancel", "取消"),
                    None,
                    ButtonKind::Normal,
                    false,
                    p,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.close_library_dialog(window, cx))),
            )
            .child(submit);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.52 * progress,
            })
            .text_color(p.text)
            .child(
                v_flex()
                    .relative()
                    .top(motion::overlay_offset(progress))
                    .opacity(progress)
                    .w(px(560.))
                    .max_w_full()
                    .max_h(window.viewport_size().height - px(60.))
                    .rounded(p.style.radius_sheet())
                    .overflow_hidden()
                    .bg(p.bg)
                    .border_1()
                    .border_color(p.line2)
                    .shadow_lg()
                    .child(header)
                    .child(
                        div()
                            .id("library-dialog-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(body.px(px(24.)).py(px(20.)).gap(px(15.)))
                            .test_support(),
                    )
                    .child(footer),
            )
            .into_any_element()
    }
    pub(super) fn close_library_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snippets.library {
            self.dismiss_snippet_dialog();
        } else if self.notes.library {
            self.dismiss_note_dialog(window, cx);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}
