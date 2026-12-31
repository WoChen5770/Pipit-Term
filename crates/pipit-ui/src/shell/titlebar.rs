//! Unified Hosts and session title bar.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Icon, Sizable, TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_ui_controls::Button;

use crate::design_tokens::TOP_TAB_BAR_HEIGHT_PX;
use crate::i18n::tr;
use crate::icon_assets::app_logo_image;
#[cfg(target_os = "macos")]
use crate::mac_window_controls::{self, WindowChromeState};
use crate::motion;
use crate::settings_window::{SettingsSection, UpdateNotice, UpdatePanel};
use crate::ui_theme::UiSemanticPalette;

use super::AppShell;
use super::McpRuntimeStatus;
use super::command_control::McpPanelTab;
use super::drawers::RightRailTool;

const BRAND_BUTTON_SIZE_PX: f32 = 30.0;
const BRAND_LOGO_SIZE_PX: f32 = 20.0;
const BRAND_LOGO_HOVER_SIZE_PX: f32 = 22.0;
const BRAND_LOGO_RIGHT_GAP_PX: f32 = 8.0;

#[derive(Clone, Copy)]
pub(super) enum WorkspaceTool {
    Files,
    Search,
    Snippets,
    Theme,
    SyncGroup,
    Notes,
    Android,
    Assistant,
}

impl WorkspaceTool {
    pub(super) const ALL: [Self; 8] = [
        Self::Assistant,
        Self::Files,
        Self::Snippets,
        Self::Theme,
        Self::Search,
        Self::SyncGroup,
        Self::Notes,
        Self::Android,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Files => "workspace-tool-files",
            Self::Search => "workspace-tool-search",
            Self::Snippets => "workspace-tool-snippets",
            Self::Theme => "workspace-tool-theme",
            Self::SyncGroup => "workspace-tool-sync",
            Self::Notes => "workspace-tool-notes",
            Self::Android => "workspace-tool-android",
            Self::Assistant => "workspace-tool-assistant",
        }
    }

    pub(super) fn label(self, lang: pipit_core::ResolvedLanguage) -> &'static str {
        match self {
            Self::Files => tr(lang, "Files", "文件传输"),
            Self::Search => tr(lang, "Search Terminal", "搜索终端"),
            Self::Snippets => tr(lang, "Snippets", "快捷片段"),
            Self::Theme => tr(lang, "Toggle Appearance", "切换浅色 / 深色"),
            Self::SyncGroup => tr(lang, "Sync Input Group", "同步输入组"),
            Self::Notes => tr(lang, "Notes Library", "笔记库"),
            Self::Android => tr(lang, "Android Devices", "Android 设备"),
            Self::Assistant => tr(lang, "AI Assistant", "AI 助手"),
        }
    }
}

impl AppShell {
    pub(super) fn workspace_tools(&self) -> impl Iterator<Item = WorkspaceTool> + '_ {
        WorkspaceTool::ALL.into_iter().filter(|tool| {
            !self.workspace_ui_locked()
                && (!matches!(tool, WorkspaceTool::Assistant)
                    || self.contextual_session().is_some())
        })
    }
    pub(super) fn run_workspace_tool(
        &mut self,
        action: WorkspaceTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        self.context_menu_selected = 0;
        self.restore_workspace_focus(window, cx);
        match action {
            WorkspaceTool::Files => self.open_remote_files(window, cx),
            WorkspaceTool::Search => {
                self.on_toggle_search(&crate::actions::ToggleSearch, window, cx)
            }
            WorkspaceTool::Snippets => self.show_snippets_library(cx),
            WorkspaceTool::Theme => self.toggle_appearance_mode(window, cx),
            WorkspaceTool::SyncGroup => self.show_sync_group(cx),
            WorkspaceTool::Notes => self.show_notes_library(cx),
            WorkspaceTool::Android => self.open_android(window, cx),
            WorkspaceTool::Assistant => {
                let closing = self.is_right_tool_selected(RightRailTool::Assistant);
                self.toggle_right_tool(Some(RightRailTool::Assistant), cx);
                if !closing {
                    self.focus_ai_prompt(window, cx);
                }
            }
        }
    }

    pub(crate) fn render_titlebar(
        &self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let reduced = motion::reduced_motion(self.settings.reduce_motion, cx);
        let logo_size = motion::animate_f32(
            "brand-logo-hover-size",
            if self.brand_logo_hovered {
                BRAND_LOGO_HOVER_SIZE_PX
            } else {
                BRAND_LOGO_SIZE_PX
            },
            reduced,
            window,
            cx,
        );
        let command_jobs_active = self.is_right_tool_selected(RightRailTool::CommandJobs);
        let pending_count = self.command_control.pending_count();
        let running_count = self.command_control.running_task_count();
        let has_active_ops = self.command_control.has_active_mcp_operations();
        let has_bg_hosts = self.command_control.has_background_hosts();
        let runtime_status = self.command_control.runtime_status();

        enum McpTriggerState {
            Pending {
                dot: Hsla,
                fg: Hsla,
                bg: Hsla,
                border: Hsla,
                label: String,
                pulse: bool,
            },
            Error {
                dot: Hsla,
                fg: Hsla,
                bg: Hsla,
                border: Hsla,
                label: String,
            },
            Active {
                dot: Hsla,
                fg: Hsla,
                bg: Hsla,
                border: Hsla,
                label: Option<String>,
                pulse: bool,
            },
            Ready,
            Inactive,
        }

        let mcp_trigger = if pending_count > 0 {
            let label = if lang.is_zh() {
                format!("{pending_count} 待审")
            } else {
                format!("{pending_count} pending")
            };
            McpTriggerState::Pending {
                dot: p.warning_dot,
                fg: p.warning_fg,
                bg: p.warning_bg,
                border: p
                    .warning_dot
                    .opacity(if command_jobs_active { 0.65 } else { 0.35 }),
                label,
                pulse: true,
            }
        } else if matches!(
            runtime_status,
            McpRuntimeStatus::PortInUse(_) | McpRuntimeStatus::Error(_)
        ) {
            let label = match runtime_status {
                McpRuntimeStatus::PortInUse(_) => tr(lang, "Port Busy", "端口占用").to_owned(),
                _ => tr(lang, "Error", "MCP 异常").to_owned(),
            };
            McpTriggerState::Error {
                dot: p.danger_dot,
                fg: p.danger_fg,
                bg: p.danger_bg,
                border: p
                    .danger_dot
                    .opacity(if command_jobs_active { 0.65 } else { 0.35 }),
                label,
            }
        } else if has_active_ops || has_bg_hosts {
            let pill_bg = p.accent_soft;
            let label = (running_count > 0).then(|| {
                if lang.is_zh() {
                    format!("{running_count} 运行中")
                } else {
                    format!("{running_count} running")
                }
            });
            McpTriggerState::Active {
                dot: p.info_dot,
                fg: p.accent_ink(p.title_bar.blend(pill_bg)),
                bg: pill_bg,
                border: p.accent_line,
                label,
                pulse: true,
            }
        } else if matches!(runtime_status, McpRuntimeStatus::Listening { .. }) {
            McpTriggerState::Ready
        } else {
            McpTriggerState::Inactive
        };

        let mcp_tooltip = RightRailTool::CommandJobs.tooltip(lang);
        let command_jobs_control: AnyElement = match mcp_trigger {
            McpTriggerState::Pending {
                dot,
                fg,
                bg,
                border,
                label,
                pulse,
            } if !narrow => {
                let pulse_bright = !pulse || reduced || self.mcp_host_pulse_on;
                let dot_opacity = if pulse && !pulse_bright { 0.45 } else { 1.0 };
                pill_button("titlebar-command-jobs", p)
                    .occlude()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_color(fg)
                    .accessibility_label(mcp_tooltip.clone())
                    .tooltip(mcp_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let closing = this.is_right_tool_selected(RightRailTool::CommandJobs);
                        if !closing && this.command_control.has_pending_approvals() {
                            this.command_control
                                .select_tab(Some(McpPanelTab::Approvals));
                        }
                        this.toggle_right_tool(Some(RightRailTool::CommandJobs), cx);
                        if closing {
                            this.restore_workspace_focus(window, cx);
                        }
                    }))
                    .child(
                        div()
                            .id("titlebar-command-jobs-dot")
                            .flex_shrink_0()
                            .size(px(8.0))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(pulse && pulse_bright, |d| d.bg(dot.opacity(0.28)))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(dot)
                                    .opacity(dot_opacity),
                            )
                            .test_support(),
                    )
                    .child(Icon::new(LucideIcon::Waypoints).xsmall().text_color(fg))
                    .child(
                        div()
                            .text_size(p.font_micro())
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .text_color(fg)
                            .child(label),
                    )
                    .into_any_element()
            }
            McpTriggerState::Error {
                dot,
                fg,
                bg,
                border,
                label,
            } if !narrow => pill_button("titlebar-command-jobs", p)
                .occlude()
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_color(fg)
                .accessibility_label(mcp_tooltip.clone())
                .tooltip(mcp_tooltip)
                .on_click(cx.listener(|this, _, window, cx| {
                    let closing = this.is_right_tool_selected(RightRailTool::CommandJobs);
                    this.toggle_right_tool(Some(RightRailTool::CommandJobs), cx);
                    if closing {
                        this.restore_workspace_focus(window, cx);
                    }
                }))
                .child(
                    div()
                        .id("titlebar-command-jobs-dot")
                        .flex_shrink_0()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(dot)
                        .test_support(),
                )
                .child(Icon::new(LucideIcon::Waypoints).xsmall().text_color(fg))
                .child(
                    div()
                        .text_size(p.font_micro())
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .text_color(fg)
                        .child(label),
                )
                .into_any_element(),
            McpTriggerState::Active {
                dot,
                fg,
                bg,
                border,
                label: Some(label),
                pulse,
            } if !narrow => {
                let pulse_bright = !pulse || reduced || self.mcp_host_pulse_on;
                let dot_opacity = if pulse && !pulse_bright { 0.45 } else { 1.0 };
                pill_button("titlebar-command-jobs", p)
                    .occlude()
                    .bg(bg)
                    .border_1()
                    .border_color(if command_jobs_active {
                        p.accent
                    } else {
                        border
                    })
                    .text_color(fg)
                    .accessibility_label(mcp_tooltip.clone())
                    .tooltip(mcp_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let closing = this.is_right_tool_selected(RightRailTool::CommandJobs);
                        this.toggle_right_tool(Some(RightRailTool::CommandJobs), cx);
                        if closing {
                            this.restore_workspace_focus(window, cx);
                        }
                    }))
                    .child(
                        div()
                            .id("titlebar-command-jobs-dot")
                            .flex_shrink_0()
                            .size(px(8.0))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(pulse && pulse_bright, |d| d.bg(dot.opacity(0.28)))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(dot)
                                    .opacity(dot_opacity),
                            )
                            .test_support(),
                    )
                    .child(Icon::new(LucideIcon::Waypoints).xsmall().text_color(fg))
                    .child(
                        div()
                            .text_size(p.font_micro())
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .text_color(fg)
                            .child(label),
                    )
                    .into_any_element()
            }
            state => {
                let (alert_dot, is_inactive) = match state {
                    McpTriggerState::Pending { dot, pulse, .. } => (Some((dot, pulse)), false),
                    McpTriggerState::Error { dot, .. } => (Some((dot, false)), false),
                    McpTriggerState::Active { dot, pulse, .. } => (Some((dot, pulse)), false),
                    McpTriggerState::Ready => (None, false),
                    McpTriggerState::Inactive => (None, true),
                };
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(
                        chrome_button("titlebar-command-jobs", p)
                            .occlude()
                            .icon(LucideIcon::Waypoints)
                            .border_1()
                            .border_color(if command_jobs_active {
                                p.border_subtle
                            } else {
                                Hsla::transparent_black()
                            })
                            .when(command_jobs_active, |button| {
                                button.bg(p.active_pill).text_color(p.active_pill_fg)
                            })
                            .when(is_inactive && !command_jobs_active, |button| {
                                button.text_color(p.text_muted).opacity(0.72)
                            })
                            .accessibility_label(mcp_tooltip.clone())
                            .tooltip(mcp_tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let closing =
                                    this.is_right_tool_selected(RightRailTool::CommandJobs);
                                if !closing && this.command_control.has_pending_approvals() {
                                    this.command_control
                                        .select_tab(Some(McpPanelTab::Approvals));
                                }
                                this.toggle_right_tool(Some(RightRailTool::CommandJobs), cx);
                                if closing {
                                    this.restore_workspace_focus(window, cx);
                                }
                            })),
                    )
                    .when_some(alert_dot, |el, (dot_color, pulse)| {
                        let pulse_bright = !pulse || reduced || self.mcp_host_pulse_on;
                        let dot_opacity = if pulse && !pulse_bright { 0.28 } else { 1.0 };
                        let cutout_color = if command_jobs_active {
                            p.active_pill
                        } else {
                            p.title_bar
                        };
                        el.child(
                            div()
                                .id("titlebar-command-jobs-dot")
                                .absolute()
                                .top(px(2.0))
                                .right(px(2.0))
                                .size(px(10.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(pulse && pulse_bright, |dot| dot.bg(dot_color.opacity(0.22)))
                                .child(
                                    div()
                                        .size(px(8.0))
                                        .rounded_full()
                                        .bg(dot_color)
                                        .border_1()
                                        .border_color(cutout_color)
                                        .opacity(dot_opacity),
                                )
                                .test_support(),
                        )
                    })
                    .into_any_element()
            }
        };
        let assistant_active = self.is_right_tool_selected(RightRailTool::Assistant);
        let assistant_busy = self.ai_panel.is_busy();
        let assistant_pending_approval = self.ai_panel.has_pending_approval();
        let assistant_available = !self.workspace_ui_locked();
        let update_notice = UpdatePanel::get(cx).and_then(|panel| panel.read(cx).titlebar_notice());
        #[cfg(target_os = "macos")]
        let chrome_state = WindowChromeState::current(window, p.is_dark);
        #[cfg(target_os = "macos")]
        let mac_controls = Some(
            mac_window_controls::render(lang, chrome_state, window, cx, |_, window, _| {
                window.remove_window()
            })
            .into_any_element(),
        );
        #[cfg(not(target_os = "macos"))]
        let mac_controls: Option<AnyElement> = None;
        TitleBar::new()
            .h(px(TOP_TAB_BAR_HEIGHT_PX))
            .bg(p.title_bar)
            .when(cfg!(target_os = "macos"), |bar| bar.pl(px(0.0)))
            .child(
                h_flex()
                    .flex_1()
                    .flex_basis(px(0.0))
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .gap(px(4.0))
                    .pr(px(12.0))
                    .when_some(mac_controls, |row, controls| row.child(controls))
                    .child(
                        div()
                            .id("brand-logo-hover-target")
                            .size(px(BRAND_BUTTON_SIZE_PX))
                            .mr(px(BRAND_LOGO_RIGHT_GAP_PX))
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                if this.brand_logo_hovered != *hovered {
                                    this.brand_logo_hovered = *hovered;
                                    cx.notify();
                                }
                            }))
                            .child(
                                brand_button("tab-pinned-home", p)
                                    .occlude()
                                    .child(
                                        img(app_logo_image())
                                            .size(px(logo_size))
                                            .object_fit(ObjectFit::Contain),
                                    )
                                    .accessibility_label(tr(lang, "Hosts", "主机"))
                                    .tooltip(tr(lang, "Hosts", "主机"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.focus_hosts_home(window, cx)
                                    })),
                            ),
                    )
                    .child(self.render_horizontal_tabs(narrow, window, cx)),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.0))
                    .mr(px(8.0))
                    .child(command_jobs_control)
                    .when(assistant_available, |row| {
                        row.child(
                            div()
                                .relative()
                                .flex_shrink_0()
                                .child(
                                    chrome_button("titlebar-ai-assistant", p)
                                        .occlude()
                                        .icon(LucideIcon::Sparkles)
                                        .border_1()
                                        .border_color(if assistant_active {
                                            p.border_subtle
                                        } else {
                                            Hsla::transparent_black()
                                        })
                                        .when(assistant_active, |button| {
                                            button.bg(p.active_pill).text_color(p.active_pill_fg)
                                        })
                                        .accessibility_label(RightRailTool::Assistant.tooltip(lang))
                                        .tooltip(RightRailTool::Assistant.tooltip(lang))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let closing = this
                                                .is_right_tool_selected(RightRailTool::Assistant);
                                            this.toggle_right_tool(
                                                Some(RightRailTool::Assistant),
                                                cx,
                                            );
                                            if closing {
                                                this.restore_workspace_focus(window, cx);
                                            } else {
                                                this.focus_ai_prompt(window, cx);
                                            }
                                        })),
                                )
                                .when(assistant_busy || assistant_pending_approval, |el| {
                                    el.child(
                                        div()
                                            .id("titlebar-ai-assistant-dot")
                                            .absolute()
                                            .top(px(2.0))
                                            .right(px(2.0))
                                            .size(px(10.0))
                                            .rounded_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                div()
                                                    .size(px(8.0))
                                                    .rounded_full()
                                                    .bg(if assistant_pending_approval {
                                                        p.warning_dot
                                                    } else {
                                                        p.info_dot
                                                    })
                                                    .border_1()
                                                    .border_color(p.title_bar),
                                            )
                                            .test_support(),
                                    )
                                }),
                        )
                    })
                    .when_some(update_notice, |row, notice| {
                        let ready = matches!(notice, UpdateNotice::Ready(_));
                        let color = if ready { p.success_fg } else { p.accent };
                        row.child(
                            chrome_button("titlebar-software-update", p)
                                .occlude()
                                .icon(if ready {
                                    LucideIcon::Check
                                } else {
                                    LucideIcon::Download
                                })
                                .text_color(color)
                                .bg(if ready { p.success_bg } else { p.accent_soft })
                                .when(!narrow, |button| {
                                    button.w_auto().px(px(8.0)).label(notice.label(lang))
                                })
                                .accessibility_label(notice.tooltip(lang))
                                .tooltip(notice.tooltip(lang))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings_tab(SettingsSection::About, window, cx);
                                })),
                        )
                    }),
            )
    }
}

fn chrome_button(id: &'static str, p: UiSemanticPalette) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .size(px(30.0))
        .flex_shrink_0()
        .p_0()
        .rounded(p.radius_control())
        .tab_stop(true)
}

fn pill_button(id: &'static str, p: UiSemanticPalette) -> Button {
    Button::new(id)
        .preserve_layout()
        .ghost()
        .xsmall()
        .h(px(28.0))
        .min_h(px(28.0))
        .max_h(px(28.0))
        .px(px(8.0))
        .gap(px(5.0))
        .flex_shrink_0()
        .rounded(p.radius_control())
        .tab_stop(true)
}

fn brand_button(id: &'static str, p: UiSemanticPalette) -> Button {
    Button::new(id)
        .preserve_layout()
        .ghost()
        .xsmall()
        .size(px(BRAND_BUTTON_SIZE_PX))
        .flex_shrink_0()
        .p_0()
        .rounded(p.radius_control())
        .tab_stop(true)
}
