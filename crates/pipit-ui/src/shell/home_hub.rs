//! Sources and groups for the pinned Hosts page.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::ui_mono_font;
use crate::design_tokens::{
    HOST_GROUP_GUIDE_PX, HOST_GROUP_INDENT_PX, HOSTS_HUB_NAV_WIDTH_PX,
    SPACE_1, SPACE_2, SPACE_3, SPACE_4, environment_colors,
};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_theme::UiSemanticPalette;

use super::home_page::{HomeGroupFilter, HostDrag, group_path_labels};
use super::host_inventory::InventoryTree;
use super::{ActiveContextMenu, ActiveModal, AppShell, DragPreview};

#[derive(Clone, Copy)]
struct GroupDrag {
    group_id: uuid::Uuid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupDropPlacement {
    Before,
    After,
}

impl AppShell {
    pub(super) fn render_home_source_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let unlocked = self.workspace_ui_unlocked();
        let group_dragging = unlocked
            && cx.has_active_drag()
            && self
                .home_group_drag_preview
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some();
        let shell_weak = cx.weak_entity();
        let hosts = if unlocked {
            self.vault.list_hosts().unwrap_or_default()
        } else {
            Vec::new()
        };
        let groups = if unlocked {
            self.vault.list_groups().unwrap_or_default()
        } else {
            Vec::new()
        };
        let tree = InventoryTree::new(&groups);
        let counts = tree.subtree_counts(&hosts);
        let paths = &tree.paths;
        let parents: HashSet<_> = tree.parent_ids.values().flatten().copied().collect();
        let group_ids: Vec<_> = groups
            .iter()
            .filter(|group| parents.contains(&group.meta.id))
            .map(|group| group.meta.id)
            .collect();
        let all_collapsed = !group_ids.is_empty()
            && group_ids
                .iter()
                .all(|id| self.home_nav_collapsed_groups.contains(id));
        let ordered_groups: Vec<_> = tree
            .ordered_groups
            .iter()
            .map(|id| &groups[tree.group_indices[id]])
            .collect();
        let mut last_sibling = HashMap::new();
        for group in &ordered_groups {
            last_sibling.insert(tree.parent_ids[&group.meta.id], group.meta.id);
        }

        let row_h = palette.style.sidebar_row_h();
        let row_h_px = f32::from(row_h);
        let drop_zone_h = px((row_h_px * 0.28).clamp(8.0, 14.0));
        let compact_icon = palette.style.row_height(24.0, 24.0);
        let library_bg = palette.sidebar.blend(palette.canvas.opacity(0.42));
        let selected_ink = palette.accent_ink(library_bg.blend(palette.accent_soft));
        let live_only = self.inventory_filters.live_only;
        let live_count = if unlocked {
            hosts
                .iter()
                .filter(|host| self.live_host_session(host.meta.id).is_some())
                .count()
        } else {
            0
        };
        let source = |id: SharedString,
                      filter,
                      label: String,
                      mark: AnyElement,
                      count: Option<usize>,
                      indent,
                      cx: &mut Context<Self>| {
            let selected = !live_only && self.home_group_filter == filter;
            let help = match filter {
                HomeGroupFilter::Group(id) => {
                    group_path_labels(paths.get(&id), &groups).join(" / ")
                }
                _ => label.clone(),
            };
            let expand_ids = match filter {
                HomeGroupFilter::Group(id) => tree.subtree_ids(id),
                _ => Vec::new(),
            };
            let count_id = SharedString::from(format!("{id}-count"));
            let button = Button::new(id)
                .preserve_layout()
                .ghost()
                .small()
                .tab_stop(true)
                .accessibility_label(help.clone())
                .tooltip(help)
                .w_full()
                .h(row_h)
                .p_0()
                .rounded(palette.radius_control())
                .border_1()
                .border_color(if selected && filter == HomeGroupFilter::All {
                    palette.accent_line.opacity(0.45)
                } else {
                    transparent_black()
                })
                .when(selected && filter == HomeGroupFilter::All, |button| {
                    button.bg(palette.accent_soft)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    for id in &expand_ids {
                        this.home_nav_collapsed_groups.remove(id);
                    }
                    this.inventory_filters.live_only = false;
                    this.set_home_group(filter, cx);
                }))
                .child(
                    h_flex()
                        .relative()
                        .size_full()
                        .min_w_0()
                        .pr(px(SPACE_2))
                        .pl(px(SPACE_2 + indent))
                        .gap(px(SPACE_2))
                        .text_size(palette.font_item())
                        .text_color(if selected {
                            selected_ink
                        } else {
                            palette.text_secondary
                        })
                        .when(selected, |row| row.font_weight(FontWeight::SEMIBOLD))
                        .child(
                            h_flex()
                                .w(px(SPACE_4))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .child(mark),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .when_some(count, |row, count| {
                            row.child(
                                div()
                                    .id(count_id)
                                    .flex_shrink_0()
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(if selected {
                                        selected_ink
                                    } else {
                                        palette.text_muted
                                    })
                                    .role(Role::Label)
                                    .aria_label(count.to_string())
                                    .child(count.to_string())
                                    .test_support(),
                            )
                        }),
                );
            let allow_group_drop = matches!(filter, HomeGroupFilter::All);
            let host_drop_group = match filter {
                HomeGroupFilter::All => Some(None),
                HomeGroupFilter::Group(id) => Some(Some(id)),
                HomeGroupFilter::Recent => None,
            };
            let allow_host_drop = host_drop_group.is_some();
            let target_group = host_drop_group.flatten();
            button.when(allow_group_drop || allow_host_drop, |button| {
                button
                    .can_drop(move |dragged: &dyn std::any::Any, _, _| {
                        (allow_group_drop && dragged.downcast_ref::<GroupDrag>().is_some())
                            || (allow_host_drop && dragged.downcast_ref::<HostDrag>().is_some())
                    })
                    .when(allow_group_drop, |button| {
                        button
                            .drag_over::<GroupDrag>(move |style, _, _, _| {
                                style
                                    .bg(palette.accent_soft)
                                    .border_1()
                                    .border_color(palette.accent_line)
                            })
                            .on_drop(cx.listener(move |this, drag: &GroupDrag, _, cx| {
                                this.move_host_group(drag.group_id, None, cx);
                            }))
                    })
                    .when(allow_host_drop, |button| {
                        button
                            .drag_over::<HostDrag>(move |style, _, _, _| {
                                style
                                    .bg(palette.accent_soft)
                                    .border_1()
                                    .border_color(palette.accent_line)
                            })
                            .on_drop(cx.listener(move |this, drag: &HostDrag, _, cx| {
                                this.move_host_to_group(drag.host_id, target_group, cx);
                            }))
                    })
            })
        };
        let icon = |name, color| {
            Icon::new(name)
                .size(px(14.0))
                .text_color(color)
                .into_any_element()
        };

        v_flex()
            .id("hosts-hub-navigation")
            .w(px(HOSTS_HUB_NAV_WIDTH_PX))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_x_hidden()
            .overflow_y_scroll()
            .bg(library_bg)
            .border_r_1()
            .border_color(palette.border_hairline)
            .px(px(SPACE_2 + 2.0))
            .py(px(SPACE_4))
            .gap(px(2.0))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .px(px(SPACE_2))
                    .mb(px(SPACE_2))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_muted)
                            .child(tr(lang, "LIBRARY", "资源库")),
                    )
                    .when(unlocked, |header| {
                        header.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(2.0))
                                .when(!group_ids.is_empty(), |controls| {
                                    let label = if all_collapsed {
                                        tr(lang, "Expand all groups", "展开全部分组")
                                    } else {
                                        tr(lang, "Collapse all groups", "收起全部分组")
                                    };
                                    controls.child(
                                        Button::new("home-expand-collapse-groups")
                                            .preserve_layout()
                                            .ghost()
                                            .xsmall()
                                            .size(compact_icon)
                                            .p_0()
                                            .rounded(palette.radius_control_inner())
                                            .icon(if all_collapsed {
                                                LucideIcon::ChevronsUpDown
                                            } else {
                                                LucideIcon::ChevronsDownUp
                                            })
                                            .accessibility_label(label)
                                            .tooltip(label)
                                            .tab_stop(true)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if all_collapsed {
                                                    this.home_nav_collapsed_groups.clear();
                                                } else {
                                                    this.home_nav_collapsed_groups
                                                        .extend(group_ids.iter().copied());
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("home-new-group")
                                        .preserve_layout()
                                        .ghost()
                                        .xsmall()
                                        .size(compact_icon)
                                        .p_0()
                                        .rounded(palette.radius_control_inner())
                                        .icon(IconName::Plus)
                                        .accessibility_label(tr(lang, "New Group", "新建分组"))
                                        .tooltip(tr(lang, "New Group", "新建分组"))
                                        .tab_stop(true)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_group_editor_in(None, window, cx)
                                        })),
                                ),
                        )
                    }),
            )
            .child(source(
                "home-src-all".into(),
                HomeGroupFilter::All,
                tr(lang, "All Hosts", "全部主机").into(),
                icon(
                    LucideIcon::Server,
                    if !live_only && self.home_group_filter == HomeGroupFilter::All {
                        selected_ink
                    } else {
                        palette.text_secondary
                    },
                ),
                unlocked.then_some(hosts.len()),
                0.0,
                cx,
            ))
            .when(unlocked && live_count > 0, |sidebar| {
                let label = tr(lang, "Active Sessions", "活跃会话");
                sidebar.child(
                    Button::new("home-src-live")
                        .preserve_layout()
                        .ghost()
                        .small()
                        .tab_stop(true)
                        .accessibility_label(label)
                        .tooltip(label)
                        .w_full()
                        .h(row_h)
                        .p_0()
                        .rounded(palette.radius_control())
                        .border_1()
                        .border_color(if live_only {
                            palette.success_dot.opacity(0.40)
                        } else {
                            transparent_black()
                        })
                        .when(live_only, |button| button.bg(palette.success_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.inventory_filters.live_only = !this.inventory_filters.live_only;
                            this.set_home_group(HomeGroupFilter::All, cx);
                        }))
                        .child(
                            h_flex()
                                .relative()
                                .size_full()
                                .min_w_0()
                                .px(px(SPACE_2))
                                .gap(px(SPACE_2))
                                .text_size(palette.font_item())
                                .text_color(if live_only {
                                    palette.success_fg
                                } else {
                                    palette.text_secondary
                                })
                                .when(live_only, |row| {
                                    row.font_weight(FontWeight::SEMIBOLD)
                                })
                                .child(
                                    h_flex()
                                        .w(px(SPACE_4))
                                        .flex_shrink_0()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            div()
                                                .size(px(7.0))
                                                .rounded_full()
                                                .bg(palette.success_dot),
                                        ),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(label))
                                .child(
                                    div()
                                        .id("home-src-live-count")
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(palette.radius_pill())
                                        .bg(palette.success_bg)
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.success_fg)
                                        .child(live_count.to_string())
                                        .test_support(),
                                ),
                        ),
                )
            })
            .when(unlocked && !groups.is_empty(), |sidebar| {
                sidebar.child(
                    h_flex()
                        .id("home-nav-groups-header")
                        .w_full()
                        .items_center()
                        .justify_between()
                        .px(px(SPACE_2))
                        .pt(px(SPACE_3))
                        .pb(px(SPACE_1))
                        .text_size(palette.font_micro())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_faint)
                        .child(tr(lang, "GROUPS", "分组目录"))
                        .child(
                            div()
                                .font_family(ui_mono_font())
                                .child(groups.len().to_string()),
                        )
                        .test_support(),
                )
            })
            .when(unlocked, |sidebar| {
                sidebar.child(
                    v_flex()
                        .id("home-nav-groups")
                        .w_full()
                        .min_w_0()
                        .gap(px(1.0))
                        .children(
                            ordered_groups
                                .into_iter()
                                .filter(|group| {
                                    paths.get(&group.meta.id).is_none_or(|path| {
                                        path.iter()
                                            .take(path.len().saturating_sub(1))
                                            .all(|id| !self.home_nav_collapsed_groups.contains(id))
                                    })
                                })
                                .map(|group| {
                                    let id = group.meta.id;
                                    let group_preview_label = if group.name.trim().is_empty() {
                                        tr(lang, "Group", "分组").to_owned()
                                    } else {
                                        group.name.clone()
                                    };
                                    let path = paths.get(&id).cloned().unwrap_or_else(|| vec![id]);
                                    let drop_path = path.clone();
                                    let zone_path = drop_path.clone();
                                    let drag_shell = shell_weak.clone();
                                    let depth = path.len().saturating_sub(1).min(5);
                                    let has_children = parents.contains(&id);
                                    let collapsed = self.home_nav_collapsed_groups.contains(&id);
                                    let last = last_sibling.get(&tree.parent_ids[&id]) == Some(&id);
                                    let count = counts.get(&id).copied().unwrap_or_default();
                                    let selected_group = !live_only
                                        && self.home_group_filter == HomeGroupFilter::Group(id);
                                    let color = environment_colors(&group.name, palette.is_dark)
                                        .map_or_else(
                                            || {
                                                if selected_group {
                                                    selected_ink
                                                } else {
                                                    palette.text_muted
                                                }
                                            },
                                            |colors| colors.foreground,
                                        );
                                    let toggle_label = format!(
                                        "{} {}",
                                        if collapsed {
                                            tr(lang, "Expand subgroups", "展开子分组")
                                        } else {
                                            tr(lang, "Collapse subgroups", "收起子分组")
                                        },
                                        group.name
                                    );
                                    h_flex()
                                        .id(SharedString::from(format!("home-nav-group-row-{id}")))
                                        .relative()
                                        .w_full()
                                        .h(row_h)
                                        .min_w_0()
                                        .items_center()
                                        .rounded(palette.radius_control())
                                        .border_1()
                                        .border_color(if selected_group {
                                            palette.accent_line.opacity(0.45)
                                        } else {
                                            transparent_black()
                                        })
                                        .when(selected_group, |row| {
                                            row.bg(palette.accent_soft)
                                        })
                                        .on_drag(GroupDrag { group_id: id }, move |_, _, _, cx| {
                                            let preview = cx.new(|_| {
                                                DragPreview::new(group_preview_label.clone())
                                            });
                                            if let Some(shell) = drag_shell.upgrade() {
                                                shell.update(cx, |shell, cx| {
                                                    shell.home_group_drag_preview =
                                                        Some(preview.downgrade());
                                                    cx.notify();
                                                });
                                            }
                                            preview
                                        })
                                        .can_drop(move |dragged: &dyn std::any::Any, _, _| {
                                            dragged.downcast_ref::<GroupDrag>().is_some_and(
                                                |drag| !drop_path.contains(&drag.group_id),
                                            ) || dragged.downcast_ref::<HostDrag>().is_some()
                                        })
                                        .drag_over::<GroupDrag>(move |style, _, _, _| {
                                            style
                                                .bg(palette.accent_soft)
                                                .border_1()
                                                .border_color(palette.accent_line)
                                        })
                                        .drag_over::<HostDrag>(move |style, _, _, _| {
                                            style
                                                .bg(palette.accent_soft)
                                                .border_1()
                                                .border_color(palette.accent_line)
                                        })
                                        .on_drop(cx.listener(
                                            move |this, drag: &GroupDrag, _, cx| {
                                                this.move_host_group(drag.group_id, Some(id), cx);
                                            },
                                        ))
                                        .on_drop(cx.listener(
                                            move |this, drag: &HostDrag, _, cx| {
                                                this.move_host_to_group(drag.host_id, Some(id), cx);
                                            },
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(
                                                move |this, ev: &MouseDownEvent, window, cx| {
                                                    this.active_context_menu =
                                                        Some(ActiveContextMenu::HostGroup {
                                                            group_id: id,
                                                            position: ev.position,
                                                        });
                                                    this.context_menu_selected = 0;
                                                    window.focus(&this.focus_handle, cx);
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                },
                                            ),
                                        )
                                        .children((0..depth).map(|level| {
                                            let direct = level + 1 == depth;
                                            let ancestor = groups
                                                .iter()
                                                .find(|item| item.meta.id == path[level]);
                                            let continues = ancestor.is_some_and(|ancestor| {
                                                last_sibling
                                                    .get(&tree.parent_ids[&ancestor.meta.id])
                                                    != Some(&ancestor.meta.id)
                                            });
                                            div()
                                                .relative()
                                                .w(px(HOST_GROUP_INDENT_PX))
                                                .h_full()
                                                .flex_shrink_0()
                                                .when(direct || continues, |guide| {
                                                    guide.child(
                                                        div()
                                                            .absolute()
                                                            .left(px(HOST_GROUP_INDENT_PX / 2.0))
                                                            .top_0()
                                                            .w(px(HOST_GROUP_GUIDE_PX))
                                                            .h(px(if direct && last {
                                                                row_h_px / 2.0
                                                            } else {
                                                                row_h_px
                                                            }))
                                                            .bg(palette.border_hairline),
                                                    )
                                                })
                                                .when(direct, |guide| {
                                                    guide.child(
                                                        div()
                                                            .absolute()
                                                            .left(px(HOST_GROUP_INDENT_PX / 2.0))
                                                            .top(px(row_h_px / 2.0))
                                                            .w(px(HOST_GROUP_INDENT_PX / 2.0))
                                                            .h(px(HOST_GROUP_GUIDE_PX))
                                                            .bg(palette.border_hairline),
                                                    )
                                                })
                                        }))
                                        .child(if has_children {
                                            Button::new(SharedString::from(format!(
                                                "home-nav-toggle-{id}"
                                            )))
                                            .preserve_layout()
                                            .ghost()
                                            .xsmall()
                                            .size(compact_icon)
                                            .p_0()
                                            .rounded(palette.radius_control_inner())
                                            .icon(if collapsed {
                                                IconName::ChevronRight
                                            } else {
                                                IconName::ChevronDown
                                            })
                                            .accessibility_label(toggle_label.clone())
                                            .tooltip(toggle_label)
                                            .tab_stop(true)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.home_nav_collapsed_groups.remove(&id) {
                                                    this.home_nav_collapsed_groups.insert(id);
                                                }
                                                cx.notify();
                                            }))
                                            .into_any_element()
                                        } else {
                                            div().w(compact_icon).flex_shrink_0().into_any_element()
                                        })
                                        .child(
                                            div().flex_1().min_w_0().child(source(
                                                format!("home-src-group-{id}").into(),
                                                HomeGroupFilter::Group(id),
                                                group.name.clone(),
                                                Icon::new(if has_children && !collapsed {
                                                    IconName::FolderOpen
                                                } else {
                                                    IconName::Folder
                                                })
                                                .size(px(14.0))
                                                .text_color(color)
                                                .into_any_element(),
                                                Some(count),
                                                0.0,
                                                cx,
                                            )),
                                        )
                                        .when(group_dragging, |row| {
                                            row.child(group_drop_zone(
                                                id,
                                                zone_path.clone(),
                                                GroupDropPlacement::Before,
                                                drop_zone_h,
                                                palette,
                                                cx,
                                            ))
                                            .child(group_drop_zone(
                                                id,
                                                zone_path,
                                                GroupDropPlacement::After,
                                                drop_zone_h,
                                                palette,
                                                cx,
                                            ))
                                        })
                                        .test_support()
                                }),
                        )
                        .test_support(),
                )
            })
            .when(unlocked, |sidebar| {
                sidebar.child(div().flex_1().min_h(px(SPACE_2))).child(
                    h_flex()
                        .id("home-nav-footer")
                        .w_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .pt(px(SPACE_2 + 2.0))
                        .mt(px(SPACE_1))
                        .px(px(SPACE_2))
                        .text_size(palette.font_micro())
                        .text_color(palette.text_faint)
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .size(px(5.0))
                                        .rounded_full()
                                        .bg(if live_count > 0 {
                                            palette.success_dot
                                        } else {
                                            palette.border_strong
                                        }),
                                )
                                .child(match lang {
                                    pipit_core::ResolvedLanguage::En => {
                                        format!("{} hosts", hosts.len())
                                    }
                                    pipit_core::ResolvedLanguage::ZhCn => {
                                        format!("{} 台主机", hosts.len())
                                    }
                                }),
                        )
                        .child(
                            div()
                                .font_family(ui_mono_font())
                                .child(match lang {
                                    pipit_core::ResolvedLanguage::En => {
                                        format!("{} groups", groups.len())
                                    }
                                    pipit_core::ResolvedLanguage::ZhCn => {
                                        format!("{} 组", groups.len())
                                    }
                                }),
                        )
                        .test_support(),
                )
            })
            .smooth_y_scroll("hosts-hub-navigation")
    }

    fn move_host_group(
        &mut self,
        group_id: uuid::Uuid,
        parent_id: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) {
        match self.vault.move_group(group_id, parent_id) {
            Ok(_) => {
                if let Some(parent) = parent_id {
                    self.home_nav_collapsed_groups.remove(&parent);
                    self.collapsed_groups.remove(&parent);
                }
                cx.notify();
            }
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn reorder_host_group_relative(
        &mut self,
        group_id: uuid::Uuid,
        target_id: uuid::Uuid,
        placement: GroupDropPlacement,
        cx: &mut Context<Self>,
    ) {
        if group_id == target_id || group_id.is_nil() || target_id.is_nil() {
            return;
        }
        let groups = self.vault.list_groups().unwrap_or_default();
        let tree = InventoryTree::new(&groups);
        let Some(target_path) = tree.paths.get(&target_id) else {
            return;
        };
        if target_path.contains(&group_id) {
            return;
        }
        let Some(parent_id) = tree.parent_ids.get(&target_id).copied() else {
            return;
        };
        let siblings: Vec<_> = tree
            .children
            .get(&parent_id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|id| *id != group_id)
            .collect();
        let Some(target_index) = siblings.iter().position(|id| *id == target_id) else {
            return;
        };
        let index = match placement {
            GroupDropPlacement::Before => target_index,
            GroupDropPlacement::After => target_index + 1,
        };
        match self.vault.reorder_group(group_id, parent_id, index) {
            Ok(_) => {
                if let Some(parent) = parent_id {
                    self.home_nav_collapsed_groups.remove(&parent);
                    self.collapsed_groups.remove(&parent);
                }
                cx.notify();
            }
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(super) fn host_group_action(
        &mut self,
        id: uuid::Uuid,
        action: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_menu = None;
        let group = self
            .vault
            .list_groups()
            .ok()
            .and_then(|groups| groups.into_iter().find(|group| group.meta.id == id));
        let Some(group) = group else {
            self.toast_message =
                Some(tr(self.lang(), "Group no longer exists", "分组已不存在").into());
            cx.notify();
            return;
        };
        match action {
            0 => self.open_group_editor_in(Some(id), window, cx),
            1 => self.open_group_rename(group, window, cx),
            2 => {
                self.active_modal = Some(ActiveModal::ConfirmDeleteGroup {
                    group_id: id,
                    group_name: group.name,
                });
                cx.notify();
            }
            _ => {}
        }
    }
}

fn group_drop_zone(
    target_id: uuid::Uuid,
    drop_path: Vec<uuid::Uuid>,
    placement: GroupDropPlacement,
    height: Pixels,
    palette: UiSemanticPalette,
    cx: &mut Context<AppShell>,
) -> impl IntoElement {
    let zone_id = match placement {
        GroupDropPlacement::Before => format!("home-nav-group-before-{target_id}"),
        GroupDropPlacement::After => format!("home-nav-group-after-{target_id}"),
    };
    div()
        .id(SharedString::from(zone_id))
        .absolute()
        .left_0()
        .right_0()
        .h(height)
        .when(placement == GroupDropPlacement::Before, |zone| {
            zone.top_0().border_t_2()
        })
        .when(placement == GroupDropPlacement::After, |zone| {
            zone.bottom_0().border_b_2()
        })
        .border_color(transparent_black())
        .can_drop(move |dragged: &dyn std::any::Any, _, _| {
            dragged.downcast_ref::<GroupDrag>().is_some_and(|drag| {
                drag.group_id != target_id && !drop_path.contains(&drag.group_id)
            })
        })
        .drag_over::<GroupDrag>(move |style, _, _, _| {
            style
                .bg(palette.accent_soft)
                .border_color(palette.accent)
        })
        .on_drop(cx.listener(move |this, drag: &GroupDrag, _, cx| {
            this.reorder_host_group_relative(drag.group_id, target_id, placement, cx);
        }))
        .test_support()
}
