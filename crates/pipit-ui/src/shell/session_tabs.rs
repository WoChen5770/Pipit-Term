use std::collections::{HashMap, HashSet};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    ResolvedLanguage, RgbColor, SessionDestination, SessionId, SessionMetadata, SessionState,
};

use crate::actions::shortcut_label;
use crate::i18n::tr;
use crate::ui_kit::{kbd_cap, small_input};
use crate::ui_theme::UiSemanticPalette;

use super::{
    ActiveContextMenu, ActiveModal, ActiveWorkspaceView, AppShell, DragPreview, PanelId, Placement,
    host_os_icon::host_os_svg,
};

pub(crate) struct TabRename {
    pub session_id: SessionId,
    pub input: Entity<InputState>,
    _sub: Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TopTabId {
    Session(SessionId),
    Settings,
}

#[derive(Clone, Copy)]
pub(super) struct TabDrag {
    pub tab: TopTabId,
}

pub(super) fn session_host_address(meta: &SessionMetadata) -> Option<&str> {
    if !matches!(
        meta.protocol_label.as_str(),
        "SSH" | "Mosh" | "Telnet" | "RDP" | "VNC"
    ) {
        return None;
    }
    let address = meta.destination.as_ref()?.address.split(" · ").next()?;
    let endpoint = address.rsplit('@').next()?;
    if endpoint.parse::<std::net::IpAddr>().is_ok() {
        return Some(endpoint);
    }
    let hostname = endpoint
        .rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .map_or(endpoint, |(host, _)| host)
        .trim_matches(['[', ']']);
    (!hostname.is_empty()).then_some(hostname)
}

fn session_tab_ip(meta: &SessionMetadata) -> Option<&str> {
    let has_custom_title = meta
        .tab_title
        .as_deref()
        .map(str::trim)
        .is_some_and(|title| !title.is_empty());
    if has_custom_title {
        return None;
    }
    session_host_address(meta).filter(|address| address.parse::<std::net::IpAddr>().is_ok())
}

pub(super) fn settings_tab_open_position(
    session_count: usize,
    active_tab_index: Option<usize>,
    from_home: bool,
) -> usize {
    match active_tab_index {
        Some(index) => (index + 1).min(session_count),
        None if from_home => 0,
        None => session_count,
    }
}

fn reorder_top_tabs<T>(
    session_tabs: &mut Vec<T>,
    mut session_id: impl FnMut(&T) -> SessionId,
    settings_position: &mut usize,
    has_settings: bool,
    dragged: TopTabId,
    target: TopTabId,
) -> bool {
    if dragged == target {
        return false;
    }
    let settings_pos = (*settings_position).min(session_tabs.len());
    let mut display = Vec::with_capacity(session_tabs.len() + if has_settings { 1 } else { 0 });
    let mut unique_ids = HashSet::with_capacity(session_tabs.len());
    for (index, tab) in session_tabs.iter().enumerate() {
        let id = session_id(tab);
        if !unique_ids.insert(id) {
            return false;
        }
        if has_settings && index == settings_pos {
            display.push(TopTabId::Settings);
        }
        display.push(TopTabId::Session(id));
    }
    if has_settings && settings_pos == session_tabs.len() {
        display.push(TopTabId::Settings);
    }
    let Some(source_index) = display.iter().position(|tab| *tab == dragged) else {
        return false;
    };
    let Some(target_index) = display.iter().position(|tab| *tab == target) else {
        return false;
    };
    if source_index == target_index {
        return false;
    }
    let moved = display.remove(source_index);
    display.insert(target_index, moved);

    let mut entries: Vec<Option<T>> = std::mem::take(session_tabs).into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(entries.len());
    let mut next_settings_pos = 0;
    for tab in display {
        match tab {
            TopTabId::Session(id) => {
                let index = entries
                    .iter()
                    .position(|entry| entry.as_ref().is_some_and(|entry| session_id(entry) == id))
                    .expect("session tab ids are unique");
                ordered.push(entries[index].take().expect("session tab moved once"));
            }
            TopTabId::Settings => next_settings_pos = ordered.len(),
        }
    }
    *session_tabs = ordered;
    *settings_position = next_settings_pos;
    true
}

fn session_tab_title_parts(name: &str, address: &str) -> (String, Option<String>) {
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(address) {
        return (address.to_owned(), None);
    }
    let name = if !address.is_empty() {
        let address = format!("({})", address.to_ascii_lowercase());
        let lower = name.to_ascii_lowercase();
        lower.find(&address).map_or_else(
            || name.to_owned(),
            |start| {
                let end = start + address.len();
                format!("{}{}", &name[..start], &name[end..])
                    .trim()
                    .to_owned()
            },
        )
    } else {
        name.to_owned()
    };
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(address) {
        return (address.to_owned(), None);
    }
    (address.to_owned(), Some(name.to_owned()))
}

fn format_session_tab_title(name: &str, address: &str) -> String {
    let (address, name) = session_tab_title_parts(name, address);
    match name {
        Some(name) => format!("{address} ({name})"),
        None => address,
    }
}

fn measure_tab_text(
    window: &Window,
    font_family: &SharedString,
    font_size: Pixels,
    weight: FontWeight,
    text: &str,
) -> Pixels {
    let text = text.replace('\n', " ").replace('\r', " ");
    let font = Font {
        family: font_family.clone(),
        weight,
        ..Default::default()
    };
    let run = TextRun {
        len: text.len(),
        font,
        ..Default::default()
    };
    window
        .text_system()
        .shape_line(text.into(), font_size, &[run], None)
        .width()
}

fn session_tab_chrome_width(
    has_host_icon: bool,
    pane_count: usize,
    has_keyboard_badge: bool,
) -> Pixels {
    let mut width = 16.0 + 2.0;
    let mut gaps = 0usize;
    if has_host_icon {
        width += 14.0;
        gaps += 1;
    }
    width += 6.0;
    gaps += 1;
    if pane_count > 1 {
        width += 20.0;
        gaps += 1;
    }
    if has_keyboard_badge {
        width += 43.0;
        gaps += 1;
    }
    width += 16.0;
    gaps += 1;
    px(width + gaps as f32 * 5.0)
}

#[derive(Clone, Copy)]
pub(super) enum SessionTabAction {
    Duplicate,
    CopyAddress,
    Reconnect,
    Color,
    SplitRight,
    SplitDown,
    Maximize,
    Restore,
    SaveProfile,
    Close,
    CloseOthers,
}

impl SessionTabAction {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Duplicate => "ctx-tab-duplicate",
            Self::CopyAddress => "ctx-tab-copy-address",
            Self::Reconnect => "ctx-tab-reconnect",
            Self::Color => "ctx-tab-color",
            Self::SplitRight => "ctx-tab-split-right",
            Self::SplitDown => "ctx-tab-split-down",
            Self::Maximize => "ctx-tab-maximize",
            Self::Restore => "ctx-tab-restore",
            Self::SaveProfile => "ctx-tab-save-ssh",
            Self::Close => "ctx-tab-close",
            Self::CloseOthers => "ctx-tab-close-others",
        }
    }

    pub(super) fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Duplicate => tr(lang, "Duplicate Session", "复制会话"),
            Self::CopyAddress => tr(lang, "Copy Address", "复制地址"),
            Self::Reconnect => tr(lang, "Reconnect", "重新连接"),
            Self::Color => tr(lang, "Tab Color…", "设置标签颜色…"),
            Self::SplitRight => tr(lang, "Split Right", "向右分屏"),
            Self::SplitDown => tr(lang, "Split Down", "向下分屏"),
            Self::Maximize => tr(lang, "Maximize Pane", "最大化窗格"),
            Self::Restore => tr(lang, "Restore Panes", "恢复窗格"),
            Self::SaveProfile => tr(lang, "Save SSH Profile…", "保存 SSH 主机…"),
            Self::Close => tr(lang, "Close Tab", "关闭标签页"),
            Self::CloseOthers => tr(lang, "Close Other Tabs", "关闭其他标签页"),
        }
    }
}

impl AppShell {
    pub(super) fn session_tab_dot(&self, meta: &SessionMetadata, p: UiSemanticPalette) -> Hsla {
        fn is_production(value: &str) -> bool {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "prod" | "production" | "生产"
            )
        }

        match meta.state {
            SessionState::Running if meta.destination.is_none() => p.text_faint,
            SessionState::Running => {
                let production = meta.group.as_deref().is_some_and(is_production)
                    || meta
                        .destination
                        .as_ref()
                        .and_then(|destination| destination.host_profile_id)
                        .and_then(|id| self.vault.get_host(id).ok())
                        .is_some_and(|host| host.tags.iter().any(|tag| is_production(tag)));
                if production {
                    p.danger_dot
                } else {
                    p.success_dot
                }
            }
            SessionState::Connecting => p.warning_dot,
            SessionState::Disconnected { .. } => p.danger_dot,
            SessionState::Exited { .. } => p.text_faint,
        }
    }

    fn session_tab_host_icon(
        &self,
        meta: &SessionMetadata,
    ) -> Option<(AnyElement, Option<&'static str>)> {
        let host = meta
            .destination
            .as_ref()?
            .host_profile_id
            .and_then(|id| self.vault.get_host(id).ok())?;
        let (fallback_icon, system_label, color) = self.host_icon_meta(&host);
        let mark = if let Some(data) = host_os_svg(self.host_os(&host)) {
            svg()
                .data(data)
                .size(px(14.0))
                .text_color(color)
                .into_any_element()
        } else {
            Icon::new(fallback_icon)
                .size(px(14.0))
                .text_color(color)
                .into_any_element()
        };
        Some((mark, system_label))
    }

    pub(super) fn render_horizontal_tabs(
        &self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let tab_font_family = cx.theme().font_family.clone();
        let mut strip = h_flex()
            .id("workspace-tab-strip")
            .flex_1()
            .min_w_0()
            .h(px(30.0))
            .gap(px(2.0))
            .overflow_x_scroll()
            .overflow_y_hidden();

        if self.docked_session_sidebar_visible() {
            return strip;
        }
        let settings_pos = self.settings_tab_position.min(self.session_tabs.len());
        let workspace_locked = self.workspace_ui_locked();
        let mut settings_rendered = self.settings_tab.is_none() || workspace_locked;
        let mut visible_index = 0usize;
        for (index, tab) in self.session_tabs.iter().enumerate() {
            if !settings_rendered && index == settings_pos {
                strip = strip.child(self.render_settings_top_tab(narrow, cx));
                settings_rendered = true;
            }
            if workspace_locked
                && !tab
                    .sessions
                    .iter()
                    .all(|session| self.is_local_terminal_session(*session))
            {
                continue;
            }
            let sid = tab.id;
            let select_target = tab.active_session;
            let Some(meta) = self
                .registry
                .get(sid)
                .or_else(|| self.registry.get(select_target))
                .map(|handle| handle.metadata())
            else {
                continue;
            };
            let badge_index = visible_index;
            visible_index += 1;
            let pane_count = tab.sessions.len();
            let active = matches!(
                self.active_view,
                ActiveWorkspaceView::Session(active_id) if tab.sessions.contains(&active_id)
            );
            let dot = self.session_tab_dot(&meta, p);
            let host_icon = self.session_tab_host_icon(&meta);
            let ip_parts = self.session_tab_ip_parts(&meta);
            let title = self.session_tab_title(&meta);
            let drag_preview_label = title.clone();
            let tab_text_size = p.font_item();
            let tab_text_weight = if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            };
            let hover_group = SharedString::from(format!("top-tab-hover-{sid}"));
            let rename = self
                .rename_tab
                .as_ref()
                .filter(|rename| rename.session_id == sid);
            let keyboard_badge = (badge_index < 9 && !narrow && rename.is_none())
                .then(|| format!("{}{}", shortcut_label("⌘", "Alt+"), badge_index + 1));
            let ip_layout = ip_parts.is_some() && rename.is_none();
            let ip_tab_basis = if ip_layout {
                let label = match &ip_parts {
                    Some((ip, Some(name))) => format!("{ip} ({name})"),
                    Some((ip, None)) => ip.clone(),
                    None => unreachable!(),
                };
                let label_width = measure_tab_text(
                    window,
                    &tab_font_family,
                    tab_text_size,
                    tab_text_weight,
                    &label,
                );
                label_width
                    + session_tab_chrome_width(
                        host_icon.is_some(),
                        pane_count,
                        keyboard_badge.is_some(),
                    )
                    + px(2.0)
            } else {
                px(0.0)
            };

            strip = strip.child(
                h_flex()
                    .id(SharedString::from(format!("top-tab-{sid}")))
                    .aria_label(title.clone())
                    .group(hover_group.clone())
                    .flex_initial()
                    .min_w(px(if narrow {
                        if pane_count > 1 { 84.0 } else { 72.0 }
                    } else if pane_count > 1 {
                        112.0
                    } else {
                        96.0
                    }))
                    .when(ip_layout, |tab| tab.flex_basis(ip_tab_basis))
                    .when(!ip_layout, |tab| {
                        tab.flex_1().max_w(px(if narrow { 144.0 } else { 192.0 }))
                    })
                    .h_full()
                    .px(px(8.0))
                    .gap(px(5.0))
                    .rounded(p.radius_control())
                    .overflow_hidden()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active {
                        p.border_subtle
                    } else {
                        Hsla::transparent_black()
                    })
                    .bg(if active {
                        p.bg_3
                    } else {
                        Hsla::transparent_black()
                    })
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .hover(move |style| {
                        if active {
                            style
                        } else {
                            style.bg(p.border_hairline).text_color(p.text_primary)
                        }
                    })
                    .on_drag(
                        TabDrag {
                            tab: TopTabId::Session(sid),
                        },
                        move |_, _, _, cx| cx.new(|_| DragPreview::new(drag_preview_label.clone())),
                    )
                    .can_drop(move |dragged: &dyn std::any::Any, _, _| {
                        dragged
                            .downcast_ref::<TabDrag>()
                            .is_some_and(|drag| drag.tab != TopTabId::Session(sid))
                    })
                    .drag_over::<TabDrag>(move |style, _, _, _| style.bg(p.accent_soft))
                    .on_drop(cx.listener(move |this, drag: &TabDrag, _, cx| {
                        this.reorder_top_tab(drag.tab, TopTabId::Session(sid), cx);
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.active_context_menu = Some(ActiveContextMenu::SessionTab {
                                session_id: sid,
                                position: ev.position,
                            });
                            this.context_menu_selected = 0;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if this
                            .rename_tab
                            .as_ref()
                            .is_some_and(|rename| rename.session_id == sid)
                        {
                            return;
                        }
                        this.select_session_tab(select_target, window, cx);
                        if event.click_count() == 2 {
                            this.begin_tab_rename(sid, window, cx);
                        }
                    }))
                    .when_some(host_icon, |row, (mark, system_label)| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("top-tab-host-icon-{sid}")))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(14.0))
                                .role(Role::Group)
                                .aria_label(system_label.unwrap_or(tr(lang, "Host", "主机")))
                                .child(mark)
                                .test_support(),
                        )
                    })
                    .when(rename.is_none(), |row| {
                        let title_id = SharedString::from(format!("top-tab-title-{sid}"));
                        let title_content = if let Some((ip, name)) = ip_parts {
                            if let Some(name) = name {
                                let full = format!("{ip} ({name})");
                                let full_width = measure_tab_text(
                                    window,
                                    &tab_font_family,
                                    tab_text_size,
                                    tab_text_weight,
                                    &full,
                                );
                                let full_label_id =
                                    SharedString::from(format!("top-tab-title-full-{sid}"));
                                let ip_label_id =
                                    SharedString::from(format!("top-tab-title-ip-{sid}"));
                                div()
                                    .id(title_id)
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .child(container_query(move |size, _, _| {
                                        let (label_id, text) = if size.width >= full_width {
                                            (full_label_id, full)
                                        } else {
                                            (ip_label_id, ip)
                                        };
                                        div()
                                            .id(label_id)
                                            .size_full()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .text_size(tab_text_size)
                                            .font_weight(tab_text_weight)
                                            .child(text)
                                            .test_support()
                                    }))
                                    .test_support()
                                    .into_any_element()
                            } else {
                                div()
                                    .id(title_id)
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(tab_text_size)
                                    .font_weight(tab_text_weight)
                                    .child(ip)
                                    .test_support()
                                    .into_any_element()
                            }
                        } else {
                            div()
                                .id(title_id)
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(tab_text_size)
                                .font_weight(tab_text_weight)
                                .child(title)
                                .test_support()
                                .into_any_element()
                        };
                        row.child(div().flex_shrink_0().size(px(6.0)).rounded_full().bg(dot))
                            .child(title_content)
                    })
                    .when_some(rename, |row, rename| {
                        row.child(div().flex_1().min_w_0().child(
                            small_input(&rename.input).aria_label(tr(
                                lang,
                                "Rename Tab",
                                "重命名标签",
                            )),
                        ))
                    })
                    .when(rename.is_none() && pane_count > 1, |row| {
                        row.child(kbd_cap(format!("{pane_count}"), false, &p))
                    })
                    .when_some(keyboard_badge, |row, label| {
                        row.child(kbd_cap(label, false, &p))
                    })
                    .when(rename.is_none(), |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .opacity(if active { 0.65 } else { 0.0 })
                                .group_hover(hover_group, |style| style.opacity(1.0))
                                .child(
                                    Button::new(SharedString::from(format!("top-tab-close-{sid}")))
                                        .ghost()
                                        .xsmall()
                                        .size(px(16.0))
                                        .p_0()
                                        .rounded(p.radius_badge())
                                        .tab_stop(false)
                                        .icon(Icon::new(IconName::Close).size(px(10.0)))
                                        .accessibility_label(tr(lang, "Close Tab", "关闭标签页"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.close_workspace_tab(sid, window, cx);
                                        })),
                                ),
                        )
                    })
                    .test_support(),
            );
        }
        if !settings_rendered {
            strip = strip.child(self.render_settings_top_tab(narrow, cx));
        }
        strip
    }

    pub(super) fn reorder_top_tab(
        &mut self,
        dragged: TopTabId,
        target: TopTabId,
        cx: &mut Context<Self>,
    ) {
        if reorder_top_tabs(
            &mut self.session_tabs,
            |tab| tab.id,
            &mut self.settings_tab_position,
            self.settings_tab.is_some(),
            dragged,
            target,
        ) {
            self.active_context_menu = None;
            cx.notify();
        }
    }

    fn render_settings_top_tab(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let p = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let active = self.active_view == ActiveWorkspaceView::Settings;
        let title = tr(lang, "Preferences", "偏好设置");
        let drag_preview_label: SharedString = title.into();
        h_flex()
            .id("top-tab-settings")
            .aria_label(title)
            .group("top-tab-hover-settings")
            .flex_shrink_0()
            .min_w(px(if narrow { 80.0 } else { 96.0 }))
            .max_w(px(if narrow { 120.0 } else { 144.0 }))
            .h_full()
            .px(px(8.0))
            .gap(px(5.0))
            .rounded(p.radius_control())
            .overflow_hidden()
            .cursor_pointer()
            .border_1()
            .border_color(if active {
                p.border_subtle
            } else {
                Hsla::transparent_black()
            })
            .bg(if active {
                p.bg_3
            } else {
                Hsla::transparent_black()
            })
            .text_color(if active {
                p.text_primary
            } else {
                p.text_secondary
            })
            .hover(move |style| {
                if active {
                    style
                } else {
                    style.bg(p.border_hairline).text_color(p.text_primary)
                }
            })
            .on_drag(
                TabDrag {
                    tab: TopTabId::Settings,
                },
                move |_, _, _, cx| cx.new(|_| DragPreview::new(drag_preview_label.clone())),
            )
            .can_drop(move |dragged: &dyn std::any::Any, _, _| {
                dragged
                    .downcast_ref::<TabDrag>()
                    .is_some_and(|drag| drag.tab != TopTabId::Settings)
            })
            .drag_over::<TabDrag>(move |style, _, _, _| style.bg(p.accent_soft))
            .on_drop(cx.listener(move |this, drag: &TabDrag, _, cx| {
                this.reorder_top_tab(drag.tab, TopTabId::Settings, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                if this.workspace_ui_locked() {
                    this.focus_vault_unlock_entry(window, cx);
                    return;
                }
                this.active_view = ActiveWorkspaceView::Settings;
                this.files.close();
                this.notes.library = false;
                this.snippets.library = false;
                if let Some(tab) = this.settings_tab.as_ref() {
                    let focus = tab.read(cx).focus_handle.clone();
                    window.focus(&focus, cx);
                }
                cx.notify();
            }))
            .child(
                Icon::new(IconName::Settings)
                    .xsmall()
                    .text_color(if active { p.accent } else { p.text_muted }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_size(p.font_item())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .child(title),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .opacity(if active { 0.65 } else { 0.0 })
                    .group_hover("top-tab-hover-settings", |style| style.opacity(1.0))
                    .child(
                        Button::new("top-tab-close-settings")
                            .ghost()
                            .xsmall()
                            .size(px(16.0))
                            .p_0()
                            .rounded(p.radius_badge())
                            .tab_stop(false)
                            .icon(Icon::new(IconName::Close).size(px(10.0)))
                            .accessibility_label(tr(
                                lang,
                                "Close Preferences Tab",
                                "关闭偏好设置标签页",
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_settings_tab(window, cx);
                            })),
                    ),
            )
            .test_support()
    }

    pub(super) fn ordered_sessions(&self, cx: &App) -> Vec<SessionMetadata> {
        let dock = self.dock_area.read(cx);
        let Some(tree) = dock.layout(DockPlacement::Center) else {
            return self.registry.list();
        };
        let ids: HashMap<_, _> = self
            .panels
            .iter()
            .map(|(&id, panel)| (PanelId::from(panel.entity_id()), id))
            .collect();
        let mut seen = HashSet::new();
        tree.panels()
            .filter_map(|panel| {
                let id = *ids.get(&panel)?;
                if !seen.insert(id) {
                    return None;
                }
                self.registry.get(id).map(|handle| handle.metadata())
            })
            .collect()
    }

    pub(super) fn session_tab_title(&self, meta: &SessionMetadata) -> String {
        if let Some(custom) = meta
            .tab_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            return custom.to_owned();
        }
        let Some(address) = session_host_address(meta) else {
            return meta.title.clone();
        };
        let Some(destination) = meta.destination.as_ref() else {
            return meta.title.clone();
        };
        if destination.temporary_ssh {
            return address.to_owned();
        }
        let name = destination
            .host_profile_id
            .and_then(|id| self.vault.with_host(id, |host| host.name.clone()).ok())
            .unwrap_or_else(|| meta.title.clone());
        format_session_tab_title(&name, address)
    }

    fn session_tab_ip_parts(&self, meta: &SessionMetadata) -> Option<(String, Option<String>)> {
        let address = session_tab_ip(meta)?;
        let destination = meta.destination.as_ref()?;
        if destination.temporary_ssh {
            return Some((address.to_owned(), None));
        }
        let name = destination
            .host_profile_id
            .and_then(|id| self.vault.with_host(id, |host| host.name.clone()).ok())
            .unwrap_or_else(|| meta.title.clone());
        Some(session_tab_title_parts(&name, address))
    }

    pub(super) fn profile_tab_color(&self, target: &SessionDestination) -> Option<RgbColor> {
        self.vault
            .get_host(target.host_profile_id?)
            .ok()?
            .appearance
            .color
    }

    pub(super) fn handle_tab_number(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        let switch = if cfg!(target_os = "macos") {
            mods.platform && !mods.alt
        } else {
            mods.alt && !mods.platform
        };
        if !switch || mods.control || mods.shift {
            return false;
        }
        let Ok(index @ 1..=9) = event.keystroke.key.parse::<usize>() else {
            return false;
        };
        if self.workspace_ui_locked() {
            let visible = self
                .session_tabs
                .iter()
                .filter(|tab| {
                    tab.sessions
                        .iter()
                        .all(|session| self.is_local_terminal_session(*session))
                })
                .map(|tab| tab.active_session);
            if let Some(target) = visible.into_iter().nth(index - 1) {
                self.select_session_tab(target, window, cx);
            } else {
                return false;
            }
        } else if self.session_tabs.len() > 1 {
            if let Some(tab) = self.session_tabs.get(index - 1) {
                let target = tab.active_session;
                self.select_session_tab(target, window, cx);
            }
        } else if let Some(session) = self.ordered_sessions(cx).get(index - 1) {
            self.select_session_tab(session.id, window, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn begin_tab_rename(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.registry.get(id) else {
            return;
        };
        let title = handle.metadata().display_title().to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let sub = cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Blur)
                && this
                    .rename_tab
                    .as_ref()
                    .is_some_and(|rename| rename.session_id == id)
            {
                this.rename_tab = None;
                cx.notify();
            }
        });
        window.focus(&input.focus_handle(cx), cx);
        self.rename_tab = Some(TabRename {
            session_id: id,
            input,
            _sub: sub,
        });
        cx.notify();
    }

    pub(super) fn handle_tab_rename_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(rename) = self.rename_tab.as_ref() else {
            return false;
        };
        if !rename.input.focus_handle(cx).is_focused(window) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if !matches!(key, "enter" | "escape") || rename.input.read(cx).is_composing() {
            return false;
        }
        let session_id = rename.session_id;
        if key == "enter" {
            let value = rename.input.read(cx).value();
            let title: String = value
                .trim()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(120)
                .collect();
            let _ = self.registry.update_metadata(session_id, |meta| {
                meta.tab_title = (!title.is_empty()).then_some(title);
            });
        }
        self.rename_tab = None;
        self.restore_workspace_focus(window, cx);
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }

    pub(super) fn session_tab_actions(&self, id: SessionId, cx: &App) -> Vec<SessionTabAction> {
        let Some(session) = self.registry.get(id) else {
            return Vec::new();
        };
        let metadata = session.metadata();
        let mut actions = Vec::new();
        let stored = metadata
            .destination
            .as_ref()
            .and_then(|target| target.host_profile_id)
            .is_some();
        let local = session
            .transport()
            .is_some_and(|transport| transport.local_shell_program().is_some());
        let ephemeral = metadata.ephemeral;
        if local || stored || (self.is_live_ssh(id) && !ephemeral) {
            actions.push(SessionTabAction::Duplicate);
        }
        if metadata.destination.is_some() {
            actions.push(SessionTabAction::CopyAddress);
        }
        if self.is_live_ssh(id)
            && !ephemeral
            && !matches!(metadata.state, SessionState::Connecting)
        {
            actions.push(SessionTabAction::Reconnect);
        }
        actions.push(SessionTabAction::Color);
        if !ephemeral {
            actions.push(SessionTabAction::SplitRight);
            actions.push(SessionTabAction::SplitDown);
        }
        actions.push(if self.dock_area.read(cx).zoomed_group().is_some() {
            SessionTabAction::Restore
        } else {
            SessionTabAction::Maximize
        });
        if self.temporary_ssh_profile(id).is_some() {
            actions.push(SessionTabAction::SaveProfile);
        }
        actions.push(SessionTabAction::Close);
        if !self.workspace_ui_locked() {
            actions.push(SessionTabAction::CloseOthers);
        }
        actions
    }

    pub(super) fn run_session_tab_action(
        &mut self,
        session_id: SessionId,
        action: SessionTabAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_menu = None;
        self.context_menu_selected = 0;
        let Some(session) = self.registry.get(session_id) else {
            return;
        };
        let metadata = session.metadata();
        match action {
            SessionTabAction::Reconnect => {
                self.select_session_tab(session_id, window, cx);
                self.reconnect_ssh_session(session_id, window, cx);
            }
            SessionTabAction::Duplicate => {
                self.select_session_tab(session_id, window, cx);
                if self.is_live_ssh(session_id) {
                    self.duplicate_live_ssh(session_id, window, cx);
                } else if let Some(id) = metadata
                    .destination
                    .and_then(|target| target.host_profile_id)
                {
                    match self.vault.get_host(id) {
                        Ok(host) => self.launch_saved_host(&host, window, cx),
                        Err(_) => self.open_vault_modal(window, cx),
                    }
                } else if session
                    .transport()
                    .is_some_and(|transport| transport.local_shell_program().is_some())
                {
                    self.spawn_local_pty_tab(None, window, cx);
                }
            }
            SessionTabAction::CopyAddress => {
                if let Some(target) = metadata.destination {
                    cx.write_to_clipboard(ClipboardItem::new_string(target.address));
                }
                self.restore_workspace_focus(window, cx);
            }
            SessionTabAction::Color => {
                self.active_modal = Some(ActiveModal::TabColor { session_id })
            }
            SessionTabAction::SplitRight | SessionTabAction::SplitDown => {
                let placement = if matches!(action, SessionTabAction::SplitRight) {
                    Placement::Right
                } else {
                    Placement::Bottom
                };
                let target = self
                    .tab_for_session(session_id)
                    .map(|tab| tab.active_session)
                    .unwrap_or(session_id);
                self.split_session(target, placement, window, cx);
            }
            SessionTabAction::Maximize => {
                self.select_session_tab(session_id, window, cx);
                if let Some(panel) = self.panels.get(&session_id) {
                    let id = PanelId::from(panel.entity_id());
                    self.dock_area.update(cx, |dock, cx| {
                        if let Some(node) = dock
                            .layout(DockPlacement::Center)
                            .and_then(|tree| tree.find_panel_node(id))
                        {
                            dock.set_zoomed_in(node, window, cx);
                        }
                    });
                }
            }
            SessionTabAction::Restore => self
                .dock_area
                .update(cx, |dock, cx| dock.set_zoomed_out(window, cx)),
            SessionTabAction::SaveProfile => self.save_temporary_ssh(session_id, window, cx),
            SessionTabAction::Close => self.close_workspace_tab(session_id, window, cx),
            SessionTabAction::CloseOthers => {
                if !self.workspace_ui_locked() {
                    self.close_other_tabs(session_id, window, cx);
                }
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::{TestEventExt, TestWindowExt};
    use gpui_kit::{
        AppContext, Bounds, MouseButton, SharedString, TestAppContext, WindowBounds, WindowOptions,
        point, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        CoreResult, HostOs, HostProfile, ProtocolConfig, SessionDestination, SessionId,
        SessionMetadata, SessionRegistry, SettingsStore, SshHostConfig, TerminalSize,
        TerminalTransport, TransportOutput, VaultRecordMeta,
    };
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::settings_tab_open_position;
    use super::{TopTabId, format_session_tab_title, reorder_top_tabs, session_host_address};
    use crate::shell::{ActiveWorkspaceView, AppShell};
    use crate::themes::ThemeRegistry;

    fn destination_meta(protocol: &str, address: &str, temporary_ssh: bool) -> SessionMetadata {
        let mut meta = SessionMetadata::new_terminal(SessionId::new(), "Example", protocol);
        meta.destination = Some(SessionDestination {
            host_profile_id: None,
            address: address.into(),
            temporary_ssh,
        });
        meta
    }

    #[test]
    fn host_tab_title_puts_address_before_parenthesized_name() {
        assert_eq!(
            format_session_tab_title("OpenWrt H01", "192.168.123.5"),
            "192.168.123.5 (OpenWrt H01)"
        );
        assert_eq!(
            format_session_tab_title("  OpenWrt H01  ", "192.168.123.5"),
            "192.168.123.5 (OpenWrt H01)"
        );
        assert_eq!(
            format_session_tab_title("Ubuntu", "2001:db8::1"),
            "2001:db8::1 (Ubuntu)"
        );
    }

    #[test]
    fn host_tab_title_avoids_duplicate_addresses() {
        assert_eq!(
            format_session_tab_title("192.168.123.5", "192.168.123.5"),
            "192.168.123.5"
        );
        assert_eq!(
            format_session_tab_title("", "192.168.123.5"),
            "192.168.123.5"
        );
        assert_eq!(
            format_session_tab_title("OpenWrt H01 (192.168.123.5)", "192.168.123.5"),
            "192.168.123.5 (OpenWrt H01)"
        );
    }

    #[test]
    fn host_address_strips_credentials_and_ports() {
        let meta = destination_meta("SSH", "root@192.168.123.5:22", false);
        assert_eq!(session_host_address(&meta), Some("192.168.123.5"));
        let ipv6 = destination_meta("SSH", "root@[2001:db8::1]:2222", false);
        assert_eq!(session_host_address(&ipv6), Some("2001:db8::1"));
        let hostname = destination_meta("RDP", "fixture@host-01.example:3389", false);
        assert_eq!(session_host_address(&hostname), Some("host-01.example"));
        let container = destination_meta("SSH", "root@192.168.123.5:22 · web", false);
        assert_eq!(session_host_address(&container), Some("192.168.123.5"));
        let local = destination_meta("Local PTY", "root@192.168.123.5:22", false);
        assert_eq!(session_host_address(&local), None);
    }

    #[test]
    fn settings_tab_opens_next_to_the_active_session_or_first_on_home() {
        assert_eq!(settings_tab_open_position(3, Some(0), false), 1);
        assert_eq!(settings_tab_open_position(3, Some(1), false), 2);
        assert_eq!(settings_tab_open_position(3, Some(2), false), 3);
        assert_eq!(settings_tab_open_position(3, None, false), 3);
        assert_eq!(settings_tab_open_position(3, None, true), 0);
        assert_eq!(settings_tab_open_position(0, None, true), 0);
    }

    #[test]
    fn top_tab_reorder_moves_sessions_and_tracks_settings_position() {
        let ids: Vec<_> = (0..4).map(|_| SessionId::new()).collect();
        let reorder = |tabs: &mut Vec<SessionId>,
                       settings_position: &mut usize,
                       has_settings: bool,
                       dragged: TopTabId,
                       target: TopTabId| {
            reorder_top_tabs(
                tabs,
                |id| *id,
                settings_position,
                has_settings,
                dragged,
                target,
            )
        };

        let mut tabs = ids.clone();
        let mut settings_position = 2;
        assert!(reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Session(ids[0]),
            TopTabId::Session(ids[2]),
        ));
        assert_eq!(tabs, vec![ids[1], ids[2], ids[0], ids[3]]);
        assert_eq!(settings_position, 1);

        let mut tabs = ids.clone();
        let mut settings_position = 2;
        assert!(reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Session(ids[2]),
            TopTabId::Session(ids[0]),
        ));
        assert_eq!(tabs, vec![ids[2], ids[0], ids[1], ids[3]]);
        assert_eq!(settings_position, 3);

        let mut tabs = ids.clone();
        let mut settings_position = 2;
        assert!(reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Session(ids[1]),
            TopTabId::Settings,
        ));
        assert_eq!(tabs, ids);
        assert_eq!(settings_position, 1);

        let mut tabs = ids.clone();
        let mut settings_position = 2;
        assert!(reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Session(ids[2]),
            TopTabId::Settings,
        ));
        assert_eq!(tabs, ids);
        assert_eq!(settings_position, 3);

        let mut tabs = ids.clone();
        let mut settings_position = 2;
        assert!(reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Settings,
            TopTabId::Session(ids[2]),
        ));
        assert_eq!(tabs, ids);
        assert_eq!(settings_position, 3);

        let mut tabs = ids.clone();
        let mut settings_position = 2;
        assert!(reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Settings,
            TopTabId::Session(ids[0]),
        ));
        assert_eq!(tabs, ids);
        assert_eq!(settings_position, 0);

        let mut tabs = ids.clone();
        let mut settings_position = 1;
        assert!(!reorder(
            &mut tabs,
            &mut settings_position,
            true,
            TopTabId::Settings,
            TopTabId::Settings,
        ));
        assert!(!reorder(
            &mut tabs,
            &mut settings_position,
            false,
            TopTabId::Settings,
            TopTabId::Session(ids[0]),
        ));
    }

    struct OfflineTransport;

    impl TerminalTransport for OfflineTransport {
        fn write(&self, _: &[u8]) -> CoreResult<()> {
            Ok(())
        }

        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }

        fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
            None
        }

        fn close(&self) -> CoreResult<()> {
            Ok(())
        }

        fn protocol_label(&self) -> &'static str {
            "Local PTY"
        }
    }

    #[gpui_kit::test]
    fn horizontal_tabs_support_drag_reordering_without_changing_active_session(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            registry.clone(),
                            vault.clone(),
                            settings.clone(),
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        let ids: Vec<_> = (0..3)
            .map(|index| {
                let meta = SessionMetadata::new_terminal(
                    SessionId::new(),
                    format!("Tab {index}"),
                    "Local PTY",
                );
                registry
                    .register_terminal(meta, Arc::new(OfflineTransport), None)
                    .unwrap()
            })
            .collect();

        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let dock = shell.create_dock_area(window, cx);
                for &id in &ids {
                    shell.push_session_tab(crate::shell::SessionTab {
                        id,
                        dock_area: dock.clone(),
                        sessions: vec![id],
                        active_session: id,
                    });
                }
                shell.active_session = Some(ids[0]);
                shell.dock_area = dock;
                cx.notify();
            });
            window.render_frame(cx);

            let source = SharedString::from(format!("top-tab-{}", ids[0]));
            let target = SharedString::from(format!("top-tab-{}", ids[2]));
            assert!(window.find(source.clone()).visible());
            let start = window.find(source.clone()).bounds().center();
            window.pointer_move(start, None, cx);
            window.pointer_down(start, MouseButton::Left, cx);
            let triggered = point(start.x + px(24.0), start.y);
            window.pointer_move(triggered, Some(MouseButton::Left), cx);
            let preview = window.find("drag-preview");
            assert!(preview.visible());
            assert_eq!(preview.label(), Some("Tab 0"));
            let before = preview.bounds();
            let moved = point(triggered.x + px(44.0), triggered.y + px(12.0));
            window.pointer_move(moved, Some(MouseButton::Left), cx);
            let after = window.find("drag-preview").bounds();
            assert!(
                (after.left() - before.left() - px(44.0)).abs() <= px(0.5),
                "top tab preview must follow the pointer horizontally: {before:?} -> {after:?}"
            );
            assert!(
                (after.top() - before.top() - px(12.0)).abs() <= px(0.5),
                "top tab preview must follow the pointer vertically: {before:?} -> {after:?}"
            );
            let cancel = point(px(2.0), px(2.0));
            window.pointer_move(cancel, Some(MouseButton::Left), cx);
            window.pointer_up(cancel, MouseButton::Left, cx);
            window.render_frame(cx);
            assert!(window.try_find("drag-preview").is_none());

            window.drag_to(source, target, cx);
            window.render_frame(cx);

            let order: Vec<_> = shell
                .read(cx)
                .session_tabs
                .iter()
                .map(|tab| tab.id)
                .collect();
            assert_eq!(order, vec![ids[1], ids[2], ids[0]]);
            assert_eq!(shell.read(cx).active_session, Some(ids[0]));
            let lefts: Vec<_> = order
                .iter()
                .map(|id| {
                    window
                        .find(SharedString::from(format!("top-tab-{id}")))
                        .bounds()
                        .left()
                })
                .collect();
            assert!(lefts.windows(2).all(|pair| pair[0] < pair[1]));

            shell.update(cx, |shell, cx| {
                shell.active_session = Some(ids[1]);
                shell.active_view = ActiveWorkspaceView::Session(ids[1]);
                shell.open_settings_tab(
                    crate::settings_window::SettingsSection::General,
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
            assert_eq!(shell.read(cx).settings_tab_position, 1);

            let settings = SharedString::from("top-tab-settings");
            let second_session = SharedString::from(format!("top-tab-{}", ids[1]));
            let third_session = SharedString::from(format!("top-tab-{}", ids[2]));
            assert!(
                window.find(second_session.clone()).bounds().left()
                    < window.find(settings.clone()).bounds().left()
            );
            assert!(
                window.find(settings.clone()).bounds().left()
                    < window.find(third_session).bounds().left()
            );
            let start = window.find(settings.clone()).bounds().center();
            window.pointer_move(start, None, cx);
            window.pointer_down(start, MouseButton::Left, cx);
            let triggered = point(start.x + px(20.0), start.y);
            window.pointer_move(triggered, Some(MouseButton::Left), cx);
            let preview = window.find("drag-preview");
            assert!(preview.visible());
            assert_eq!(preview.label(), Some("Preferences"));
            let cancel = point(px(2.0), px(2.0));
            window.pointer_move(cancel, Some(MouseButton::Left), cx);
            window.pointer_up(cancel, MouseButton::Left, cx);
            window.render_frame(cx);
            assert!(window.try_find("drag-preview").is_none());

            window.drag_to(settings.clone(), second_session.clone(), cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).settings_tab_position, 0);
            assert!(
                window.find(settings.clone()).bounds().left()
                    < window.find(second_session.clone()).bounds().left()
            );

            window.drag_to(second_session.clone(), settings.clone(), cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).settings_tab_position, 1);
            assert!(
                window.find(second_session).bounds().left()
                    < window.find(settings.clone()).bounds().left()
            );
            assert!(
                window.find(settings).bounds().left()
                    < window
                        .find(SharedString::from(format!("top-tab-{}", ids[2])))
                        .bounds()
                        .left()
            );
            assert_eq!(shell.read(cx).active_session, Some(ids[1]));
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn crowded_tabs_keep_titlebar_controls_inside_the_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1000.0), px(720.0)), cx);
            let mut options = gpui_kit::component::TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(bounds));
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault.clone(),
                        settings.clone(),
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let ids: Vec<_> = (0..12)
            .map(|index| {
                let meta = SessionMetadata::new_terminal(
                    SessionId::new(),
                    format!("Session {index}"),
                    "Local PTY",
                );
                registry
                    .register_terminal(meta, Arc::new(OfflineTransport), None)
                    .unwrap()
            })
            .collect();

        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let dock = shell.create_dock_area(window, cx);
                for &id in &ids {
                    shell.push_session_tab(crate::shell::SessionTab {
                        id,
                        dock_area: dock.clone(),
                        sessions: vec![id],
                        active_session: id,
                    });
                }
                shell.active_session = Some(ids[0]);
                shell.dock_area = dock;
                cx.notify();
            });
            window.render_frame(cx);

            let viewport = window.viewport_size();
            let command_jobs = window.find("titlebar-command-jobs");
            assert!(
                command_jobs.visible(),
                "the command jobs button must stay inside the window with crowded tabs"
            );
            assert!(
                command_jobs.bounds().right() <= viewport.width,
                "the command jobs button must not be pushed past the window edge: {:?}",
                command_jobs.bounds()
            );
            // Windows draws its caption buttons in the title bar. macOS leaves
            // them to the system and Linux to server-side decorations, so the
            // controls element is only a zero-sized placeholder there.
            #[cfg(target_os = "windows")]
            {
                let window_controls = window.find("window-controls");
                assert!(
                    window_controls.visible(),
                    "the window controls must stay inside the window with crowded tabs"
                );
                assert!(
                    window_controls.bounds().right() <= viewport.width,
                    "the window controls must not be pushed past the window edge: {:?}",
                    window_controls.bounds()
                );
                assert_eq!(
                    window_controls.bounds().right(),
                    viewport.width,
                    "the window controls must stay flush with the window edge"
                );
            }
            #[cfg(not(target_os = "windows"))]
            {
                assert!(window.try_find("window-controls").is_some());
                assert!(window.try_find("close").is_none());
            }
            let first_tab = window.find(SharedString::from(format!("top-tab-{}", ids[0])));
            assert!(first_tab.visible(), "the first tab must remain visible");
            let pinned_home = window.find("tab-pinned-home");
            assert!(
                pinned_home.bounds().right() <= command_jobs.bounds().left(),
                "the tab strip must not overlap the command jobs button"
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn ip_tabs_drop_the_name_before_truncating_the_address(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let address = "2001:db8:85a3::8a2e:370:7334";
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "OpenWrt H01".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new(address, 22, "root")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
            let mut options = gpui_kit::component::TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(bounds));
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault.clone(),
                        settings.clone(),
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let full_title = format!("{address} (OpenWrt H01)");
        let mut meta =
            SessionMetadata::new_terminal(SessionId::new(), format!("root@{address}: ~"), "SSH");
        meta.destination = Some(SessionDestination {
            host_profile_id: Some(host.meta.id),
            address: format!("root@[{address}]:22"),
            temporary_ssh: false,
        });
        let id = registry
            .register_terminal(meta, Arc::new(OfflineTransport), None)
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let dock = shell.create_dock_area(window, cx);
                shell.push_session_tab(crate::shell::SessionTab {
                    id,
                    dock_area: dock.clone(),
                    sessions: vec![id],
                    active_session: id,
                });
                shell.active_session = Some(id);
                shell.dock_area = dock;
                cx.notify();
            });
            window.render_frame(cx);

            let tab = window.find(SharedString::from(format!("top-tab-{id}")));
            let title = window.find(SharedString::from(format!("top-tab-title-{id}")));
            assert_eq!(tab.label(), Some(full_title.as_str()));
            let full_label_id = SharedString::from(format!("top-tab-title-full-{id}"));
            let ip_label_id = SharedString::from(format!("top-tab-title-ip-{id}"));
            assert!(
                window
                    .try_find(full_label_id)
                    .is_some_and(|label| label.visible()),
                "the full IP and name should fit at this width: tab={:?}, title={:?}, ip={:?}",
                tab.bounds(),
                title.bounds(),
                window.find(ip_label_id.clone()).bounds()
            );
            assert!(window.try_find(ip_label_id).is_none());
            assert!(
                tab.bounds().size.width > px(240.0),
                "IP tab must use the available width before truncating: {:?}",
                tab.bounds()
            );
            assert!(
                title.bounds().size.width > px(200.0),
                "IP tab title must receive enough width for the name when it fits: {:?}",
                title.bounds()
            );

            let mut long_name_host = vault.get_host(host.meta.id).unwrap();
            long_name_host.name = "A very long host display name ".repeat(8);
            vault.save_host(long_name_host).unwrap();
            shell.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);

            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-title-full-{id}")))
                    .is_none(),
                "the trailing name must disappear before the IP is truncated"
            );
            let ip_title = window.find(SharedString::from(format!("top-tab-title-ip-{id}")));
            assert!(ip_title.visible());
            assert!(
                ip_title.bounds().size.width > px(160.0),
                "the full IP must remain visible after the name is hidden: {:?}",
                ip_title.bounds()
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn saved_host_tab_shows_host_system_icon(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Ubuntu-HK".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.168.123.5", 22, "root")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        settings
            .update(|settings| {
                settings
                    .detected_host_os
                    .insert(host.meta.id, HostOs::Debian);
            })
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1000.0), px(720.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            registry.clone(),
                            vault.clone(),
                            settings.clone(),
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        let mut meta =
            SessionMetadata::new_terminal(SessionId::new(), "root@192.168.123.5: ~", "SSH");
        meta.destination = Some(SessionDestination {
            host_profile_id: Some(host.meta.id),
            address: "root@192.168.123.5:22".into(),
            temporary_ssh: false,
        });
        let sid = registry
            .register_terminal(meta, Arc::new(OfflineTransport), None)
            .unwrap();
        let local_meta = SessionMetadata::new_terminal(SessionId::new(), "zsh", "Local PTY");
        let local = registry
            .register_terminal(local_meta, Arc::new(OfflineTransport), None)
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let dock = shell.create_dock_area(window, cx);
                for id in [sid, local] {
                    shell.push_session_tab(crate::shell::SessionTab {
                        id,
                        dock_area: dock.clone(),
                        sessions: vec![id],
                        active_session: id,
                    });
                }
                shell.active_session = Some(sid);
                shell.dock_area = dock;
                cx.notify();
            });
            window.render_frame(cx);
            let icon = window.find(SharedString::from(format!("top-tab-host-icon-{sid}")));
            assert!(icon.visible());
            assert_eq!(icon.label(), Some("Debian"));
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-host-icon-{local}")))
                    .is_none()
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn saved_host_tab_uses_profile_name_even_after_shell_title_changes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Ubuntu-HK".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.168.123.5", 22, "root")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry,
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            let mut meta = SessionMetadata::new_terminal(SessionId::new(), "root@ubuntu: ~", "SSH");
            meta.destination = Some(SessionDestination {
                host_profile_id: Some(host.meta.id),
                address: "root@192.168.123.5:22".into(),
                temporary_ssh: false,
            });
            assert_eq!(
                shell.read(cx).session_tab_title(&meta),
                "192.168.123.5 (Ubuntu-HK)"
            );
            meta.tab_title = Some("自定义名称".into());
            assert_eq!(shell.read(cx).session_tab_title(&meta), "自定义名称");
            meta.tab_title = None;
            meta.destination = Some(SessionDestination {
                host_profile_id: None,
                address: "root@192.168.123.5:22".into(),
                temporary_ssh: true,
            });
            assert_eq!(shell.read(cx).session_tab_title(&meta), "192.168.123.5");
            meta.destination = None;
            meta.title = "zsh 1".into();
            assert_eq!(shell.read(cx).session_tab_title(&meta), "zsh 1");
            window.remove_window();
        })
        .unwrap();
    }
}
