use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SidebarMode, SyncStatus, VaultStatus};

use crate::actions::shortcut_label;
use crate::design_tokens::{EXPANDED_NAV_RAIL_WIDTH_PX, ICON_RAIL_WIDTH_PX};
use crate::i18n::{tr, vault_status_label};
use crate::motion;
use crate::settings_window::SettingsSection;
use crate::ui_kit::truncate_text;
use crate::ui_theme::UiSemanticPalette;

use super::home_page::HomeGroupFilter;
use super::titlebar::WorkspaceTool;
use super::{ActiveWorkspaceView, AppShell};

const RAIL_ROW_INSET_X_PX: f32 = 8.0;
const RAIL_ROW_GAP_PX: f32 = 4.0;
const RAIL_FOOTER_FAN_STAGGER: f32 = 0.16;
// Matches collapsed rail content width: ICON_RAIL_WIDTH_PX (56) - 1px right border - 2 * 8px inset.
const RAIL_ICON_SLOT_WIDTH_PX: f32 = ICON_RAIL_WIDTH_PX - 1.0 - 2.0 * RAIL_ROW_INSET_X_PX;

/// Per-icon progress for the footer fan: the bottom-most icon starts first and the
/// top-most icon, which lands rightmost, finishes last with the widest travel.
fn footer_fan_progress(progress: f32, rank_from_bottom: usize, count: usize) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    if count <= 1 {
        return progress;
    }
    let delay = RAIL_FOOTER_FAN_STAGGER * rank_from_bottom as f32 / (count - 1) as f32;
    ((progress - delay) / (1.0 - RAIL_FOOTER_FAN_STAGGER)).clamp(0.0, 1.0)
}

impl AppShell {
    /// Expanded labeled navigation sidebar (`SidebarMode::Expanded`).
    pub(crate) fn render_sidebar_expanded(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.render_nav_rail(true, window, cx)
    }

    /// Collapsed icon-only navigation rail (`SidebarMode::IconRail`).
    pub(crate) fn render_icon_rail(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.render_nav_rail(false, window, cx)
    }

    fn render_nav_rail(
        &self,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let row_h = palette.style.rail_row_h();
        let reduced = motion::reduced_motion(self.settings.reduce_motion, cx);
        let expanded_w = EXPANDED_NAV_RAIL_WIDTH_PX * palette.style.font_scale.max(1.0);
        let target_w = if expanded {
            expanded_w
        } else {
            ICON_RAIL_WIDTH_PX
        };
        let animated_w =
            motion::animate_f32("workspace-sidebar-width", target_w, reduced, window, cx);
        let label_opacity = if expanded {
            ((animated_w - ICON_RAIL_WIDTH_PX) / (expanded_w - ICON_RAIL_WIDTH_PX).max(1.0))
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let active_icon_fg = palette.accent_ink(palette.title_bar.blend(palette.active_pill));
        let lang = self.lang();
        let vault_status = self.displayed_vault_status();
        let vault_label = if self.vault_lock_screen && self.vault.status() == VaultStatus::Unlocked
        {
            tr(lang, "Workspace Locked", "工作台已锁定")
        } else {
            vault_status_label(lang, vault_status)
        };
        let settings_label = tr(lang, "Settings", "偏好设置");
        let on_hosts_view = self.active_view == ActiveWorkspaceView::HostsHome
            && !self.file_workspace_visible()
            && !self.notes.library
            && !self.snippets.library;
        let hosts_active = on_hosts_view && self.home_group_filter != HomeGroupFilter::Recent;
        let recent_active = on_hosts_view && self.home_group_filter == HomeGroupFilter::Recent;
        let settings_active = self.active_view == ActiveWorkspaceView::Settings;

        let new_tab_tooltip = format!(
            "{} ({})",
            tr(lang, "New Terminal", "新建本地终端"),
            shortcut_label("⌘T", "Ctrl+Shift+T"),
        );
        let vault_action_label = match vault_status {
            VaultStatus::Unlocked => tr(lang, "Click to Lock", "点击锁定"),
            VaultStatus::Locked => tr(lang, "Click to Unlock", "点击解锁"),
            VaultStatus::Uninitialized => tr(lang, "Set Master Password", "设置主密码"),
        };
        let vault_tooltip = format!(
            "{vault_action_label} ({})",
            shortcut_label("⌘⇧L", "Ctrl+Shift+L")
        );
        let settings_tooltip = format!("{settings_label} ({})", shortcut_label("⌘,", "Ctrl+,"));

        let nav_item =
            |id: &'static str,
             icon: Icon,
             label: &'static str,
             tooltip_text: Option<String>,
             active: bool,
             on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>| {
                let hover_bg = palette.hover;
                let hover_fg = palette.text_primary;
                let resolved_tooltip = if expanded {
                    tooltip_text
                } else {
                    Some(tooltip_text.unwrap_or_else(|| label.to_owned()))
                };
                let row_btn = h_flex()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(label)
                    .tab_stop(true)
                    .flex_1()
                    .min_w_0()
                    .h(row_h)
                    .items_center()
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .bg(if active {
                        palette.active_pill
                    } else {
                        transparent_black()
                    })
                    .text_color(if active {
                        palette.active_pill_fg
                    } else {
                        palette.text_secondary
                    })
                    .hover(move |st| {
                        if active {
                            st
                        } else {
                            st.bg(hover_bg).text_color(hover_fg)
                        }
                    })
                    .on_click(move |ev, window, cx| on_click(ev, window, cx))
                    .when_some(resolved_tooltip, |btn, tip| {
                        btn.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    .child(
                        div()
                            .w(px(RAIL_ICON_SLOT_WIDTH_PX))
                            .h(row_h)
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(active, |slot| slot.text_color(active_icon_fg))
                            .child(icon.size(px(16.0))),
                    )
                    .when(expanded, |btn| {
                        btn.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .pr(px(8.0))
                                .opacity(label_opacity)
                                .child(
                                    truncate_text(label)
                                        .text_size(palette.font_item())
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        }),
                                ),
                        )
                    });

                h_flex()
                    .relative()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(RAIL_ROW_INSET_X_PX))
                    .when(active, |tile| {
                        tile.child(
                            div()
                                .absolute()
                                .left_0()
                                .top((row_h - px(16.0)) / 2.0)
                                .h(px(16.0))
                                .w(px(3.0))
                                .rounded_r(palette.radius_indicator())
                                .bg(palette.accent),
                        )
                    })
                    .child(row_btn.test_support())
            };

        let toggle_id = if expanded {
            "rail-collapse-sidebar"
        } else {
            "rail-expand-sidebar"
        };
        let toggle_icon = if expanded {
            Icon::new(IconName::PanelLeftClose)
        } else {
            Icon::new(IconName::PanelLeftOpen)
        };
        let toggle_label = if expanded {
            tr(lang, "Collapse Sidebar", "收起侧边栏")
        } else {
            tr(lang, "Expand Sidebar", "展开侧边栏")
        };
        let target_mode = if expanded {
            SidebarMode::IconRail
        } else {
            SidebarMode::Expanded
        };

        let cloud_snapshot = crate::cloud_sync::CloudSyncRuntime::shared_or_detached(cx).snapshot();
        let cloud_enabled = cloud_snapshot.enabled_count > 0 && !self.workspace_ui_locked();
        let vault_enabled = self.workspace_lock_enabled();
        let utility_count = 1 + usize::from(vault_enabled) + usize::from(cloud_enabled);
        let fan = motion::animate_f32(
            "workspace-sidebar-footer-fan",
            if expanded { 1.0 } else { 0.0 },
            reduced,
            window,
            cx,
        );
        let gap = px(RAIL_ROW_GAP_PX);
        let utility_size = row_h;
        let expanded_content_w = px(expanded_w - 1.0 - 2.0 * RAIL_ROW_INSET_X_PX);
        let collapsed_x = (px(RAIL_ICON_SLOT_WIDTH_PX) - utility_size) / 2.0;
        let step = if utility_count > 1 {
            (expanded_content_w - utility_size) / (utility_count - 1) as f32
        } else {
            px(0.0)
        };
        let pitch = utility_size + gap;
        let utility_area_h =
            utility_size * utility_count as f32 + gap * utility_count.saturating_sub(1) as f32;
        let utility_position = |rank: usize| -> (Pixels, Pixels) {
            let t = footer_fan_progress(fan, rank, utility_count);
            let target_x = if utility_count > 1 {
                step * rank as f32
            } else {
                px(0.0)
            };
            let x = collapsed_x + (target_x - collapsed_x) * t;
            let bottom = pitch * rank as f32 * (1.0 - t);
            (px(RAIL_ROW_INSET_X_PX) + x, bottom)
        };

        let sync_label =
            crate::cloud_sync::sync_indicator_label(lang, &self.sync_status, &cloud_snapshot);
        let sync_tooltip = crate::cloud_sync::sync_indicator_tooltip(lang, &cloud_snapshot);
        let cloud_aria: SharedString =
            format!("{}: {}", tr(lang, "Cloud Sync", "云同步"), sync_label).into();
        let (cloud_icon, cloud_fg, cloud_hover_fg, cloud_badge) = match &self.sync_status {
            SyncStatus::Conflict(count) => (
                LucideIcon::CloudAlert,
                palette.warning_fg,
                palette.warning_fg,
                Some(*count),
            ),
            SyncStatus::Offline(_) => (
                LucideIcon::CloudAlert,
                palette.danger_fg,
                palette.danger_fg,
                None,
            ),
            SyncStatus::Synced => (
                LucideIcon::CloudCheck,
                palette.text_secondary,
                palette.text_primary,
                None,
            ),
            SyncStatus::Syncing => (
                LucideIcon::CloudSync,
                palette.text_secondary,
                palette.text_primary,
                None,
            ),
            SyncStatus::Disabled => (
                LucideIcon::Cloud,
                palette.text_muted,
                palette.text_primary,
                None,
            ),
        };

        let utility_button =
            |id: &'static str,
             icon: Icon,
             aria: SharedString,
             tooltip: SharedString,
             fg: Hsla,
             hover_fg: Hsla,
             badge: Option<usize>,
             (left, bottom): (Pixels, Pixels),
             on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>| {
                let hover_bg = palette.hover;
                let badge_bg = palette.warning_bg;
                let badge_fg = palette.warning_fg;
                h_flex()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(aria)
                    .tab_stop(true)
                    .absolute()
                    .left(left)
                    .bottom(bottom)
                    .w(utility_size)
                    .h(utility_size)
                    .items_center()
                    .justify_center()
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .text_color(fg)
                    .hover(move |st| st.bg(hover_bg).text_color(hover_fg))
                    .on_click(move |ev, window, cx| on_click(ev, window, cx))
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .child(icon.size(px(16.0)))
                    .when_some(badge, move |btn, count| {
                        btn.child(
                            div()
                                .absolute()
                                .top(px(4.0))
                                .right(px(4.0))
                                .min_w(px(14.0))
                                .h(px(14.0))
                                .px(px(3.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(badge_bg)
                                .text_color(badge_fg)
                                .text_size(px(9.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(count.to_string()),
                        )
                    })
                    .test_support()
            };

        let cloud_rank = 0usize;
        let vault_rank = if cloud_enabled { 1usize } else { 0usize };
        let toggle_rank = utility_count - 1;
        let vault_aria: SharedString = vault_label.to_owned().into();
        let vault_tip: SharedString = vault_tooltip.into();
        let toggle_aria: SharedString = toggle_label.into();
        let footer = v_flex()
            .flex_shrink_0()
            .w_full()
            .gap(gap)
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(utility_area_h)
                    .flex_shrink_0()
                    .when(cloud_enabled, |area| {
                        let (left, bottom) = utility_position(cloud_rank);
                        area.child(utility_button(
                            "rail-cloud-sync",
                            Icon::new(cloud_icon),
                            cloud_aria,
                            sync_tooltip,
                            cloud_fg,
                            cloud_hover_fg,
                            cloud_badge,
                            (left, bottom),
                            Box::new(cx.listener(|this, _, window, cx| {
                                this.open_settings_tab(SettingsSection::Cloud, window, cx);
                            })),
                        ))
                    })
                    .when(vault_enabled, |area| {
                        let (left, bottom) = utility_position(vault_rank);
                        area.child(utility_button(
                            "rail-vault",
                            Icon::new(if vault_status == VaultStatus::Unlocked {
                                LucideIcon::LockKeyholeOpen
                            } else {
                                LucideIcon::LockKeyhole
                            }),
                            vault_aria,
                            vault_tip,
                            palette.text_secondary,
                            palette.text_primary,
                            None,
                            (left, bottom),
                            Box::new(cx.listener(|this, _, window, cx| {
                                this.open_vault_modal(window, cx);
                            })),
                        ))
                    })
                    .child({
                        let (left, bottom) = utility_position(toggle_rank);
                        utility_button(
                            toggle_id,
                            toggle_icon,
                            toggle_aria.clone(),
                            toggle_aria,
                            palette.text_secondary,
                            palette.text_primary,
                            None,
                            (left, bottom),
                            Box::new(cx.listener(move |this, _, _, cx| {
                                let _ = this.settings_store.update(|s| {
                                    s.sidebar_mode = target_mode;
                                });
                                cx.notify();
                            })),
                        )
                    }),
            )
            .child(nav_item(
                "rail-settings",
                Icon::new(IconName::Settings),
                settings_label,
                Some(settings_tooltip),
                settings_active,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.open_settings_tab(SettingsSection::General, window, cx);
                })),
            ));

        v_flex()
            .id(if expanded {
                "motty-sidebar-expanded"
            } else {
                "motty-icon-rail"
            })
            .w(px(animated_w))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .py(px(8.0))
            .gap(px(4.0))
            .bg(palette.title_bar)
            .border_r_1()
            .border_color(palette.border_hairline)
            .child(nav_item(
                "rail-hosts",
                Icon::new(LucideIcon::Server),
                tr(lang, "Hosts", "主机"),
                None,
                hosts_active,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.focus_hosts_home(window, cx);
                })),
            ))
            .child(nav_item(
                "rail-recent",
                Icon::new(LucideIcon::Clock),
                tr(lang, "Recent", "最近连接"),
                None,
                recent_active,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.show_recent_connections(window, cx);
                })),
            ))
            .child(nav_item(
                "rail-files",
                Icon::new(IconName::FolderOpen),
                WorkspaceTool::Files.label(lang),
                None,
                self.file_workspace_visible(),
                Box::new(cx.listener(|this, _, window, cx| {
                    this.run_workspace_tool(WorkspaceTool::Files, window, cx);
                })),
            ))
            .child(nav_item(
                "rail-snippets",
                Icon::new(LucideIcon::Code),
                WorkspaceTool::Snippets.label(lang),
                None,
                self.snippets.library,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.run_workspace_tool(WorkspaceTool::Snippets, window, cx);
                })),
            ))
            .child(nav_item(
                "rail-notes",
                Icon::new(IconName::FileText),
                WorkspaceTool::Notes.label(lang),
                None,
                self.notes.library,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.run_workspace_tool(WorkspaceTool::Notes, window, cx);
                })),
            ))
            .child(div().h(px(8.0)).flex_shrink_0())
            .child(nav_item(
                "rail-new-tab",
                Icon::new(IconName::Plus),
                tr(lang, "New Terminal", "新建本地终端"),
                Some(new_tab_tooltip),
                false,
                Box::new(cx.listener(|this, _, window, cx| {
                    this.spawn_local_pty_tab(None, window, cx);
                })),
            ))
            .child(div().flex_1().min_h(px(8.0)))
            .child(footer)
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};
    use parking_lot::RwLock;
    use pipit_core::cloud::{CloudDestination, CloudProvider};
    use pipit_core::{SessionRegistry, SettingsStore, SidebarMode};
    use pipit_vault::VaultService;

    use crate::cloud_sync::CloudSyncRuntime;
    use crate::shell::AppShell;
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn sidebar_toggle_renders_above_vault_and_settings_in_footer(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.sidebar_mode = SidebarMode::IconRail;
                settings.reduce_motion = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, _) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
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
                            vault,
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
            window.render_frame(cx);
            let expand_top = window.find("rail-expand-sidebar").bounds().top();
            let vault_top = window.find("rail-vault").bounds().top();
            let settings_top = window.find("rail-settings").bounds().top();
            assert!(expand_top < vault_top);
            assert!(vault_top < settings_top);

            window.click("rail-expand-sidebar", cx);
        })
        .unwrap();

        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let collapse = window.find("rail-collapse-sidebar").bounds();
            let vault = window.find("rail-vault").bounds();
            let settings = window.find("rail-settings").bounds();
            assert_eq!(collapse.top(), vault.top());
            assert!(vault.left() < collapse.left());
            assert_eq!(collapse.size.width, px(38.0));
            assert_eq!(collapse.size.height, px(38.0));
            assert_eq!(vault.size.width, px(38.0));
            assert_eq!(vault.size.height, px(38.0));
            assert!(collapse.bottom() < settings.top());
            window.remove_window();
        })
        .unwrap();
    }

    #[test]
    fn footer_fan_progress_staggers_bottom_to_top() {
        assert_eq!(super::footer_fan_progress(0.0, 0, 3), 0.0);
        assert_eq!(super::footer_fan_progress(0.0, 2, 3), 0.0);
        assert_eq!(super::footer_fan_progress(1.0, 0, 3), 1.0);
        assert_eq!(super::footer_fan_progress(1.0, 2, 3), 1.0);
        let bottom = super::footer_fan_progress(0.5, 0, 3);
        let middle = super::footer_fan_progress(0.5, 1, 3);
        let top = super::footer_fan_progress(0.5, 2, 3);
        assert!(bottom > middle);
        assert!(middle > top);
        assert_eq!(super::footer_fan_progress(0.5, 0, 1), 0.5);
    }

    #[gpui_kit::test]
    fn cloud_sync_entry_tracks_sync_and_workspace_lock_state(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.sidebar_mode = SidebarMode::IconRail;
                settings.reduce_motion = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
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
                            vault,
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
            window.render_frame(cx);
            assert!(window.try_find("rail-cloud-sync").is_none());
        })
        .unwrap();

        let shared = cx.update(|cx| CloudSyncRuntime::shared_or_detached(cx));
        let destination = CloudDestination::for_provider(CloudProvider::WebDav);
        shared.activate_destination(&destination);
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let expand = window.find("rail-expand-sidebar").bounds();
            let vault = window.find("rail-vault").bounds();
            let cloud = window.find("rail-cloud-sync").bounds();
            let settings = window.find("rail-settings").bounds();
            assert!(expand.top() < vault.top());
            assert!(vault.top() < cloud.top());
            assert!(cloud.top() < settings.top());
            window.click("rail-expand-sidebar", cx);
        })
        .unwrap();

        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let cloud = window.find("rail-cloud-sync").bounds();
            let vault = window.find("rail-vault").bounds();
            let collapse = window.find("rail-collapse-sidebar").bounds();
            let settings = window.find("rail-settings").bounds();
            assert_eq!(cloud.top(), vault.top());
            assert_eq!(vault.top(), collapse.top());
            assert!(cloud.left() < vault.left());
            assert!(vault.left() < collapse.left());
            let gap_left = vault.left() - cloud.right();
            let gap_right = collapse.left() - vault.right();
            assert!((gap_left - gap_right).abs() < px(0.5));
            assert_eq!(cloud.size.width, px(38.0));
            assert_eq!(cloud.size.height, px(38.0));
            assert_eq!(vault.size.width, px(38.0));
            assert_eq!(collapse.size.width, px(38.0));
            assert!(collapse.bottom() < settings.top());
        })
        .unwrap();

        shell.update(cx, |shell, cx| {
            shell.vault_lock_screen = true;
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("rail-cloud-sync").is_none());
            assert!(window.find("rail-vault").visible());
        })
        .unwrap();

        shell.update(cx, |shell, cx| {
            shell.vault_lock_screen = false;
            cx.notify();
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("rail-cloud-sync").visible());
            window.click("rail-cloud-sync", cx);
            window.render_frame(cx);
            assert!(window.find("top-tab-settings").visible());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn recent_is_independent_below_hosts_and_settings_opens_as_tab(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.sidebar_mode = SidebarMode::Expanded;
                settings.reduce_motion = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, _) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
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
                            vault,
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
            window.render_frame(cx);
            let hosts_top = window.find("rail-hosts").bounds().top();
            let recent_top = window.find("rail-recent").bounds().top();
            let files_top = window.find("rail-files").bounds().top();
            assert!(hosts_top < recent_top);
            assert!(recent_top < files_top);
            assert!(window.try_find("home-src-recent").is_none());

            // Click independent Recent Connections nav item
            window.click("rail-recent", cx);
            window.render_frame(cx);
            assert!(window.find("recent-page").visible());
            assert!(window.try_find("home-gallery-scroll").is_none());
            assert!(window.try_find("home-src-all").is_none());

            // Switch back to Hosts
            window.click("rail-hosts", cx);
            window.render_frame(cx);
            assert!(window.find("home-gallery-scroll").visible());
            assert!(window.try_find("recent-page").is_none());

            // Open Settings as an embedded tab (no second window)
            window.click("rail-settings", cx);
            window.render_frame(cx);
            assert_eq!(cx.windows().len(), 1);
            assert!(window.find("top-tab-settings").visible());
            assert!(window.find("pipit-settings-window").visible());

            // Switching to Hosts keeps the Settings tab open in the tab bar
            window.click("rail-hosts", cx);
            window.render_frame(cx);
            assert!(window.find("home-gallery-scroll").visible());
            assert!(window.find("top-tab-settings").visible());

            // Click the Settings tab to return to Settings, then close it
            window.click("top-tab-settings", cx);
            window.render_frame(cx);
            assert!(window.find("pipit-settings-window").visible());

            window.click("top-tab-close-settings", cx);
            window.render_frame(cx);
            assert!(window.try_find("top-tab-settings").is_none());
            assert!(window.try_find("pipit-settings-window").is_none());
            assert!(window.find("home-gallery-scroll").visible());

            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn vault_entry_is_hidden_when_workspace_lock_is_disabled(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.sidebar_mode = SidebarMode::IconRail;
                settings.reduce_motion = true;
                settings.vault_security.workspace_lock_enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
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
                            vault,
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
            window.render_frame(cx);
            assert!(window.try_find("rail-vault").is_none());
            assert!(window.find("rail-settings").visible());
            assert!(shell.read(cx).workspace_ui_unlocked());
            assert!(window.try_find("home-vault-form").is_none());
            assert!(window.try_find("rail-vault").is_none());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn disabling_workspace_lock_live_keeps_vault_open_and_hides_entry(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.sidebar_mode = SidebarMode::IconRail;
                settings.reduce_motion = true;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("test password").unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1200.), px(720.)), cx);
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
            window.render_frame(cx);
            assert!(window.find("rail-vault").visible());
            assert!(shell.read(cx).workspace_ui_unlocked());
        })
        .unwrap();

        settings
            .update(|settings| settings.vault_security.workspace_lock_enabled = false)
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).workspace_ui_unlocked());
            assert!(window.try_find("rail-vault").is_none());
            assert!(window.try_find("home-unlock-submit").is_none());
        })
        .unwrap();

        settings
            .update(|settings| settings.vault_security.workspace_lock_enabled = true)
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).workspace_ui_unlocked());
            assert!(window.find("rail-vault").visible());
            window.remove_window();
        })
        .unwrap();
    }
}
