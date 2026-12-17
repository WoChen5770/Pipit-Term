use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::HostProfile;

use super::AppShell;
use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

const PROTOCOLS: [&str; 6] = ["SSH", "Serial", "Telnet", "Mosh", "RDP", "VNC"];

#[derive(Default)]
pub(super) struct InventoryFilters {
    protocol: Option<&'static str>,
    tag: Option<String>,
}

impl InventoryFilters {
    pub(super) fn matches(&self, host: &HostProfile) -> bool {
        self.protocol
            .is_none_or(|label| label == host.protocol.protocol_label())
            && self.tag.as_ref().is_none_or(|tag| host.tags.contains(tag))
    }

    pub(super) fn is_active(&self) -> bool {
        self.protocol.is_some() || self.tag.is_some()
    }
}

impl AppShell {
    pub(super) fn render_inventory_filter_controls(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let all_protocols = tr(lang, "All Protocols", "全部协议");
        let all_tags = tr(lang, "All Tags", "全部标签");
        let protocol = self.inventory_filters.protocol;
        let tag = self.inventory_filters.tag.clone();
        let filter_button = |id, label: String, active| {
            Button::new(id)
                .outline()
                .small()
                .h(px(crate::design_tokens::HOST_OMNIBOX_HEIGHT_PX))
                .rounded(palette.radius_control())
                .bg(palette.card)
                .tab_stop(true)
                .when(active, |button| button.primary())
                .accessibility_label(label.clone())
                .child(
                    div()
                        .max_w(px(if compact { 80.0 } else { 160.0 }))
                        .truncate()
                        .child(label),
                )
                .child(Icon::new(IconName::ChevronDown).xsmall().flex_shrink_0())
        };

        let shell = cx.weak_entity();
        let protocol_filter = filter_button(
            "inventory-protocol-filter",
            protocol.map_or_else(
                || {
                    if compact {
                        tr(lang, "Protocol", "协议")
                    } else {
                        all_protocols
                    }
                    .to_owned()
                },
                |value| {
                    if compact {
                        value.into()
                    } else {
                        format!("{} · {value}", tr(lang, "Protocol", "协议"))
                    }
                },
            ),
            protocol.is_some(),
        )
        .dropdown_menu(move |menu, _, _| {
            std::iter::once(None)
                .chain(PROTOCOLS.map(Some))
                .fold(menu, |menu, value| {
                    let shell = shell.clone();
                    menu.item(
                        PopupMenuItem::new(value.unwrap_or(all_protocols))
                            .checked(value == protocol)
                            .on_click(move |_, _, cx| {
                                let _ = shell.update(cx, |this, cx| {
                                    if this.inventory_filters.protocol != value {
                                        this.inventory_filters.protocol = value;
                                        this.inventory_filter_changed(cx);
                                    }
                                });
                            }),
                    )
                })
        });

        let shell = cx.weak_entity();
        let tag_filter = filter_button(
            "inventory-tag-filter",
            tag.as_ref().map_or_else(
                || {
                    if compact {
                        tr(lang, "Tag", "标签")
                    } else {
                        all_tags
                    }
                    .to_owned()
                },
                |value| {
                    if compact {
                        value.clone()
                    } else {
                        format!("{} · {value}", tr(lang, "Tag", "标签"))
                    }
                },
            ),
            tag.is_some(),
        )
        .dropdown_menu(move |menu, _, cx| {
            let mut tags: Vec<_> = shell
                .upgrade()
                .and_then(|shell| shell.read(cx).vault.list_hosts().ok())
                .unwrap_or_default()
                .into_iter()
                .flat_map(|host| host.tags)
                .collect();
            tags.sort_unstable();
            tags.dedup();

            std::iter::once(None)
                .chain(tags.into_iter().map(Some))
                .fold(menu.scrollable(true).max_w(px(300.0)), |menu, value| {
                    let shell = shell.clone();
                    menu.item(
                        PopupMenuItem::new(value.as_deref().unwrap_or(all_tags).to_owned())
                            .checked(value == tag)
                            .on_click(move |_, _, cx| {
                                let _ = shell.update(cx, |this, cx| {
                                    if this.inventory_filters.tag != value {
                                        this.inventory_filters.tag = value.clone();
                                        this.inventory_filter_changed(cx);
                                    }
                                });
                            }),
                    )
                })
        });

        h_flex()
            .gap(px(6.0))
            .child(protocol_filter)
            .child(tag_filter)
    }

    fn inventory_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.home_selected_hosts.clear();
        self.home_focused_host = None;
        self.home_focused_group = None;
        self.home_search_collapsed_groups.clear();
        cx.notify();
    }

    pub(super) fn render_inventory_selection_actions(
        &self,
        visible: &[HostProfile],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let (_, projection) = self.home_inventory_projection(self.home_group_filter, visible, cx);
        let selected: Vec<_> = projection
            .batch_targets(&self.home_selected_hosts)
            .into_iter()
            .collect();
        if selected.is_empty() {
            return None;
        }
        let selected_count = selected.len();
        let selected_for_move = selected.clone();
        let shell = cx.weak_entity();

        Some(
            h_flex()
                .flex_shrink_0()
                .min_w_0()
                .gap(px(6.0))
                .items_center()
                .justify_start()
                .child(
                    Button::new("inventory-move-to-group")
                        .primary()
                        .xsmall()
                        .h(px(26.0))
                        .px(px(6.0))
                        .rounded(palette.radius_control())
                        .icon(LucideIcon::FolderInput)
                        .label(format!(
                            "{} ({selected_count})",
                            tr(lang, "Move to Group", "移动到分组")
                        ))
                        .dropdown_menu(move |menu, _, cx| {
                            let groups = shell
                                .upgrade()
                                .and_then(|shell| shell.read(cx).vault.list_groups().ok())
                                .unwrap_or_default();
                            let paths = super::home_page::ancestry(&groups);
                            let mut destinations: Vec<_> = groups
                                .iter()
                                .map(|group| {
                                    let label = super::home_page::group_path_labels(
                                        paths.get(&group.meta.id),
                                        &groups,
                                    )
                                    .join(" / ");
                                    (
                                        Some(group.meta.id),
                                        if label.is_empty() {
                                            tr(lang, "Group", "分组").to_owned()
                                        } else {
                                            label
                                        },
                                    )
                                })
                                .collect();
                            destinations.sort_by(|left, right| left.1.cmp(&right.1));

                            std::iter::once((
                                None,
                                tr(lang, "Top Level", "顶层（无分组）").to_owned(),
                            ))
                            .chain(destinations)
                            .fold(
                                menu.scrollable(true).max_w(px(320.0)),
                                |menu, (group_id, label)| {
                                    let shell = shell.clone();
                                    let ids = selected_for_move.clone();
                                    menu.item(PopupMenuItem::new(label).on_click(
                                        move |_, _, cx| {
                                            let _ = shell.update(cx, |shell, cx| {
                                                shell.move_hosts_by_id(&ids, group_id, true, cx);
                                            });
                                        },
                                    ))
                                },
                            )
                        }),
                )
                .child(
                    Button::new("inventory-clear-selection")
                        .outline()
                        .xsmall()
                        .h(px(26.0))
                        .px(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(palette.card)
                        .icon(IconName::CircleX)
                        .label(tr(lang, "Clear", "取消选择"))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.home_selected_hosts.clear();
                            shell.home_focused_host = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}
