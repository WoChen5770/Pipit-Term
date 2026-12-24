use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::HostProfile;

use super::AppShell;
use super::home_page::HostSortColumn;
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{ConfirmAction, ConfirmTone};
use crate::ui_theme::UiSemanticPalette;

const PROTOCOLS: [&str; 7] = ["SSH", "ADB", "Serial", "Telnet", "Mosh", "RDP", "VNC"];

fn protocol_display_label(value: &str, lang: pipit_core::ResolvedLanguage) -> &str {
    match value {
        "Serial" => tr(lang, "Serial", "串口"),
        other => other,
    }
}

#[derive(Default)]
pub(super) struct InventoryFilters {
    protocol: Option<&'static str>,
    tag: Option<String>,
    pub(super) live_only: bool,
}

impl InventoryFilters {
    pub(super) fn matches(&self, host: &HostProfile) -> bool {
        self.protocol
            .is_none_or(|label| label == host.protocol.protocol_label())
            && self.tag.as_ref().is_none_or(|tag| host.tags.contains(tag))
    }

    pub(super) fn is_active(&self) -> bool {
        self.protocol.is_some() || self.tag.is_some() || self.live_only
    }

    pub(super) fn retain_existing_tag(&mut self, hosts: &[HostProfile]) -> bool {
        if self
            .tag
            .as_ref()
            .is_some_and(|tag| !hosts.iter().any(|host| host.tags.contains(tag)))
        {
            self.tag = None;
            return true;
        }
        false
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
        let current_sort = (self.home_host_sort.column(), self.home_host_sort.descending());
        let filter_button = |id, label: String, active: bool| {
            let active_ink = palette.accent_ink(palette.canvas.blend(palette.accent_soft));
            Button::new(id)
                .preserve_layout()
                .outline()
                .small()
                .h(palette.style.omnibox_h())
                .px(px(10.0))
                .rounded(palette.radius_control())
                .when(!active, |button| {
                    button.bg(palette.card).border_color(palette.border_subtle)
                })
                .when(active, |button| {
                    button
                        .bg(palette.accent_soft)
                        .border_color(palette.accent_line)
                        .text_color(active_ink)
                })
                .tab_stop(true)
                .accessibility_label(label.clone())
                .tooltip(label.clone())
                .child(
                    div()
                        .max_w(px(if compact { 76.0 } else { 150.0 }))
                        .truncate()
                        .child(label.clone()),
                )
                .child(Icon::new(IconName::ChevronDown).xsmall().flex_shrink_0())
        };

        let shell = cx.weak_entity();
        let protocol_filter = filter_button(
            "inventory-protocol-filter",
            protocol.map_or_else(
                || all_protocols.to_owned(),
                |value| {
                    let display = protocol_display_label(value, lang);
                    if compact {
                        display.into()
                    } else {
                        format!("{} · {display}", tr(lang, "Protocol", "协议"))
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
                        PopupMenuItem::new(
                            value.map_or(all_protocols, |v| protocol_display_label(v, lang)),
                        )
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
                || all_tags.to_owned(),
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

        let sort_options = [
            (None, false, tr(lang, "Default Order", "默认排序")),
            (
                Some(HostSortColumn::Address),
                false,
                tr(lang, "Address ↑", "按地址升序"),
            ),
            (
                Some(HostSortColumn::Address),
                true,
                tr(lang, "Address ↓", "按地址降序"),
            ),
            (
                Some(HostSortColumn::Rtt),
                false,
                tr(lang, "Latency ↑", "按延迟升序"),
            ),
            (
                Some(HostSortColumn::Rtt),
                true,
                tr(lang, "Latency ↓", "按延迟降序"),
            ),
        ];
        let sort_label = sort_options
            .iter()
            .find(|(col, desc, _)| (*col, *desc) == current_sort)
            .map_or(tr(lang, "Sort", "排序"), |(_, _, label)| *label);
        let sort_active = current_sort.0.is_some();
        let shell = cx.weak_entity();
        let sort_filter = filter_button(
            "inventory-sort-filter",
            if !sort_active {
                tr(lang, "Sort", "排序").to_owned()
            } else if compact {
                sort_label.to_owned()
            } else {
                format!("{sort_label}")
            },
            sort_active,
        )
        .dropdown_menu(move |menu, _, _| {
            sort_options
                .into_iter()
                .fold(menu, |menu, (col, desc, label)| {
                    let shell = shell.clone();
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked((col, desc) == current_sort)
                            .on_click(move |_, _, cx| {
                                let _ = shell.update(cx, |this, cx| {
                                    this.home_host_sort.set(col, desc);
                                    cx.notify();
                                });
                            }),
                    )
                })
        });

        h_flex()
            .gap(px(6.0))
            .items_center()
            .child(protocol_filter)
            .child(tag_filter)
            .child(sort_filter)
    }

    fn inventory_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.home_selected_hosts.clear();
        self.home_focused_host = None;
        self.home_focused_group = None;
        self.home_search_collapsed_groups.clear();
        cx.notify();
    }

    pub(super) fn render_inventory_selection_dock(
        &self,
        visible: &[HostProfile],
        canvas_width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let narrow = canvas_width < 650.0;
        let ultra_narrow = canvas_width < 420.0;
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
        let selected_for_delete = selected.clone();
        let selected_addresses: Vec<String> = visible
            .iter()
            .filter(|host| selected.contains(&host.meta.id))
            .filter_map(|host| {
                super::home_page::network_hostname(&host.protocol)
                    .map(|addr| addr.trim().trim_matches(['[', ']']).to_owned())
                    .filter(|addr| !addr.is_empty())
            })
            .collect();
        let shell = cx.weak_entity();
        let dock_shadow =
            Hsla::from(rgb(0x000000)).opacity(if palette.is_dark { 0.50 } else { 0.16 });
        let btn_h = palette.style.row_height(30.0, 28.0);

        Some(
            h_flex()
                .id("inventory-batch-dock")
                .flex_shrink_0()
                .max_w_full()
                .items_center()
                .gap(px(if narrow { SPACE_1 } else { 6.0 }))
                .pl(px(if narrow { 10.0 } else { 12.0 }))
                .pr(px(if narrow { 6.0 } else { 8.0 }))
                .py(px(6.0))
                .rounded(px(13.0))
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_subtle)
                .shadow(vec![
                    BoxShadow::new(px(0.0), px(12.0), dock_shadow).blur_radius(px(28.0)),
                    BoxShadow::new(px(0.0), px(2.0), dock_shadow.opacity(0.6)).blur_radius(px(6.0)),
                ])
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.0))
                        .pr(px(if narrow { 2.0 } else { 4.0 }))
                        .child(
                            div()
                                .min_w(px(21.0))
                                .h(px(21.0))
                                .px(px(6.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.0))
                                .bg(palette.accent)
                                .text_color(palette.accent_fg)
                                .font_family(ui_mono_font())
                                .text_size(palette.font_micro())
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(selected_count.to_string()),
                        )
                        .when(!narrow, |row| {
                            row.child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "selected", "已选")),
                            )
                        }),
                )
                .child(div().w(px(1.0)).h(px(18.0)).bg(palette.border_subtle))
                .child(
                    Button::new("inventory-move-to-group")
                        .preserve_layout()
                        .ghost()
                        .small()
                        .h(btn_h)
                        .px(px(if ultra_narrow { 6.0 } else { SPACE_2 }))
                        .rounded(palette.radius_control())
                        .icon(LucideIcon::FolderInput)
                        .when(!ultra_narrow, |btn| {
                            btn.label(if narrow {
                                tr(lang, "Move", "移动")
                            } else {
                                tr(lang, "Move to Group", "移动分组")
                            })
                        })
                        .accessibility_label(format!(
                            "{} ({selected_count})",
                            tr(lang, "Move to Group", "移动分组")
                        ))
                        .tooltip(format!(
                            "{} ({selected_count})",
                            tr(lang, "Move to Group", "移动分组")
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

                            std::iter::once((None, tr(lang, "Ungrouped", "未分组").to_owned()))
                                .chain(destinations)
                                .fold(
                                    menu.scrollable(true).max_w(px(320.0)),
                                    |menu, (group_id, label)| {
                                        let shell = shell.clone();
                                        let ids = selected_for_move.clone();
                                        menu.item(PopupMenuItem::new(label).on_click(
                                            move |_, _, cx| {
                                                let _ = shell.update(cx, |shell, cx| {
                                                    shell.move_hosts_by_id(
                                                        &ids, group_id, true, cx,
                                                    );
                                                });
                                            },
                                        ))
                                    },
                                )
                        }),
                )
                .when(!selected_addresses.is_empty(), |dock| {
                    let addresses = selected_addresses.join("\n");
                    let count = selected_addresses.len();
                    let label = if narrow {
                        tr(lang, "Copy", "复制")
                    } else {
                        tr(lang, "Copy Addresses", "复制地址")
                    };
                    dock.child(
                        Button::new("inventory-copy-addresses")
                            .preserve_layout()
                            .ghost()
                            .small()
                            .h(btn_h)
                            .px(px(if ultra_narrow { 6.0 } else { SPACE_2 }))
                            .rounded(palette.radius_control())
                            .icon(IconName::Copy)
                            .when(!ultra_narrow, |btn| btn.label(label))
                            .accessibility_label(format!(
                                "{} ({count})",
                                tr(lang, "Copy Addresses", "批量复制地址")
                            ))
                            .tooltip(format!(
                                "{} ({count})",
                                tr(lang, "Copy Addresses", "批量复制地址")
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(addresses.clone()));
                                let message = match lang {
                                    pipit_core::ResolvedLanguage::En => {
                                        format!("Copied {count} addresses")
                                    }
                                    pipit_core::ResolvedLanguage::ZhCn => {
                                        format!("已复制 {count} 个地址")
                                    }
                                };
                                this.toast_message = Some(message.clone());
                                this.toast_dismiss_task = Some(cx.spawn(async move |this, cx| {
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_secs(2))
                                        .await;
                                    let _ = this.update(cx, |this, cx| {
                                        if this.toast_message.as_ref() == Some(&message) {
                                            this.toast_message = None;
                                            cx.notify();
                                        }
                                    });
                                }));
                                cx.notify();
                            })),
                    )
                })
                .child(
                    Button::new("inventory-delete-selected")
                        .preserve_layout()
                        .ghost()
                        .small()
                        .h(btn_h)
                        .px(px(if ultra_narrow { 6.0 } else { SPACE_2 }))
                        .rounded(palette.radius_control())
                        .text_color(palette.danger_fg)
                        .icon(
                            Icon::new(LucideIcon::Trash)
                                .xsmall()
                                .text_color(palette.danger_fg),
                        )
                        .when(!ultra_narrow, |btn| {
                            btn.label(if narrow {
                                tr(lang, "Delete", "删除")
                            } else {
                                tr(lang, "Delete All", "删除全部")
                            })
                        })
                        .accessibility_label(format!(
                            "{} ({selected_count})",
                            tr(lang, "Delete All", "删除全部")
                        ))
                        .tooltip(format!(
                            "{} ({selected_count})",
                            tr(lang, "Delete All", "删除全部")
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_delete_selected_hosts(&selected_for_delete, cx);
                        })),
                )
                .child(div().w(px(1.0)).h(px(18.0)).bg(palette.border_subtle))
                .child(
                    Button::new("inventory-clear-selection")
                        .preserve_layout()
                        .ghost()
                        .small()
                        .h(btn_h)
                        .px(px(if ultra_narrow { 6.0 } else { SPACE_2 }))
                        .rounded(palette.radius_control())
                        .icon(IconName::CircleX)
                        .when(!ultra_narrow, |btn| {
                            btn.label(if narrow {
                                tr(lang, "Clear", "清除")
                            } else {
                                tr(lang, "Clear Selection", "取消选择")
                            })
                        })
                        .accessibility_label(tr(lang, "Clear Selection", "取消选择"))
                        .tooltip(tr(lang, "Clear Selection", "取消选择"))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.home_selected_hosts.clear();
                            shell.home_focused_host = None;
                            cx.notify();
                        })),
                )
                .test_support()
                .into_any_element(),
        )
    }

    fn confirm_delete_selected_hosts(&mut self, ids: &[uuid::Uuid], cx: &mut Context<Self>) {
        let ids = ids.to_vec();
        let mut names = Vec::new();
        for &id in &ids {
            if let Ok(host) = self.vault.get_host(id) {
                names.push(host.name);
            }
        }
        let count = names.len();
        if count == 0 {
            return;
        }
        let lang = self.lang();
        let mut preview: Vec<_> = names.into_iter().take(5).collect();
        if count > preview.len() {
            preview.push(if lang.is_zh() {
                format!("…等共 {count} 台")
            } else {
                format!("…and {} more", count - preview.len())
            });
        }
        let message = if lang.is_zh() {
            format!("确定要删除选中的 {count} 台主机吗？此操作无法撤销，但不会断开已建立的会话。")
        } else if count == 1 {
            "Are you sure you want to delete the selected host? This action cannot be undone. Active sessions will stay open.".to_owned()
        } else {
            format!(
                "Are you sure you want to delete the {count} selected hosts? This action cannot be undone. Active sessions will stay open."
            )
        };
        let answer = self.request_confirmation(
            ConfirmAction::new(
                tr(lang, "Delete Selected Hosts", "删除所选主机"),
                tr(lang, "Delete All", "删除全部"),
                ConfirmTone::Danger,
            )
            .message(message)
            .code(preview.join("\n")),
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(true) {
                return;
            }
            let _ = this.update(cx, |shell, cx| {
                shell.delete_selected_hosts(&ids, cx);
            });
        })
        .detach();
    }

    fn delete_selected_hosts(&mut self, ids: &[uuid::Uuid], cx: &mut Context<Self>) {
        let existing = match self.vault.list_hosts() {
            Ok(hosts) => hosts
                .into_iter()
                .map(|host| host.meta.id)
                .collect::<std::collections::HashSet<_>>(),
            Err(error) => {
                self.toast_message = Some(format!(
                    "{}: {error}",
                    tr(self.lang(), "Failed to delete host", "删除主机失败")
                ));
                cx.notify();
                return;
            }
        };
        let mut deleted = 0usize;
        let mut failed = 0usize;
        let mut first_error = None;
        for &id in ids {
            if !existing.contains(&id) {
                continue;
            }
            match self.vault.delete_host(id) {
                Ok(()) => deleted += 1,
                Err(error) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(error.to_string());
                    }
                }
            }
        }
        self.reconcile_home_inventory_selection();
        if failed > 0 {
            let detail = first_error.unwrap_or_default();
            self.toast_message = Some(match self.lang() {
                pipit_core::ResolvedLanguage::ZhCn => {
                    format!("已删除 {deleted} 台，{failed} 台删除失败：{detail}")
                }
                pipit_core::ResolvedLanguage::En => {
                    format!("Deleted {deleted}; {failed} failed: {detail}")
                }
            });
        } else if deleted > 0 {
            self.toast_message = Some(match self.lang() {
                pipit_core::ResolvedLanguage::ZhCn => format!("已删除 {deleted} 台主机"),
                pipit_core::ResolvedLanguage::En => {
                    let noun = if deleted == 1 { "host" } else { "hosts" };
                    format!("Deleted {deleted} {noun}")
                }
            });
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::InventoryFilters;
    use pipit_core::{HostAppearance, HostProfile, ProtocolConfig, SshHostConfig, VaultRecordMeta};
    use uuid::Uuid;

    fn host_with_tags(tags: &[&str]) -> HostProfile {
        HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "host".into(),
            group_id: None,
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            protocol: ProtocolConfig::Ssh(SshHostConfig::new("10.0.0.1", 22, "root")),
            notes: None,
            appearance: HostAppearance::default(),
        }
    }

    #[test]
    fn retain_existing_tag_clears_orphan_filter() {
        let mut filters = InventoryFilters {
            protocol: None,
            tag: Some("prod".into()),
            live_only: false,
        };
        assert!(!filters.retain_existing_tag(&[host_with_tags(&["prod", "db"])]));
        assert_eq!(filters.tag.as_deref(), Some("prod"));

        assert!(filters.retain_existing_tag(&[host_with_tags(&["db"])]));
        assert_eq!(filters.tag, None);

        filters.tag = Some("staging".into());
        assert!(filters.retain_existing_tag(&[]));
        assert_eq!(filters.tag, None);
    }
}
