use std::collections::{HashMap, HashSet};

use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SessionDestination, SessionId, SessionMetadata, SessionState};
use pipit_ui_controls::Button;

use crate::actions::shortcut_label;
use crate::i18n::tr;
use crate::motion;
use crate::ui_kit::small_input;
use crate::ui_theme::UiSemanticPalette;

use super::{
    ActiveContextMenu, ActiveModal, ActiveWorkspaceView, AppShell, DragPreview, PanelId, Placement,
    host_os_icon::host_os_image,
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
        "SSH" | "Mosh" | "Telnet" | "RDP" | "VNC" | "ADB"
    ) {
        return None;
    }
    let address = meta.destination.as_ref()?.address.split(" · ").next()?;
    if meta.protocol_label == "ADB" {
        return Some(address);
    }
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

fn top_tab_background(palette: &UiSemanticPalette, active: bool) -> Hsla {
    let (mut color, shade) = if active {
        (palette.tab_active, 0.015)
    } else {
        (palette.bg_2, 0.025)
    };
    color.l = (color.l - shade).max(0.0);
    color
}

fn top_tab_color_wash(color: Hsla, palette: &UiSemanticPalette, active: bool) -> Background {
    let opacity = match (palette.is_dark, active) {
        (true, true) => 0.24,
        (false, true) => 0.15,
        (true, false) => 0.12,
        (false, false) => 0.08,
    };
    linear_gradient(
        0.0,
        linear_color_stop(color.opacity(opacity), 0.0),
        linear_color_stop(color.opacity(0.0), 1.0),
    )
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
        match meta.state {
            SessionState::Running if meta.destination.is_none() => p.text_faint,
            SessionState::Running => p.success_dot,
            SessionState::Connecting => p.warning_dot,
            SessionState::Disconnected { .. } => p.danger_dot,
            SessionState::Exited { .. } => p.text_faint,
        }
    }

    fn session_tab_host_icon(
        &self,
        meta: &SessionMetadata,
        palette: &UiSemanticPalette,
    ) -> Option<(AnyElement, Option<&'static str>)> {
        let host = meta
            .destination
            .as_ref()
            .and_then(|destination| destination.host_profile_id)
            .and_then(|id| self.vault.get_host(id).ok());
        let Some(host) = host else {
            return (meta.protocol_label == "RDP").then(|| {
                let image = host_os_image(pipit_core::HostOs::Windows).unwrap();
                (
                    img(image)
                        .size(px(14.0))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                    Some("Windows"),
                )
            });
        };
        let (fallback_icon, system_label, _) = self.host_icon_meta(&host);
        let raw_color = super::host_color::resolved_host_icon_color(
            host.appearance.color,
            palette.accent,
            palette.text_secondary,
        );
        let color = super::home_page::contrast_safe_icon_color(
            raw_color.into(),
            &[
                top_tab_background(palette, true),
                top_tab_background(palette, false),
                palette.title_bar,
                palette.tab_bar,
                palette.hover,
            ],
            palette.text_primary,
        );
        let mark = if let Some(image) = self.host_os(&host).and_then(host_os_image) {
            img(image)
                .size(px(14.0))
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            Icon::new(
                if matches!(host.protocol, pipit_core::ProtocolConfig::Adb(_))
                    && host.appearance.icon.is_none()
                {
                    gpui_kit::assets::IconName::Smartphone
                } else {
                    fallback_icon.into()
                },
            )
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
        let reduced = motion::reduced_motion(self.settings.reduce_motion, cx);
        let tab_bar_h = p.style.row_height(32.0, 30.0);
        let mut strip = h_flex()
            .id("workspace-tab-strip")
            .flex_1()
            .min_w_0()
            .h(tab_bar_h)
            .gap(px(4.0))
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
            let tab_color = meta
                .tab_color
                .map(|color| Hsla::from(rgb(color.to_u32())))
                .or_else(|| {
                    meta.destination
                        .as_ref()
                        .and_then(|target| self.profile_tab_color(target, p.accent))
                });
            let host_icon = self.session_tab_host_icon(&meta, &p);
            let ip_label = session_tab_ip(&meta).map(str::to_owned);
            let title = self.session_tab_title(&meta);
            let tooltip_title = title.clone();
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
            let has_keyboard_badge = keyboard_badge.is_some();
            let ip_layout = ip_label.is_some() && rename.is_none();
            let ip_title_layout = ip_label.filter(|_| rename.is_none()).map(|ip| {
                let ip_width = measure_tab_text(
                    window,
                    &tab_font_family,
                    tab_text_size,
                    tab_text_weight,
                    &ip,
                );
                let title_width = ip_width + px(2.0);
                let underline = tab_color.map(|color| {
                    let progress = motion::animate_f32(
                        SharedString::from(format!("top-tab-ip-emphasis-{sid}")),
                        if active { 100.0 } else { 0.0 },
                        reduced,
                        window,
                        cx,
                    ) / 100.0;
                    let width = ip_width;
                    let left = (title_width - width) * 0.5;
                    (color.opacity(0.52 + 0.4 * progress), left, width)
                });
                (ip, title_width, underline)
            });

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
                    .when(ip_layout, |tab| tab.w_auto().flex_shrink_0())
                    .when(!ip_layout, |tab| {
                        tab.flex_1().max_w(px(if narrow { 144.0 } else { 192.0 }))
                    })
                    .relative()
                    .h_full()
                    .px(px(8.0))
                    .gap(px(5.0))
                    .rounded(p.radius_control())
                    .overflow_hidden()
                    .cursor_pointer()
                    .bg(top_tab_background(&p, active))
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .hover(move |style| {
                        if active {
                            style
                        } else {
                            style.bg(p.hover).text_color(p.text_primary)
                        }
                    })
                    .tooltip(move |window, cx| {
                        Tooltip::new(tooltip_title.clone()).build(window, cx)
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
                    .drag_over::<TabDrag>(move |style, _, _, _| {
                        style.bg(p.accent_soft).border_l_2().border_color(p.accent)
                    })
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
                    .when_some(tab_color, |row, color| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("top-tab-wash-{sid}")))
                                .absolute()
                                .inset_0()
                                .bg(top_tab_color_wash(color, &p, active))
                                .test_support(),
                        )
                    })
                    .when(rename.is_none(), |row| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("top-tab-status-{sid}")))
                                .flex_shrink_0()
                                .size(px(6.0))
                                .rounded_full()
                                .bg(dot)
                                .test_support(),
                        )
                    })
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
                        let title_content =
                            if let Some((ip, title_width, underline)) = ip_title_layout {
                                div()
                                    .id(title_id)
                                    .relative()
                                    .flex_none()
                                    .w(title_width)
                                    .min_w_0()
                                    .text_size(tab_text_size)
                                    .font_weight(tab_text_weight)
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .child(ip),
                                    )
                                    .when_some(underline, |title, (color, left, width)| {
                                        title.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "top-tab-ip-color-{sid}"
                                                )))
                                                .absolute()
                                                .left(left)
                                                .w(width)
                                                .top_full()
                                                .h(px(2.0))
                                                .rounded_full()
                                                .bg(color)
                                                .test_support(),
                                        )
                                    })
                                    .test_support()
                                    .into_any_element()
                            } else {
                                div()
                                    .id(title_id)
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(tab_text_size)
                                    .font_weight(tab_text_weight)
                                    .child(title)
                                    .test_support()
                                    .into_any_element()
                            };
                        row.child(title_content)
                    })
                    .when_some(rename, |row, rename| {
                        row.child(div().flex_1().min_w_0().child(
                            small_input(&rename.input).aria_label(tr(
                                lang,
                                "Rename Tab",
                                "重命名标签页",
                            )),
                        ))
                    })
                    .when(rename.is_none() && pane_count > 1, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .h(px(16.0))
                                .px(px(5.0))
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(p.hover)
                                .text_size(p.font_micro())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_muted)
                                .child(format!("{pane_count}")),
                        )
                    })
                    .when_some(keyboard_badge, |row, label| {
                        row.child(
                            div()
                                .relative()
                                .flex_shrink_0()
                                .size(px(24.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("top-tab-shortcut-{sid}")))
                                        .flex()
                                        .size_full()
                                        .items_center()
                                        .justify_center()
                                        .text_size(p.font_micro())
                                        .text_color(p.text_muted)
                                        .child(label)
                                        .opacity(1.0)
                                        .group_hover(hover_group.clone(), |style| {
                                            style.opacity(0.0)
                                        }),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .opacity(0.0)
                                        .group_hover(hover_group.clone(), |style| {
                                            style.opacity(1.0)
                                        })
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "top-tab-close-{sid}"
                                            )))
                                            .ghost()
                                            .preserve_layout()
                                            .xsmall()
                                            .size_full()
                                            .p_0()
                                            .rounded(p.radius_badge())
                                            .tab_stop(false)
                                            .icon(Icon::new(IconName::Close).size(px(12.0)))
                                            .accessibility_label(tr(
                                                lang,
                                                "Close Tab",
                                                "关闭标签页",
                                            ))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close_workspace_tab(sid, window, cx);
                                            })),
                                        ),
                                ),
                        )
                    })
                    .when(rename.is_none() && !has_keyboard_badge, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .opacity(if active { 0.65 } else { 0.0 })
                                .group_hover(hover_group, |style| style.opacity(1.0))
                                .child(
                                    Button::new(SharedString::from(format!("top-tab-close-{sid}")))
                                        .ghost()
                                        .preserve_layout()
                                        .xsmall()
                                        .size(px(24.0))
                                        .p_0()
                                        .rounded(p.radius_badge())
                                        .tab_stop(false)
                                        .icon(Icon::new(IconName::Close).size(px(12.0)))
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
        let title = tr(lang, "Settings", "偏好设置");
        let drag_preview_label: SharedString = title.into();
        let tooltip_title = title;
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
            .bg(top_tab_background(&p, active))
            .text_color(if active {
                p.text_primary
            } else {
                p.text_secondary
            })
            .hover(move |style| {
                if active {
                    style
                } else {
                    style.bg(p.hover).text_color(p.text_primary)
                }
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip_title).build(window, cx))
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
            .drag_over::<TabDrag>(move |style, _, _, _| {
                style.bg(p.accent_soft).border_l_2().border_color(p.accent)
            })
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
                this.command_bar.snippet_popover = None;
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
                div()
                    .id("top-tab-wash-settings")
                    .absolute()
                    .inset_0()
                    .bg(top_tab_color_wash(p.accent, &p, active))
                    .test_support(),
            )
            .child(
                Icon::new(IconName::Settings)
                    .xsmall()
                    .text_color(if active {
                        p.accent_ink(top_tab_background(&p, true))
                    } else {
                        p.text_muted
                    }),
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
                            .preserve_layout()
                            .xsmall()
                            .size(px(24.0))
                            .p_0()
                            .rounded(p.radius_badge())
                            .tab_stop(false)
                            .icon(Icon::new(IconName::Close).size(px(12.0)))
                            .accessibility_label(tr(
                                lang,
                                "Close Settings Tab",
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

    pub(super) fn profile_tab_color(
        &self,
        target: &SessionDestination,
        accent: Hsla,
    ) -> Option<Hsla> {
        match target.host_profile_id {
            Some(host_id) => {
                let host = self.vault.get_host(host_id).ok()?;
                super::host_color::resolved_host_tint(host.appearance.color, accent)
            }
            None => Some(accent),
        }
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
        if self.is_live_ssh(id) && !ephemeral && !matches!(metadata.state, SessionState::Connecting)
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
                if self.active_modal.is_none() {
                    self.active_modal = Some(ActiveModal::TabColor { session_id });
                }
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

    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::test::{TestEventExt, TestWindowExt};
    use gpui_kit::{
        AppContext, Bounds, Hsla, MouseButton, Rgba, SharedString, TestAppContext, WindowBounds,
        WindowOptions, point, px, rgb, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        CoreResult, HostAppearance, HostColor, HostOs, HostProfile, ProtocolConfig, RgbColor,
        SessionDestination, SessionId, SessionMetadata, SessionRegistry, SessionState,
        SettingsStore, SshHostConfig, TerminalSize, TerminalTransport, TransportOutput,
        VaultRecordMeta,
    };
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::settings_tab_open_position;
    use super::{TopTabId, format_session_tab_title, reorder_top_tabs, session_host_address};
    use crate::shell::home_page::contrast_safe_icon_color;
    use crate::shell::{ActiveModal, ActiveWorkspaceView, AppShell};
    use crate::themes::{ThemeRegistry, contrast_ratio};

    #[test]
    fn custom_host_icon_colors_fall_back_when_they_blend_into_the_surface() {
        for (raw, surface, fallback) in [
            (0xFFFFFF, 0x11151C, 0xDCE3EC),
            (0x000000, 0xF5F6F8, 0x20242C),
        ] {
            let surface: Hsla = rgb(surface).into();
            let fallback: Hsla = rgb(fallback).into();
            let safe = contrast_safe_icon_color(rgb(raw), &[surface], fallback);
            let fg = u32::from(Rgba::from(safe)) >> 8;
            let bg = u32::from(Rgba::from(surface)) >> 8;
            assert!(
                contrast_ratio(fg, bg) >= 3.0,
                "#{raw:06X} should not disappear on its surface"
            );
        }
    }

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

    #[gpui_kit::test]
    fn session_close_confirmation_shortcut_persists_and_skips_future_prompts(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings_path = directory.path().join("settings.json");
        let settings = Arc::new(SettingsStore::open(settings_path.clone()));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.confirm_close_active_session = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let ids: Vec<_> = (0..3)
            .map(|index| {
                let mut metadata = SessionMetadata::new_terminal(
                    SessionId::new(),
                    format!("Session {index}"),
                    "Local PTY",
                );
                metadata.state = SessionState::Running;
                registry
                    .register_terminal(metadata.clone(), Arc::new(OfflineTransport), None)
                    .unwrap();
                metadata.id
            })
            .collect();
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
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.close_session_tab(ids[0], window, cx));
            window.render_frame(cx);
            assert!(window.find("confirm-prompt-close-without-asking").visible());
            window.click("confirm-prompt-cancel", cx);
            assert!(settings.snapshot().confirm_close_active_session);
            assert!(registry.get(ids[0]).is_some());
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.close_session_tab(ids[0], window, cx));
            window.render_frame(cx);
            window.click("confirm-prompt-close-without-asking", cx);
            assert!(!settings.snapshot().confirm_close_active_session);
            assert!(!shell.read(cx).settings.confirm_close_active_session);
            assert!(
                !SettingsStore::open(settings_path.clone())
                    .snapshot()
                    .confirm_close_active_session
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert!(registry.get(ids[0]).is_none());
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.close_session_tab(ids[1], window, cx));
            assert!(shell.read(cx).active_modal.is_none());
            assert!(registry.get(ids[1]).is_none());
        })
        .unwrap();
        settings
            .update(|settings| settings.confirm_close_active_session = true)
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.close_session_tab(ids[2], window, cx));
            window.render_frame(cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::ConfirmPrompt { .. })
            ));
            window.press("escape", cx);
            assert!(settings.snapshot().confirm_close_active_session);
            assert!(registry.get(ids[2]).is_some());
            window.remove_window();
        })
        .unwrap();
    }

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
        settings
            .update(|settings| settings.language = pipit_core::AppLanguage::En)
            .unwrap();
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
            assert_eq!(preview.label(), Some("Settings"));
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
            let assistant = window.find("titlebar-ai-assistant");
            assert!(
                assistant.visible(),
                "the AI assistant button must stay inside the window with crowded tabs"
            );
            assert!(
                assistant.bounds().left() >= command_jobs.bounds().right(),
                "the AI assistant button must sit to the right of the command jobs button"
            );
            assert!(
                assistant.bounds().right() <= viewport.width,
                "the AI assistant button must not be pushed past the window edge: {:?}",
                assistant.bounds()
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
            #[cfg(target_os = "macos")]
            {
                let close = window.find("mac-window-close");
                let minimize = window.find("mac-window-minimize");
                let zoom = window.find("mac-window-zoom");
                assert!(close.visible());
                assert!(minimize.visible());
                assert!(zoom.visible());
                assert!(close.bounds().left() >= px(0.0));
                assert!(close.bounds().right() <= minimize.bounds().left());
                assert!(minimize.bounds().right() <= zoom.bounds().left());
                assert!(zoom.bounds().right() <= px(80.0));
                let brand_center = window.find("tab-pinned-home").bounds().center();
                assert!(
                    (zoom.bounds().center().y - brand_center.y).abs() <= px(1.0),
                    "window controls and brand logo must share the title bar center line"
                );
            }
            let first_tab = window.find(SharedString::from(format!("top-tab-{}", ids[0])));
            assert!(first_tab.visible(), "the first tab must remain visible");
            let first_title = window.find(SharedString::from(format!("top-tab-title-{}", ids[0])));
            assert!(
                first_title.bounds().size.height < first_tab.bounds().size.height,
                "tab text must use its natural line height instead of filling the bar"
            );
            assert!(
                (first_title.bounds().center().y - first_tab.bounds().center().y).abs() <= px(1.0),
                "tab text must be vertically centered in the tab"
            );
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
    fn ip_tabs_show_only_the_address_and_ignore_the_host_name(cx: &mut TestAppContext) {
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
                appearance: HostAppearance {
                    color: HostColor::Custom(RgbColor::new(17, 34, 51)),
                    ..Default::default()
                },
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
            let title_id = SharedString::from(format!("top-tab-title-{id}"));
            let title = window.find(title_id.clone());
            assert_eq!(tab.label(), Some(full_title.as_str()));
            assert!(
                window
                    .find(SharedString::from(format!("top-tab-wash-{id}")))
                    .visible()
            );
            let old_full_label_id = SharedString::from(format!("top-tab-title-full-{id}"));
            assert!(
                window.try_find(old_full_label_id).is_none(),
                "the host name must not be rendered in the tab"
            );
            assert!(title.visible());
            assert!(
                title.bounds().size.width > px(160.0),
                "the full IP must remain visible: {:?}",
                title.bounds()
            );
            let initial_tab_width = tab.bounds().size.width;
            let initial_title_width = title.bounds().size.width;
            let underline = window
                .find(SharedString::from(format!("top-tab-ip-color-{id}")))
                .bounds();
            let palette = crate::ui_theme::UiSemanticPalette::current(cx);
            let expected_ip_width = super::measure_tab_text(
                window,
                &cx.theme().font_family,
                palette.font_item(),
                gpui_kit::FontWeight::MEDIUM,
                address,
            );
            assert!((underline.size.width - expected_ip_width).abs() <= px(1.0));
            assert!((underline.center().x - title.bounds().center().x).abs() <= px(1.0));
            assert_eq!(underline.top() - title.bounds().bottom(), px(0.0));
            assert_eq!(underline.size.height, px(2.0));
            assert!(underline.bottom() <= tab.bounds().bottom());

            let mut long_name_host = vault.get_host(host.meta.id).unwrap();
            long_name_host.name = "A very long host display name ".repeat(8);
            vault.save_host(long_name_host).unwrap();
            shell.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);

            let tab = window.find(SharedString::from(format!("top-tab-{id}")));
            let title = window.find(title_id);
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-title-full-{id}")))
                    .is_none(),
                "changing the host name must not add a name label"
            );
            assert_eq!(
                tab.bounds().size.width,
                initial_tab_width,
                "host name changes must not affect tab width"
            );
            assert_eq!(
                title.bounds().size.width,
                initial_title_width,
                "host name changes must not affect the visible IP width"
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
                    .try_find(SharedString::from(format!("top-tab-wash-{sid}")))
                    .is_none()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-ip-color-{sid}")))
                    .is_none()
            );
            let mut themed_host = vault.get_host(host.meta.id).unwrap();
            themed_host.appearance.color = HostColor::Theme;
            vault.save_host(themed_host).unwrap();
            shell.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
            assert!(
                window
                    .find(SharedString::from(format!("top-tab-wash-{sid}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-ip-color-{sid}")))
                    .is_some()
            );
            let icon_bounds = icon.bounds();
            let title = window
                .find(SharedString::from(format!("top-tab-title-{sid}")))
                .bounds();
            let palette = crate::ui_theme::UiSemanticPalette::current(cx);
            let expected_width = super::measure_tab_text(
                window,
                &cx.theme().font_family,
                palette.font_item(),
                gpui_kit::FontWeight::MEDIUM,
                "192.168.123.5",
            );
            assert!(
                title.size.width >= expected_width,
                "IPv4 must not be truncated: {title:?}"
            );
            let tab = window
                .find(SharedString::from(format!("top-tab-{sid}")))
                .bounds();
            let close = window
                .find(SharedString::from(format!("top-tab-close-{sid}")))
                .bounds();
            assert_eq!(close.size, size(px(24.0), px(24.0)));
            assert!(title.right() <= close.left());
            assert!(close.top() >= tab.top() && close.bottom() <= tab.bottom());
            assert!(
                tab.right() - close.right() <= px(10.0),
                "trailing blank space must stay within tab padding"
            );
            shell.update(cx, |shell, _| {
                let rdp = SessionMetadata::new_desktop(SessionId::new(), "192.0.2.3", "RDP");
                assert_eq!(
                    shell.session_tab_host_icon(&rdp, &palette).unwrap().1,
                    Some("Windows")
                );
            });
            for state in [
                SessionState::Running,
                SessionState::Disconnected { reason: None },
            ] {
                registry.set_state(sid, state).unwrap();
                shell.update(cx, |_, cx| cx.notify());
                window.render_frame(cx);
                let status = window
                    .find(SharedString::from(format!("top-tab-status-{sid}")))
                    .bounds();
                assert_eq!(status.size, size(px(6.0), px(6.0)));
                assert_eq!(icon_bounds.left() - status.right(), px(5.0));
                assert!(icon_bounds.right() <= title.left());
            }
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

    #[gpui_kit::test]
    fn ip_tab_underline_matches_ip_width_on_foreground(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = false)
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let address_a = "192.168.123.254";
        let address_b = "192.168.123.5";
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
        let register = |address: &str| {
            let mut meta = SessionMetadata::new_terminal(
                SessionId::new(),
                format!("root@{address}: ~"),
                "SSH",
            );
            meta.destination = Some(SessionDestination {
                host_profile_id: None,
                address: format!("root@{address}:22"),
                temporary_ssh: true,
            });
            registry
                .register_terminal(meta, Arc::new(OfflineTransport), None)
                .unwrap()
        };
        let tab_a = register(address_a);
        let tab_b = register(address_b);
        let underline_a_id = SharedString::from(format!("top-tab-ip-color-{tab_a}"));
        let title_a_id = SharedString::from(format!("top-tab-title-{tab_a}"));
        let underline_b_id = SharedString::from(format!("top-tab-ip-color-{tab_b}"));
        let title_b_id = SharedString::from(format!("top-tab-title-{tab_b}"));

        let (inactive_b_width, active_b_width, inactive_a_width, active_a_width) = cx
            .update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    let dock = shell.create_dock_area(window, cx);
                    for id in [tab_a, tab_b] {
                        shell.push_session_tab(crate::shell::SessionTab {
                            id,
                            dock_area: dock.clone(),
                            sessions: vec![id],
                            active_session: id,
                        });
                    }
                    shell.active_session = Some(tab_a);
                    shell.active_view = ActiveWorkspaceView::Session(tab_a);
                    shell.dock_area = dock;
                    cx.notify();
                });
                window.render_frame(cx);

                let palette = crate::ui_theme::UiSemanticPalette::current(cx);
                let font_family = cx.theme().font_family.clone();
                let font_size = palette.font_item();
                let inactive_a = super::measure_tab_text(
                    window,
                    &font_family,
                    font_size,
                    gpui_kit::FontWeight::MEDIUM,
                    address_a,
                );
                let active_a = super::measure_tab_text(
                    window,
                    &font_family,
                    font_size,
                    gpui_kit::FontWeight::SEMIBOLD,
                    address_a,
                );
                let inactive_b = super::measure_tab_text(
                    window,
                    &font_family,
                    font_size,
                    gpui_kit::FontWeight::MEDIUM,
                    address_b,
                );
                let active_b = super::measure_tab_text(
                    window,
                    &font_family,
                    font_size,
                    gpui_kit::FontWeight::SEMIBOLD,
                    address_b,
                );

                let underline_a = window.find(underline_a_id.clone()).bounds();
                let title_a = window.find(title_a_id.clone()).bounds();
                assert!((underline_a.size.width - active_a).abs() <= px(1.0));
                assert!((underline_a.center().x - title_a.center().x).abs() <= px(1.0));

                let underline_b = window.find(underline_b_id.clone()).bounds();
                let title_b = window.find(title_b_id.clone()).bounds();
                assert!((underline_b.size.width - inactive_b).abs() <= px(1.0));
                assert!((underline_b.center().x - title_b.center().x).abs() <= px(1.0));

                shell.update(cx, |shell, cx| {
                    shell.active_session = Some(tab_b);
                    shell.active_view = ActiveWorkspaceView::Session(tab_b);
                    cx.notify();
                });
                window.render_frame(cx);

                let start_b = window.find(underline_b_id.clone()).bounds();
                assert!(
                    (start_b.size.width - active_b).abs() <= px(1.0),
                    "tab B underline should immediately match the active IP width: {start_b:?}"
                );
                (inactive_b, active_b, inactive_a, active_a)
            })
            .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mid_b = window.find(underline_b_id.clone()).bounds();
            let title_b = window.find(title_b_id.clone()).bounds();
            assert!(
                (mid_b.size.width - active_b_width).abs() <= px(1.0),
                "tab B underline should keep matching the IP width: underline={:?} IP={:?}",
                mid_b.size.width,
                active_b_width,
            );
            assert!((mid_b.center().x - title_b.center().x).abs() <= px(1.0));
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(250));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let settled_b = window.find(underline_b_id.clone()).bounds();
            let title_b = window.find(title_b_id.clone()).bounds();
            assert!((settled_b.size.width - active_b_width).abs() <= px(1.0));
            assert!((settled_b.center().x - title_b.center().x).abs() <= px(1.0));

            let settled_a = window.find(underline_a_id.clone()).bounds();
            let title_a = window.find(title_a_id.clone()).bounds();
            assert!((settled_a.size.width - inactive_a_width).abs() <= px(1.0));
            assert!((settled_a.center().x - title_a.center().x).abs() <= px(1.0));

            shell.update(cx, |shell, cx| {
                shell.settings.reduce_motion = true;
                shell.active_session = Some(tab_a);
                shell.active_view = ActiveWorkspaceView::Session(tab_a);
                cx.notify();
            });
            window.render_frame(cx);
            let immediate_a = window.find(underline_a_id.clone()).bounds();
            assert!((immediate_a.size.width - active_a_width).abs() <= px(1.0));
            let immediate_b = window.find(underline_b_id.clone()).bounds();
            assert!((immediate_b.size.width - inactive_b_width).abs() <= px(1.0));
            window.remove_window();
        })
        .unwrap();
    }
}
