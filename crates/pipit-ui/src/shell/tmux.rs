use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gpui_kit::base::Placement;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dock::{DockPlacement, InsertTarget, PanelId};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SessionId, SessionState};
use pipit_transport::tmux::{Layout, TmuxController, TmuxSnapshot};

use crate::actions::ui_mono_font;
use crate::design_tokens::{FONT_ITEM_PX, FONT_MICRO_PX, SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{StatusChip, inset_group_card, inset_group_divider, status_chip};
use crate::ui_theme::UiSemanticPalette;

use super::{AppShell, ShellAsyncMessage};

pub(super) struct TmuxWorkspace {
    controller: Arc<TmuxController>,
    panes: BTreeMap<u32, SessionId>,
    layouts: BTreeMap<u32, Layout>,
    last_active_window: Option<u32>,
    hidden: BTreeSet<u32>,
    _watch: tokio::task::JoinHandle<()>,
}

impl Drop for TmuxWorkspace {
    fn drop(&mut self) {
        self._watch.abort();
    }
}

impl AppShell {
    pub(super) fn watch_tmux(&mut self, root: SessionId, controller: Arc<TmuxController>) {
        let mut updates = controller.updates();
        let sender = self.async_tx.clone();
        let watch = self.tokio_handle.spawn(async move {
            while updates.changed().await.is_ok() {
                let snapshot = updates.borrow_and_update().clone();
                if sender
                    .send(ShellAsyncMessage::TmuxLayout(root, snapshot))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        self.tmux_workspaces.insert(
            root,
            TmuxWorkspace {
                controller,
                panes: BTreeMap::new(),
                layouts: BTreeMap::new(),
                last_active_window: None,
                hidden: BTreeSet::new(),
                _watch: watch,
            },
        );
    }

    pub(super) fn apply_tmux(
        &mut self,
        root: SessionId,
        snapshot: TmuxSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut workspace) = self.tmux_workspaces.remove(&root) else {
            return;
        };
        let Some(parent) = self.registry.get(root).map(|handle| handle.metadata()) else {
            return;
        };
        if !snapshot.connected {
            if snapshot.windows.is_empty() {
                for (_, session) in std::mem::take(&mut workspace.panes) {
                    self.close_session_tab(session, window, cx);
                }
                workspace.layouts.clear();
                workspace.last_active_window = None;
                workspace.hidden.clear();
            } else {
                let lang = self.lang();
                let reason = tr(
                    lang,
                    "The tmux control connection is disconnected. Reconnect its SSH tab to restore the panes.",
                    "tmux 控制连接已断开。重新连接原 SSH 标签即可恢复窗格。",
                );
                for id in workspace.panes.values() {
                    let _ = self.registry.set_state(
                        *id,
                        SessionState::Disconnected {
                            reason: Some(reason.into()),
                        },
                    );
                }
            }
            self.tmux_workspaces.insert(root, workspace);
            cx.notify();
            return;
        }

        let focused = self.active_session;
        let focus_in_tmux =
            focused == Some(root) || workspace.panes.values().any(|id| Some(*id) == focused);
        let remote_active_changed = workspace.last_active_window != snapshot.active_window;
        let mut wanted = BTreeSet::new();
        for remote in &snapshot.windows {
            let mut panes = Vec::new();
            remote.layout.panes(&mut panes);
            wanted.extend(panes.into_iter().map(|(id, _)| id));
        }
        let removed: Vec<_> = workspace
            .panes
            .keys()
            .copied()
            .filter(|id| !wanted.contains(id))
            .collect();
        for id in removed {
            if let Some(session) = workspace.panes.remove(&id) {
                self.close_session_tab(session, window, cx);
            }
        }
        workspace.hidden.retain(|id| wanted.contains(id));
        workspace
            .layouts
            .retain(|id, _| snapshot.windows.iter().any(|remote| remote.id == *id));

        let mut remounted = false;
        for remote in &snapshot.windows {
            let mut panes = Vec::new();
            remote.layout.panes(&mut panes);
            let mut added = false;
            for (id, size) in panes {
                if workspace.hidden.contains(&id) {
                    continue;
                }
                let title = if id == remote.layout.first_pane() {
                    format!("tmux · {}", remote.name)
                } else {
                    format!("{} · %{id}", remote.name)
                };
                if let Some(session) = workspace.panes.get(&id).copied() {
                    let _ = self.registry.set_state(session, SessionState::Running);
                    let _ = self.registry.update_metadata(session, |metadata| {
                        metadata.title = title;
                    });
                } else if let Some(session) = self.mount_terminal_in_state(
                    title,
                    parent.group.clone(),
                    parent.destination.clone(),
                    workspace.controller.open_pane(id),
                    SessionState::Running,
                    size,
                    None,
                    window,
                    cx,
                ) {
                    workspace.panes.insert(id, session);
                    added = true;
                }
            }
            let new_topology = workspace
                .layouts
                .get(&remote.id)
                .is_none_or(|layout| !layout.topology_eq(&remote.layout));
            if new_topology || added {
                self.place_tmux_layout(&remote.layout, &workspace.panes, window, cx);
                workspace.layouts.insert(remote.id, remote.layout.clone());
                remounted = true;
            }
        }
        workspace.last_active_window = snapshot.active_window;
        if let Some(active) = snapshot
            .windows
            .iter()
            .find(|remote| Some(remote.id) == snapshot.active_window)
            && let Some(session) = workspace.panes.get(&active.layout.first_pane()).copied()
            && focus_in_tmux
            && (remote_active_changed || remounted)
        {
            self.select_session_tab(session, window, cx);
        } else if remounted && let Some(focused) = focused.filter(|id| self.panels.contains_key(id))
        {
            self.select_session_tab(focused, window, cx);
        }
        self.tmux_workspaces.insert(root, workspace);
        cx.notify();
    }

    fn place_tmux_layout(
        &mut self,
        layout: &Layout,
        panes: &BTreeMap<u32, SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel_ids: BTreeMap<_, _> = panes
            .iter()
            .filter_map(|(tmux, id)| {
                self.panels
                    .get(id)
                    .map(|panel| (*tmux, PanelId::from(panel.entity_id())))
            })
            .collect();
        let Some(anchor) = representative(layout, &panel_ids) else {
            return;
        };
        let mut leaves = Vec::new();
        layout.panes(&mut leaves);
        self.dock_area.update(cx, |dock, cx| {
            // Take old subdivisions out of the way while retaining each terminal entity.
            for (id, _) in leaves {
                let Some(&panel) = panel_ids.get(&id).filter(|&&panel| panel != anchor) else {
                    continue;
                };
                let Some(tree) = dock.layout(DockPlacement::Center) else {
                    break;
                };
                let Some(node) = tree.find_panel_node(anchor) else {
                    break;
                };
                if tree.find_panel_node(panel) != Some(node) {
                    dock.move_panel(
                        panel,
                        InsertTarget::Tabs {
                            node,
                            ix: None,
                            activate: false,
                        },
                        window,
                        cx,
                    );
                }
            }
            for (anchor, side, panels) in split_plan(layout, &panel_ids) {
                let Some(node) = dock
                    .layout(DockPlacement::Center)
                    .and_then(|tree| tree.find_panel_node(anchor))
                else {
                    continue;
                };
                dock.move_panel(
                    panels,
                    InsertTarget::Split {
                        node,
                        placement: side,
                        size: None,
                    },
                    window,
                    cx,
                );
            }
        });
    }

    pub(super) fn tmux_focus(&self, session: SessionId) {
        for workspace in self.tmux_workspaces.values() {
            if let Some((&pane, _)) = workspace.panes.iter().find(|(_, id)| **id == session) {
                workspace.controller.select_pane(pane);
                break;
            }
        }
    }

    pub(super) fn close_tmux_panes(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(workspace) = self.tmux_workspaces.remove(&session) {
            let children: Vec<_> = workspace.panes.values().copied().collect();
            for pane in children {
                self.close_session_tab(pane, window, cx);
            }
        } else {
            for workspace in self.tmux_workspaces.values_mut() {
                if let Some((&pane, _)) = workspace.panes.iter().find(|(_, id)| **id == session) {
                    workspace.panes.remove(&pane);
                    workspace.hidden.insert(pane);
                    break;
                }
            }
        }
    }
}

/// Obsidian Aurora tmux roster: grouped `inset_group_card` surface, hairline-divided window
/// rows, monospace identifiers, and `status_chip` state signalling.
impl AppShell {
    #[allow(dead_code)]
    pub(super) fn render_tmux_roster(&self, root: SessionId, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let Some(workspace) = self.tmux_workspaces.get(&root) else {
            return div().into_any_element();
        };
        let snapshot = {
            let receiver = workspace.controller.updates();
            let guard = receiver.borrow();
            let snapshot: TmuxSnapshot = (*guard).clone();
            snapshot
        };
        let connected = snapshot.connected;
        let state_chip = if connected {
            status_chip(tr(lang, "Attached", "已附加"), StatusChip::Ok, &palette)
        } else {
            status_chip(tr(lang, "Detached", "已分离"), StatusChip::Warn, &palette)
        };
        let mut card = inset_group_card(&palette).text_size(px(FONT_ITEM_PX));
        card = card.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(SPACE_2))
                .px(px(SPACE_2))
                .py(px(SPACE_1))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(palette.text_muted)
                        .child(Icon::new(IconName::SquareTerminal).xsmall()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .whitespace_nowrap()
                        .font_family(ui_mono_font())
                        .text_size(px(FONT_MICRO_PX))
                        .text_color(palette.text_secondary)
                        .child(format!("tmux · {}", snapshot.windows.len())),
                )
                .child(div().flex_1().min_w_0())
                .child(state_chip),
        );
        if snapshot.windows.is_empty() {
            card = card.child(inset_group_divider(&palette)).child(
                div()
                    .px(px(SPACE_2))
                    .py(px(SPACE_1))
                    .text_color(palette.text_muted)
                    .child(tr(lang, "No tmux windows yet.", "暂无 tmux 窗口。")),
            );
            return card.into_any_element();
        }
        for window in &snapshot.windows {
            let id = window.id;
            let active = snapshot.active_window == Some(id);
            let mut panes = Vec::new();
            window.layout.panes(&mut panes);
            let pane_count = panes.len();
            let session = workspace.panes.get(&window.layout.first_pane()).copied();
            let row_id = SharedString::from(format!("tmux-window-{root}-{id}"));
            let open_id = SharedString::from(format!("tmux-window-open-{root}-{id}"));
            card = card.child(inset_group_divider(&palette)).child(
                h_flex()
                    .id(row_id)
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .h(px(28.0))
                    .px(px(SPACE_2))
                    .rounded(palette.radius_control())
                    .bg(if active {
                        palette.active_pill
                    } else {
                        transparent_black()
                    })
                    .hover(|style| style.bg(palette.hover))
                    .when_some(session, |row, session| {
                        row.cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_session_tab(session, window, cx);
                                this.tmux_focus(session);
                            }))
                    })
                    .child(
                        div().flex_shrink_0().child(
                            Icon::new(if active {
                                IconName::ChevronRight
                            } else {
                                IconName::SquareTerminal
                            })
                            .xsmall(),
                        ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .whitespace_nowrap()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if active {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            })
                            .child(window.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(ui_mono_font())
                            .text_size(px(FONT_MICRO_PX))
                            .text_color(palette.text_muted)
                            .child(format!("@{id}")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(ui_mono_font())
                            .text_size(px(FONT_MICRO_PX))
                            .text_color(palette.text_muted)
                            .child(format!("{}p", pane_count)),
                    )
                    .child(div().flex_1().min_w_0())
                    .when(active, |row| {
                        row.child(status_chip(
                            tr(lang, "Active", "当前"),
                            StatusChip::Accent,
                            &palette,
                        ))
                    })
                    .when_some(session, |row, session| {
                        row.child(
                            Button::new(if active {
                                SharedString::from(format!("tmux-window-focus-{root}-{id}"))
                            } else {
                                open_id
                            })
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronRight)
                            .tooltip(tr(lang, "Focus Pane", "聚焦窗格"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.select_session_tab(session, window, cx);
                                    this.tmux_focus(session);
                                },
                            )),
                        )
                    }),
            );
        }
        let controller = workspace.controller.clone();
        card = card.child(inset_group_divider(&palette)).child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap(px(SPACE_1))
                .px(px(SPACE_2))
                .py(px(SPACE_1))
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(ui_mono_font())
                        .text_size(px(FONT_MICRO_PX))
                        .text_color(palette.text_muted)
                        .child(tr(lang, "Windows", "窗口")),
                )
                .child(div().flex_1().min_w_0())
                .child(
                    Button::new(SharedString::from(format!("tmux-roster-refresh-{root}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::RefreshCw)
                        .tooltip(tr(lang, "Refresh Windows", "刷新窗口"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let _ = controller.updates();
                            cx.notify();
                        })),
                ),
        );
        card.into_any_element()
    }

    /// Compact Obsidian Aurora control strip for a tmux root window.
    #[allow(dead_code)]
    pub(super) fn render_tmux_controls(
        &self,
        root: SessionId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let Some(workspace) = self.tmux_workspaces.get(&root) else {
            return div().into_any_element();
        };
        let controller = workspace.controller.clone();
        let snapshot = {
            let receiver = controller.updates();
            let guard = receiver.borrow();
            let snapshot: TmuxSnapshot = (*guard).clone();
            snapshot
        };
        h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_1))
            .px(px(SPACE_2))
            .py(px(SPACE_1))
            .border_t_1()
            .border_color(palette.border_hairline)
            .child(
                Icon::new(IconName::SquareTerminal)
                    .xsmall()
                    .text_color(palette.text_muted),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(ui_mono_font())
                    .text_size(px(FONT_MICRO_PX))
                    .text_color(palette.text_muted)
                    .child(format!(
                        "{} · {}",
                        tr(lang, "Windows", "窗口"),
                        snapshot.windows.len()
                    )),
            )
            .child(div().flex_1().min_w_0())
            .when_some(snapshot.active_window, |row, window| {
                row.child(
                    Button::new(SharedString::from(format!("tmux-next-window-{root}")))
                        .ghost()
                        .xsmall()
                        .label(format!("@{window}"))
                        .tooltip(tr(lang, "Active Window", "活动窗口")),
                )
            })
            .child(
                Button::new(SharedString::from(format!("tmux-refresh-{root}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .tooltip(tr(lang, "Refresh Windows", "刷新窗口"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let _ = controller.updates();
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

fn representative(layout: &Layout, panels: &BTreeMap<u32, PanelId>) -> Option<PanelId> {
    match layout {
        Layout::Pane { id, .. } => panels.get(id).copied(),
        Layout::Split { children, .. } => children
            .iter()
            .find_map(|child| representative(child, panels)),
    }
}

fn split_plan(
    layout: &Layout,
    panels: &BTreeMap<u32, PanelId>,
) -> Vec<(PanelId, Placement, PanelId)> {
    fn visit(
        layout: &Layout,
        panels: &BTreeMap<u32, PanelId>,
        splits: &mut Vec<(PanelId, Placement, PanelId)>,
    ) {
        if let Layout::Split {
            horizontal,
            children,
        } = layout
        {
            let side = if *horizontal {
                Placement::Right
            } else {
                Placement::Bottom
            };
            let anchors = children
                .iter()
                .filter_map(|child| representative(child, panels));
            let mut previous = None;
            for next in anchors {
                if let Some(previous) = previous {
                    splits.push((previous, side, next));
                }
                previous = Some(next);
            }
            for child in children {
                visit(child, panels, splits);
            }
        }
    }
    let mut splits = Vec::new();
    visit(layout, panels, &mut splits);
    splits
}
