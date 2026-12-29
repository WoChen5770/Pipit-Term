//! Hosts Hub inventory, grouping and host actions.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    HostGroup, HostOs, HostProfile, HostsViewMode, ProtocolConfig, ResolvedLanguage, SessionState,
    VaultStatus,
};
use uuid::Uuid;

use crate::actions::ui_mono_font;
use crate::design_tokens::{
    COMPACT_HOST_ROW_HEIGHT_PX, CONTROL_HEIGHT_SMALL_PX, HOST_CARD_FOOTER_HEIGHT_PX,
    HOST_CARD_GAP_PX, HOST_CARD_HEIGHT_PX, HOST_CARD_ICON_PX, HOST_CARD_MIN_WIDTH_PX,
    HOST_ENDPOINT_PX, HOST_GALLERY_NARROW_PX, HOST_GROUP_HEADER_HEIGHT_PX,
    HOST_LIST_ACTIONS_WIDTH_PX, HOST_LIST_CHECK_TRACK_PX, HOST_LIST_HEADER_HEIGHT_PX,
    HOST_LIST_ICON_PX, HOST_LIST_IDENTITY_MIN_PX, HOST_LIST_INDENT_PX,
    HOST_LIST_NARROW_IDENTITY_PX, HOST_LIST_PADDING_PX, HOST_LIST_ROW_HEIGHT_PX,
    HOST_METRIC_COLUMN_WIDTHS_PX, HOST_TITLE_PX, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_5,
    SPACE_6, SPACE_8, environment_colors,
};
use crate::i18n::tr;
use crate::motion;
use crate::smooth_scroll::SmoothScrollExt;
use crate::themes::contrast_ratio;
use crate::ui_kit::{kbd_cap, library_create_button, protocol_badge, segmented_shell, small_input};
use crate::ui_theme::UiSemanticPalette;
use crate::vault_bridge::host_matches_query;

use super::host_inventory::{
    CheckState, InventoryEntry, InventoryProjection, InventoryScope, InventoryTree,
    SelectionTarget, inventory_paths, selection_delta, selection_summary,
};
use super::{ActiveContextMenu, AppShell, DragPreview, host_os_icon::host_os_image};

/// Active filter selection in the Hosts Home Page left Source List.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum HomeGroupFilter {
    #[default]
    All,
    Recent,
    Group(Uuid),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct HostSort {
    column: Option<HostSortColumn>,
    descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostSortColumn {
    Address,
    Rtt,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HostDrag {
    pub(super) host_id: Uuid,
}

impl HostSort {
    fn toggle(&mut self, column: HostSortColumn) {
        if self.column == Some(column) {
            if self.descending {
                self.column = None;
                self.descending = false;
            } else {
                self.descending = true;
            }
        } else {
            self.column = Some(column);
            self.descending = false;
        }
    }

    fn sort_by_key<P: Ord, K: Ord>(
        self,
        hosts: &mut [HostProfile],
        mut key: impl FnMut(&HostProfile) -> (P, K),
    ) {
        if self.descending {
            hosts.sort_by_cached_key(|host| {
                let (priority, value) = key(host);
                (priority, Reverse(value))
            });
        } else {
            hosts.sort_by_cached_key(key);
        }
    }
}

pub(super) fn network_hostname(protocol: &ProtocolConfig) -> Option<&str> {
    match protocol {
        ProtocolConfig::Ssh(config) => Some(&config.hostname),
        ProtocolConfig::Mosh(config) => Some(&config.ssh.hostname),
        ProtocolConfig::Telnet(config) => Some(&config.hostname),
        ProtocolConfig::Rdp(config) => Some(&config.hostname),
        ProtocolConfig::Vnc(config) => Some(&config.hostname),
        ProtocolConfig::Serial(_) => None,
        ProtocolConfig::Adb(config) => match &config.target {
            pipit_core::AdbTarget::Wireless { hostname, .. } => Some(hostname),
            pipit_core::AdbTarget::Usb { .. } => None,
        },
    }
}

fn host_address_key(host: &HostProfile) -> (u8, (Option<IpAddr>, String, String)) {
    let address = network_hostname(&host.protocol)
        .unwrap_or_default()
        .trim()
        .trim_matches(['[', ']']);
    let ip = address.parse::<IpAddr>().ok().or_else(|| {
        let (address, _) = address.split_once('%')?;
        address.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
    });
    let (priority, hostname) = if ip.is_some() {
        (0, String::new())
    } else if !address.is_empty() {
        (1, address.to_lowercase())
    } else {
        (2, String::new())
    };
    (priority, (ip, hostname, host.name.to_lowercase()))
}

#[derive(Clone, Copy)]
pub(super) enum HostMenuAction {
    Open,
    NewSession,
    Sftp,
    AdbFiles,
    Edit,
    Duplicate,
    Move,
    Delete,
}

impl HostMenuAction {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Open => "ctx-host-open",
            Self::NewSession => "ctx-host-new-session",
            Self::Sftp => "ctx-host-sftp",
            Self::AdbFiles => "ctx-host-adb-files",
            Self::Edit => "ctx-host-edit",
            Self::Duplicate => "ctx-host-dup",
            Self::Move => "ctx-host-move",
            Self::Delete => "ctx-host-del",
        }
    }

    pub(super) fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::Open => tr(lang, "Open Session", "打开会话"),
            Self::NewSession => tr(lang, "New Session", "新建会话"),
            Self::Sftp => tr(lang, "Open SFTP", "打开 SFTP"),
            Self::AdbFiles => tr(lang, "Open Files", "打开文件"),
            Self::Edit => tr(lang, "Edit Host…", "编辑主机…"),
            Self::Duplicate => tr(lang, "Duplicate Host", "复制主机"),
            Self::Move => tr(lang, "Move to Group…", "移动到分组…"),
            Self::Delete => tr(lang, "Delete Host", "删除主机"),
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::Open => IconName::Play,
            Self::NewSession => IconName::Plus,
            Self::Sftp => IconName::FolderOpen,
            Self::AdbFiles => IconName::FolderOpen,
            Self::Duplicate => IconName::Copy,
            Self::Edit => IconName::Settings2,
            Self::Move => IconName::Folder,
            Self::Delete => IconName::Delete,
        }
    }

    pub(super) fn group(self) -> u8 {
        match self {
            Self::Open | Self::NewSession | Self::Sftp | Self::AdbFiles => 0,
            Self::Edit | Self::Duplicate | Self::Move => 2,
            Self::Delete => 3,
        }
    }

    pub(super) fn is_danger(self) -> bool {
        matches!(self, Self::Delete)
    }
}

pub(super) fn ancestry(groups: &[HostGroup]) -> HashMap<Uuid, Vec<Uuid>> {
    inventory_paths(groups)
}

impl AppShell {
    pub(super) fn is_hosts_inventory(&self) -> bool {
        self.active_view == super::ActiveWorkspaceView::HostsHome
            && !self.notes.library
            && !self.snippets.library
            && !self.file_workspace_visible()
    }

    pub(crate) fn render_home_gallery(
        &self,
        available: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let status = self.displayed_vault_status();
        let unlocked = status == VaultStatus::Unlocked;
        let filter = self.home_group_filter;
        let mode = self.settings.hosts_view_mode;
        let narrow = available < px(HOST_GALLERY_NARROW_PX);
        let padding = palette.style.page_pad(narrow);
        let width = (f32::from(available) - 2.0 * padding).max(1.0);
        let scope_hosts = self.home_gallery_hosts_base(filter, status, cx);
        let live_only = self.inventory_filters.live_only;
        let pulse_live_count = scope_hosts
            .iter()
            .filter(|host| self.live_host_session(host.meta.id).is_some())
            .count();
        let reachable_rtts: Vec<u64> = scope_hosts
            .iter()
            .filter_map(|host| self.host_rtt_ms(host))
            .collect();
        let avg_rtt_ms = (!reachable_rtts.is_empty())
            .then(|| reachable_rtts.iter().sum::<u64>() / reachable_rtts.len() as u64);
        let hosts = if live_only {
            scope_hosts
                .iter()
                .filter(|host| self.live_host_session(host.meta.id).is_some())
                .cloned()
                .collect()
        } else {
            scope_hosts.clone()
        };
        let selection_dock = unlocked
            .then(|| self.render_inventory_selection_dock(&hosts, width, cx))
            .flatten();
        let (tree, projection) = self.home_inventory_projection(filter, &hosts, cx);
        let title = match filter {
            HomeGroupFilter::Group(id) if unlocked => tree
                .labels
                .get(&id)
                .cloned()
                .unwrap_or_else(|| tr(lang, "All Hosts", "全部主机").into()),
            HomeGroupFilter::Recent if unlocked => {
                tr(lang, "Recent Connections", "最近连接").into()
            }
            _ if unlocked && live_only => tr(lang, "Active Sessions", "活跃会话").into(),
            _ if unlocked => tr(lang, "All Hosts", "全部主机").into(),
            _ => tr(lang, "Hosts", "主机").into(),
        };
        let mut breadcrumbs = h_flex().min_w_0().items_center().gap(px(SPACE_1));
        if let InventoryScope::Group(id) = projection.scope
            && unlocked
            && projection.scope_exists
        {
            breadcrumbs = breadcrumbs.child(
                Button::new("home-breadcrumb-all")
                    .ghost()
                    .xsmall()
                    .label(tr(lang, "All Hosts", "全部主机"))
                    .tab_stop(true)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.inventory_filters.live_only = false;
                        this.set_home_group(HomeGroupFilter::All, cx);
                    })),
            );
            if let Some(path) = tree.paths.get(&id) {
                for ancestor in path.iter().copied().take(path.len().saturating_sub(1)) {
                    let label = tree.labels[&ancestor].clone();
                    breadcrumbs = breadcrumbs
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .size(px(12.0))
                                .text_color(palette.text_faint),
                        )
                        .child(
                            Button::new(SharedString::from(format!("home-breadcrumb-{ancestor}")))
                                .ghost()
                                .xsmall()
                                .tab_stop(true)
                                .tooltip(label.clone())
                                .label(label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inventory_filters.live_only = false;
                                    this.set_home_group(HomeGroupFilter::Group(ancestor), cx);
                                })),
                        );
                }
            }
            breadcrumbs = breadcrumbs
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(12.0))
                        .text_color(palette.text_faint),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_secondary)
                        .child(title.clone()),
                );
        }
        let show_fleet_pulse = unlocked && (pulse_live_count > 0 || avg_rtt_ms.is_some());
        let fleet_pulse = show_fleet_pulse.then(|| {
            let live_label = match lang {
                ResolvedLanguage::En => format!("{pulse_live_count} live"),
                ResolvedLanguage::ZhCn => format!("{pulse_live_count} 活跃会话"),
            };
            h_flex()
                .id("home-fleet-pulse")
                .flex_shrink_0()
                .items_center()
                .gap(px(SPACE_2))
                .pl(px(SPACE_1))
                .when(pulse_live_count > 0, |strip| {
                    strip.child(
                        Button::new("home-pulse-live")
                            .preserve_layout()
                            .ghost()
                            .xsmall()
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(palette.radius_pill())
                            .bg(palette.success_bg)
                            .border_1()
                            .border_color(if live_only {
                                palette.success_dot
                            } else {
                                transparent_black()
                            })
                            .text_color(palette.success_fg)
                            .font_weight(FontWeight::MEDIUM)
                            .tooltip(if live_only {
                                tr(lang, "Show all hosts in scope", "恢复显示全部主机")
                            } else {
                                tr(lang, "Filter to active sessions", "仅显示活跃会话")
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(palette.font_micro())
                                    .child(
                                        div()
                                            .size(px(6.0))
                                            .rounded_full()
                                            .bg(palette.success_dot),
                                    )
                                    .child(live_label),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.inventory_filters.live_only =
                                    !this.inventory_filters.live_only;
                                this.home_selected_hosts.clear();
                                this.home_focused_host = None;
                                cx.notify();
                            })),
                    )
                })
                .when(!narrow && avg_rtt_ms.is_some(), |strip| {
                    let avg = avg_rtt_ms.unwrap_or(0);
                    let reachable_count = reachable_rtts.len();
                    let total_count = scope_hosts.len();
                    strip.child(
                        h_flex()
                            .items_center()
                            .gap(px(SPACE_2))
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .child(
                                h_flex()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .font_family(ui_mono_font())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_secondary)
                                            .child(format!("{reachable_count}/{total_count}")),
                                    )
                                    .child(tr(lang, "reachable", "可达")),
                            )
                            .child(
                                h_flex()
                                    .gap(px(3.0))
                                    .child(tr(lang, "avg", "平均"))
                                    .child(
                                        div()
                                            .font_family(ui_mono_font())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_secondary)
                                            .child(format!("{avg} ms")),
                                    ),
                            ),
                    )
                })
                .test_support()
        });
        let has_any_hosts = if !unlocked {
            false
        } else if matches!(filter, HomeGroupFilter::All) {
            !scope_hosts.is_empty()
        } else {
            !self.vault.list_hosts().unwrap_or_default().is_empty()
        };
        let header = v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px(px(padding))
            .pt(px(SPACE_5))
            .pb(px(SPACE_3))
            .when(
                matches!(filter, HomeGroupFilter::Group(_)) && unlocked,
                |header| header.child(breadcrumbs.mb(px(SPACE_1))),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_3))
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .gap(px(SPACE_2 + 2.0))
                            .items_center()
                            .child(crate::ui_kit::workspace_page_title(title, &palette))
                            .when(unlocked, |row| {
                                row.child(
                                    div()
                                        .id("home-title-count")
                                        .flex_shrink_0()
                                        .px(px(SPACE_2))
                                        .py(px(1.5))
                                        .rounded(palette.radius_badge())
                                        .bg(palette.bg_4)
                                        .font_family(ui_mono_font())
                                        .text_color(palette.text_secondary)
                                        .text_size(palette.font_caption())
                                        .role(Role::Label)
                                        .aria_label(projection.matched_indices.len().to_string())
                                        .child(projection.matched_indices.len().to_string())
                                        .test_support(),
                                )
                            })
                            .children(fleet_pulse),
                    )
                    .when(unlocked, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(SPACE_2))
                                .when(has_any_hosts, |actions| {
                                    actions.child(
                                        Button::new("home-export-hosts")
                                            .preserve_layout()
                                            .ghost()
                                            .small()
                                            .h(palette.style.omnibox_h())
                                            .px(px(12.0))
                                            .bg(palette.card)
                                            .rounded(palette.radius_control())
                                            .icon(Icon::new(LucideIcon::Upload).size(px(14.0)))
                                            .label(tr(lang, "Export", "导出"))
                                            .tooltip(tr(
                                                lang,
                                                "Export saved hosts and groups as a credential-free JSON bundle",
                                                "导出已保存主机与分组为无凭证 JSON 配置包",
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.export_portable_hosts_json(cx)
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("home-import-hosts")
                                        .preserve_layout()
                                        .ghost()
                                        .small()
                                        .h(palette.style.omnibox_h())
                                        .px(px(12.0))
                                        .bg(palette.card)
                                        .rounded(palette.radius_control())
                                        .icon(Icon::new(LucideIcon::Download).size(px(14.0)))
                                        .label(tr(lang, "Import", "导入"))
                                        .tooltip(tr(
                                            lang,
                                            "Import hosts from Xshell, WindTerm, MobaXterm, OpenSSH, FinalShell and more",
                                            "从 Xshell、WindTerm、MobaXterm、OpenSSH、FinalShell 等 20 款客户端导入主机",
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_host_import_modal(window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("home-new-host")
                                        .preserve_layout()
                                        .primary()
                                        .small()
                                        .h(palette.style.omnibox_h())
                                        .px(px(13.0))
                                        .rounded(palette.radius_control())
                                        .icon(IconName::Plus)
                                        .label(tr(lang, "New Host", "新建主机"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_host_editor(None, window, cx)
                                        })),
                                ),
                        )
                    }),
            );

        let protocol = self
            .home_connect_protocol(cx)
            .map(|target| target.protocol_label());
        let omnibox_h = palette.style.omnibox_h();
        let search_focused = protocol.is_some()
            || self
                .host_filter_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
        let search = h_flex()
            .id("home-search-field")
            .min_w(px(if narrow { 0.0 } else { 200.0 }))
            .when(narrow, |el| el.w_full().flex_shrink_0())
            .when(!narrow, |el| el.flex_basis(px(300.0)).flex_shrink(1.0).max_w(px(420.0)))
            .h(omnibox_h)
            .px(px(SPACE_3))
            .gap(px(SPACE_2))
            .items_center()
            .rounded(palette.radius_control())
            .bg(palette.input_bg)
            .border_1()
            .border_color(if search_focused {
                palette.accent_line
            } else {
                palette.border_subtle
            })
            .when(search_focused, |el| {
                el.shadow(vec![
                    BoxShadow::new(px(0.0), px(0.0), palette.accent_soft).spread_radius(px(2.5)),
                ])
            })
            .child(
                Icon::new(IconName::Search)
                    .size(px(15.0))
                    .text_color(if search_focused {
                        palette.accent_ink(palette.input_bg)
                    } else {
                        palette.text_muted
                    }),
            )
            .child(
                div().flex_1().min_w_0().child(
                    small_input(&self.host_filter_input)
                        .appearance(false)
                        .cleanable(true)
                        .p_0(),
                ),
            )
            .when_some(protocol, |search, label| {
                search.child(protocol_badge(label, &palette)).child(
                    h_flex()
                        .id("home-omnibox-connect")
                        .flex_shrink_0()
                        .h(omnibox_h - px(10.0))
                        .px(px(SPACE_2))
                        .gap(px(SPACE_1))
                        .items_center()
                        .rounded(palette.radius_control_inner())
                        .bg(palette.accent)
                        .text_color(palette.accent_fg)
                        .text_size(palette.font_micro())
                        .font_weight(FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .focusable()
                        .tab_stop(true)
                        .hover(move |style| style.bg(palette.accent_hover))
                        .focus_visible(move |style| {
                            style
                                .border_1()
                                .border_color(palette.accent_fg)
                                .bg(palette.accent_hover)
                        })
                        .role(Role::Button)
                        .aria_label(tr(lang, "Connect", "连接"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit_home_omnibox(window, cx);
                        }))
                        .child(tr(lang, "Connect", "连接"))
                        .child(kbd_cap("↵", true, &palette))
                        .test_support(),
                )
            })
            .test_support();
        let group_ids = projection.collapsible_groups.clone();
        let expand = !group_ids.is_empty()
            && group_ids
                .iter()
                .all(|id| self.home_effective_collapsed(cx).contains(id));
        let fold_label = if expand {
            tr(lang, "Expand groups", "展开分组")
        } else {
            tr(lang, "Collapse groups", "收起分组")
        };
        let toggle_groups =
            (!group_ids.is_empty() && filter != HomeGroupFilter::Recent).then(|| {
                Button::new("home-toggle-groups")
                    .preserve_layout()
                    .ghost()
                    .small()
                    .tab_stop(true)
                    .h(omnibox_h)
                    .w(omnibox_h)
                    .p_0()
                    .bg(palette.card)
                    .rounded(palette.radius_control())
                    .icon(
                        Icon::new(if expand {
                            LucideIcon::ChevronsUpDown
                        } else {
                            LucideIcon::ChevronsDownUp
                        })
                        .size(px(15.0)),
                    )
                    .accessibility_label(fold_label)
                    .tooltip(fold_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let collapsed = if this.home_inventory_searching(cx) {
                            &mut this.home_search_collapsed_groups
                        } else {
                            &mut this.collapsed_groups
                        };
                        if expand {
                            collapsed.retain(|id| !group_ids.contains(id));
                        } else {
                            collapsed.extend(group_ids.iter().copied());
                        }
                        this.restore_home_visible_focus(window, cx);
                        cx.notify();
                    }))
            });
        let segment_active_ink = palette.accent_ink(palette.card);
        let segments = segmented_shell(&palette)
            .h(omnibox_h)
            .bg(palette.segmented_bg)
            .p(px(3.0))
            .children(
                [
                    (
                        "home-mode-grid",
                        tr(lang, "Cards", "卡片"),
                        LucideIcon::LayoutGrid,
                        HostsViewMode::CardGrid,
                    ),
                    (
                        "home-mode-list",
                        tr(lang, "List", "列表"),
                        LucideIcon::List,
                        HostsViewMode::CompactList,
                    ),
                ]
                .into_iter()
                .map(|(id, label, icon, value)| {
                    let active = mode == value;
                    Button::new(id)
                        .preserve_layout()
                        .ghost()
                        .small()
                        .h(omnibox_h - px(6.0))
                        .when(narrow, |btn| btn.w(px(30.0)).p_0())
                        .when(!narrow, |btn| btn.px(px(10.0)))
                        .rounded(palette.radius_control_inner())
                        .tab_stop(true)
                        .accessibility_label(label)
                        .tooltip(label)
                        .when(active, |button| {
                            button
                                .bg(palette.card)
                                .text_color(palette.text_primary)
                                .font_weight(FontWeight::SEMIBOLD)
                                .shadow_xs()
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    Icon::new(icon)
                                        .size(px(14.0))
                                        .text_color(if active {
                                            segment_active_ink
                                        } else {
                                            palette.text_muted
                                        }),
                                )
                                .when(!narrow, |row| {
                                    row.child(div().text_size(palette.font_caption()).child(label))
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this
                                .settings_store
                                .update(|settings| settings.hosts_view_mode = value)
                                .is_ok()
                            {
                                this.settings.hosts_view_mode = value;
                                cx.notify();
                            }
                        }))
                }),
            );
        let has_filters =
            self.home_inventory_searching(cx) || (unlocked && self.inventory_filters.is_active());
        let toolbar = h_flex()
            .id(if unlocked {
                "home-toolbar"
            } else {
                "home-locked-connect"
            })
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_2))
            .px(px(padding))
            .pb(px(SPACE_3))
            .child(search)
            .when(unlocked, |toolbar| {
                toolbar
                    .child(self.render_inventory_filter_controls(narrow, cx))
                    .when(has_filters, |toolbar| {
                        toolbar.child(
                            Button::new("home-toolbar-clear-filters")
                                .preserve_layout()
                                .ghost()
                                .small()
                                .flex_shrink_0()
                                .h(omnibox_h)
                                .px(px(10.0))
                                .rounded(palette.radius_control())
                                .icon(IconName::Close)
                                .label(tr(lang, "Reset", "重置"))
                                .accessibility_label(tr(lang, "Reset Filters", "重置筛选"))
                                .tooltip(tr(lang, "Reset Filters", "重置筛选"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.inventory_filters = Default::default();
                                    this.home_search_collapsed_groups.clear();
                                    this.host_filter_input
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    cx.notify();
                                })),
                        )
                    })
                    .when(!narrow, |toolbar| toolbar.child(div().flex_1().min_w_0()))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap(px(SPACE_2))
                            .items_center()
                            .children(toggle_groups)
                            .child(segments),
                    )
            })
            .test_support();
        let surface = motion::surface(
            "home-gallery-surface",
            (filter, status),
            if mode == HostsViewMode::CardGrid {
                hosts.len()
            } else {
                0
            },
            motion::reduced_motion(self.settings.reduce_motion, cx) || !unlocked,
            window,
            cx,
        );
        let current = self.render_gallery_contents(
            (filter, status),
            &hosts,
            width,
            |index| surface.card_opacity(index),
            cx,
        );
        let previous = surface
            .previous
            .and_then(|key @ (filter, previous_status)| {
                if previous_status == VaultStatus::Unlocked && !unlocked {
                    return None;
                }
                let hosts = self.home_gallery_hosts(filter, previous_status, cx);
                Some(self.render_gallery_contents(key, &hosts, width, |_| 1.0, cx))
            });
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(palette.canvas)
            .when(unlocked, |page| page.child(header).child(toolbar))
            .child(
                v_flex()
                    .id("home-list-region")
                    .group(HOME_LIST_HOVER_GROUP)
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .when(
                        mode == HostsViewMode::CompactList && !hosts.is_empty() && unlocked,
                        |region| {
                            region.child(
                                div()
                                    .px(px(padding))
                                    .child(self.render_host_list_header(width, &hosts, cx)),
                            )
                        },
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .when_some(previous, |container, previous| {
                                container.child(
                                    div()
                                        .id("home-gallery-outgoing")
                                        .absolute()
                                        .inset_0()
                                        .overflow_hidden()
                                        .px(px(padding))
                                        .opacity(1.0 - surface.opacity)
                                        .child(previous)
                                        .child(motion::exiting_shield()),
                                )
                            })
                            .child(
                                div()
                                    .id("home-gallery-scroll")
                                    .relative()
                                    .size_full()
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .px(px(padding))
                                    .pb(px(if selection_dock.is_some() {
                                        88.0
                                    } else {
                                        SPACE_8
                                    }))
                                    .top(px(4.0 * (1.0 - surface.opacity)))
                                    .opacity(surface.opacity)
                                    .child(current)
                                    .smooth_y_scroll_with(
                                        "home-gallery-scroll",
                                        &self.home_gallery_scroll,
                                    ),
                            )
                            .when_some(selection_dock, |container, dock| {
                                container.child(
                                    h_flex()
                                        .absolute()
                                        .bottom(px(18.0))
                                        .left_0()
                                        .right_0()
                                        .px(px(SPACE_3))
                                        .justify_center()
                                        .child(dock),
                                )
                            }),
                    ),
            )
    }

    fn apply_host_manual_order(&self, hosts: &mut [HostProfile]) {
        if hosts.len() < 2 || self.settings.host_manual_order.is_empty() {
            return;
        }
        let mut ranks = HashMap::with_capacity(self.settings.host_manual_order.len());
        for (index, id) in self.settings.host_manual_order.iter().enumerate() {
            ranks.entry(*id).or_insert(index);
        }
        hosts.sort_by_key(|host| ranks.get(&host.meta.id).copied().unwrap_or(usize::MAX));
    }

    fn expand_group_after_host_drop(&mut self, group_id: Uuid) {
        let groups = self.vault.list_groups().unwrap_or_default();
        let tree = InventoryTree::new(&groups);
        tree.expand_subtree(group_id, &mut self.collapsed_groups);
        tree.expand_subtree(group_id, &mut self.home_search_collapsed_groups);
        self.home_nav_collapsed_groups.remove(&group_id);
    }

    pub(super) fn move_host_to_group(
        &mut self,
        host_id: Uuid,
        group_id: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        if host_id.is_nil() {
            return;
        }
        if let Some(group_id) = group_id {
            let exists = self
                .vault
                .list_groups()
                .unwrap_or_default()
                .iter()
                .any(|group| group.meta.id == group_id);
            if !exists {
                return;
            }
        }
        let result = self.vault.get_host(host_id).and_then(|mut host| {
            if host.group_id == group_id {
                Ok(host)
            } else {
                host.group_id = group_id;
                self.vault.save_host(host)
            }
        });
        match result {
            Ok(_) => {
                if let Some(group_id) = group_id {
                    self.expand_group_after_host_drop(group_id);
                }
                cx.notify();
            }
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn reorder_host_on_host(&mut self, source_id: Uuid, target_id: Uuid, cx: &mut Context<Self>) {
        if source_id == target_id || source_id.is_nil() || target_id.is_nil() {
            return;
        }
        let Ok(mut source_host) = self.vault.get_host(source_id) else {
            return;
        };
        let Ok(target_host) = self.vault.get_host(target_id) else {
            return;
        };
        let mut ordered = self.vault.list_hosts().unwrap_or_default();
        let sort = self.home_host_sort;
        if let Some(column) = sort.column {
            match column {
                HostSortColumn::Address => sort.sort_by_key(&mut ordered, host_address_key),
                HostSortColumn::Rtt => {
                    ordered.sort_by_cached_key(host_address_key);
                    self.sort_inventory_by_rtt(&mut ordered, sort.descending);
                }
            }
        } else {
            self.apply_host_manual_order(&mut ordered);
        }
        let Some(source_pos) = ordered.iter().position(|host| host.meta.id == source_id) else {
            return;
        };
        let Some(target_pos) = ordered.iter().position(|host| host.meta.id == target_id) else {
            return;
        };
        let moving_down = source_pos < target_pos;
        ordered.remove(source_pos);
        let Some(target_pos) = ordered.iter().position(|host| host.meta.id == target_id) else {
            return;
        };
        let insert_at = if moving_down {
            target_pos + 1
        } else {
            target_pos
        };
        let original_group = source_host.group_id;
        let target_group = target_host.group_id;
        if original_group != target_group {
            source_host.group_id = target_group;
            if let Err(error) = self.vault.save_host(source_host.clone()) {
                self.toast_message = Some(error.to_string());
                cx.notify();
                return;
            }
        }
        ordered.insert(insert_at, source_host);
        let order: Vec<Uuid> = ordered.iter().map(|host| host.meta.id).collect();
        let persisted_order = order.clone();
        if let Err(error) = self.settings_store.update(move |settings| {
            settings.host_manual_order = persisted_order;
        }) {
            if original_group != target_group {
                if let Ok(mut rollback) = self.vault.get_host(source_id) {
                    rollback.group_id = original_group;
                    let _ = self.vault.save_host(rollback);
                }
            }
            self.toast_message = Some(error.to_string());
            cx.notify();
            return;
        }
        self.settings.host_manual_order = order;
        self.home_host_sort = HostSort::default();
        if let Some(target_group) = target_group {
            self.expand_group_after_host_drop(target_group);
        }
        cx.notify();
    }

    pub(super) fn home_gallery_hosts_base(
        &self,
        filter: HomeGroupFilter,
        status: VaultStatus,
        cx: &App,
    ) -> Vec<HostProfile> {
        if status != VaultStatus::Unlocked {
            return Vec::new();
        }
        let groups = self.vault.list_groups().unwrap_or_default();
        let tree = InventoryTree::new(&groups);
        let mut hosts = match filter {
            HomeGroupFilter::All => self.vault.list_hosts().unwrap_or_default(),
            HomeGroupFilter::Group(gid) => self
                .vault
                .list_hosts()
                .unwrap_or_default()
                .into_iter()
                .filter(|host| {
                    host.group_id
                        .and_then(|id| tree.paths.get(&id))
                        .is_some_and(|path| path.contains(&gid))
                })
                .collect(),
            HomeGroupFilter::Recent => self
                .vault
                .list_hosts()
                .unwrap_or_default()
                .into_iter()
                .filter(|host| self.has_recent_connection(host.meta.id))
                .collect(),
        };
        hosts.retain(|host| self.inventory_filters.matches(host));
        let query = self.host_filter_input.read(cx).value();
        if !query.trim().is_empty() && self.home_connect_protocol(cx).is_none() {
            hosts.retain(|host| {
                host_matches_query(&query, host) || tree.matches_group_path(&query, host.group_id)
            });
        }
        let sort = self.home_host_sort;
        if let Some(column) = sort.column {
            match column {
                HostSortColumn::Address => sort.sort_by_key(&mut hosts, host_address_key),
                HostSortColumn::Rtt => {
                    hosts.sort_by_cached_key(host_address_key);
                    self.sort_inventory_by_rtt(&mut hosts, sort.descending);
                }
            }
        } else {
            self.apply_host_manual_order(&mut hosts);
        }
        hosts
    }

    pub(super) fn home_gallery_hosts(
        &self,
        filter: HomeGroupFilter,
        status: VaultStatus,
        cx: &App,
    ) -> Vec<HostProfile> {
        let mut hosts = self.home_gallery_hosts_base(filter, status, cx);
        if self.inventory_filters.live_only {
            hosts.retain(|host| self.live_host_session(host.meta.id).is_some());
        }
        hosts
    }

    pub(super) fn home_inventory_searching(&self, cx: &App) -> bool {
        !self.host_filter_input.read(cx).value().trim().is_empty()
            && self.home_connect_protocol(cx).is_none()
    }

    fn home_effective_collapsed(&self, cx: &App) -> &HashSet<Uuid> {
        if self.home_inventory_searching(cx) {
            &self.home_search_collapsed_groups
        } else {
            &self.collapsed_groups
        }
    }

    pub(super) fn home_inventory_projection(
        &self,
        filter: HomeGroupFilter,
        hosts: &[HostProfile],
        cx: &App,
    ) -> (InventoryTree, InventoryProjection) {
        let unlocked = self.workspace_ui_unlocked();
        let groups = if unlocked && filter != HomeGroupFilter::Recent {
            self.vault.list_groups().unwrap_or_default()
        } else {
            Vec::new()
        };
        let tree = InventoryTree::new(&groups);
        let scope = match filter {
            HomeGroupFilter::Group(id) => InventoryScope::Group(id),
            _ => InventoryScope::All,
        };
        let mut open = HashSet::new();
        let mut closed = self.collapsed_groups.clone();
        if self.home_inventory_searching(cx) {
            open = tree.temporary_open_groups(hosts, scope);
            open.retain(|id| !self.home_search_collapsed_groups.contains(id));
            closed.extend(self.home_search_collapsed_groups.iter().copied());
        }
        let projection = InventoryProjection::new(
            &tree,
            if unlocked { hosts } else { &[] },
            scope,
            &closed,
            &open,
        );
        (tree, projection)
    }

    fn restore_home_visible_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hosts =
            self.home_gallery_hosts(self.home_group_filter, self.displayed_vault_status(), cx);
        let (tree, projection) = self.home_inventory_projection(self.home_group_filter, &hosts, cx);
        if let Some(id) = self.home_focused_host
            && !projection.is_visible(id)
        {
            self.home_focused_host = None;
            self.home_focused_group = projection.focus_fallback(id);
            if self.home_focused_group.is_some() {
                window.focus(&self.home_group_focus_handle, cx);
            }
        }
        if let Some(id) = self.home_focused_group
            && !projection.visible_group_ids.contains(&id)
        {
            self.home_focused_group = tree
                .paths
                .get(&id)
                .and_then(|path| {
                    path.iter()
                        .find(|id| projection.effective_collapsed_groups.contains(id))
                })
                .copied();
            if self.home_focused_group.is_some() {
                window.focus(&self.home_group_focus_handle, cx);
            } else {
                window.focus(&self.focus_handle, cx);
            }
        }
    }

    pub(super) fn reconcile_home_inventory_selection(&mut self) {
        let hosts: Vec<_> = if self.workspace_ui_unlocked() {
            self.vault
                .list_hosts()
                .unwrap_or_default()
                .into_iter()
                .filter(|host| !host.meta.is_deleted() && !host.meta.id.is_nil())
                .collect()
        } else {
            Vec::new()
        };
        let valid: HashSet<_> = hosts.iter().map(|host| host.meta.id).collect();
        self.home_selected_hosts.retain(|id| valid.contains(id));
        if self
            .home_focused_host
            .is_some_and(|id| !valid.contains(&id))
        {
            self.home_focused_host = None;
        }
        self.inventory_filters.retain_existing_tag(&hosts);
    }

    fn toggle_home_content_group(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let collapsed = if self.home_inventory_searching(cx) {
            &mut self.home_search_collapsed_groups
        } else {
            &mut self.collapsed_groups
        };
        if !collapsed.remove(&id) {
            collapsed.insert(id);
        }
        self.restore_home_visible_focus(window, cx);
        cx.notify();
    }

    fn render_gallery_contents(
        &self,
        (filter, status): (HomeGroupFilter, VaultStatus),
        hosts: &[HostProfile],
        width: f32,
        card_opacity: impl Fn(usize) -> f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if status != VaultStatus::Unlocked || self.displayed_vault_status() != VaultStatus::Unlocked
        {
            let gate = self.displayed_vault_status();
            return self.render_vault_gate(gate, cx).into_any_element();
        }
        if !hosts.is_empty() {
            return self.render_home_tree(filter, hosts, width, card_opacity, cx);
        }
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let empty = self.vault.list_hosts().is_ok_and(|hosts| hosts.is_empty());
        let recent_empty = filter == HomeGroupFilter::Recent
            && !empty
            && !self
                .vault
                .list_hosts()
                .unwrap_or_default()
                .iter()
                .any(|host| self.has_recent_connection(host.meta.id));
        v_flex()
            .id("home-empty-state")
            .test_support()
            .w_full()
            .py(px(28.0))
            .items_center()
            .justify_center()
            .gap(px(SPACE_3))
            .child(
                div()
                    .size(px(44.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .child(
                        Icon::new(if empty {
                            LucideIcon::Server
                        } else if recent_empty {
                            LucideIcon::Clock
                        } else {
                            LucideIcon::Search
                        })
                        .size(px(20.0))
                        .text_color(palette.accent_ink(palette.bg_2)),
                    ),
            )
            .child(
                v_flex()
                    .items_center()
                    .gap(px(SPACE_1))
                    .text_center()
                    .child(
                        div()
                            .text_size(palette.font_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(if empty {
                                tr(lang, "No saved hosts", "暂无已保存主机")
                            } else if recent_empty {
                                tr(lang, "No recent connections", "暂无最近连接")
                            } else {
                                tr(lang, "No matching hosts", "没有匹配的主机")
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(360.0))
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(if empty {
                                tr(
                                    lang,
                                    "Add a host to connect, browse files, and monitor resources.",
                                    "添加主机后即可连接、浏览文件与监控资源。",
                                )
                            } else if recent_empty {
                                tr(
                                    lang,
                                    "Connections you start will appear here in timeline order.",
                                    "建立连接后，会按时间线显示在这里。",
                                )
                            } else {
                                tr(
                                    lang,
                                    "Try a different keyword, protocol, or tag.",
                                    "试试调整关键词、协议或标签筛选。",
                                )
                            }),
                    ),
            )
            .when(empty, |container| {
                container.child(
                    h_flex()
                        .gap(px(SPACE_2))
                        .child(
                            library_create_button("home-empty-new-host", &palette, cx)
                                .h(palette.style.omnibox_h())
                                .icon(IconName::Plus)
                                .label(tr(lang, "New Host", "新建主机"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_host_editor(None, window, cx)
                                })),
                        )
                        .child(
                            Button::new("home-empty-import")
                                .ghost()
                                .small()
                                .h(palette.style.omnibox_h())
                                .px(px(13.0))
                                .bg(palette.card)
                                .rounded(palette.radius_control())
                                .icon(Icon::new(LucideIcon::Download).size(px(14.0)))
                                .label(tr(lang, "Import Hosts", "导入主机"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_host_import_modal(window, cx)
                                })),
                        ),
                )
            })
            .when(!empty && !recent_empty, |container| {
                container.child(
                    Button::new("home-clear-filter")
                        .outline()
                        .small()
                        .h(palette.style.omnibox_h())
                        .rounded(palette.radius_control())
                        .label(tr(lang, "Reset Filters", "重置筛选"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.inventory_filters = Default::default();
                            this.home_search_collapsed_groups.clear();
                            this.host_filter_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    pub(super) fn recent_connection_ms(&self, id: Uuid) -> Option<u64> {
        let logged = self.activity.last_connection_ms(id);
        let recorded = self.recent_host_times_ms.get(&id).copied();
        match (logged, recorded) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (left, right) => left.or(right),
        }
    }

    pub(super) fn has_recent_connection(&self, id: Uuid) -> bool {
        self.recent_connection_ms(id).is_some()
    }

    pub(super) fn render_workspace_vault_gate(
        &self,
        status: VaultStatus,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .id("workspace-vault-gate")
            .overflow_y_scroll()
            .child(self.render_vault_gate(status, cx))
            .smooth_y_scroll("workspace-vault-gate")
    }

    pub(super) fn render_vault_gate(
        &self,
        status: VaultStatus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let is_init = status == VaultStatus::Uninitialized;
        let ui_only_lock =
            status == VaultStatus::Locked && self.vault.status() == VaultStatus::Unlocked;
        let is_authenticating = self.vault_auth_attempt.is_some();
        let icon_fg = palette.accent_ink(palette.canvas.blend(palette.accent_soft));

        v_flex()
            .id("home-vault-form")
            .test_support()
            .w_full()
            .min_h_full()
            .px(px(SPACE_4))
            .pt(px(SPACE_4))
            .pb(px(SPACE_8 + SPACE_4))
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(340.0))
                    .max_w_full()
                    .items_center()
                    .child(
                        div()
                            .size(px(56.0))
                            .rounded(palette.radius_card())
                            .bg(palette.accent_soft)
                            .border_1()
                            .border_color(palette.accent_line.opacity(0.35))
                            .text_color(icon_fg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(if is_init {
                                    LucideIcon::ShieldCheck
                                } else {
                                    LucideIcon::LockKeyhole
                                })
                                .size(px(24.0)),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .mt(px(SPACE_5))
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                div()
                                    .text_size(palette.font_px(20.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .text_center()
                                    .child(if is_init {
                                        tr(lang, "Set Master Password", "设置主密码")
                                    } else {
                                        tr(lang, "Workspace Is Locked", "工作台已锁定")
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_body())
                                    .line_height(relative(1.5))
                                    .text_center()
                                    .text_color(palette.text_muted)
                                    .child(if is_init {
                                        tr(
                                            lang,
                                            "Create a master password to protect saved hosts, credentials, snippets, and notes.",
                                            "设置主密码以保护已保存的主机、凭据、快捷片段和笔记。",
                                        )
                                    } else if ui_only_lock {
                                        tr(
                                            lang,
                                            "The workspace is hidden while MCP and background tasks keep running. Unlock to return.",
                                            "工作台已隐藏，MCP 与后台任务仍在运行。解锁即可恢复工作台。",
                                        )
                                    } else {
                                        tr(
                                            lang,
                                            "Unlock the workspace with your master password to access your saved data.",
                                            "使用主密码解锁工作台以查看和管理已保存的资料。",
                                        )
                                    }),
                            ),
                    )
                    .when(!is_init, |el| {
                        el.child(
                            v_flex()
                                .w_full()
                                .mt(px(SPACE_6))
                                .gap(px(SPACE_3))
                                .child(
                                    Input::new(&self.home_vault_password_input)
                                        .mask_toggle()
                                        .disabled(is_authenticating)
                                        .w_full()
                                        .h(px(40.0))
                                        .px(px(SPACE_3))
                                        .py_0()
                                        .rounded(palette.radius_control())
                                        .bg(palette.card)
                                        .border_1()
                                        .border_color(if self.home_vault_error.is_some() {
                                            palette.danger_dot
                                        } else {
                                            palette.border_subtle
                                        })
                                        .shadow_xs()
                                        .text_size(palette.font_body()),
                                )
                                .when_some(self.home_vault_error.clone(), |col, err| {
                                    col.child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap(px(6.0))
                                            .px(px(2.0))
                                            .text_size(palette.font_item())
                                            .text_color(palette.danger_fg)
                                            .child(
                                                Icon::new(LucideIcon::CircleAlert)
                                                    .size(px(13.0))
                                                    .flex_shrink_0(),
                                            )
                                            .child(div().flex_1().min_w_0().child(err)),
                                    )
                                })
                                .child(
                                    v_flex()
                                        .w_full()
                                        .gap(px(SPACE_2))
                                        .child(
                                            Button::new("home-unlock-submit")
                                                .primary()
                                                .w_full()
                                                .h(palette.style.row_height(38.0, 34.0))
                                                .rounded(palette.radius_control())
                                                .font_weight(FontWeight::MEDIUM)
                                                .loading(is_authenticating)
                                                .disabled(is_authenticating)
                                                .label(tr(
                                                    lang,
                                                    "Unlock Workspace",
                                                    "解锁",
                                                ))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit_vault_password(
                                                        super::vault_password::VaultPasswordEntry::Workspace,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .when(self.vault.has_biometric_unlock(), |el| {
                                            let bio_label = pipit_vault::biometric_label();
                                            let biometric_text = match lang {
                                                ResolvedLanguage::En => {
                                                    format!("Unlock with {bio_label}")
                                                }
                                                ResolvedLanguage::ZhCn => {
                                                    format!("使用 {bio_label} 解锁")
                                                }
                                            };
                                            el.child(
                                                Button::new("home-biometric-unlock")
                                                    .outline()
                                                    .w_full()
                                                    .h(palette.style.row_height(38.0, 34.0))
                                                    .rounded(palette.radius_control())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .icon(
                                                        Icon::new(LucideIcon::FingerprintPattern)
                                                            .size(px(15.0)),
                                                    )
                                                    .disabled(is_authenticating)
                                                    .label(biometric_text)
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.submit_biometric_unlock(
                                                            super::vault_password::VaultPasswordEntry::Workspace,
                                                            window,
                                                            cx,
                                                        )
                                                    })),
                                            )
                                        }),
                                ),
                        )
                    })
                    .when(is_init, |el| {
                        el.child(
                            div().w_full().mt(px(SPACE_6)).child(
                                Button::new("home-setup-vault-btn")
                                    .primary()
                                    .w_full()
                                    .h(palette.style.row_height(38.0, 34.0))
                                    .rounded(palette.radius_control())
                                    .font_weight(FontWeight::MEDIUM)
                                    .label(tr(lang, "Set Master Password", "设置密码"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_vault_modal(window, cx);
                                    })),
                            ),
                        )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn live_host_session(&self, host_id: Uuid) -> Option<pipit_core::SessionId> {
        if host_id.is_nil() {
            return None;
        }
        self.registry
            .list()
            .into_iter()
            .rev()
            .find(|meta| {
                meta.state == SessionState::Running
                    && meta
                        .destination
                        .as_ref()
                        .and_then(|target| target.host_profile_id)
                        == Some(host_id)
            })
            .map(|meta| meta.id)
    }

    pub(super) fn activate_inventory_host(
        &mut self,
        host: &HostProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.live_host_session(host.meta.id) {
            self.select_session_tab(session, window, cx);
        } else {
            self.launch_saved_host(host, window, cx);
        }
    }

    pub(super) fn host_menu_actions(&self, host: &HostProfile) -> Vec<HostMenuAction> {
        let mut actions = vec![HostMenuAction::Open];
        if self.live_host_session(host.meta.id).is_some() {
            actions.push(HostMenuAction::NewSession);
        }
        if matches!(host.protocol, pipit_core::ProtocolConfig::Ssh(_)) {
            actions.push(HostMenuAction::Sftp);
        }
        if matches!(host.protocol, ProtocolConfig::Adb(_)) {
            actions.push(HostMenuAction::AdbFiles);
        }
        if !host.meta.id.is_nil() && self.workspace_ui_unlocked() {
            actions.extend([
                HostMenuAction::Edit,
                HostMenuAction::Duplicate,
                HostMenuAction::Move,
                HostMenuAction::Delete,
            ]);
        }
        actions
    }

    pub(super) fn run_host_menu_action(
        &mut self,
        host: &HostProfile,
        action: HostMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_menu = None;
        self.context_menu_selected = 0;
        match action {
            HostMenuAction::Open => self.activate_inventory_host(host, window, cx),
            HostMenuAction::NewSession => self.launch_saved_host(host, window, cx),
            HostMenuAction::Sftp => {
                if let Some(id) = self.live_host_session(host.meta.id)
                    && self.session_supports_sftp(id)
                {
                    self.select_session_tab(id, window, cx);
                    self.show_remote_files_workspace(id, cx);
                } else {
                    self.launch_saved_host_with_files(host, true, window, cx);
                }
            }
            HostMenuAction::Edit => self.open_host_editor(Some(host), window, cx),
            HostMenuAction::AdbFiles => self.launch_saved_host_with_files(host, true, window, cx),
            HostMenuAction::Duplicate => {
                let mut duplicate = host.clone();
                duplicate.meta = pipit_core::VaultRecordMeta::new(Uuid::nil());
                duplicate.name =
                    format!("{} ({})", duplicate.name, tr(self.lang(), "Copy", "副本"));
                if let Err(error) = self.vault.save_host(duplicate) {
                    self.toast_message = Some(error.to_string());
                }
            }
            HostMenuAction::Move => {
                self.active_modal = Some(super::ActiveModal::MoveHosts {
                    ids: vec![host.meta.id],
                });
            }
            HostMenuAction::Delete => {
                self.active_modal = Some(super::ActiveModal::ConfirmDeleteHost {
                    host_id: host.meta.id,
                    host_name: host.name.clone(),
                });
            }
        }
        cx.notify();
    }

    pub(super) fn move_hosts_by_id(
        &mut self,
        ids: &[Uuid],
        parent: Option<Uuid>,
        clear_selection: bool,
        cx: &mut Context<Self>,
    ) {
        let mut failed = Vec::new();
        let mut moved = 0;
        for &id in ids {
            match self.vault.get_host(id).and_then(|mut host| {
                host.group_id = parent;
                self.vault.save_host(host)
            }) {
                Ok(_) => moved += 1,
                Err(error) => failed.push(format!("{id}: {error}")),
            }
        }
        if clear_selection {
            self.home_selected_hosts.clear();
            self.home_focused_host = None;
            self.home_batch_color_open = false;
        }
        let lang = self.lang();
        let mut status = format!("{} {moved}", tr(lang, "Hosts moved", "已移动主机"));
        if !failed.is_empty() {
            status.push('\n');
            status.push_str(&failed.join("\n"));
        }
        self.toast_message = Some(status);
        cx.notify();
    }

    pub(super) fn move_inventory_hosts(
        &mut self,
        parent: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(super::ActiveModal::MoveHosts { ids }) = self.active_modal.as_ref() else {
            return;
        };
        let ids = ids.clone();
        self.move_hosts_by_id(&ids, parent, false, cx);
        self.dismiss_modal(window, cx);
    }

    pub(super) fn handle_home_selection_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_hosts_inventory()
            || self.recent_page_visible()
            || !self.focus_handle.is_focused(window)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        if !(key == "enter" || (key == "f10" && event.keystroke.modifiers.shift)) {
            return;
        }
        let Some(selected) = self.home_focused_host else {
            return;
        };
        let hosts =
            self.home_gallery_hosts(self.home_group_filter, self.displayed_vault_status(), cx);
        let (_, projection) = self.home_inventory_projection(self.home_group_filter, &hosts, cx);
        let host = hosts
            .into_iter()
            .find(|host| host.meta.id == selected && projection.is_visible(selected));
        if let Some(host) = host {
            if key == "enter" {
                self.activate_inventory_host(&host, window, cx);
            } else {
                self.open_inventory_menu(host, window.mouse_position(), window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn open_inventory_menu(
        &mut self,
        host: HostProfile,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.home_focused_host = Some(host.meta.id);
        self.active_context_menu = Some(ActiveContextMenu::Host {
            host: Box::new(host),
            position,
        });
        self.context_menu_selected = 0;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn host_menu_button(&self, host: &HostProfile, cx: &mut Context<Self>) -> Button {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let target = host.clone();
        Button::new(SharedString::from(format!("host-more-{}", host.meta.id)))
            .xsmall()
            .ghost()
            .size(px(30.0))
            .rounded(palette.radius_control())
            .icon(IconName::Ellipsis)
            .tab_stop(true)
            .accessibility_label(tr(lang, "Host Actions", "主机操作"))
            .tooltip(tr(lang, "Host Actions", "主机操作"))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.open_inventory_menu(target.clone(), window.mouse_position(), window, cx);
            }))
    }

    fn host_is_selected(&self, host: &HostProfile) -> bool {
        self.home_selected_hosts.contains(&host.meta.id)
    }

    pub(super) fn host_icon_meta(
        &self,
        host: &HostProfile,
    ) -> (IconName, Option<&'static str>, Rgba) {
        let system = self.host_os(host);
        let (icon, os_label, default_color) = match system {
            Some(HostOs::MacOs) => (IconName::Cpu, Some(HostOs::MacOs.name()), 0x8798AC),
            Some(HostOs::Windows) => (
                IconName::LayoutDashboard,
                Some(HostOs::Windows.name()),
                0x0084DA,
            ),
            Some(HostOs::Ubuntu) => (
                IconName::SquareTerminal,
                Some(HostOs::Ubuntu.name()),
                0xE95420,
            ),
            Some(HostOs::Debian) => (
                IconName::SquareTerminal,
                Some(HostOs::Debian.name()),
                0xD70A53,
            ),
            Some(HostOs::CentOs) => (
                IconName::SquareTerminal,
                Some(HostOs::CentOs.name()),
                0x9363CE,
            ),
            Some(HostOs::Alpine) => (
                IconName::SquareTerminal,
                Some(HostOs::Alpine.name()),
                0x328DBC,
            ),
            Some(HostOs::Fedora) => (
                IconName::SquareTerminal,
                Some(HostOs::Fedora.name()),
                0x3C6EB4,
            ),
            Some(HostOs::Arch) => (
                IconName::SquareTerminal,
                Some(HostOs::Arch.name()),
                0x1793D1,
            ),
            Some(system @ (HostOs::Rocky | HostOs::Alma)) => {
                (IconName::SquareTerminal, Some(system.name()), 0x10B981)
            }
            Some(HostOs::OpenSuse) => (
                IconName::SquareTerminal,
                Some(HostOs::OpenSuse.name()),
                0x73BA25,
            ),
            Some(HostOs::Proxmox) => (
                IconName::SquareTerminal,
                Some(HostOs::Proxmox.name()),
                0xE57000,
            ),
            Some(system @ (HostOs::OpenWrt | HostOs::ImmortalWrt)) => {
                (IconName::Network, Some(system.name()), 0x28B87A)
            }
            Some(
                system @ (HostOs::Synology
                | HostOs::TrueNas
                | HostOs::Unraid
                | HostOs::FnOs
                | HostOs::OpenMediaVault),
            ) => (IconName::SquareTerminal, Some(system.name()), 0x4A8CE8),
            Some(HostOs::FreeBsd) => (
                IconName::SquareTerminal,
                Some(HostOs::FreeBsd.name()),
                0xAB2B28,
            ),
            Some(system) if system != HostOs::Server => (
                IconName::SquareTerminal,
                Some(system.name()),
                0x728D50,
            ),
            _ => match host.protocol {
                ProtocolConfig::Rdp(_) | ProtocolConfig::Vnc(_) => {
                    (IconName::LayoutDashboard, None, 0x7B61FF)
                }
                ProtocolConfig::Serial(_) => (IconName::Network, None, 0xE8A63C),
                ProtocolConfig::Ssh(_) | ProtocolConfig::Mosh(_) => {
                    (IconName::SquareTerminal, None, 0x5B9CF5)
                }
                ProtocolConfig::Telnet(_) => (IconName::Globe, None, 0x64748B),
                ProtocolConfig::Adb(_) => (IconName::LayoutDashboard, None, 0x3DDC84),
            },
        };
        let color = rgb(host
            .appearance
            .color
            .custom_rgb()
            .map_or(default_color, |color| color.to_u32()));
        (icon, os_label, color)
    }

    pub(super) fn host_os(&self, host: &HostProfile) -> Option<HostOs> {
        host.appearance
            .icon
            .or_else(|| {
                if matches!(host.protocol, ProtocolConfig::Rdp(_)) {
                    Some(HostOs::Windows)
                } else {
                    self.settings.detected_host_os.get(&host.meta.id).copied()
                }
            })
    }

    fn selection_checkbox_box(state: CheckState, palette: &UiSemanticPalette) -> Div {
        let checked = state != CheckState::Unchecked;
        h_flex()
            .size(px(15.0))
            .flex_shrink_0()
            .rounded(palette.radius_badge())
            .items_center()
            .justify_center()
            .border_1()
            .border_color(if checked {
                palette.accent
            } else {
                palette.border_strong
            })
            .bg(if checked {
                palette.accent
            } else {
                hsla(0.0, 0.0, 0.0, 0.0)
            })
            .when(state == CheckState::Mixed, |box_el| {
                box_el.child(
                    div()
                        .w(px(8.0))
                        .h(px(2.0))
                        .rounded_full()
                        .bg(palette.accent_fg),
                )
            })
            .when(state == CheckState::Checked, |box_el| {
                box_el.child(
                    Icon::new(IconName::Check)
                        .size(px(10.0))
                        .text_color(palette.accent_fg),
                )
            })
    }

    fn host_connect_button(
        &self,
        host: &HostProfile,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let lang = self.lang();
        let target = host.clone();
        let is_live = self.live_host_session(host.meta.id).is_some();
        let label = if is_live {
            tr(lang, "Open", "进入")
        } else {
            tr(lang, "Connect", "连接")
        };
        let id = SharedString::from(format!("host-connect-{}", host.meta.id));
        let palette = UiSemanticPalette::current(cx);
        let (bg, ink) = if is_live {
            (palette.success_bg, palette.success_fg)
        } else {
            (
                palette.accent_soft,
                palette.accent_ink(palette.card.blend(palette.accent_soft)),
            )
        };
        let button = Button::new(id)
            .ghost()
            .rounded(palette.radius_control())
            .bg(bg)
            .text_color(ink);
        button
            .xsmall()
            .h(px(28.0))
            .when(compact, |button| button.w(px(28.0)))
            .when(!compact, |button| button.px(px(10.0)))
            .icon(IconName::Play)
            .tab_stop(true)
            .accessibility_label(label)
            .tooltip(label)
            .when(!compact, |button| button.label(label))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.activate_inventory_host(&target, window, cx);
            }))
    }

    pub(super) fn set_home_group(&mut self, filter: HomeGroupFilter, cx: &mut Context<Self>) {
        self.home_group_filter = filter;
        self.home_gallery_scroll.set_offset(point(px(0.0), px(0.0)));
        self.home_selected_hosts.clear();
        self.home_focused_host = None;
        self.home_focused_group = None;
        self.home_search_collapsed_groups.clear();
        if let HomeGroupFilter::Group(id) = filter {
            let groups = self.vault.list_groups().unwrap_or_default();
            InventoryTree::new(&groups).expand_subtree(id, &mut self.collapsed_groups);
        }
        cx.notify();
    }

    fn render_home_select_all(
        &self,
        id: SharedString,
        hosts: &[HostProfile],
        hover_reveal: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_inventory_checkbox(
            id,
            hosts
                .iter()
                .filter(|host| !host.meta.is_deleted())
                .map(|host| host.meta.id)
                .collect(),
            tr(self.lang(), "Select all hosts", "选择所有主机").into(),
            hover_reveal,
            cx,
        )
    }

    fn render_inventory_checkbox(
        &self,
        id: SharedString,
        mut ids: Vec<Uuid>,
        label: String,
        hover_reveal: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let mut unique = HashSet::new();
        ids.retain(|id| !id.is_nil() && unique.insert(*id));
        let summary = selection_summary(&ids, &self.home_selected_hosts);
        let lang = self.lang();
        let state_label = match summary.state {
            CheckState::Unchecked => tr(lang, "not selected", "未选中"),
            CheckState::Mixed => tr(lang, "partially selected", "部分选中"),
            CheckState::Checked => tr(lang, "selected", "已选中"),
        };
        let help = format!(
            "{label} · {state_label} ({}/{})",
            summary.selected, summary.total
        );
        h_flex()
            .id(id)
            .size(px(19.0))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(palette.radius_badge())
            .border_2()
            .border_color(transparent_black())
            .child(Self::selection_checkbox_box(summary.state, &palette))
            .when(summary.enabled(), |checkbox| {
                checkbox
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .role(Role::CheckBox)
                    .aria_label(help.clone())
                    .aria_toggled(match summary.state {
                        CheckState::Unchecked => Toggled::False,
                        CheckState::Mixed => Toggled::Mixed,
                        CheckState::Checked => Toggled::True,
                    })
                    .focus_visible(move |style| style.border_color(palette.accent).opacity(1.0))
                    .tooltip(move |window, cx| Tooltip::new(help.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if !this.workspace_ui_unlocked() {
                            return;
                        }
                        let matches = this.home_gallery_hosts(
                            this.home_group_filter,
                            this.displayed_vault_status(),
                            cx,
                        );
                        let (_, current) =
                            this.home_inventory_projection(this.home_group_filter, &matches, cx);
                        let targets: Vec<_> = ids
                            .iter()
                            .copied()
                            .filter(|id| !current.targets(SelectionTarget::Host(*id)).is_empty())
                            .collect();
                        let delta = selection_delta(&targets, &this.home_selected_hosts);
                        let focus = (ids.len() == 1 && !delta.add.is_empty()).then_some(ids[0]);
                        delta.apply(&mut this.home_selected_hosts);
                        if let Some(id) = focus {
                            this.home_focused_host = Some(id);
                            this.home_focused_group = None;
                            window.focus(&this.focus_handle, cx);
                        } else if this
                            .home_focused_host
                            .is_some_and(|id| !this.home_selected_hosts.contains(&id))
                        {
                            this.home_focused_host = None;
                        }
                        cx.notify();
                    }))
            })
            .when(!summary.enabled(), |checkbox| checkbox.opacity(0.45))
            .when_some(hover_reveal, |checkbox, group| {
                checkbox
                    .opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
            })
            .test_support()
            .into_any_element()
    }

    fn render_home_tree(
        &self,
        filter: HomeGroupFilter,
        hosts: &[HostProfile],
        width: f32,
        card_opacity: impl Fn(usize) -> f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let (tree, projection) = self.home_inventory_projection(filter, hosts, cx);
        let compact = self.settings.hosts_view_mode == HostsViewMode::CompactList;
        let last_host_index = projection.entries.iter().rev().find_map(|entry| {
            if let InventoryEntry::HostBatch { indices, .. } = entry {
                indices.last().copied()
            } else {
                None
            }
        });
        let mut root = v_flex()
            .flex_shrink_0()
            .min_w_0()
            .w_full()
            .when(compact, |list| {
                list.bg(palette.card)
                    .rounded_b(palette.radius_card())
                    .when(palette.card == palette.canvas, |list| {
                        list.border_l_1()
                            .border_r_1()
                            .border_b_1()
                            .border_color(palette.border_hairline)
                    })
                    .overflow_hidden()
            });
        for entry in &projection.entries {
            match entry {
                InventoryEntry::HostBatch {
                    group_id,
                    indices,
                    depth,
                } => {
                    let card_width = host_card_width(width);
                    let edge = group_id
                        .and_then(|id| tree.paths.get(&id))
                        .into_iter()
                        .flatten()
                        .rev()
                        .filter_map(|id| tree.labels.get(id))
                        .find_map(|name| environment_colors(name, palette.is_dark));
                    let content = if compact {
                        v_flex().w_full().min_w_0()
                    } else {
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .gap(px(HOST_CARD_GAP_PX))
                            .items_start()
                    };
                    root = root.child(content.children(indices.iter().map(|&index| {
                        self.render_inventory_host(
                            &hosts[index],
                            compact,
                            if compact { width } else { card_width },
                            edge,
                            card_opacity(index),
                            *depth,
                            compact && Some(index) == last_host_index,
                            cx,
                        )
                    })));
                }
                InventoryEntry::DirectHeader { group_id, .. } => {
                    let stats = &projection.groups[group_id];
                    let drop_group_id = *group_id;
                    let targets = projection.targets(SelectionTarget::Direct(drop_group_id));
                    let hover_group =
                        SharedString::from(format!("home-direct-hover-{drop_group_id}"));
                    let hover_reveal = (selection_summary(&targets, &self.home_selected_hosts)
                        .state
                        == CheckState::Unchecked)
                        .then(|| hover_group.clone());
                    root = root.child(
                        h_flex()
                            .id(SharedString::from(format!(
                                "home-direct-heading-{group_id}"
                            )))
                            .group(hover_group)
                            .w_full()
                            .min_w_0()
                            .h(px(if compact { 34.0 } else { 30.0 }))
                            .items_center()
                            .gap(px(SPACE_2))
                            .when(compact, |row| row.px(px(HOST_LIST_PADDING_PX)))
                            .when(!compact, |row| row.mb(px(6.0)))
                            .child(div().w(px(HOST_LIST_CHECK_TRACK_PX)).flex_shrink_0().child(
                                self.render_inventory_checkbox(
                                    format!("home-direct-select-{group_id}").into(),
                                    targets,
                                    tr(lang, "Select direct hosts", "选择直属主机").into(),
                                    hover_reveal,
                                    cx,
                                ),
                            ))
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_muted)
                                    .child(tr(lang, "Direct hosts", "直属主机")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("home-direct-count-{group_id}")))
                                    .px(px(SPACE_1))
                                    .rounded(palette.radius_badge())
                                    .bg(palette.bg_4)
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_secondary)
                                    .role(Role::Label)
                                    .aria_label(stats.direct_count().to_string())
                                    .child(stats.direct_count().to_string())
                                    .test_support(),
                            )
                            .can_drop(|dragged: &dyn std::any::Any, _, _| {
                                dragged.downcast_ref::<HostDrag>().is_some()
                            })
                            .drag_over::<HostDrag>(move |style, _, _, _| {
                                style.bg(palette.accent_soft)
                            })
                            .on_drop(cx.listener(move |this, drag: &HostDrag, _, cx| {
                                this.move_host_to_group(drag.host_id, Some(drop_group_id), cx);
                            }))
                            .test_support(),
                    );
                }
                InventoryEntry::GroupHeader { group_id, depth } => {
                    let id = *group_id;
                    let stats = &projection.groups[&id];
                    let collapsed = projection.effective_collapsed_groups.contains(&id);
                    let labels = tree.path_labels(id);
                    let full_path = labels.join(" / ");
                    let name = tree.labels[&id].clone();
                    let host_unit = |count: usize| {
                        if count == 1 {
                            tr(lang, "host", "台")
                        } else {
                            tr(lang, "hosts", "台")
                        }
                    };
                    let subgroup_unit = |count: usize| {
                        if count == 1 {
                            tr(lang, "subgroup", "个子分组")
                        } else {
                            tr(lang, "subgroups", "个子分组")
                        }
                    };
                    let description = if stats.matching_child_count > 0 {
                        format!(
                            "{} {} {} · {} {}",
                            tr(lang, "Direct", "直属"),
                            stats.direct_count(),
                            host_unit(stats.direct_count()),
                            stats.matching_child_count,
                            subgroup_unit(stats.matching_child_count)
                        )
                    } else {
                        String::new()
                    };
                    let tooltip = if description.is_empty() {
                        format!(
                            "{full_path} · {} {}",
                            stats.subtree_count,
                            host_unit(stats.subtree_count)
                        )
                    } else {
                        format!(
                            "{full_path} · {} {} · {description}",
                            stats.subtree_count,
                            host_unit(stats.subtree_count)
                        )
                    };
                    let targets = projection.targets(SelectionTarget::Group(id));
                    let hover_group = SharedString::from(format!("home-folder-hover-{id}"));
                    let hover_reveal = (selection_summary(&targets, &self.home_selected_hosts)
                        .state
                        == CheckState::Unchecked)
                        .then(|| hover_group.clone());
                    let mut label = h_flex().min_w_0().flex_1().items_center().gap(px(SPACE_2));
                    if !compact && labels.len() > 1 {
                        label = label
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_muted)
                                    .child(labels[..labels.len() - 1].join(" / ")),
                            )
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .size(px(12.0))
                                    .text_color(palette.text_secondary),
                            );
                    }
                    label = label
                        .child(
                            div()
                                .min_w_0()
                                .max_w(px((width * 0.4).max(60.0)))
                                .truncate()
                                .text_size(palette.font_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(SPACE_1))
                                .rounded(palette.radius_badge())
                                .bg(palette.bg_4)
                                .font_family(ui_mono_font())
                                .text_size(palette.font_caption())
                                .text_color(palette.text_secondary)
                                .id(SharedString::from(format!("home-folder-count-{id}")))
                                .role(Role::Label)
                                .aria_label(stats.subtree_count.to_string())
                                .child(stats.subtree_count.to_string())
                                .test_support(),
                        )
                        .when(
                            width > HOST_GALLERY_NARROW_PX && !description.is_empty(),
                            |label| {
                                label.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_muted)
                                        .child(description),
                                )
                            },
                        );
                    let indent = if compact {
                        list_identity_indent(width, *depth)
                    } else {
                        0.0
                    };
                    let button = Button::new(SharedString::from(format!("home-folder-{id}")))
                        .preserve_layout()
                        .ghost()
                        .small()
                        .w_full()
                        .h(px(if compact {
                            HOST_GROUP_HEADER_HEIGHT_PX
                        } else {
                            30.0
                        }))
                        .p_0()
                        .pl(px(indent))
                        .tab_stop(true)
                        .tooltip(tooltip.clone())
                        .accessibility_label(tooltip)
                        .when(self.home_focused_group == Some(id), |button| {
                            button.track_focus(&self.home_group_focus_handle)
                        })
                        .child(
                            h_flex()
                                .relative()
                                .w_full()
                                .min_w_0()
                                .h_full()
                                .items_center()
                                .gap(px(SPACE_2))
                                .when(compact && *depth > 0 && indent > 0.0, |row| {
                                    let step = HOST_LIST_INDENT_PX;
                                    row.child(
                                        div()
                                            .absolute()
                                            .left(px(7.0 - step))
                                            .top_0()
                                            .h(px(HOST_GROUP_HEADER_HEIGHT_PX / 2.0))
                                            .w(px(1.0))
                                            .bg(palette.border_hairline),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(7.0 - step))
                                            .top(px(HOST_GROUP_HEADER_HEIGHT_PX / 2.0))
                                            .w(px(step - 10.0))
                                            .h(px(1.0))
                                            .bg(palette.border_hairline),
                                    )
                                })
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .size(px(14.0))
                                    .text_color(palette.text_secondary),
                                )
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::Folder
                                    } else {
                                        IconName::FolderOpen
                                    })
                                    .size(px(16.0))
                                    .text_color(
                                        palette
                                            .accent_ink(if compact {
                                                palette.canvas.blend(palette.card.opacity(
                                                    if *depth == 0 { 0.25 } else { 0.65 },
                                                ))
                                            } else {
                                                palette.canvas
                                            })
                                            .opacity(0.9),
                                    ),
                                )
                                .child(label),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.toggle_home_content_group(id, window, cx);
                        }));
                    root = root.child(
                        h_flex()
                            .id(SharedString::from(format!("home-folder-heading-{id}")))
                            .group(hover_group)
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .h(px(if compact {
                                HOST_GROUP_HEADER_HEIGHT_PX
                            } else {
                                30.0
                            }))
                            .when(compact, |row| {
                                row.px(px(HOST_LIST_PADDING_PX))
                                    .bg(palette.canvas.blend(
                                        palette.card.opacity(if *depth == 0 { 0.25 } else { 0.65 }),
                                    ))
                            })
                            .when(!compact, |row| row.mt(px(SPACE_3)).mb(px(SPACE_1)))
                            .child(div().w(px(HOST_LIST_CHECK_TRACK_PX)).flex_shrink_0().child(
                                self.render_inventory_checkbox(
                                    format!("home-folder-select-{id}").into(),
                                    targets,
                                    format!("{} {full_path}", tr(lang, "Select group", "选择分组")),
                                    hover_reveal,
                                    cx,
                                ),
                            ))
                            .child(div().flex_1().min_w_0().child(button))
                            .can_drop(|dragged: &dyn std::any::Any, _, _| {
                                dragged.downcast_ref::<HostDrag>().is_some()
                            })
                            .drag_over::<HostDrag>(move |style, _, _, _| {
                                style.bg(palette.accent_soft).border_color(palette.accent)
                            })
                            .on_drop(cx.listener(move |this, drag: &HostDrag, _, cx| {
                                this.move_host_to_group(drag.host_id, Some(id), cx);
                            }))
                            .test_support(),
                    );
                }
            }
        }
        root.into_any_element()
    }
}

pub(super) fn group_path_labels(path: Option<&Vec<Uuid>>, groups: &[HostGroup]) -> Vec<String> {
    path.into_iter()
        .flatten()
        .filter_map(|id| groups.iter().find(|group| group.meta.id == *id))
        .map(|group| group.name.clone())
        .collect()
}

const HOME_LIST_HOVER_GROUP: &str = "home-list-hover";

impl AppShell {
    pub(super) fn home_host_display_name(&self, host: &HostProfile) -> String {
        host.name.clone()
    }

    pub(super) fn render_host_column_header(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        column: Option<HostSortColumn>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let header = h_flex()
            .id(id)
            .h(px(CONTROL_HEIGHT_SMALL_PX))
            .gap(px(2.0))
            .whitespace_nowrap();
        let Some(column) = column else {
            return header.child(label);
        };
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let sort = self.home_host_sort;
        let active = sort.column == Some(column);
        let header_accent = palette.accent_ink(palette.canvas.blend(palette.card.opacity(0.3)));
        let accessible_label = label;
        header
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .role(Role::Button)
            .aria_label(if active {
                let direction = if sort.descending {
                    tr(lang, "descending", "降序")
                } else {
                    tr(lang, "ascending", "升序")
                };
                format!("{accessible_label} · {direction}")
            } else {
                accessible_label.to_owned()
            })
            .when(active, |header| header.text_color(header_accent))
            .hover(move |style| style.text_color(header_accent).underline())
            .focus_visible(move |style| style.text_color(header_accent).underline())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.home_host_sort.toggle(column);
                cx.notify();
            }))
            .child(label)
            .when(active, |header| {
                header.child(
                    Icon::new(if sort.descending {
                        IconName::ArrowDown
                    } else {
                        IconName::ArrowUp
                    })
                    .size(px(11.0)),
                )
            })
    }

    fn render_host_list_header(
        &self,
        width: f32,
        hosts: &[HostProfile],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let layout = HostListLayout::new(width);
        let controls = h_flex().justify_end().children(
            [
                (
                    -1.0,
                    IconName::ChevronLeft,
                    tr(lang, "Previous metrics", "向左滚动指标"),
                    "home-metrics-prev",
                ),
                (
                    1.0,
                    IconName::ChevronRight,
                    tr(lang, "More metrics", "向右滚动指标"),
                    "home-metrics-next",
                ),
            ]
            .into_iter()
            .filter(|_| layout.band < HOST_LIST_BAND_WIDTH)
            .map(|(direction, icon, label, id)| {
                let scroll = self.home_metrics_scroll.clone();
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .size(palette.style.row_height(24.0, 24.0))
                    .p_0()
                    .icon(icon)
                    .tab_stop(true)
                    .tooltip(label)
                    .accessibility_label(label)
                    .on_click(move |_, window, _| {
                        let max = px(HOST_LIST_BAND_WIDTH - layout.band);
                        let x = (scroll.offset().x - px(layout.band * 0.8 * direction))
                            .clamp(-max, px(0.0));
                        scroll.set_offset(point(x, px(0.0)));
                        window.refresh();
                    })
            }),
        );
        h_flex()
            .id("home-list-header")
            .bg(palette.canvas.blend(palette.card.opacity(0.45)))
            .rounded_t(palette.radius_card())
            .when(palette.card == palette.canvas, |header| {
                header.border_1().border_color(palette.border_hairline)
            })
            .when(palette.card != palette.canvas, |header| {
                header
                    .border_b_1()
                    .border_color(palette.border_hairline.opacity(0.6))
            })
            .h(px(HOST_LIST_HEADER_HEIGHT_PX))
            .text_size(palette.font_micro())
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_muted)
            .child(
                layout.columns(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .w(px(HOST_LIST_CHECK_TRACK_PX))
                                .flex_shrink_0()
                                .child(self.render_home_select_all(
                                    "home-header-select-all".into(),
                                    hosts,
                                    (!hosts.iter().any(|host| self.host_is_selected(host)))
                                        .then_some(HOME_LIST_HOVER_GROUP.into()),
                                    cx,
                                )),
                        )
                        .child(
                            self.render_host_column_header(
                                "home-sort-name",
                                tr(lang, "Name", "名称"),
                                None,
                                cx,
                            )
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .test_support(),
                        )
                        .child(
                            self.render_host_column_header(
                                "home-sort-address",
                                tr(lang, "Address", "地址"),
                                Some(HostSortColumn::Address),
                                cx,
                            )
                            .w(px(layout.address))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .test_support(),
                        ),
                    self.host_list_band(layout, self.host_metric_headers(cx)),
                    controls,
                ),
            )
            .test_support()
    }

    fn host_list_band(
        &self,
        layout: HostListLayout,
        metrics: impl IntoElement,
    ) -> impl IntoElement {
        h_flex()
            .id("metrics-band")
            .w(px(layout.band))
            .min_w_0()
            .flex_shrink_0()
            .overflow_x_scroll()
            .overflow_y_hidden()
            .restrict_scroll_to_axis()
            .track_scroll(&self.home_metrics_scroll)
            .child(
                div()
                    .w(px(HOST_LIST_BAND_WIDTH))
                    .flex_shrink_0()
                    .child(metrics),
            )
            .test_support()
    }

    fn render_inventory_host(
        &self,
        host: &HostProfile,
        compact: bool,
        width: f32,
        _group_edge: Option<crate::design_tokens::EnvironmentColors>,
        opacity: f32,
        depth: usize,
        last_in_list: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let (icon, system_label, brand_color) = self.host_icon_meta(host);
        let custom_color =
            super::host_color::resolved_host_tint(host.appearance.color, palette.accent);
        let raw_icon_color: Rgba = if host.appearance.color.is_theme() {
            palette.accent.into()
        } else {
            brand_color
        };
        let icon_color =
            contrast_safe_icon_color(raw_icon_color, &[palette.card], palette.text_primary);
        let id = host.meta.id;
        let key = id.to_string();
        let hostname = network_hostname(&host.protocol)
            .map(|host| host.trim().trim_matches(['[', ']']))
            .filter(|host| !host.is_empty());
        let endpoint = if matches!(host.protocol, ProtocolConfig::Adb(_)) {
            host.connection_address()
        } else {
            hostname
                .map(str::to_owned)
                .unwrap_or_else(|| host.connection_address())
        };
        let hostname = if matches!(host.protocol, ProtocolConfig::Adb(_)) {
            Some(endpoint.as_str())
        } else {
            hostname
        };
        let name = host.name.trim();
        let has_name = !name.is_empty();
        let drag_label = if has_name {
            name.to_owned()
        } else if !endpoint.is_empty() {
            endpoint.clone()
        } else {
            tr(lang, "Host", "主机").to_owned()
        };
        let name_equals_endpoint = name
            .trim_matches(['[', ']'])
            .eq_ignore_ascii_case(&endpoint);
        let identity_label = if has_name && !name_equals_endpoint {
            format!("{name}, {endpoint}")
        } else {
            endpoint.clone()
        };
        let selected = self.host_is_selected(host);
        let is_live = self.live_host_session(id).is_some();
        let metrics = self.host_telemetry(host);
        let copy_accent = palette.accent_ink(palette.card);
        let copy_address = |label: Stateful<Div>, hostname: &str, cx: &mut Context<Self>| {
            let action = tr(lang, "Copy Address", "复制地址");
            let hostname = hostname.to_owned();
            let help = format!("{hostname} · {action}");
            label
                .focusable()
                .tab_stop(true)
                .role(Role::Button)
                .aria_label(format!("{action} {hostname}"))
                .cursor_pointer()
                .hover(move |style| style.text_color(copy_accent).underline())
                .focus_visible(move |style| style.text_color(copy_accent).underline())
                .tooltip(move |window, cx| {
                    let help = help.clone();
                    Tooltip::element(move |_, _| {
                        div()
                            .id("host-copy-tooltip")
                            .aria_label(help.clone())
                            .child(help.clone())
                            .test_support()
                    })
                    .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if !this.workspace_ui_unlocked() {
                        return;
                    }
                    cx.write_to_clipboard(ClipboardItem::new_string(hostname.clone()));
                    let message = tr(lang, "Address copied", "地址已复制").to_owned();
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
                }))
        };
        let layout = HostListLayout::new(width);
        let indent = list_identity_indent(width, depth);
        let name_hint = if host.tags.is_empty() {
            name.to_owned()
        } else {
            format!("{name} · {}", host.tags.join(", "))
        };
        let title = has_name.then(|| {
            div()
                .id(SharedString::from(format!("host-copy-name-{key}")))
                .min_w_0()
                .when(!compact, |title| title.max_w_full())
                .truncate()
                .text_size(palette.font_px(if compact { 13.0 } else { HOST_TITLE_PX }))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(palette.style.line_height(18.0))
                .text_color(palette.text_primary)
                .tooltip(move |window, cx| Tooltip::new(name_hint.clone()).build(window, cx))
                .child(name.to_owned())
                .test_support()
        });
        let adb_mode = match &host.protocol {
            ProtocolConfig::Adb(config) => Some(config.target.mode_label()),
            _ => None,
        };
        let protocol = h_flex()
            .id(SharedString::from(format!("host-protocol-{key}")))
            .flex_shrink_0()
            .gap(px(4.0))
            .child(
                protocol_badge(host.protocol.protocol_label(), &palette)
                    .bg(transparent_black())
                    .px(px(6.0))
                    .py(px(1.5))
                    .text_size(palette.font_px(10.0))
                    .line_height(palette.style.line_height(13.0)),
            )
            .when_some(adb_mode, |badge, mode| {
                badge.child(
                    div()
                        .id(SharedString::from(format!("host-adb-mode-{key}")))
                        .role(Role::Label)
                        .aria_label(mode)
                        .text_size(palette.font_micro())
                        .text_color(palette.text_secondary)
                        .child(mode)
                        .test_support(),
                )
            })
            .test_support();
        let extra_tags = host.tags.len().saturating_sub(1);
        let tag = host.tags.first().map(|tag| {
            let help = host.tags.join(", ");
            h_flex()
                .flex_shrink_0()
                .min_w_0()
                .items_center()
                .gap(px(4.0))
                .child(
                    h_flex()
                        .id(SharedString::from(format!("host-tag-{key}-0")))
                        .min_w_0()
                        .max_w(px(if compact { 72.0 } else { 88.0 }))
                        .h(px(if compact { 18.0 } else { 20.0 }))
                        .items_center()
                        .gap(px(4.0))
                        .text_size(palette.font_px(10.5))
                        .line_height(palette.style.line_height(13.0))
                        .text_color(palette.text_muted)
                        .child(div().min_w_0().truncate().child(tag.clone()))
                        .tooltip(move |window, cx| Tooltip::new(help.clone()).build(window, cx))
                        .test_support(),
                )
                .when(!compact && extra_tags > 0, |chip| {
                    let more_help = host.tags.join(", ");
                    chip.child(
                        div()
                            .id(SharedString::from(format!("host-tag-more-{key}")))
                            .flex_shrink_0()
                            .px(px(2.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .text_size(palette.font_px(10.0))
                            .font_family(ui_mono_font())
                            .text_color(palette.text_faint)
                            .tooltip(move |window, cx| {
                                Tooltip::new(more_help.clone()).build(window, cx)
                            })
                            .child(format!("+{extra_tags}")),
                    )
                })
        });
        let (details, footer_tag, card_protocol) = if compact {
            let show_protocol = !has_name || layout.name_width - indent >= 158.0;
            let show_tag = !has_name || layout.name_width - indent >= 224.0;
            (
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .children(title)
                    .when(show_protocol, |line| line.child(protocol))
                    .when(show_tag, |line| line.children(tag)),
                None,
                None,
            )
        } else {
            (
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .children(title),
                tag,
                Some(protocol),
            )
        };
        let address_hint = endpoint.clone();
        let address = div()
            .id(SharedString::from(format!("host-copy-address-{key}")))
            .min_w_0()
            .max_w_full()
            .truncate()
            .font_family(ui_mono_font())
            .text_size(palette.font_px(HOST_ENDPOINT_PX))
            .line_height(palette.style.line_height(18.0))
            .text_color(palette.text_muted)
            .when_some(hostname, |address, hostname| {
                copy_address(address, hostname, cx)
            })
            .when(hostname.is_none(), |address| {
                address
                    .tooltip(move |window, cx| Tooltip::new(address_hint.clone()).build(window, cx))
            })
            .child(endpoint.clone())
            .test_support();
        let address_line = h_flex()
            .id(SharedString::from(format!("host-address-line-{key}")))
            .items_center()
            .when(compact, |line| line.w(px(layout.address)).flex_shrink_0())
            .when(!compact, |line| {
                line.w_full().gap(px(6.0)).children(card_protocol)
            })
            .min_w_0()
            .child(address)
            .test_support();
        let system_mark = if let Some(image) = self.host_os(host).and_then(host_os_image) {
            img(image)
                .size(px(if compact { 17.0 } else { 20.0 }))
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            Icon::new(
                if matches!(host.protocol, ProtocolConfig::Adb(_)) && host.appearance.icon.is_none()
                {
                    LucideIcon::Smartphone
                } else {
                    icon.into()
                },
            )
            .size(px(if compact { 17.0 } else { 20.0 }))
            .text_color(icon_color)
            .into_any_element()
        };
        let tile = h_flex()
            .relative()
            .size(px(if compact {
                HOST_LIST_ICON_PX
            } else {
                HOST_CARD_ICON_PX
            }))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id(SharedString::from(format!("host-os-icon-{key}")))
                    .role(Role::Group)
                    .aria_label(system_label.unwrap_or(tr(lang, "Unknown system", "未知系统")))
                    .child(system_mark)
                    .test_support(),
            )
            .when(is_live, |tile| {
                tile.child(
                    div()
                        .id(SharedString::from(format!("host-active-session-{key}")))
                        .absolute()
                        .right(px(-2.0))
                        .bottom(px(-2.0))
                        .size(px(if compact { 9.0 } else { 10.0 }))
                        .rounded_full()
                        .bg(palette.success_dot)
                        .border_2()
                        .border_color(palette.card)
                        .role(Role::Label)
                        .aria_label(tr(lang, "Active session", "活跃会话")),
                )
            });
        let row_hover_group = SharedString::from(format!("inventory-hover-{key}"));
        let check = (!id.is_nil()).then(|| {
            self.render_inventory_checkbox(
                format!("host-select-{key}").into(),
                vec![id],
                format!("{} {identity_label}", tr(lang, "Select host", "选择主机")),
                (!selected).then(|| row_hover_group.clone()),
                cx,
            )
        });
        let identity = if compact {
            h_flex()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .w(px(HOST_LIST_CHECK_TRACK_PX))
                        .flex_shrink_0()
                        .children(check),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(SPACE_2))
                        .pl(px(indent))
                        .pr(px(SPACE_1))
                        .when(layout.name_width - indent >= 100.0, |row| row.child(tile))
                        .child(details.flex_1()),
                )
                .child(address_line)
                .into_any_element()
        } else {
            h_flex()
                .relative()
                .w_full()
                .min_w_0()
                .h(px(HOST_CARD_ICON_PX))
                .items_center()
                .gap(px(12.0))
                .child(tile)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.0))
                        .child(details.w_full().pr(px(22.0)))
                        .child(address_line),
                )
                .when_some(check, |identity, check| {
                    identity.child(div().absolute().right_0().top(px(1.0)).child(check))
                })
                .into_any_element()
        };
        let target = host.clone();
        let adb_files = matches!(host.protocol, ProtocolConfig::Adb(_));
        let sftp_label = if adb_files {
            tr(lang, "Open Files", "打开文件")
        } else {
            tr(lang, "Open SFTP", "打开 SFTP")
        };
        let sftp = (adb_files || matches!(host.protocol, ProtocolConfig::Ssh(_))).then(|| {
            Button::new(SharedString::from(format!("host-sftp-{key}")))
                .ghost()
                .xsmall()
                .size(px(30.0))
                .rounded(palette.radius_control())
                .icon(IconName::FolderOpen)
                .accessibility_label(sftp_label)
                .tooltip(sftp_label)
                .tab_stop(true)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.run_host_menu_action(
                        &target,
                        if adb_files {
                            HostMenuAction::AdbFiles
                        } else {
                            HostMenuAction::Sftp
                        },
                        window,
                        cx,
                    );
                }))
        });
        let mut actions = h_flex()
            .id(SharedString::from(format!("host-actions-{key}")))
            .flex_shrink_0()
            .justify_end()
            .items_center()
            .gap(px(SPACE_1));
        if compact {
            actions = actions
                .when(layout.actions >= HOST_LIST_ACTIONS_WIDTH_PX, |row| {
                    row.children(sftp)
                })
                .child(self.host_connect_button(host, true, cx))
                .child(self.host_menu_button(host, cx));
        } else {
            actions = actions
                .when(width >= 230.0, |row| row.children(sftp))
                .child(self.host_connect_button(host, width < 230.0, cx))
                .child(self.host_menu_button(host, cx));
        }
        let actions = actions.test_support();
        let connect_host = host.clone();
        let menu_host = host.clone();
        let key_host = host.clone();
        let root = div()
            .id(SharedString::from(format!(
                "home-{}-{key}",
                if compact { "row" } else { "card" }
            )))
            .group(row_hover_group)
            .focusable()
            .tab_stop(true)
            .role(Role::Group)
            .aria_label(identity_label)
            .aria_selected(selected)
            .flex_shrink_0()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .when(compact && last_in_list, |row| row.rounded_b(palette.radius_card()))
            .when(!compact, |card| card.border_1())
            .border_color(if selected {
                palette.accent_line
            } else if palette.card == palette.canvas {
                palette.border_hairline
            } else {
                transparent_black()
            })
            .bg(if selected {
                palette.accent_soft
            } else {
                palette.card
            })
            .focus_visible(move |style| {
                style
                    .border_color(palette.accent)
                    .bg(palette.accent_soft)
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(0.0), palette.accent)
                            .spread_radius(px(2.0))
                            .inset(),
                    ])
            })
            .when(!selected, |row| {
                row.hover(move |style| {
                    let style = style.bg(palette.card_hover);
                    if compact {
                        style
                    } else if let Some(color) = custom_color {
                        style.border_color(color.opacity(0.42))
                    } else {
                        style.border_color(palette.border_subtle)
                    }
                })
            })
            .when_some(custom_color, |row, color| {
                if compact {
                    row.child(
                        div()
                            .id(SharedString::from(format!("host-row-wash-{key}")))
                            .absolute()
                            .left(px(7.0))
                            .top(px(5.0))
                            .bottom(px(5.0))
                            .w(relative(0.46))
                            .rounded(palette.radius_control())
                            .bg(linear_gradient(
                                90.0,
                                linear_color_stop(
                                    color.opacity(if palette.is_dark { 0.18 } else { 0.12 }),
                                    0.0,
                                ),
                                linear_color_stop(color.opacity(0.0), 1.0),
                            ))
                            .test_support(),
                    )
                } else {
                    row.child(
                        div()
                            .id(SharedString::from(format!("host-card-bloom-{key}")))
                            .absolute()
                            .left_0()
                            .top_0()
                            .w(px(220.0))
                            .h(px(110.0))
                            .bg(linear_gradient(
                                135.0,
                                linear_color_stop(
                                    color.opacity(if palette.is_dark { 0.14 } else { 0.09 }),
                                    0.0,
                                ),
                                linear_color_stop(color.opacity(0.0), 0.56),
                            ))
                            .test_support(),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("host-card-rim-{key}")))
                            .absolute()
                            .left_0()
                            .top_0()
                            .w(relative(0.72))
                            .h(px(1.5))
                            .bg(linear_gradient(
                                90.0,
                                linear_color_stop(color.opacity(0.85), 0.0),
                                linear_color_stop(color.opacity(0.0), 1.0),
                            )),
                    )
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.is_keyboard()
                    || (event.click_count() >= 2
                        && !event.modifiers().platform
                        && !event.modifiers().control)
                {
                    this.activate_inventory_host(&connect_host, window, cx);
                }
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "f10" && event.keystroke.modifiers.shift {
                    this.open_inventory_menu(key_host.clone(), window.mouse_position(), window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_inventory_menu(menu_host.clone(), event.position, window, cx);
                }),
            )
            .when(id != Uuid::nil(), |row| {
                row.on_drag(HostDrag { host_id: id }, move |_, _, _, cx| {
                    cx.new(|_| DragPreview::new(drag_label.clone()))
                })
                .can_drop(move |dragged: &dyn std::any::Any, _, _| {
                    dragged
                        .downcast_ref::<HostDrag>()
                        .is_some_and(|drag| drag.host_id != id)
                })
                .drag_over::<HostDrag>(move |style, _, _, _| {
                    style.bg(palette.accent_soft).border_color(palette.accent)
                })
                .on_drop(cx.listener(move |this, drag: &HostDrag, _, cx| {
                    this.reorder_host_on_host(drag.host_id, id, cx);
                }))
            });
        if compact {
            let row_h = palette
                .style
                .row_height(HOST_LIST_ROW_HEIGHT_PX, COMPACT_HOST_ROW_HEIGHT_PX);
            let band =
                self.host_list_band(layout, self.render_host_metric_cells(host, &metrics, cx));
            return root
                .flex()
                .items_center()
                .w_full()
                .h(row_h)
                .when(!last_in_list, |row| {
                    row.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left(px(layout.padding + HOST_LIST_CHECK_TRACK_PX))
                            .right(px(layout.padding))
                            .h(px(1.0))
                            .bg(palette.border_hairline.opacity(0.6)),
                    )
                })
                .when(depth > 0, |row| {
                    let step = HOST_LIST_INDENT_PX;
                    row.when(indent > 0.0, |row| {
                        row.child(
                            div()
                                .absolute()
                                .left(px(layout.padding
                                    + HOST_LIST_CHECK_TRACK_PX
                                    + (indent - step).max(0.0)
                                    + 7.0))
                                .top_0()
                                .bottom_0()
                                .w(px(1.0))
                                .bg(palette.border_hairline),
                        )
                    })
                })
                .child(layout.columns(identity, band, actions))
                .test_support()
                .into_any_element();
        }
        let card_pad = palette.style.card_pad();
        let card_shadow =
            Hsla::from(rgb(0x000000)).opacity(if palette.is_dark { 0.26 } else { 0.045 });
        let footer_bg = palette
            .bg_2
            .opacity(if palette.is_dark { 0.55 } else { 0.65 });
        root.w(px(width))
            .min_h(px(HOST_CARD_HEIGHT_PX))
            .opacity(opacity)
            .rounded(palette.radius_card())
            .shadow(vec![
                BoxShadow::new(px(0.0), px(4.0), card_shadow).blur_radius(px(14.0)),
            ])
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .min_h(px(HOST_CARD_HEIGHT_PX - 2.0))
                    .justify_between()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .flex_1()
                            .px(card_pad)
                            .pt(px(14.0))
                            .pb(px(11.0))
                            .gap(px(12.0))
                            .child(identity)
                            .child(self.render_host_card_metrics(host, &metrics, cx)),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("host-card-footer-{key}")))
                            .w_full()
                            .min_w_0()
                            .h(px(HOST_CARD_FOOTER_HEIGHT_PX))
                            .px(card_pad)
                            .bg(footer_bg)
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_2))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(SPACE_2))
                                    .child(self.render_card_latency(host, &metrics, cx))
                                    .children(footer_tag),
                            )
                            .child(actions)
                            .test_support(),
                    ),
            )
            .test_support()
            .into_any_element()
    }
}

fn opaque_rgb(color: Hsla) -> u32 {
    (u32::from(Rgba::from(color)) >> 8) & 0x00FF_FFFF
}

fn mix_rgb(from: u32, to: u32, amount: f32) -> u32 {
    let amount = amount.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let from = ((from >> shift) & 0xFF) as f32;
        let to = ((to >> shift) & 0xFF) as f32;
        (from + (to - from) * amount).round() as u32
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

pub(super) fn contrast_safe_icon_color(raw: Rgba, surfaces: &[Hsla], fallback: Hsla) -> Hsla {
    let base: Hsla = raw.into();
    let base = Hsla { a: 1.0, ..base };
    let base_rgb = (u32::from(raw) >> 8) & 0x00FF_FFFF;
    let min_contrast = |candidate: u32| {
        surfaces
            .iter()
            .map(|surface| contrast_ratio(candidate, opaque_rgb(*surface)))
            .fold(f64::INFINITY, f64::min)
    };
    if min_contrast(base_rgb) >= 3.0 {
        return base;
    }

    let fallback = Hsla { a: 1.0, ..fallback };
    let fallback_rgb = opaque_rgb(fallback);
    for step in 1..=10 {
        let candidate = mix_rgb(base_rgb, fallback_rgb, step as f32 / 10.0);
        if min_contrast(candidate) >= 3.0 {
            return rgb(candidate).into();
        }
    }
    fallback
}

fn host_card_width(width: f32) -> f32 {
    let columns = ((width + HOST_CARD_GAP_PX) / (HOST_CARD_MIN_WIDTH_PX + HOST_CARD_GAP_PX))
        .floor()
        .clamp(1.0, 4.0);
    ((width + HOST_CARD_GAP_PX) / columns - HOST_CARD_GAP_PX)
        .floor()
        .max(1.0)
}

fn list_identity_indent(width: f32, depth: usize) -> f32 {
    let step = HOST_LIST_INDENT_PX;
    let layout = HostListLayout::new(width);
    // Only indent the name. Address, telemetry and actions stay aligned at every depth.
    (depth as f32 * step).min((layout.name_width - 100.0).max(0.0))
}

const HOST_LIST_BAND_WIDTH: f32 = HOST_METRIC_COLUMN_WIDTHS_PX[0]
    + HOST_METRIC_COLUMN_WIDTHS_PX[1]
    + HOST_METRIC_COLUMN_WIDTHS_PX[2]
    + HOST_METRIC_COLUMN_WIDTHS_PX[3]
    + HOST_METRIC_COLUMN_WIDTHS_PX[4]
    + HOST_METRIC_COLUMN_WIDTHS_PX[5]
    + SPACE_1 * 5.0;

#[derive(Clone, Copy)]
struct HostListLayout {
    actions: f32,
    name_width: f32,
    address: f32,
    band: f32,
    padding: f32,
    gap: f32,
}

impl HostListLayout {
    fn new(gallery_width: f32) -> Self {
        let (identity, padding, gap) = if gallery_width < HOST_GALLERY_NARROW_PX {
            (HOST_LIST_NARROW_IDENTITY_PX, HOST_LIST_PADDING_PX, SPACE_1)
        } else {
            (HOST_LIST_IDENTITY_MIN_PX, HOST_LIST_PADDING_PX, SPACE_2)
        };
        // On the smallest windows SFTP is still available in the host menu.
        let actions = if gallery_width < 410.0 {
            64.0
        } else {
            HOST_LIST_ACTIONS_WIDTH_PX
        };
        let available = (gallery_width - 2.0 * padding - 2.0 * gap - actions).max(0.0);
        let minimum_band = (available - HOST_LIST_CHECK_TRACK_PX - 136.0)
            .clamp(48.0, HOST_METRIC_COLUMN_WIDTHS_PX[0]);
        let band = (available - identity).clamp(minimum_band, HOST_LIST_BAND_WIDTH);
        let text = (available - band - HOST_LIST_CHECK_TRACK_PX).max(0.0);
        let address = (text * 0.35).round().max(112.0);
        let address = address.min((text - 24.0).max(0.0));
        Self {
            actions,
            name_width: text - address,
            address,
            band,
            padding,
            gap,
        }
    }

    fn columns(
        self,
        identity: impl IntoElement,
        band: impl IntoElement,
        actions: impl IntoElement,
    ) -> Div {
        h_flex()
            .w_full()
            .min_w_0()
            .px(px(self.padding))
            .gap(px(self.gap))
            .child(div().flex_1().min_w_0().overflow_hidden().child(identity))
            .child(band)
            .child(div().w(px(self.actions)).flex_shrink_0().child(actions))
    }
}
