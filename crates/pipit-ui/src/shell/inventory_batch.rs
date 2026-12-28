use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Popover;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{HostColor, HostProfile, RgbColor};

use super::AppShell;
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{ConfirmAction, ConfirmTone, menu_card};
use crate::ui_theme::UiSemanticPalette;

const PROTOCOLS: [&str; 7] = ["SSH", "ADB", "Serial", "Telnet", "Mosh", "RDP", "VNC"];
const HOST_COLOR_PRESETS: [(&str, &str, RgbColor); 8] = [
    ("Red", "红色", RgbColor::new(214, 63, 75)),
    ("Orange", "橙色", RgbColor::new(234, 88, 12)),
    ("Amber", "琥珀色", RgbColor::new(219, 150, 41)),
    ("Green", "绿色", RgbColor::new(38, 147, 95)),
    ("Teal", "青色", RgbColor::new(13, 148, 136)),
    ("Blue", "蓝色", RgbColor::new(56, 126, 215)),
    ("Indigo", "靛紫色", RgbColor::new(91, 75, 240)),
    ("Rose", "玫红色", RgbColor::new(217, 70, 143)),
];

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
        let filter_button = |id, label: String, active: bool| {
            let active_ink = palette.accent_ink(palette.canvas.blend(palette.accent_soft));
            Button::new(id)
                .preserve_layout()
                .ghost()
                .small()
                .h(palette.style.omnibox_h())
                .px(px(10.0))
                .rounded(palette.radius_control())
                .when(!active, |button| button.bg(palette.card))
                .when(active, |button| {
                    button.bg(palette.accent_soft).text_color(active_ink)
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

        h_flex()
            .gap(px(6.0))
            .items_center()
            .child(protocol_filter)
            .child(tag_filter)
    }

    fn inventory_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.home_selected_hosts.clear();
        self.home_focused_host = None;
        self.home_focused_group = None;
        self.home_batch_color_open = false;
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
        let selected_for_color = selected.clone();
        let selected_for_delete = selected.clone();
        let selected_colors: Vec<HostColor> = visible
            .iter()
            .filter(|host| selected.contains(&host.meta.id))
            .map(|host| host.appearance.color)
            .collect();
        let uniform_color: Option<HostColor> = match selected_colors.as_slice() {
            [] => None,
            [first, rest @ ..] if rest.iter().all(|color| color == first) => Some(*first),
            _ => None,
        };
        let trigger_indicator = uniform_color
            .and_then(|color| super::host_color::resolved_host_tint(color, palette.accent));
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
        let color_open = self.home_batch_color_open;
        let color_label = format!(
            "{} ({selected_count})",
            tr(lang, "Host Color", "主机颜色")
        );
        let color_trigger = Button::new("inventory-host-color")
            .preserve_layout()
            .ghost()
            .small()
            .h(btn_h)
            .px(px(if ultra_narrow { 6.0 } else { SPACE_2 }))
            .rounded(palette.radius_control())
            .when(color_open, |btn| btn.bg(palette.hover))
            .accessibility_label(color_label.clone())
            .tooltip(color_label)
            .aria_expanded(color_open)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .when_some(trigger_indicator, |row, fill| {
                        row.child(
                            div()
                                .id("inventory-host-color-indicator")
                                .size(px(12.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(fill)
                                .border_1()
                                .border_color(palette.border_strong)
                                .test_support(),
                        )
                    })
                    .when(trigger_indicator.is_none(), |row| {
                        row.child(Icon::new(LucideIcon::Palette).xsmall().flex_shrink_0())
                    })
                    .when(!ultra_narrow, |row| {
                        row.child(if narrow {
                            tr(lang, "Color", "颜色")
                        } else {
                            tr(lang, "Host Color", "主机颜色")
                        })
                    }),
            );
        let mut color_popover = Popover::new("inventory-host-color-popover")
            .anchor(Anchor::BottomLeft)
            .offset(px(8.0))
            .open(color_open)
            .trigger(color_trigger)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.home_batch_color_open = *open;
                cx.notify();
            }));
        if color_open {
            let ids_for_theme = selected_for_color.clone();
            let ids_for_none = selected_for_color.clone();
            let follow_theme_active = uniform_color == Some(HostColor::Theme);
            let no_color_active = uniform_color == Some(HostColor::None);
            let accent = palette.accent;
            let active_border = palette.text_primary;
            let panel = menu_card(&palette)
                .id("inventory-host-color-panel")
                .p(px(SPACE_3))
                .gap(px(SPACE_2))
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary)
                        .child(tr(lang, "Host Color", "主机颜色")),
                )
                .child(
                    h_flex()
                        .gap(px(6.0))
                        .items_center()
                        .children(HOST_COLOR_PRESETS.into_iter().enumerate().map(
                            |(index, (en_name, zh_name, rgb_color))| {
                                let is_active =
                                    uniform_color == Some(HostColor::Custom(rgb_color));
                                let swatch_label = tr(lang, en_name, zh_name);
                                let click_ids = selected_for_color.clone();
                                let key_ids = selected_for_color.clone();
                                let fill = super::host_color::hsla_from_rgb(rgb_color);
                                div()
                                    .id(SharedString::from(format!(
                                        "inventory-host-color-swatch-{index}"
                                    )))
                                    .role(Role::Button)
                                    .tab_stop(true)
                                    .focusable()
                                    .aria_label(swatch_label.to_owned())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(swatch_label).build(window, cx)
                                    })
                                    .size(px(22.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(fill)
                                    .border_1()
                                    .border_color(if is_active {
                                        active_border
                                    } else {
                                        Hsla::from(rgb(0x000000)).opacity(0.14)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |style| style.border_color(accent))
                                    .focus_visible(move |style| style.border_color(accent))
                                    .when(is_active, |el| {
                                        el.child(
                                            Icon::new(IconName::Check)
                                                .size(px(12.0))
                                                .text_color(rgb(0xFFFFFF)),
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.home_batch_color_open = false;
                                        this.set_hosts_color_by_id(
                                            &click_ids,
                                            HostColor::Custom(rgb_color),
                                            cx,
                                        );
                                    }))
                                    .on_key_down(cx.listener(
                                        move |this, event: &KeyDownEvent, window, cx| {
                                            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                                && !event.keystroke.modifiers.modified()
                                            {
                                                window.prevent_default();
                                                cx.stop_propagation();
                                                this.home_batch_color_open = false;
                                                this.set_hosts_color_by_id(
                                                    &key_ids,
                                                    HostColor::Custom(rgb_color),
                                                    cx,
                                                );
                                            }
                                        },
                                    ))
                                    .test_support()
                            },
                        )),
                )
                .child(div().w_full().h(px(1.0)).bg(palette.border_hairline))
                .child(
                    Button::new("inventory-host-color-theme")
                        .preserve_layout()
                        .ghost()
                        .small()
                        .w_full()
                        .h(palette.style.row_height(28.0, 26.0))
                        .px(px(SPACE_2))
                        .justify_between()
                        .rounded(palette.radius_control())
                        .accessibility_label(tr(lang, "Follow theme", "跟随主题"))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(
                                    div()
                                        .size(px(12.0))
                                        .rounded_full()
                                        .bg(palette.accent)
                                        .flex_shrink_0(),
                                )
                                .child(tr(lang, "Follow theme", "跟随主题")),
                        )
                        .when(follow_theme_active, |btn| {
                            btn.child(
                                Icon::new(IconName::Check)
                                    .xsmall()
                                    .text_color(palette.accent_ink(palette.popover)),
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.home_batch_color_open = false;
                            this.set_hosts_color_by_id(&ids_for_theme, HostColor::Theme, cx);
                        })),
                )
                .child(
                    Button::new("inventory-host-color-none")
                        .preserve_layout()
                        .ghost()
                        .small()
                        .w_full()
                        .h(palette.style.row_height(28.0, 26.0))
                        .px(px(SPACE_2))
                        .justify_between()
                        .rounded(palette.radius_control())
                        .accessibility_label(tr(lang, "No color", "无颜色"))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(super::host_color::no_color_swatch(12.0, 6.0, &palette))
                                .child(tr(lang, "No color", "无颜色")),
                        )
                        .when(no_color_active, |btn| {
                            btn.child(
                                Icon::new(IconName::Check)
                                    .xsmall()
                                    .text_color(palette.accent_ink(palette.popover)),
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.home_batch_color_open = false;
                            this.set_hosts_color_by_id(&ids_for_none, HostColor::None, cx);
                        })),
                )
                .test_support();
            color_popover = color_popover.content(move |_, _, _| panel);
        }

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
                .child(color_popover)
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
                            shell.home_batch_color_open = false;
                            cx.notify();
                        })),
                )
                .test_support()
                .into_any_element(),
        )
    }

    fn set_hosts_color_by_id(
        &mut self,
        ids: &[uuid::Uuid],
        color: HostColor,
        cx: &mut Context<Self>,
    ) {
        let mut updated = 0usize;
        let mut failed = Vec::new();
        for &id in ids {
            match self.vault.get_host(id).and_then(|mut host| {
                host.appearance.color = color;
                self.vault.save_host(host)
            }) {
                Ok(_) => updated += 1,
                Err(error) => failed.push(format!("{id}: {error}")),
            }
        }
        let lang = self.lang();
        let mut status = match (color, lang) {
            (HostColor::Custom(_), pipit_core::ResolvedLanguage::ZhCn) => {
                format!("已更新 {updated} 台主机颜色")
            }
            (HostColor::Custom(_), pipit_core::ResolvedLanguage::En) => {
                let noun = if updated == 1 { "host" } else { "hosts" };
                format!("Updated color for {updated} {noun}")
            }
            (HostColor::Theme, pipit_core::ResolvedLanguage::ZhCn) => {
                format!("已将 {updated} 台主机颜色设为跟随主题")
            }
            (HostColor::Theme, pipit_core::ResolvedLanguage::En) => {
                let noun = if updated == 1 { "host" } else { "hosts" };
                format!("Set color to follow theme for {updated} {noun}")
            }
            (HostColor::None, pipit_core::ResolvedLanguage::ZhCn) => {
                format!("已清除 {updated} 台主机颜色")
            }
            (HostColor::None, pipit_core::ResolvedLanguage::En) => {
                let noun = if updated == 1 { "host" } else { "hosts" };
                format!("Cleared color for {updated} {noun}")
            }
        };
        if !failed.is_empty() {
            status.push('\n');
            status.push_str(&failed.join("\n"));
        }
        self.toast_message = Some(status);
        cx.notify();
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
