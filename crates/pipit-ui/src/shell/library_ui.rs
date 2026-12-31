//! Resources-library geometry with colors and global style tokens from the active application palette.
mod drag;
pub(super) use drag::{LibraryTree, RowOrder, SortOrder, tree_scroll};

use crate::actions::ui_mono_font;
use crate::design_tokens::{HOST_GROUP_GUIDE_PX, HOST_GROUP_INDENT_PX, UiStyle, environment_colors};
use crate::ui_theme::UiSemanticPalette;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{ButtonCustomVariant, ButtonVariants};
use pipit_ui_controls::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::ResolvedLanguage;

#[derive(Clone, Copy)]
pub(super) struct LibraryPalette {
    pub dark: bool,
    pub style: UiStyle,
    pub bg: Hsla,
    pub side: Hsla,
    pub panel: Hsla,
    pub popover: Hsla,
    pub raised: Hsla,
    pub hover: Hsla,
    pub scrim: Hsla,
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
            popover: p.popover,
            raised: p.card_hover,
            hover: p.hover,
            scrim: p.scrim(),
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
    pub list: f32,
    pub compact: bool,
    pub detail_x: f32,
    pub detail_y: f32,
    pub note_x: f32,
    pub note_y: f32,
}
impl LibraryMetrics {
    pub fn new(width: f32) -> Self {
        if width >= 1550. {
            Self {
                list: 320.,
                compact: false,
                detail_x: 40.,
                detail_y: 32.,
                note_x: 48.,
                note_y: 32.,
            }
        } else if width <= 980. {
            Self {
                list: 276.,
                compact: true,
                detail_x: 24.,
                detail_y: 24.,
                note_x: 24.,
                note_y: 24.,
            }
        } else if width <= 1190. {
            Self {
                list: 296.,
                compact: false,
                detail_x: 24.,
                detail_y: 24.,
                note_x: 24.,
                note_y: 24.,
            }
        } else {
            Self {
                list: 304.,
                compact: false,
                detail_x: 32.,
                detail_y: 28.,
                note_x: 36.,
                note_y: 24.,
            }
        }
    }
}
pub(super) fn mono() -> &'static str {
    ui_mono_font()
}
pub(super) fn icon(name: &str, size: f32, color: Hsla) -> Icon {
    let icon_name = match name {
        "host" => LucideIcon::Server,
        "folder" => LucideIcon::Folder,
        "code" => LucideIcon::Code,
        "note" => LucideIcon::FileText,
        "transfer" => LucideIcon::ArrowUpDown,
        "lock" => LucideIcon::Lock,
        "gear" => LucideIcon::Settings,
        "search" => LucideIcon::Search,
        "plus" => LucideIcon::Plus,
        "x" => LucideIcon::X,
        "star" => LucideIcon::Star,
        "pin" => LucideIcon::Pin,
        "clock" => LucideIcon::Clock,
        "chevron" => LucideIcon::ChevronRight,
        "down" => LucideIcon::ChevronDown,
        "arrow" => LucideIcon::ArrowRight,
        "info" => LucideIcon::Info,
        "warn" => LucideIcon::TriangleAlert,
        "sun" => LucideIcon::Sun,
        "moon" => LucideIcon::Moon,
        "copy" => LucideIcon::Copy,
        "edit" => LucideIcon::Pencil,
        "more" => LucideIcon::Ellipsis,
        "term" => LucideIcon::Terminal,
        "check" => LucideIcon::Check,
        "link" => LucideIcon::Link,
        "unlink" => LucideIcon::Unlink,
        "all" => LucideIcon::LayoutGrid,
        "sort" => LucideIcon::ListFilter,
        "eye" => LucideIcon::Eye,
        "braces" => LucideIcon::Braces,
        "export" => LucideIcon::Upload,
        "trash" => LucideIcon::Trash,
        "document" => LucideIcon::File,
        "shield" => LucideIcon::Shield,
        "save" => LucideIcon::Save,
        "heading" => LucideIcon::Heading2,
        "bold" => LucideIcon::Bold,
        "italic" => LucideIcon::Italic,
        "inline-code" => LucideIcon::CodeXml,
        "list" => LucideIcon::List,
        "task" => LucideIcon::ListTodo,
        "quote" => LucideIcon::Quote,
        "zap" => LucideIcon::Zap,
        "folder-plus" => LucideIcon::FolderPlus,
        "play" => LucideIcon::Play,
        "split" => LucideIcon::Columns2,
        "rotate" => LucideIcon::RotateCw,
        "refresh" => LucideIcon::RefreshCw,
        _ => LucideIcon::File,
    };
    Icon::new(icon_name)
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
    DangerGhost,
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
        ButtonKind::Ghost => (transparent_black(), p.muted, transparent_black()),
        ButtonKind::Selected => (p.soft, p.text, p.accent_line),
        ButtonKind::Danger => (p.red, crate::ui_theme::on_fill(p.red), p.red),
        ButtonKind::DangerGhost => (transparent_black(), p.red, transparent_black()),
    };
    let hover = match kind {
        ButtonKind::Primary => p.primary_hover,
        ButtonKind::Danger => bg.blend(fg.opacity(0.1)),
        ButtonKind::DangerGhost => p.red.opacity(0.10),
        _ => p.raised,
    };
    let active = match kind {
        ButtonKind::Primary | ButtonKind::Danger => hover,
        ButtonKind::DangerGhost => p.red.opacity(0.16),
        _ => p.hover,
    };
    let height = if small {
        p.style.control_h_sm()
    } else {
        p.style.control_h_primary()
    };
    let mut content = h_flex()
        .items_center()
        .justify_center()
        .gap(px(7.))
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
        .line_height(p.style.line_height(16.));
    if let Some(name) = name {
        content = content.child(icon(name, 14., fg));
    }
    content = content.child(
        div()
            .min_w_0()
            .whitespace_nowrap()
            .child(label.clone()),
    );
    Button::new(id)
        .preserve_layout()
        .custom(
            ButtonCustomVariant::new(cx)
                .color(bg)
                .foreground(fg)
                .hover_foreground(fg)
                .hover(hover)
                .active(active),
        )
        .h(height)
        .min_h(height)
        .max_h(height)
        .flex_shrink_0()
        .p_0()
        .px(px(if small { 9. } else { 12. }))
        .bg(bg)
        .text_color(fg)
        .rounded(p.style.radius_control())
        .border_1()
        .border_color(border)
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
    let size = p.style.control_h_sm();
    Button::new(id)
        .preserve_layout()
        .custom(
            ButtonCustomVariant::new(cx)
                .color(if active { p.soft } else { transparent_black() })
                .foreground(fg)
                .hover(p.hover)
                .active(p.raised),
        )
        .size(size)
        .flex_shrink_0()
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
        .size(p.style.control_h_sm())
        .flex()
        .items_center()
        .justify_center()
        .mt(px(-4.))
        .mb(px(-4.))
        .mr(px(-4.))
        .when(!set && !selected, |d| {
            d.opacity(0.).group_hover("library-item", |s| s.opacity(1.))
        })
        .child(
            Button::new(id)
                .ghost()
                .preserve_layout()
                .on_click(callback)
                .size(p.style.control_h_sm())
                .p_0()
                .rounded(p.style.radius_badge())
                .accessibility_label(label)
                .tooltip(label)
                .child(icon(name, 16., if set { p.amber } else { p.muted })),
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
pub(super) fn search_box(
    clear_id: impl Into<ElementId>,
    state: &Entity<InputState>,
    has_query: bool,
    clear_label: &'static str,
    shortcut_hint: &'static str,
    p: LibraryPalette,
    on_clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    h_flex()
        .h(p.style.omnibox_h())
        .items_center()
        .px(px(10.))
        .gap(px(8.))
        .bg(p.panel)
        .border_1()
        .border_color(p.line2)
        .rounded(p.style.radius_control())
        .child(icon("search", 14., p.muted))
        .child(
            Input::new(state)
                .appearance(false)
                .bordered(false)
                .h(p.style.omnibox_h() - px(2.))
                .px_0()
                .flex_1()
                .min_w_0()
                .text_size(p.style.font_item())
                .text_color(p.text),
        )
        .when(has_query, |row| {
            row.child(
                Button::new(clear_id)
                    .ghost()
                    .preserve_layout()
                    .size(px(20.))
                    .flex_shrink_0()
                    .p_0()
                    .rounded(p.style.radius_badge())
                    .accessibility_label(clear_label)
                    .tooltip(clear_label)
                    .on_click(on_clear)
                    .child(icon("x", 12., p.muted)),
            )
        })
        .when(!has_query && !shortcut_hint.is_empty(), |row| {
            row.child(key(shortcut_hint, p))
        })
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
pub(super) fn pane_header(
    id: impl Into<ElementId>,
    title: &str,
    count: usize,
    actions: AnyElement,
    p: LibraryPalette,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .px(px(12.))
        .pt(px(14.))
        .pb(px(10.))
        .child(
            h_flex()
                .min_w_0()
                .flex_1()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(p.style.font_subtitle())
                        .line_height(p.style.line_height(22.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(p.style.radius_badge())
                        .bg(p.raised)
                        .font_family(mono())
                        .text_size(p.style.font_micro())
                        .line_height(p.style.line_height(15.))
                        .text_color(p.muted)
                        .child(count.to_string()),
                ),
        )
        .child(actions)
}
pub(super) fn filter_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    name: Option<&str>,
    active: bool,
    p: LibraryPalette,
    cx: &App,
) -> Button {
    button(
        id,
        label,
        name,
        if active {
            ButtonKind::Selected
        } else {
            ButtonKind::Ghost
        },
        true,
        p,
        cx,
    )
    .h(px(24.))
    .min_h(px(24.))
    .max_h(px(24.))
    .px(px(7.))
    .text_size(p.style.font_micro())
    .when(active, |b| b.text_color(p.accent))
}
pub(super) fn tree_section_label(label: &str, count: usize, p: LibraryPalette) -> Div {
    h_flex()
        .w_full()
        .h(px(24.))
        .px(px(8.))
        .mt(px(6.))
        .items_center()
        .gap(px(6.))
        .text_size(p.style.font_micro())
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.dim)
        .child(div().truncate().child(label.to_owned()))
        .child(
            div()
                .font_family(mono())
                .text_color(p.dim)
                .child(count.to_string()),
        )
}
pub(super) fn item_guides(depth: usize, p: LibraryPalette) -> Div {
    let levels = depth.min(6);
    h_flex()
        .flex_shrink_0()
        .h_full()
        .children((0..levels).map(|level| {
            div()
                .relative()
                .w(px(HOST_GROUP_INDENT_PX))
                .h_full()
                .flex_shrink_0()
                .when(level + 1 == levels, |guide| {
                    guide.child(
                        div()
                            .absolute()
                            .left(px(HOST_GROUP_INDENT_PX / 2.))
                            .top_0()
                            .bottom_0()
                            .w(px(HOST_GROUP_GUIDE_PX))
                            .bg(p.line),
                    )
                })
        }))
}

pub(super) fn reachable_folder_ids(
    parents: impl Iterator<Item = (uuid::Uuid, Option<uuid::Uuid>)>,
) -> std::collections::HashSet<uuid::Uuid> {
    let mut children = std::collections::HashMap::<_, Vec<_>>::new();
    for (id, parent) in parents {
        children.entry(parent).or_default().push(id);
    }
    let mut pending = children.remove(&None).unwrap_or_default();
    let mut reachable = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if reachable.insert(id) {
            pending.extend(children.remove(&Some(id)).unwrap_or_default());
        }
    }
    reachable
}

pub(super) fn folder_guides(
    folder_id: uuid::Uuid,
    parents: impl Iterator<Item = (uuid::Uuid, Option<uuid::Uuid>)>,
    p: LibraryPalette,
) -> Div {
    let parents: Vec<_> = parents.collect();
    let mut path = vec![folder_id];
    while let Some(parent) = parents
        .iter()
        .find(|(id, _)| Some(id) == path.last())
        .and_then(|(_, parent)| *parent)
    {
        if path.contains(&parent) {
            break;
        }
        path.push(parent);
    }
    path.reverse();
    let depth = path.len().saturating_sub(1).min(5);
    let row_h = f32::from(p.style.sidebar_row_h());
    h_flex()
        .h_full()
        .flex_shrink_0()
        .mr(px(-8.))
        .children((0..depth).map(|level| {
            let direct = level + 1 == depth;
            let parent = parents
                .iter()
                .find(|(id, _)| *id == path[level])
                .and_then(|(_, parent)| *parent);
            let last_sibling = parents
                .iter()
                .rev()
                .find(|(_, candidate)| *candidate == parent)
                .map(|(id, _)| *id);
            let continues = last_sibling != Some(path[level]);
            let last = parents
                .iter()
                .rev()
                .find(|(_, parent)| *parent == Some(path[path.len() - 2]))
                .map(|(id, _)| *id)
                == Some(folder_id);
            div()
                .relative()
                .w(px(HOST_GROUP_INDENT_PX))
                .h_full()
                .flex_shrink_0()
                .when(direct || continues, |guide| {
                    guide.child(
                        div()
                            .absolute()
                            .left(px(HOST_GROUP_INDENT_PX / 2.))
                            .top_0()
                            .w(px(HOST_GROUP_GUIDE_PX))
                            .h(px(if direct && last { row_h / 2. } else { row_h }))
                            .bg(p.line),
                    )
                })
                .when(direct, |guide| {
                    guide.child(
                        div()
                            .absolute()
                            .left(px(HOST_GROUP_INDENT_PX / 2.))
                            .top(px(row_h / 2.))
                            .w(px(HOST_GROUP_INDENT_PX / 2.))
                            .h(px(HOST_GROUP_GUIDE_PX))
                            .bg(p.line),
                    )
                })
        }))
}

pub(super) fn folder_icon(label: &str, expanded: bool, selected: bool, p: LibraryPalette) -> Div {
    let color = if selected {
        p.accent
    } else {
        environment_colors(label, p.dark).map_or(p.muted, |colors| colors.foreground)
    };
    h_flex()
        .w(px(16.))
        .flex_shrink_0()
        .justify_center()
        .child(
            Icon::new(if expanded {
                LucideIcon::FolderOpen
            } else {
                LucideIcon::Folder
            })
            .size(px(14.))
            .text_color(color),
        )
}

pub(super) fn action_bar(p: LibraryPalette) -> Stateful<Div> {
    h_flex()
        .id("library-action-bar")
        .min_h(p.style.control_h_primary() + px(16.))
        .flex_shrink_0()
        .px(px(24.))
        .py(px(8.))
        .gap(px(8.))
        .items_center()
        .bg(p.bg)
        .text_size(p.style.font_micro())
        .text_color(p.dim)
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
        let tokens = TOKENS.get_or_init(|| {
            regex::Regex::new(r#"(\{\{[^}]*\}\}|"[^"\n]*"|'[^'\n]*'|#[^\n]*|--?[a-zA-Z][\w-]*|\b(?:docker|sudo|nginx|systemctl|journalctl|curl|grep|lsof|df|free|uptime|du|sort|ls|stat|git|kubectl|helm|ssh|scp|rsync|tar|awk|sed|find|ps|ss|netstat|tail|head|cat|echo|chmod|chown|apt|yum|dnf|brew|cargo|npm|python|python3|psql|mysql|redis-cli|SELECT|FROM|WHERE|JOIN|UPDATE|DELETE|INSERT)\b)"#).unwrap()
        });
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
mod folder_tests {
    use super::reachable_folder_ids;

    #[test]
    fn reachable_folders_exclude_missing_ancestors_and_cycles() {
        let [
            root,
            child,
            missing,
            orphan,
            orphan_child,
            cycle_a,
            cycle_b,
            self_cycle,
        ] = [1, 2, 3, 4, 5, 6, 7, 8].map(uuid::Uuid::from_u128);
        let parents = [
            (child, Some(root)),
            (orphan_child, Some(orphan)),
            (orphan, Some(missing)),
            (cycle_a, Some(cycle_b)),
            (cycle_b, Some(cycle_a)),
            (self_cycle, Some(self_cycle)),
            (root, None),
        ];
        assert_eq!(
            reachable_folder_ids(parents.into_iter()),
            [root, child].into_iter().collect(),
        );
        assert!(reachable_folder_ids(std::iter::empty()).is_empty());
    }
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
            assert_eq!(p.hover, semantic.hover);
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

    #[cfg(debug_assertions)]
    #[gpui_kit::test]
    fn library_item_hover_paints_theme_color_in_tree_and_search(cx: &mut gpui_kit::TestAppContext) {
        use std::sync::Arc;

        use gpui_kit::component::ThemeMode;
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::{
            AppContext, Background, Bounds, SharedString, WindowBounds, WindowOptions, px, size,
        };
        use parking_lot::RwLock;
        use pipit_core::{
            NoteRecord, SecretText, SessionRegistry, SettingsStore, SnippetRecord, VaultRecordMeta,
        };
        use pipit_vault::VaultService;
        use uuid::Uuid;

        use crate::shell::AppShell;
        use crate::ui_theme::apply_ui_theme_with_accent;

        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let note_folder = vault.save_note_folder("Notes", None).unwrap();
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Fixture note".into(),
                    folder_id: Some(note_folder.meta.id),
                    tags: Vec::new(),
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("Fixture content"),
                },
                None,
            )
            .unwrap();
        let selected_note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Fixture selected note".into(),
                    ..note.clone()
                },
                None,
            )
            .unwrap();
        let snippet_folder = vault.save_snippet_folder("Snippets", None).unwrap();
        let mut snippet = SnippetRecord::new("Fixture snippet", "echo fixture");
        snippet.folder_id = Some(snippet_folder.meta.id);
        let snippet = vault.save_snippet(snippet).unwrap();
        let mut selected_snippet = SnippetRecord::new("Fixture selected snippet", "echo selected");
        selected_snippet.folder_id = Some(snippet_folder.meta.id);
        let selected_snippet = vault.save_snippet(selected_snippet).unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1260.), px(900.)),
                    cx,
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault.clone(),
                        settings,
                        themes.clone(),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        for theme in ThemeRegistry::new().list() {
            cx.update_window(handle, |_, window, cx| {
                let mode = if theme.is_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
                apply_ui_theme_with_accent(mode, theme, None, cx);
                let background: Background = UiSemanticPalette::current(cx).hover.into();
                for notes in [false, true] {
                    let row_id = SharedString::from(if notes {
                        format!("edit-saved-note-{}", note.meta.id)
                    } else {
                        format!("snippet-row-{}", snippet.meta.id)
                    });
                    for query in ["", "Fixture"] {
                        shell.update(cx, |shell, cx| {
                            let search = if notes {
                                shell.show_notes_library(cx);
                                shell.open_note(Some(selected_note.clone()), window, cx);
                                shell.notes.search.clone()
                            } else {
                                shell.show_snippets_library(cx);
                                shell.select_snippet(selected_snippet.meta.id, window, cx);
                                shell.snippets.search.clone()
                            };
                            search.update(cx, |search, cx| search.set_value(query, window, cx));
                        });
                        window.render_frame(cx);
                        window.hover(row_id.clone(), cx);
                        let bounds = window
                            .find(row_id.clone())
                            .bounds()
                            .scale(window.scale_factor());
                        assert!(
                            window.painted_quads().iter().any(|quad| {
                                quad.bounds == bounds && quad.background == background
                            }),
                            "{} {row_id:?} query={query:?}",
                            theme.id
                        );
                    }
                }
            })
            .unwrap();
        }
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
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
        .when(p.code == p.bg, |card| {
            card.border_1().border_color(p.line)
        })
        .bg(p.code)
        .overflow_hidden()
        .child(header)
        .child(lines)
}
pub(super) fn code_header(
    language: &str,
    line_count: Option<usize>,
    actions: AnyElement,
    lang: ResolvedLanguage,
    p: LibraryPalette,
) -> Div {
    h_flex()
        .w_full()
        .h(p.style.control_h_primary())
        .flex_shrink_0()
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .border_b_1()
        .border_color(p.line)
        .font_family(mono())
        .text_size(p.style.font_micro())
        .text_color(p.muted)
        .child(
            div()
                .size(px(6.))
                .rounded(p.style.radius_indicator())
                .bg(p.mint),
        )
        .child(language.to_uppercase())
        .when_some(line_count, |row, n| {
            let label = if lang.is_zh() {
                format!("· {n} 行")
            } else if n == 1 {
                "· 1 line".to_owned()
            } else {
                format!("· {n} lines")
            };
            row.child(div().opacity(0.65).child(label))
        })
        .child(div().flex_1())
        .child(actions)
}
pub(super) fn code_button(id: impl Into<ElementId>, label: &str, name: &str, cx: &App) -> Button {
    let p = LibraryPalette::current(cx);
    Button::new(id)
        .preserve_layout()
        .custom(
            ButtonCustomVariant::new(cx)
                .color(transparent_black())
                .foreground(p.muted)
                .hover(p.hover)
                .active(p.soft),
        )
        .h(p.style.control_h_sm())
        .min_h(p.style.control_h_sm())
        .max_h(p.style.control_h_sm())
        .p_0()
        .px(px(6.))
        .rounded(p.style.radius_badge())
        .accessibility_label(label.to_owned())
        .child(
            h_flex()
                .items_center()
                .gap(px(7.))
                .text_size(p.style.font_micro())
                .text_color(p.muted)
                .child(icon(name, 12., p.muted))
                .child(label.to_owned()),
        )
}

pub(super) fn code_icon_button(
    id: impl Into<ElementId>,
    label: &str,
    name: &str,
    cx: &App,
) -> Button {
    let p = LibraryPalette::current(cx);
    Button::new(id)
        .preserve_layout()
        .custom(
            ButtonCustomVariant::new(cx)
                .color(transparent_black())
                .foreground(p.muted)
                .hover(p.hover)
                .active(p.soft),
        )
        .size(p.style.control_h_sm())
        .flex_shrink_0()
        .p_0()
        .rounded(p.style.radius_badge())
        .accessibility_label(label.to_owned())
        .tooltip(label.to_owned())
        .child(icon(name, 14., p.muted))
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
    lang: ResolvedLanguage,
    p: LibraryPalette,
    handler: Option<std::rc::Rc<dyn Fn(&bool, &mut Window, &mut App)>>,
}
impl ExactSwitch {
    pub fn new(id: &'static str, checked: bool, lang: ResolvedLanguage, p: LibraryPalette) -> Self {
        Self {
            id,
            checked,
            lang,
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
        let label = tr(self.lang, "Send line by line", "逐行发送");
        NativeSwitch::new(self.id)
            .checked(checked)
            .accessibility_label(label)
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
                            .rounded(p.style.radius_pill())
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
pub(super) fn line_send_row(
    lines: usize,
    control: ExactSwitch,
    lang: ResolvedLanguage,
    p: LibraryPalette,
) -> Div {
    let description = if lang.is_zh() {
        format!("{lines} 行命令 · 每行单独发送")
    } else if lines == 1 {
        "1 command line · sent separately".to_owned()
    } else {
        format!("{lines} command lines · each line sent separately")
    };
    h_flex()
        .w_full()
        .items_center()
        .gap(px(16.))
        .px(px(12.))
        .py(p.style.inset_row_py())
        .mt(px(16.))
        .rounded(p.style.radius_control())
        .when(p.panel == p.bg, |row| {
            row.border_1().border_color(p.line)
        })
        .bg(p.panel)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(p.style.font_item())
                        .line_height(p.style.line_height(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text2)
                        .child(tr(lang, "Send line by line", "逐行发送")),
                )
                .child(
                    div()
                        .mt(px(4.))
                        .text_size(p.style.font_caption())
                        .line_height(p.style.line_height(16.))
                        .text_color(p.dim)
                        .child(description),
                ),
        )
        .child(control)
}

pub(super) fn field(label: &str, control: impl IntoElement, p: LibraryPalette) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(8.))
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
use crate::smooth_scroll::SmoothScrollExt;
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
            .px(px(24.))
            .pt(px(20.))
            .pb(px(20.))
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
                            .text_size(p.style.font_subtitle())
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
                .tooltip(tr(lang, "Close", "关闭"))
                .on_click(cancel),
            );
        let footer = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(8.))
            .px(px(24.))
            .py(px(16.))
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
        let viewport = window.viewport_size();
        let max_w = px((f32::from(viewport.width) - 32.).max(280.));
        let max_h = px((f32::from(viewport.height) - 60.).max(220.));
        let scrim = Hsla {
            a: p.scrim.a * progress,
            ..p.scrim
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(scrim)
            .text_color(p.text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_library_dialog(window, cx)),
            )
            .child(
                v_flex()
                    .relative()
                    .top(motion::overlay_offset(progress))
                    .opacity(progress)
                    .w(px(560.))
                    .max_w(max_w)
                    .max_h(max_h)
                    .rounded(p.style.radius_sheet())
                    .overflow_hidden()
                    .bg(p.popover)
                    .border_1()
                    .border_color(p.line2)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(
                        div()
                            .id("library-dialog-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(body.px(px(24.)).py(px(20.)).gap(px(16.)))
                            .smooth_y_scroll("library-dialog-scroll"),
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
