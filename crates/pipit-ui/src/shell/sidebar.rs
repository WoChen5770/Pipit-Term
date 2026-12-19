use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SidebarMode, VaultStatus};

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
// Matches collapsed rail content width: ICON_RAIL_WIDTH_PX (56) - 1px right border - 2 * 8px inset.
const RAIL_ICON_SLOT_WIDTH_PX: f32 = ICON_RAIL_WIDTH_PX - 1.0 - 2.0 * RAIL_ROW_INSET_X_PX;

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
        let active_icon_fg = palette.accent_ink(palette.sidebar.blend(palette.active_pill));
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
        let vault_tooltip = format!("{vault_label} ({})", shortcut_label("⌘⇧L", "Ctrl+Shift+L"));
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
            .bg(palette.sidebar)
            .border_r_1()
            .border_color(palette.border_hairline)
            .child(nav_item(
                "rail-hosts",
                Icon::new(IconName::LayoutDashboard),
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
            .child(rail_divider(&palette))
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
            .child(div().flex_1().min_h_0())
            .child(rail_divider(&palette))
            .child(
                v_flex()
                    .flex_shrink_0()
                    .w_full()
                    .gap(px(4.0))
                    .child(nav_item(
                        toggle_id,
                        toggle_icon,
                        toggle_label,
                        None,
                        false,
                        Box::new(cx.listener(move |this, _, _, cx| {
                            let _ = this.settings_store.update(|s| {
                                s.sidebar_mode = target_mode;
                            });
                            cx.notify();
                        })),
                    ))
                    .when(self.workspace_lock_enabled(), |footer| {
                        footer.child(nav_item(
                            "rail-vault",
                            Icon::new(if vault_status == VaultStatus::Unlocked {
                                LucideIcon::LockKeyholeOpen
                            } else {
                                LucideIcon::LockKeyhole
                            }),
                            vault_label,
                            Some(vault_tooltip),
                            false,
                            Box::new(cx.listener(|this, _, window, cx| {
                                this.open_vault_modal(window, cx);
                            })),
                        ))
                    })
                    .child(nav_item(
                        "rail-settings",
                        Icon::new(IconName::Settings),
                        settings_label,
                        Some(settings_tooltip),
                        settings_active,
                        Box::new(cx.listener(|this, _, window, cx| {
                            this.open_settings_tab(SettingsSection::General, window, cx);
                        })),
                    )),
            )
            .test_support()
    }
}

fn rail_divider(palette: &UiSemanticPalette) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(4.0))
        .child(div().w_full().h(px(1.0)).bg(palette.border_hairline))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};
    use parking_lot::RwLock;
    use pipit_core::{SessionRegistry, SettingsStore, SidebarMode};
    use pipit_vault::VaultService;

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
            let collapse_top = window.find("rail-collapse-sidebar").bounds().top();
            let vault_top = window.find("rail-vault").bounds().top();
            let settings_top = window.find("rail-settings").bounds().top();
            assert!(collapse_top < vault_top);
            assert!(vault_top < settings_top);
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
