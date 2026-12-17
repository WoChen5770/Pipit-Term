//! Unified Hosts and session title bar.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{IconName, Sizable, TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::design_tokens::TOP_TAB_BAR_HEIGHT_PX;
use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;

use super::drawers::RightRailTool;
use super::{ActiveWorkspaceView, AppShell};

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
            Self::Files => tr(lang, "File Transfer Window", "文件传输窗口"),
            Self::Search => tr(lang, "Search Terminal", "搜索终端"),
            Self::Snippets => tr(lang, "Snippets", "快捷片段"),
            Self::Theme => tr(lang, "Switch Light or Dark", "切换浅色或深色"),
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
            WorkspaceTool::Assistant => self.toggle_right_tool(Some(RightRailTool::Assistant), cx),
        }
    }

    pub(crate) fn render_titlebar(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let p = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let on_home = self.active_view == ActiveWorkspaceView::HostsHome;
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
        let command_jobs_active = self.is_right_tool_selected(RightRailTool::CommandJobs);
        let command_jobs_badge = if self.command_control.has_background_hosts() {
            Some((p.danger_dot, true))
        } else if self.command_control.has_pending_approvals() {
            Some((p.warning_dot, false))
        } else if self.command_control.has_running_jobs() {
            Some((p.info_dot, false))
        } else {
            None
        };
        TitleBar::new()
            .h(px(TOP_TAB_BAR_HEIGHT_PX))
            .bg(p.title_bar)
            .border_b_1()
            .border_color(p.border_hairline)
            .child(
                h_flex()
                    .flex_1()
                    .flex_basis(px(0.0))
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .gap(px(4.0))
                    .pr(px(10.0))
                    .child(
                        workspace_pill("tab-pinned-home", on_home, p)
                            .occlude()
                            .icon(IconName::LayoutDashboard)
                            .label(tr(lang, "Workbench", "工作台"))
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.focus_hosts_home(window, cx)
                                }),
                            ),
                    )
                    .child(self.render_horizontal_tabs(narrow, cx)),
            )
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .mr(px(6.0))
                    .child(
                        chrome_button("titlebar-command-jobs", p)
                            .occlude()
                            .icon(LucideIcon::ListTodo)
                            .when(command_jobs_active, |button| {
                                button.bg(p.bg_3).border_1().border_color(p.border_subtle)
                            })
                            .tooltip(RightRailTool::CommandJobs.tooltip(lang))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let closing =
                                    this.is_right_tool_selected(RightRailTool::CommandJobs);
                                this.toggle_right_tool(Some(RightRailTool::CommandJobs), cx);
                                if closing {
                                    this.restore_workspace_focus(window, cx);
                                }
                            })),
                    )
                    .when_some(command_jobs_badge, |el, (dot_color, pulse)| {
                        let pulse_bright = !pulse || reduced || self.mcp_host_pulse_on;
                        let dot_opacity = if pulse && !pulse_bright { 0.28 } else { 1.0 };
                        el.child(
                            div()
                                .id("titlebar-command-jobs-dot")
                                .absolute()
                                .top(px(2.0))
                                .right(px(2.0))
                                .size(px(8.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(pulse && pulse_bright, |dot| dot.bg(dot_color.opacity(0.22)))
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(dot_color)
                                        .opacity(dot_opacity),
                                )
                                .test_support(),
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

fn workspace_pill(id: &'static str, active: bool, p: UiSemanticPalette) -> Button {
    chrome_button(id, p)
        .w_auto()
        .max_w(px(110.0))
        .px(px(9.0))
        .when(active, |button| {
            button.bg(p.bg_3).border_1().border_color(p.border_subtle)
        })
}
