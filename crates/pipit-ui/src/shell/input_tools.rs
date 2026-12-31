use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    LineEnding, SecretText, SessionId, SessionKind, SessionMetadata, SessionState, SnippetRecord,
    SnippetSendAction, SnippetSendPlan, VaultStatus, is_multiline,
};
use pipit_terminal::TerminalSession;
use pipit_ui_controls::Button;

use crate::design_tokens::{MODAL_WIDTH_LG_PX, MODAL_WIDTH_MD_PX, SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{inset_group_card, inset_group_divider, modal_header_title, modal_shell};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, ActiveWorkspaceView, AppShell};

/// Tracks in-flight terminal snippet expansions, the in-terminal popover, and line-by-line deliveries.
pub(crate) struct CommandBar {
    pub(super) terminal_expansion: Option<pipit_terminal_gpui::SnippetExpansionRequest>,
    pub(super) invalid_expansion: bool,
    pub(super) snippet_popover: Option<TerminalSnippetPopover>,
    pub(super) snippet_lines: Option<SnippetLineOperation>,
}

pub(super) struct TerminalSnippetPopover {
    pub(super) request: pipit_terminal_gpui::SnippetExpansionRequest,
    pub(super) record: SnippetRecord,
    /// `(name, default_value, input_state)` in order of first appearance.
    pub(super) variables: Vec<(String, Option<String>, Entity<InputState>)>,
    pub(super) send_line_by_line: bool,
    pub(super) error: Option<String>,
    pub(super) focus_handle: FocusHandle,
    _events: Vec<Subscription>,
    _tab_interceptor: Subscription,
}

pub(super) struct SnippetLineOperation {
    id: uuid::Uuid,
    session: SessionId,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for SnippetLineOperation {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl CommandBar {
    pub fn new(_window: &mut Window, _cx: &mut Context<AppShell>) -> Self {
        Self {
            terminal_expansion: None,
            invalid_expansion: false,
            snippet_popover: None,
            snippet_lines: None,
        }
    }
}

fn normalize_terminal_command(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .to_owned()
}

impl AppShell {
    /// Fill text directly into the target (or active) terminal input prompt without pressing Enter.
    pub(super) fn fill_terminal_input(
        &mut self,
        session: Option<SessionId>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.write_terminal_command(session, text, false, window, cx)
    }

    /// Execute a command directly inside the target (or active) terminal PTY.
    pub(super) fn run_in_terminal(
        &mut self,
        session: Option<SessionId>,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.write_terminal_command(session, command, true, window, cx)
    }

    fn write_terminal_command(
        &mut self,
        session: Option<SessionId>,
        raw: &str,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let lang = self.lang();
        let command = normalize_terminal_command(raw);
        if command.trim().is_empty() {
            return false;
        }
        let Some(sid) = session.or(self.active_session) else {
            self.toast_message = Some(
                tr(
                    lang,
                    "Open or select a connected terminal first.",
                    "请先打开或选择一个已连接的终端。",
                )
                .into(),
            );
            cx.notify();
            return false;
        };
        let Some(runtime) = self
            .registry
            .get(sid)
            .filter(|h| {
                h.kind() == SessionKind::Terminal && h.metadata().state == SessionState::Running
            })
            .and_then(|h| h.runtime_as::<TerminalSession>())
        else {
            self.toast_message = Some(
                tr(
                    lang,
                    "The target terminal is not connected.",
                    "目标终端未连接。",
                )
                .into(),
            );
            cx.notify();
            return false;
        };

        let modes = runtime.engine().modes();
        let payload = if execute {
            if command.contains('\n') {
                if modes.bracketed_paste {
                    let mut bytes = pipit_terminal::encode_paste(&command, modes);
                    bytes.push(b'\r');
                    bytes
                } else {
                    let mut bytes = command.replace('\n', "\r").into_bytes();
                    bytes.push(b'\r');
                    bytes
                }
            } else {
                let mut bytes = command.into_bytes();
                bytes.push(b'\r');
                bytes
            }
        } else {
            pipit_terminal::encode_paste(&command, modes)
        };

        if let Err(err) = runtime.write_input(&payload) {
            self.toast_message = Some(format!(
                "{}: {err}",
                tr(lang, "Failed to write to terminal", "写入终端失败")
            ));
            cx.notify();
            return false;
        }

        self.select_session_tab(sid, window, cx);
        self.restore_workspace_focus(window, cx);
        true
    }

    fn sync_eligible(&self) -> Vec<SessionMetadata> {
        self.registry
            .list()
            .into_iter()
            .filter(|meta| {
                meta.kind == SessionKind::Terminal && meta.state == SessionState::Running
            })
            .collect()
    }

    pub(super) fn show_sync_group(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        let members = {
            let current = self.broadcast_targets.read();
            if current.is_empty() {
                self.paused_sync_group.clone()
            } else {
                current.clone()
            }
        };
        self.active_context_menu = None;
        self.active_modal = Some(ActiveModal::SyncGroup { members });
        cx.notify();
    }

    fn apply_sync_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ActiveModal::SyncGroup { members }) = self.active_modal.as_ref() else {
            return;
        };
        let eligible: HashSet<_> = self
            .sync_eligible()
            .into_iter()
            .map(|meta| meta.id)
            .collect();
        let selected: HashSet<_> = members.intersection(&eligible).copied().collect();
        if selected.len() >= 2 {
            *self.broadcast_targets.write() = selected;
            self.paused_sync_group.clear();
            self.dismiss_modal(window, cx);
            self.sync_broadcast_borders(cx);
        }
    }

    pub(super) fn toggle_sync_pause(&mut self, cx: &mut Context<Self>) {
        let eligible: HashSet<_> = self
            .sync_eligible()
            .into_iter()
            .map(|meta| meta.id)
            .collect();
        let mut current = self.broadcast_targets.write();
        if current.is_empty() {
            self.paused_sync_group.retain(|id| eligible.contains(id));
            if self.paused_sync_group.len() >= 2 {
                *current = std::mem::take(&mut self.paused_sync_group);
            } else {
                self.paused_sync_group.clear();
            }
        } else {
            self.paused_sync_group = std::mem::take(&mut *current);
        }
        drop(current);
        self.sync_broadcast_borders(cx);
    }

    pub(super) fn remove_sync_member(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        let mut active = self.broadcast_targets.write();
        let removed = active.remove(&session_id) | self.paused_sync_group.remove(&session_id);
        if !removed {
            return;
        }
        if active.len() < 2 {
            active.clear();
        }
        if self.paused_sync_group.len() < 2 {
            self.paused_sync_group.clear();
        }
        drop(active);
        self.sync_broadcast_borders(cx);
    }

    pub(super) fn render_sync_group(
        &self,
        members: &HashSet<SessionId>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let sessions = self.sync_eligible();
        let ids: HashSet<_> = sessions.iter().map(|meta| meta.id).collect();
        let selected = ids.intersection(members).count();
        let all_selected = !ids.is_empty() && selected == ids.len();
        let header = h_flex()
            .gap(px(SPACE_2))
            .justify_between()
            .items_center()
            .w_full()
            .child(modal_header_title(
                tr(lang, "Sync Input Group", "同步输入组"),
                &palette,
            ))
            .child(
                Button::new("sync-group-select-all")
                    .small()
                    .outline()
                    .label(if all_selected {
                        tr(lang, "Clear", "清空")
                    } else {
                        tr(lang, "Select All", "全选")
                    })
                    .disabled(ids.is_empty())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ActiveModal::SyncGroup { members }) = this.active_modal.as_mut()
                        {
                            if all_selected {
                                members.clear();
                            } else {
                                *members = ids.clone();
                            }
                            cx.notify();
                        }
                    })),
            );
        let session_count = sessions.len();
        let hover_bg = palette.hover;
        let active_bg = palette.active_pill;
        let body = v_flex()
            .w_full()
            .gap(px(SPACE_2))
            .when(session_count < 2, |body| {
                body.child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Open two terminal panes to sync their input.",
                            "打开两个终端窗格后即可同步输入。",
                        )),
                )
            })
            .when(session_count > 0, |body| {
                let mut card = inset_group_card(&palette);
                for (idx, session) in sessions.into_iter().enumerate() {
                    if idx > 0 {
                        card = card.child(inset_group_divider(&palette));
                    }
                    let id = session.id;
                    let checked = members.contains(&id);
                    let title = session.display_title().to_owned();
                    let destination = session
                        .destination
                        .as_ref()
                        .map(|target| target.address.clone())
                        .unwrap_or_default();
                    card = card.child(
                        h_flex()
                            .id(SharedString::from(format!("sync-group-{id}")))
                            .w_full()
                            .min_w_0()
                            .min_h(palette.style.row_height(38.0, 32.0))
                            .px(px(SPACE_3))
                            .py(px(SPACE_2))
                            .gap(px(SPACE_2))
                            .items_center()
                            .cursor_pointer()
                            .bg(if checked {
                                active_bg
                            } else {
                                transparent_black()
                            })
                            .hover(move |style| {
                                if checked {
                                    style.bg(active_bg)
                                } else {
                                    style.bg(hover_bg)
                                }
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(ActiveModal::SyncGroup { members }) =
                                    this.active_modal.as_mut()
                                {
                                    if !members.remove(&id) {
                                        members.insert(id);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                Checkbox::new(SharedString::from(format!("sync-group-check-{id}")))
                                    .checked(checked)
                                    .small()
                                    .flex_shrink_0(),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .truncate()
                                            .text_size(palette.font_item())
                                            .font_weight(if checked {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(palette.text_primary)
                                            .child(title),
                                    )
                                    .when(!destination.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .truncate()
                                                .font_family(crate::actions::ui_mono_font())
                                                .text_size(palette.font_caption())
                                                .text_color(palette.text_muted)
                                                .child(destination),
                                        )
                                    }),
                            ),
                    );
                }
                body.child(card)
            });
        let has_existing_group =
            !self.broadcast_targets.read().is_empty() || !self.paused_sync_group.is_empty();
        let footer =
            h_flex()
                .w_full()
                .gap(px(SPACE_2))
                .items_center()
                .justify_between()
                .child(div().when(has_existing_group, |left| {
                    left.child(
                        Button::new("sync-group-end")
                            .small()
                            .danger()
                            .label(tr(lang, "End Group", "结束同步"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.broadcast_targets.write().clear();
                                this.paused_sync_group.clear();
                                this.dismiss_modal(window, cx);
                                this.sync_broadcast_borders(cx);
                            })),
                    )
                }))
                .child(
                    h_flex()
                        .gap(px(SPACE_2))
                        .items_center()
                        .child(
                            Button::new("sync-group-cancel")
                                .small()
                                .ghost()
                                .label(tr(lang, "Cancel", "取消"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dismiss_modal(window, cx)
                                })),
                        )
                        .child(
                            Button::new("sync-group-apply")
                                .small()
                                .primary()
                                .disabled(selected < 2)
                                .label(tr(lang, "Start Sync", "开始同步"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_sync_group(window, cx)
                                })),
                        ),
                );
        modal_shell(
            "sync-group-scroll",
            px(MODAL_WIDTH_MD_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    pub(super) fn terminal_expansion_valid(
        &self,
        request: &pipit_terminal_gpui::SnippetExpansionRequest,
    ) -> bool {
        let Some(runtime) = request.runtime.upgrade() else {
            return false;
        };
        if !self
            .registry
            .get(request.session_id)
            .and_then(|handle| handle.runtime_as::<TerminalSession>())
            .is_some_and(|current| Arc::ptr_eq(&current, &runtime))
        {
            return false;
        }
        let index = self.snippet_index.read();
        if index.version() != request.index_version {
            return false;
        }
        let Some(_trigger) = request.context.text.get(request.range.clone()) else {
            return false;
        };
        if !index.get_by_id(request.snippet_id).is_some_and(|s| {
            s.meta.id == request.snippet_id && s.meta.revision == request.snippet_revision
        }) {
            return false;
        }
        if request.connection_attempt.is_some_and(|attempt| {
            self.activity.current_attempt(request.session_id) != Some(attempt)
        }) {
            return false;
        }
        self.registry
            .get(request.session_id)
            .filter(|h| h.metadata().state == SessionState::Running)
            .and_then(|h| h.runtime_as::<TerminalSession>())
            .and_then(|s| s.editable_input_context())
            .as_ref()
            == Some(&request.context)
    }

    pub(super) fn cancel_snippet_expansion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_bar.terminal_expansion = None;
        self.command_bar.invalid_expansion = false;
        self.snippets.library = false;
        self.focus_workspace(window, cx);
        cx.notify();
    }

    pub(super) fn request_snippet_lines_confirmation(
        &mut self,
        request: pipit_terminal_gpui::SnippetExpansionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_ui_unlocked()
            || self.active_session != Some(request.session_id)
            || !self.terminal_expansion_valid(&request)
        {
            return;
        }
        let Some(record) = self
            .snippet_index
            .read()
            .get_by_id(request.snippet_id)
            .cloned()
            .filter(|record| record.send_line_by_line)
        else {
            return;
        };
        let expanded = record.render(&[]);
        if !is_multiline(&expanded) {
            return;
        }
        let mut text = request.context.text.clone();
        text.replace_range(request.range.clone(), &expanded);
        self.active_modal = Some(ActiveModal::SnippetLinesConfirm {
            request: Some(request),
            text: pipit_core::SecretText::new(text),
            draft_targets: Vec::new(),
            draft_source: None,
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn render_snippet_lines_confirmation(
        &self,
        request: Option<&pipit_terminal_gpui::SnippetExpansionRequest>,
        text: &pipit_core::SecretText,
        draft_targets: &[(SessionId, std::sync::Weak<TerminalSession>)],
        draft_source: Option<(uuid::Uuid, u64)>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let unlocked = self.vault.status() == VaultStatus::Unlocked;
        let count = SnippetSendPlan::new(
            if unlocked { text.expose() } else { "" },
            SnippetSendAction::SendLines,
            LineEnding::Enter,
        )
        .items
        .len();
        let targets: Vec<_> = if let Some(request) = request {
            vec![request.session_id]
        } else {
            draft_targets.iter().map(|(id, _)| *id).collect()
        };
        let target = targets
            .into_iter()
            .filter_map(|id| self.registry.get(id))
            .map(|handle| handle.metadata().title)
            .collect::<Vec<_>>()
            .join(", ");
        let header = modal_header_title(
            if lang.is_zh() {
                format!("确认逐行发送（{count} 行）")
            } else {
                format!("Confirm line-by-line send ({count} lines)")
            },
            &palette,
        );
        let preview = if unlocked {
            text.expose().replace("\r\n", "\n").replace('\r', "\n")
        } else {
            String::new()
        };
        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_1))
                    .items_center()
                    .text_size(palette.font_item())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(palette.text_muted)
                            .child(tr(lang, "Terminal:", "终端：")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(target),
                    ),
            )
            .child(
                div()
                    .text_size(palette.font_body())
                    .line_height(palette.style.line_height(19.0))
                    .text_color(palette.text_secondary)
                    .child(tr(
                        lang,
                        if request.is_some() {
                            "This replaces the current input and submits each command separately."
                        } else {
                            "Each command will be submitted separately to this terminal."
                        },
                        if request.is_some() {
                            "将替换当前输入，并逐行提交以下命令。"
                        } else {
                            "将向以上终端逐行提交以下命令。"
                        },
                    )),
            )
            .when(!unlocked, |col| {
                col.child(
                    div()
                        .w_full()
                        .px(px(SPACE_3))
                        .py(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .bg(palette.warning_bg)
                        .border_1()
                        .border_color(palette.warning_fg.opacity(0.35))
                        .text_size(palette.font_item())
                        .text_color(palette.warning_fg)
                        .child(tr(
                            lang,
                            "Unlock the workspace first to preview and send this snippet.",
                            "请先解锁工作台，再预览并逐行发送此快捷片段。",
                        )),
                )
            })
            .when(unlocked, |col| {
                col.child(
                    div()
                        .id("snippet-lines-preview")
                        .w_full()
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .overflow_x_scroll()
                        .p(px(SPACE_3))
                        .rounded(palette.radius_control())
                        .bg(palette.canvas)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .font_family(crate::actions::ui_mono_font())
                        .text_size(palette.font_caption())
                        .line_height(palette.style.line_height(17.5))
                        .text_color(palette.text_primary)
                        .child(preview)
                        .smooth_y_scroll("snippet-lines-preview"),
                )
            });
        let selected = request.cloned();
        let selected_text = text.clone();
        let selected_targets = draft_targets.to_vec();
        let footer = h_flex()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("snippet-lines-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("snippet-lines-confirm")
                    .primary()
                    .small()
                    .disabled(!unlocked)
                    .label(tr(lang, "Confirm and send", "逐行发送"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        if let Some(request) = &selected {
                            shell.send_confirmed_snippet_lines(
                                request.clone(),
                                selected_text.clone(),
                                window,
                                cx,
                            )
                        } else {
                            shell.send_confirmed_library_lines(
                                &selected_text,
                                &selected_targets,
                                draft_source,
                                window,
                                cx,
                            )
                        }
                    })),
            );
        modal_shell(
            "snippet-lines-confirmation",
            px(MODAL_WIDTH_LG_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .id("snippet-lines-dialog")
        .test_support()
        .into_any_element()
    }

    pub(super) fn cancel_snippet_lines(&mut self, session: SessionId) {
        if let Some(operation) = self
            .command_bar
            .snippet_lines
            .as_ref()
            .filter(|operation| operation.session == session)
        {
            operation.cancel.store(true, Ordering::Release);
        }
    }

    fn send_confirmed_snippet_lines(
        &mut self,
        request: pipit_terminal_gpui::SnippetExpansionRequest,
        text: pipit_core::SecretText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.vault.list_snippets().ok().and_then(|records| {
            records.into_iter().find(|record| {
                record.meta.id == request.snippet_id
                    && record.meta.revision == request.snippet_revision
            })
        });
        if !self.workspace_ui_unlocked()
            || self.active_session != Some(request.session_id)
            || !self.terminal_expansion_valid(&request)
            || current.is_none()
        {
            self.dismiss_modal(window, cx);
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "The input or snippet changed. Select it again.",
                    "输入或片段已变化，请重新选择。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self.command_bar.snippet_lines.is_some() {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "A command send is already in progress.",
                    "已有命令正在发送。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if text
            .expose()
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t'))
        {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "The snippet contains unsupported control characters.",
                    "片段含不支持的控制字符。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let Some(runtime) = request.runtime.upgrade() else {
            return;
        };
        if text.expose().contains('\t') && !runtime.engine().modes().bracketed_paste {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "This Shell cannot safely paste tabs. The input was preserved.",
                    "此 Shell 未启用粘贴保护，已保留原输入。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if let Err(error) = runtime.clear_shell_input(&request.context) {
            self.toast_message = Some(error.to_string());
            cx.notify();
            return;
        }
        self.spawn_line_by_line_send(
            request.session_id,
            runtime,
            text,
            Some((request.snippet_id, request.snippet_revision)),
            window,
            cx,
        );
    }

    fn send_confirmed_library_lines(
        &mut self,
        text: &pipit_core::SecretText,
        targets: &[(SessionId, std::sync::Weak<TerminalSession>)],
        source: Option<(uuid::Uuid, u64)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((sid, expected)) = targets.first() else {
            self.dismiss_modal(window, cx);
            return;
        };
        let current = self
            .registry
            .get(*sid)
            .filter(|handle| handle.metadata().state == SessionState::Running)
            .and_then(|handle| handle.runtime_as::<TerminalSession>());
        let valid = self.workspace_ui_unlocked()
            && expected
                .upgrade()
                .zip(current.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(&a, b));
        if !valid {
            self.dismiss_modal(window, cx);
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "The target session changed. Confirm the send again.",
                    "目标会话已变化，请重新确认发送。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if let Some(runtime) = current {
            self.spawn_line_by_line_send(*sid, runtime, text.clone(), source, window, cx);
        }
    }

    fn spawn_line_by_line_send(
        &mut self,
        session_id: SessionId,
        runtime: Arc<TerminalSession>,
        text: pipit_core::SecretText,
        source: Option<(uuid::Uuid, u64)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plan = SnippetSendPlan::new(
            text.expose(),
            SnippetSendAction::SendLines,
            LineEnding::Enter,
        );
        let total = plan.items.len();
        let id = uuid::Uuid::new_v4();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let registry = self.registry.clone();
        let vault = self.vault.clone();
        let vault_epoch = vault.read_epoch();
        let observed_epoch = vault_epoch.load(Ordering::Acquire);
        let store = self.local_history.clone();
        let vault_id = vault.local_history_vault_id().unwrap_or_default();
        let delay = Duration::from_millis(self.settings.paste_line_delay_ms.max(1));
        let (results, receiver) = async_channel::bounded::<(usize, Option<String>)>(1);
        let task = cx.spawn(async move |shell, cx| {
            if let Ok((submitted, error)) = receiver.recv().await {
                let _ = shell.update(cx, |shell, cx| {
                    if !shell
                        .command_bar
                        .snippet_lines
                        .as_ref()
                        .is_some_and(|operation| operation.id == id)
                    {
                        return;
                    }
                    shell.command_bar.snippet_lines = None;
                    shell.toast_message = Some(if let Some(error) = error {
                        format!(
                            "{} {submitted}/{total} · {error}",
                            tr(shell.lang(), "Line send stopped", "逐行发送已停止")
                        )
                    } else {
                        format!(
                            "{} {submitted}/{total}",
                            tr(shell.lang(), "Lines submitted", "已逐行发送")
                        )
                    });
                    cx.notify();
                });
            }
        });
        self.command_bar.snippet_lines = Some(SnippetLineOperation {
            id,
            session: session_id,
            cancel,
            _task: task,
        });
        let lang = self.lang();
        self.tokio_handle.spawn(async move {
            let mut submitted = 0;
            let mut error = None;
            for item in &plan.items {
                if worker_cancel.load(Ordering::Acquire) {
                    error = Some(tr(lang, "Canceled", "已取消").into());
                    break;
                }
                if vault.status() != VaultStatus::Unlocked
                    || vault_epoch.load(Ordering::Acquire) != observed_epoch
                {
                    error = Some(
                        tr(
                            lang,
                            "Workspace unlock status changed",
                            "工作台解锁状态已变化",
                        )
                        .into(),
                    );
                    break;
                }
                if let Some((snippet_id, snippet_revision)) = source
                    && !vault.list_snippets().ok().is_some_and(|records| {
                        records.iter().any(|record| {
                            record.meta.id == snippet_id && record.meta.revision == snippet_revision
                        })
                    })
                {
                    error = Some(tr(lang, "Snippet changed", "快捷片段已变化").into());
                    break;
                }
                if !registry
                    .get(session_id)
                    .filter(|handle| handle.metadata().state == SessionState::Running)
                    .and_then(|handle| handle.runtime_as::<TerminalSession>())
                    .is_some_and(|current| Arc::ptr_eq(&current, &runtime))
                {
                    error = Some(tr(lang, "Connection changed", "连接状态已变化").into());
                    break;
                }
                let line = item.strip_suffix('\r').unwrap_or(item);
                let modes = runtime.engine().modes();
                if line.contains('\t') && !modes.bracketed_paste {
                    error = Some(
                        tr(
                            lang,
                            "Bracketed paste is unavailable",
                            "当前终端不支持安全粘贴",
                        )
                        .into(),
                    );
                    break;
                }
                let mut payload = pipit_terminal::encode_paste(line, modes);
                payload.push(b'\r');
                if let Err(failure) = runtime.write_input(&payload) {
                    error = Some(failure.to_string());
                    break;
                }
                if submitted == 0
                    && let Some((snippet_id, _)) = source
                {
                    store.use_snippet(vault_id, snippet_id, pipit_core::now_ms().max(0) as u64);
                }
                submitted += 1;
                tokio::time::sleep(delay).await;
            }
            let _ = results.send((submitted, error)).await;
        });
        self.dismiss_modal(window, cx);
        cx.notify();
    }

    pub(super) fn stage_terminal_snippet(
        &mut self,
        request: pipit_terminal_gpui::SnippetExpansionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() || !self.terminal_expansion_valid(&request) {
            return;
        }
        let Some(record) = self
            .snippet_index
            .read()
            .get_by_id(request.snippet_id)
            .cloned()
        else {
            return;
        };
        let mut variables = Vec::new();
        let mut events = Vec::new();
        for (name, default) in record.parameters() {
            let initial = default.clone().unwrap_or_default();
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
            events.push(cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(popover) = this.command_bar.snippet_popover.as_mut() {
                            popover.error = None;
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. }
                        if input.focus_handle(cx).is_focused(window)
                            && !input.read(cx).is_composing() =>
                    {
                        this.submit_snippet_popover(window, cx);
                    }
                    _ => {}
                },
            ));
            variables.push((name, default, input));
        }

        let initial_focus = variables
            .iter()
            .find(|(_, default, input)| default.is_none() && input.read(cx).value().is_empty())
            .or_else(|| variables.first())
            .map(|(_, _, input)| input.focus_handle(cx));
        let focus_handle = cx.focus_handle();
        let focus_target = initial_focus.unwrap_or_else(|| focus_handle.clone());

        let shell_weak = cx.entity().downgrade();
        let tab_interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "tab"
                && !event.keystroke.modifiers.control
                && !event.keystroke.modifiers.alt
                && !event.keystroke.modifiers.platform
            {
                let _ = shell_weak.update(cx, |shell, cx| {
                    if shell.handle_snippet_popover_tab(event.keystroke.modifiers.shift, window, cx)
                    {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                });
            }
        });

        let send_line_by_line = is_multiline(&record.body) && record.send_line_by_line;
        self.command_bar.terminal_expansion = None;
        self.command_bar.invalid_expansion = false;
        self.command_bar.snippet_popover = Some(TerminalSnippetPopover {
            request,
            record,
            variables,
            send_line_by_line,
            error: None,
            focus_handle,
            _events: events,
            _tab_interceptor: tab_interceptor,
        });
        window.focus(&focus_target, cx);
        cx.notify();
    }

    pub(super) fn close_snippet_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_bar.snippet_popover.take().is_some() {
            self.focus_workspace(window, cx);
            cx.notify();
        }
    }

    fn visible_snippet_popover(&self) -> Option<&TerminalSnippetPopover> {
        let popover = self.command_bar.snippet_popover.as_ref()?;
        (self.workspace_ui_unlocked()
            && self.active_modal.is_none()
            && !self.snippets.library
            && !self.notes.library
            && self.active_session == Some(popover.request.session_id)
            && self.active_view == ActiveWorkspaceView::Session(popover.request.session_id))
        .then_some(popover)
    }

    fn handle_snippet_popover_tab(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(popover) = self
            .visible_snippet_popover()
            .filter(|popover| popover.focus_handle.contains_focused(window, cx))
        else {
            return false;
        };
        if popover.variables.is_empty() {
            return true;
        }
        let len = popover.variables.len();
        let current = popover
            .variables
            .iter()
            .position(|(_, _, input)| input.focus_handle(cx).is_focused(window));
        let next = match current {
            Some(idx) if reverse => (idx + len - 1) % len,
            Some(idx) => (idx + 1) % len,
            None if reverse => len - 1,
            None => 0,
        };
        let target = popover.variables[next].2.focus_handle(cx);
        window.focus(&target, cx);
        true
    }

    pub(super) fn handle_snippet_popover_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(popover) = self
            .visible_snippet_popover()
            .filter(|popover| popover.focus_handle.contains_focused(window, cx))
        else {
            return false;
        };
        let mods = ev.keystroke.modifiers;
        let plain = !mods.shift && !mods.alt && !mods.control && !mods.platform;
        if plain && ev.keystroke.key == "escape" {
            self.close_snippet_popover(window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return true;
        }
        if ev.keystroke.key == "tab" && !mods.alt && !mods.control && !mods.platform {
            // `tab_interceptor` handles cycling before Root focus navigation; stop bubbling here
            // so the same keystroke never cycles twice or leaks into the terminal.
            cx.stop_propagation();
            window.prevent_default();
            return true;
        }
        if plain && ev.keystroke.key == "enter" {
            let composing = popover
                .variables
                .iter()
                .any(|(_, _, input)| input.read(cx).is_composing());
            if !composing {
                self.submit_snippet_popover(window, cx);
                cx.stop_propagation();
                window.prevent_default();
                return true;
            }
        }
        false
    }

    fn popover_values_and_missing(
        popover: &TerminalSnippetPopover,
        cx: &App,
    ) -> (Vec<(String, String)>, Option<FocusHandle>) {
        let mut values = Vec::with_capacity(popover.variables.len());
        let mut first_missing = None;
        for (name, default, input) in &popover.variables {
            let value = input.read(cx).value().to_string();
            if default.is_none() && value.trim().is_empty() && first_missing.is_none() {
                first_missing = Some(input.focus_handle(cx));
            }
            values.push((name.clone(), value));
        }
        (values, first_missing)
    }

    pub(super) fn copy_snippet_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visible_snippet_popover().is_none() {
            return;
        }
        let lang = self.lang();
        let Some((expanded, missing)) = self.command_bar.snippet_popover.as_ref().map(|popover| {
            let (values, missing) = Self::popover_values_and_missing(popover, cx);
            (popover.record.render(&values), missing)
        }) else {
            return;
        };
        if let Some(focus) = missing {
            if let Some(popover) = self.command_bar.snippet_popover.as_mut() {
                popover.error = Some(
                    tr(
                        lang,
                        "Fill in the required parameters first.",
                        "请先填写必需的参数。",
                    )
                    .into(),
                );
            }
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(expanded));
        self.toast_message = Some(tr(lang, "Copied to clipboard.", "已复制到剪贴板。").into());
        cx.notify();
    }

    pub(super) fn submit_snippet_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visible_snippet_popover().is_none() {
            return;
        }
        let lang = self.lang();
        let Some((request, record, send_line_by_line, values, missing)) =
            self.command_bar.snippet_popover.as_ref().map(|popover| {
                let (values, missing) = Self::popover_values_and_missing(popover, cx);
                (
                    popover.request.clone(),
                    popover.record.clone(),
                    popover.send_line_by_line,
                    values,
                    missing,
                )
            })
        else {
            return;
        };

        if let Some(focus) = missing {
            if let Some(popover) = self.command_bar.snippet_popover.as_mut() {
                popover.error = Some(
                    tr(
                        lang,
                        "Fill in the required parameters first.",
                        "请先填写必需的参数。",
                    )
                    .into(),
                );
            }
            window.focus(&focus, cx);
            cx.notify();
            return;
        }

        if !self.terminal_expansion_valid(&request) {
            if let Some(popover) = self.command_bar.snippet_popover.as_mut() {
                popover.error = Some(
                    tr(
                        lang,
                        "The source input changed. Cancel and take the snippet again.",
                        "源会话输入已变化，请取消后重新取用片段。",
                    )
                    .into(),
                );
            }
            cx.notify();
            return;
        }

        let expanded = record.render(&values);
        let normalized = expanded.replace("\r\n", "\n").replace('\r', "\n");
        if normalized
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            if let Some(popover) = self.command_bar.snippet_popover.as_mut() {
                popover.error = Some(
                    tr(
                        lang,
                        "The snippet contains unsupported control characters.",
                        "片段含不支持的控制字符。",
                    )
                    .into(),
                );
            }
            cx.notify();
            return;
        }

        if is_multiline(&normalized) && send_line_by_line {
            let mut full = request.context.text.clone();
            full.replace_range(request.range.clone(), &normalized);
            self.command_bar.snippet_popover = None;
            self.active_modal = Some(ActiveModal::SnippetLinesConfirm {
                request: Some(request),
                text: SecretText::new(full),
                draft_targets: Vec::new(),
                draft_source: None,
            });
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        let Some(runtime) = request.runtime.upgrade() else {
            return;
        };
        if let Err(err) =
            runtime.replace_shell_token(&request.context, request.range.clone(), &normalized)
        {
            let message = if normalized.contains(['\n', '\t'])
                && !runtime.engine().modes().bracketed_paste
            {
                tr(
                    lang,
                    "This Shell does not support safe multiline paste. Enable line-by-line send or copy instead.",
                    "此 Shell 未启用安全粘贴，建议开启“逐行发送”或点击“复制”。",
                )
                .to_owned()
            } else {
                err.to_string()
            };
            if let Some(popover) = self.command_bar.snippet_popover.as_mut() {
                popover.error = Some(message);
            }
            cx.notify();
            return;
        }

        self.local_history.use_snippet(
            self.vault.local_history_vault_id().unwrap_or_default(),
            record.meta.id,
            pipit_core::now_ms().max(0) as u64,
        );
        self.command_bar.snippet_popover = None;
        self.focus_workspace(window, cx);
        cx.notify();
    }

    pub(super) fn render_terminal_snippet_popover(
        &self,
        viewport: Size<Pixels>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popover = self.visible_snippet_popover()?;

        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let values: Vec<_> = popover
            .variables
            .iter()
            .map(|(name, _, input)| (name.clone(), input.read(cx).value().to_string()))
            .collect();
        let preview = popover
            .record
            .render(&values)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let multiline = is_multiline(&preview);
        let supports_bp = popover
            .request
            .runtime
            .upgrade()
            .is_some_and(|session| session.engine().modes().bracketed_paste);
        let needs_bp_warning =
            preview.contains(['\n', '\t']) && !supports_bp && !popover.send_line_by_line;
        let trigger_label = popover.record.trigger.clone().unwrap_or_default();
        let shadow_color =
            Hsla::from(rgb(0x000000)).opacity(if palette.is_dark { 0.45 } else { 0.18 });
        let two_cols = popover.variables.len() >= 2 && viewport.width >= px(480.0);

        let header = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .items_center()
                    .when(!trigger_label.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(palette.radius_badge())
                                .bg(palette.accent_soft)
                                .border_1()
                                .border_color(palette.accent_line)
                                .font_family(crate::actions::ui_mono_font())
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(
                                    palette.accent_ink(palette.popover.blend(palette.accent_soft)),
                                )
                                .child(trigger_label),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(popover.record.name.clone()),
                    ),
            )
            .child(
                Button::new("terminal-snippet-popover-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(tr(lang, "Close (Esc)", "关闭（Esc）"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_snippet_popover(window, cx);
                    })),
            );

        let params_section = (!popover.variables.is_empty()).then(|| {
            let mut container = v_flex().w_full().gap(px(SPACE_2));
            let chunk_size = if two_cols { 2 } else { 1 };
            for pair in popover.variables.chunks(chunk_size) {
                let mut row = h_flex().w_full().min_w_0().gap(px(SPACE_2)).items_start();
                for (name, default, input) in pair {
                    let required = default.is_none();
                    row = row.child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.0))
                            .child(
                                h_flex()
                                    .gap(px(3.0))
                                    .items_center()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(crate::actions::ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_secondary)
                                            .child(name.clone()),
                                    )
                                    .when(required, |label| {
                                        label.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(palette.font_caption())
                                                .text_color(palette.danger_fg)
                                                .child("*"),
                                        )
                                    }),
                            )
                            .child(Input::new(input).small()),
                    );
                }
                if two_cols && pair.len() == 1 {
                    row = row.child(div().flex_1().min_w_0());
                }
                container = container.child(row);
            }
            container
        });

        let preview_box = div()
            .id("terminal-snippet-popover-preview")
            .w_full()
            .max_h(px(140.0))
            .overflow_y_scroll()
            .overflow_x_scroll()
            .px(px(SPACE_3))
            .py(px(SPACE_2))
            .rounded(palette.radius_control())
            .bg(palette.canvas)
            .border_1()
            .border_color(palette.border_subtle)
            .font_family(crate::actions::ui_mono_font())
            .text_size(palette.font_caption())
            .line_height(palette.style.line_height(17.5))
            .text_color(palette.text_primary)
            .child(preview)
            .smooth_y_scroll("terminal-snippet-popover-preview");

        let footer = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .items_center()
            .justify_between()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.font_micro())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Tab next · Enter insert · Esc cancel",
                        "Tab 切换 · Enter 填入 · Esc 取消",
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(SPACE_2))
                    .items_center()
                    .child(
                        Button::new("terminal-snippet-popover-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_snippet_popover(window, cx);
                            })),
                    )
                    .child(
                        Button::new("terminal-snippet-popover-copy")
                            .outline()
                            .small()
                            .label(tr(lang, "Copy", "复制"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.copy_snippet_popover(window, cx);
                            })),
                    )
                    .child(
                        Button::new("terminal-snippet-popover-submit")
                            .primary()
                            .small()
                            .label(if multiline && popover.send_line_by_line {
                                tr(lang, "Send lines", "逐行发送")
                            } else {
                                tr(lang, "Insert", "填入终端")
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_snippet_popover(window, cx);
                            })),
                    ),
            );

        let card = v_flex()
            .id("terminal-snippet-popover")
            .track_focus(&popover.focus_handle)
            .w_full()
            .max_w(px(540.0))
            .gap(px(SPACE_2))
            .p(px(SPACE_3))
            .rounded(palette.radius_card())
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(12.0), shadow_color).blur_radius(px(28.0)),
            ])
            .occlude()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .child(header)
            .when_some(params_section, |card, section| card.child(section))
            .child(preview_box)
            .when(multiline, |card| {
                let checked = popover.send_line_by_line;
                card.child(
                    h_flex()
                        .id("terminal-snippet-popover-line-by-line")
                        .gap(px(SPACE_2))
                        .items_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(popover) = this.command_bar.snippet_popover.as_mut() {
                                popover.send_line_by_line = !popover.send_line_by_line;
                                popover.error = None;
                                cx.notify();
                            }
                        }))
                        .child(
                            Checkbox::new("terminal-snippet-popover-line-check")
                                .checked(checked)
                                .small(),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_secondary)
                                .child(tr(lang, "Send line by line", "逐行发送")),
                        ),
                )
            })
            .when(needs_bp_warning, |card| {
                card.child(
                    div()
                        .w_full()
                        .px(px(SPACE_2))
                        .py(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(palette.warning_bg)
                        .border_1()
                        .border_color(palette.warning_fg.opacity(0.35))
                        .text_size(palette.font_caption())
                        .text_color(palette.warning_fg)
                        .child(tr(
                            lang,
                            "Bracketed paste is unavailable. Enable line-by-line send or copy instead.",
                            "当前终端未启用安全粘贴，建议开启“逐行发送”或点击“复制”。",
                        )),
                )
            })
            .when_some(popover.error.clone(), |card, error| {
                card.child(
                    div()
                        .id("terminal-snippet-popover-error")
                        .w_full()
                        .px(px(SPACE_2))
                        .py(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .border_1()
                        .border_color(palette.danger_fg.opacity(0.35))
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(error),
                )
            })
            .child(footer)
            .test_support();

        Some(
            div()
                .absolute()
                .bottom(px(44.0))
                .left_0()
                .right_0()
                .px(px(SPACE_3))
                .flex()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }

    pub(super) fn invalidate_library_drafts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locked = self.vault.status() != VaultStatus::Unlocked;
        let snippets = self.vault.list_snippets().unwrap_or_default();
        let notes = self.vault.list_notes().unwrap_or_default();
        let missing_source = self
            .command_bar
            .terminal_expansion
            .as_ref()
            .is_some_and(|r| !snippets.iter().any(|s| s.meta.id == r.snippet_id));
        let missing_popover_source = self
            .command_bar
            .snippet_popover
            .as_ref()
            .is_some_and(|p| !snippets.iter().any(|s| s.meta.id == p.request.snippet_id));
        if missing_source || missing_popover_source || locked {
            self.command_bar = CommandBar::new(window, cx);
        }
        if let Some(request) = &self.command_bar.terminal_expansion
            && !self.terminal_expansion_valid(request)
        {
            self.command_bar.terminal_expansion = None;
            self.command_bar.invalid_expansion = true;
        }
        if let Some(popover) = &self.command_bar.snippet_popover
            && !self.terminal_expansion_valid(&popover.request)
        {
            let message = tr(
                self.lang(),
                "The source input changed. Cancel and take the snippet again.",
                "源会话输入已变化，请取消后重新取用片段。",
            )
            .to_owned();
            if let Some(popover) = self.command_bar.snippet_popover.as_mut() {
                popover.error = Some(message);
            }
        }
        if !locked {
            if self
                .snippets
                .draft_id()
                .is_some_and(|id| !snippets.iter().any(|s| s.meta.id == id))
            {
                let open = self.snippets.library;
                let lang = self.lang();
                self.snippets = super::snippets::Snippets::new(lang, window, cx);
                self.snippets.library = open;
            }
            if self
                .notes
                .draft_id()
                .is_some_and(|id| !notes.iter().any(|n| n.meta.id == id))
            {
                let open = self.notes.library;
                let lang = self.lang();
                self.notes = super::notes::Notes::new(lang, window, cx);
                self.notes.library = open;
            }
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::AppShell;
    use crate::themes::ThemeRegistry;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext, Bounds, Entity, Focusable, TestAppContext, WindowBounds,
        WindowOptions, px, size,
    };
    use parking_lot::{Mutex, RwLock};
    use pipit_core::{
        CoreResult, SessionId, SessionRegistry, SettingsStore, SnippetRecord, TerminalSize,
        TerminalTransport, TransportOutput,
    };
    use pipit_terminal::TerminalSession;
    use pipit_vault::VaultService;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    #[derive(Default)]
    struct RecordingTransport {
        writes: Mutex<Vec<Vec<u8>>>,
        fail_after: AtomicUsize,
        closed: AtomicBool,
    }

    impl RecordingTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                fail_after: AtomicUsize::new(usize::MAX),
                ..Self::default()
            })
        }
    }

    impl TerminalTransport for RecordingTransport {
        fn write(&self, bytes: &[u8]) -> CoreResult<()> {
            let mut writes = self.writes.lock();
            if self.closed.load(Ordering::Acquire)
                || writes.len() >= self.fail_after.load(Ordering::Acquire)
            {
                return Err(pipit_core::CoreError::TransportClosed);
            }
            writes.push(bytes.to_vec());
            Ok(())
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
            None
        }
        fn close(&self) -> CoreResult<()> {
            self.closed.store(true, Ordering::Release);
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
    }

    fn fixture(
        cx: &mut TestAppContext,
        directory: &std::path::Path,
        runtime: &tokio::runtime::Runtime,
    ) -> (AnyWindowHandle, Entity<AppShell>, Arc<VaultService>) {
        cx.update(gpui_kit::init);
        let vault = Arc::new(VaultService::open(&directory.join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.join("settings.json")));
        settings
            .update(|s| {
                s.reduce_motion = true;
                s.paste_line_delay_ms = 12;
            })
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1260.), px(900.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            Arc::new(SessionRegistry::new()),
                            vault.clone(),
                            settings,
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
        (handle, shell, vault)
    }

    fn terminal(shell: &Entity<AppShell>, cx: &App, id: SessionId) -> Arc<TerminalSession> {
        shell
            .read(cx)
            .registry
            .get(id)
            .unwrap()
            .runtime_as::<TerminalSession>()
            .unwrap()
    }

    fn prompt(session: &TerminalSession) {
        session
            .engine()
            .feed_bytes(b"\r\x1b[2K\x1b]133;A\x07shell$ \x1b]133;B\x07");
    }

    fn stage_popover(
        shell: &Entity<AppShell>,
        id: SessionId,
        trigger: &str,
        window: &mut gpui_kit::Window,
        cx: &mut App,
    ) {
        shell.update(cx, |shell, cx| shell.select_session_tab(id, window, cx));
        let session = terminal(shell, cx, id);
        prompt(&session);
        let view = shell.read(cx).panels[&id]
            .read(cx)
            .terminal_view()
            .unwrap()
            .clone();
        window.focus(&view.focus_handle(cx), cx);
        window.render_frame(cx);
        window.input(trigger, cx);
        session.engine().feed_bytes(trigger.as_bytes());
        window.render_frame(cx);
        shell.update(cx, |shell, cx| {
            let index = shell.snippet_index.read();
            let record = index.get(trigger).unwrap().clone();
            let index_version = index.version();
            drop(index);
            let request = pipit_terminal_gpui::SnippetExpansionRequest {
                session_id: id,
                context: session.editable_input_context().unwrap(),
                range: 0..trigger.len(),
                snippet_id: record.meta.id,
                snippet_revision: record.meta.revision,
                index_version,
                connection_attempt: None,
                runtime: Arc::downgrade(&session),
            };
            assert!(shell.terminal_expansion_valid(&request));
            shell.stage_terminal_snippet(request, window, cx);
        });
        window.render_frame(cx);
        assert!(window.find("terminal-snippet-popover").visible());
    }

    #[gpui_kit::test]
    fn snippet_popover_navigation_releases_keyboard(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell, vault) = fixture(cx, directory.path(), &runtime);
        let mut record = SnippetRecord::new("Backup", "cp {{file:app}} {{file:app}}.bak");
        record.trigger = Some("dup".into());
        vault.save_snippet(record).unwrap();
        let transport = RecordingTransport::new();
        cx.update_window(handle, |_, window, cx| {
            let (source, other) = shell.update(cx, |shell, cx| {
                shell.refresh_snippet_index();
                shell.mount_terminal_transport(
                    "Source".into(),
                    None,
                    None,
                    transport.clone(),
                    TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                let source = shell.active_session.unwrap();
                shell.mount_terminal_transport(
                    "Other".into(),
                    None,
                    None,
                    RecordingTransport::new(),
                    TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                let other = shell.active_session.unwrap();
                shell.open_settings_tab(crate::SettingsSection::General, window, cx);
                (source, other)
            });
            for destination in [
                "hosts",
                "recent",
                "settings",
                "settings-tab",
                "notes",
                "snippets",
                "session",
            ] {
                stage_popover(&shell, source, "dup", window, cx);
                if destination == "settings-tab" {
                    window.click("top-tab-settings", cx);
                } else {
                    shell.update(cx, |shell, cx| match destination {
                        "hosts" => shell.focus_hosts_home(window, cx),
                        "recent" => shell.show_recent_connections(window, cx),
                        "settings" => {
                            shell.open_settings_tab(crate::SettingsSection::General, window, cx)
                        }
                        "notes" => shell.show_notes_library(cx),
                        "snippets" => shell.show_snippets_library(cx),
                        "session" => shell.select_session_tab(other, window, cx),
                        _ => unreachable!(),
                    });
                }
                window.render_frame(cx);
                assert!(
                    shell.read(cx).command_bar.snippet_popover.is_none(),
                    "{destination}"
                );
                assert!(window.try_find("terminal-snippet-popover").is_none());
                let before = transport.writes.lock().len();
                window.press("tab", cx);
                window.press("enter", cx);
                assert_eq!(transport.writes.lock().len(), before, "{destination}");
            }
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn snippet_popover_keys_require_visible_focused_source(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell, vault) = fixture(cx, directory.path(), &runtime);
        let mut record = SnippetRecord::new("Backup", "cp {{file:app}} {{file:app}}.bak");
        record.trigger = Some("dup".into());
        vault.save_snippet(record).unwrap();
        let transport = RecordingTransport::new();
        cx.update_window(handle, |_, window, cx| {
            let source = shell.update(cx, |shell, cx| {
                shell.refresh_snippet_index();
                shell.mount_terminal_transport(
                    "Source".into(),
                    None,
                    None,
                    transport.clone(),
                    TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                shell.active_session.unwrap()
            });
            stage_popover(&shell, source, "dup", window, cx);
            let workspace_focus = shell.read(cx).focus_handle.clone();
            window.focus(&workspace_focus, cx);
            shell.update(cx, |shell, cx| {
                assert!(!shell.handle_snippet_popover_tab(false, window, cx));
            });
            let before = transport.writes.lock().len();
            window.press("enter", cx);
            assert_eq!(transport.writes.lock().len(), before);
            assert!(shell.read(cx).command_bar.snippet_popover.is_some());

            let input_focus = shell
                .read(cx)
                .command_bar
                .snippet_popover
                .as_ref()
                .unwrap()
                .variables[0]
                .2
                .focus_handle(cx);
            window.focus(&input_focus, cx);
            shell.update(cx, |shell, cx| {
                // Exercise the visibility guard even if navigation leaves a stale request.
                shell.active_view = super::ActiveWorkspaceView::HostsHome;
                assert!(!shell.handle_snippet_popover_tab(false, window, cx));
                shell.submit_snippet_popover(window, cx);
            });
            window.press("enter", cx);
            assert_eq!(transport.writes.lock().len(), before);
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn line_by_line_expansion_preserves_surrounding_input(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell, vault) = fixture(cx, directory.path(), &runtime);
        let mut record = SnippetRecord::new("Lines", "echo first\necho second");
        record.trigger = Some("lines".into());
        record.send_line_by_line = true;
        vault.save_snippet(record).unwrap();
        let transport = RecordingTransport::new();
        let suffix = " && echo done";
        let source = cx
            .update_window(handle, |_, window, cx| {
                let source = shell.update(cx, |shell, cx| {
                    shell.refresh_snippet_index();
                    shell.mount_terminal_transport(
                        "Source".into(),
                        None,
                        None,
                        transport.clone(),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    shell.active_session.unwrap()
                });
                let session = terminal(&shell, cx, source);
                prompt(&session);
                let view = shell.read(cx).panels[&source]
                    .read(cx)
                    .terminal_view()
                    .unwrap()
                    .clone();
                window.focus(&view.focus_handle(cx), cx);
                window.render_frame(cx);
                window.input("sudo lines && echo done", cx);
                session.engine().feed_bytes(b"sudo lines && echo done");
                for _ in 0..suffix.len() {
                    window.press("left", cx);
                    session.engine().feed_bytes(b"\x1b[D");
                }
                let context = session.editable_input_context().unwrap();
                assert_eq!(context.text, "sudo lines && echo done");
                assert_eq!(context.cursor, "sudo lines".len());
                window.render_frame(cx);
                window.render_frame(cx);
                window.press("tab", cx);
                source
            })
            .unwrap();
        cx.run_until_parked();
        let mut expected = transport.writes.lock().clone();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            match &shell.read(cx).active_modal {
                Some(super::ActiveModal::SnippetLinesConfirm { text, .. }) => {
                    assert_eq!(text.expose(), "sudo echo first\necho second && echo done");
                }
                _ => panic!("line-by-line confirmation did not open"),
            }
            assert_eq!(*transport.writes.lock(), expected);
            window.click("snippet-lines-confirm", cx);
        })
        .unwrap();
        let mut clear = vec![0x7f; "sudo lines".len()];
        clear.extend_from_slice(&b"\x1b[3~".repeat(suffix.len()));
        expected.extend([
            clear,
            b"sudo echo first\r".to_vec(),
            b"echo second && echo done\r".to_vec(),
        ]);
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while transport.writes.lock().len() < expected.len() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            })
            .await
            .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(*transport.writes.lock(), expected);
        cx.update_window(handle, |_, window, cx| {
            assert_eq!(shell.read(cx).active_session, Some(source));
            assert!(shell.read(cx).command_bar.snippet_lines.is_none());
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn direct_terminal_fill_and_run_write_immediately_without_command_bar(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell, _vault) = fixture(cx, directory.path(), &runtime);
        let transport = RecordingTransport::new();
        let id = cx
            .update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.mount_terminal_transport(
                        "Direct".into(),
                        None,
                        None,
                        transport.clone(),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    shell.active_session.unwrap()
                })
            })
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                assert!(shell.fill_terminal_input(Some(id), "free -h\n", window, cx));
                assert!(shell.run_in_terminal(Some(id), "ps aux --sort=-%mem | head", window, cx));
            });
            let writes = transport.writes.lock();
            assert_eq!(writes.len(), 2);
            assert_eq!(writes[0], b"free -h");
            assert_eq!(writes[1], b"ps aux --sort=-%mem | head\r");
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn gpui_line_by_line_candidate_requires_confirmation_and_submits_lines(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell, vault) = fixture(cx, directory.path(), &runtime);
        let mut record = SnippetRecord::new("System info", "echo first\necho second");
        record.trigger = Some("sysinfo".into());
        record.send_line_by_line = true;
        vault.save_snippet(record).unwrap();
        let transport = RecordingTransport::new();
        let typed = b"sysinfo"
            .iter()
            .map(|byte| vec![*byte])
            .collect::<Vec<_>>();
        let id = cx
            .update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.refresh_snippet_index();
                    shell.mount_terminal_transport(
                        "Source".into(),
                        None,
                        None,
                        transport.clone(),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    shell.active_session.unwrap()
                })
            })
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            let session = terminal(&shell, cx, id);
            prompt(&session);
            let view = shell.read(cx).panels[&id]
                .read(cx)
                .terminal_view()
                .unwrap()
                .clone();
            window.focus(&view.focus_handle(cx), cx);
            window.render_frame(cx);
            window.input("sysinfo", cx);
            session.engine().feed_bytes(b"sysinfo");
            window.render_frame(cx);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("snippet-lines-dialog").visible());
            assert_eq!(*transport.writes.lock(), typed);
            window.click("snippet-lines-confirm", cx);
            assert!(shell.read(cx).active_modal.is_none());
        })
        .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while transport.writes.lock().len() < typed.len() + 3 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            })
            .await
            .unwrap();
        });
        cx.run_until_parked();
        let mut expected = typed;
        expected.extend([
            vec![0x7f; 7],
            b"echo first\r".to_vec(),
            b"echo second\r".to_vec(),
        ]);
        assert_eq!(*transport.writes.lock(), expected);
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn terminal_snippet_inline_cursor_and_in_terminal_popover_flow(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell, vault) = fixture(cx, directory.path(), &runtime);
        let make = |trigger: &str, name: &str, body: &str| {
            let mut record = SnippetRecord::new(name, body);
            record.trigger = Some(trigger.into());
            record
        };
        vault
            .save_snippet(make("gr", "Grep", "grep {{pat}} app.log"))
            .unwrap();
        vault
            .save_snippet(make("grd", "Grep default", "grep {{pat:error}} app.log"))
            .unwrap();
        vault
            .save_snippet(make("dup", "Backup", "cp {{file}} {{file}}.bak"))
            .unwrap();
        vault
            .save_snippet(make("scp2", "Copy", "scp {{src}} {{dst}}"))
            .unwrap();
        vault
            .save_snippet(make("nlm", "CD list", "cd {{dir}}\nls -la"))
            .unwrap();

        let transport = RecordingTransport::new();
        let id = cx
            .update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.refresh_snippet_index();
                    shell.mount_terminal_transport(
                        "Source".into(),
                        None,
                        None,
                        transport.clone(),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    shell.active_session.unwrap()
                })
            })
            .unwrap();

        let type_and_tab = |trigger: &str, bp: bool, cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                let session = terminal(&shell, cx, id);
                session.engine().feed_bytes(if bp {
                    b"\r\x1b[2K\x1b[?2004h\x1b]133;A\x07shell$ \x1b]133;B\x07"
                } else {
                    b"\r\x1b[2K\x1b[?2004l\x1b]133;A\x07shell$ \x1b]133;B\x07"
                });
                let view = shell.read(cx).panels[&id]
                    .read(cx)
                    .terminal_view()
                    .unwrap()
                    .clone();
                window.focus(&view.focus_handle(cx), cx);
                window.render_frame(cx);
                window.input(trigger, cx);
                session.engine().feed_bytes(trigger.as_bytes());
                window.render_frame(cx);
                window.press("tab", cx);
                window.render_frame(cx);
            })
            .unwrap();
        };

        // 1. Single-line 1 param -> inline empty + cursor left, no popover, stays in terminal
        type_and_tab("gr", false, cx);
        let mut expected = vec![0x7f; 2];
        expected.extend_from_slice(b"grep  app.log");
        expected.extend_from_slice(&b"\x1b[D".repeat(8));
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);
        cx.update_window(handle, |_, window, cx| {
            assert!(!shell.read(cx).snippets.library);
            assert!(shell.read(cx).command_bar.snippet_popover.is_none());
            assert!(window.try_find("terminal-snippet-popover").is_none());
        })
        .unwrap();

        // 2. Single-line 1 param with default (Option A) -> default inserted + cursor left
        type_and_tab("grd", false, cx);
        let mut expected = vec![0x7f; 3];
        expected.extend_from_slice(b"grep error app.log");
        expected.extend_from_slice(&b"\x1b[D".repeat(8));
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);
        cx.update_window(handle, |_, window, cx| {
            assert!(!shell.read(cx).snippets.library);
            assert!(window.try_find("terminal-snippet-popover").is_none());
        })
        .unwrap();

        // 3. Repeated placeholder -> in-terminal popover, live sync, Enter replaces trigger and restores focus
        type_and_tab("dup", true, cx);
        cx.update_window(handle, |_, window, cx| {
            assert!(!shell.read(cx).snippets.library);
            assert!(window.find("terminal-snippet-popover").visible());
            window.input("app.conf", cx);
            window.render_frame(cx);
            let popover = shell.read(cx).command_bar.snippet_popover.as_ref().unwrap();
            let val = popover.variables[0].2.read(cx).value().to_string();
            assert_eq!(
                popover.record.render(&[("file".into(), val)]),
                "cp app.conf app.conf.bak"
            );
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(
                shell.read(cx).command_bar.snippet_popover.is_none(),
                "popover stayed open: error={:?}, input_focused={:?}",
                shell
                    .read(cx)
                    .command_bar
                    .snippet_popover
                    .as_ref()
                    .and_then(|p| p.error.clone()),
                shell
                    .read(cx)
                    .command_bar
                    .snippet_popover
                    .as_ref()
                    .map(|p| p.variables[0].2.focus_handle(cx).is_focused(window)),
            );
            let view = shell.read(cx).panels[&id]
                .read(cx)
                .terminal_view()
                .unwrap()
                .clone();
            assert!(view.focus_handle(cx).is_focused(window));
        })
        .unwrap();
        let mut expected = vec![0x7f; 3];
        expected.extend_from_slice(b"\x1b[200~cp app.conf app.conf.bak\x1b[201~");
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);

        // 4. Two distinct params -> Tab cycles focus between inputs, Enter inserts both
        type_and_tab("scp2", true, cx);
        cx.update_window(handle, |_, window, cx| {
            assert!(!shell.read(cx).snippets.library);
            assert!(window.find("terminal-snippet-popover").visible());
            window.input("a.txt", cx);
            window.press("tab", cx);
            let popover = shell.read(cx).command_bar.snippet_popover.as_ref().unwrap();
            assert!(popover.variables[1].2.focus_handle(cx).is_focused(window));
            window.input("b.txt", cx);
            window.render_frame(cx);
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(
                shell.read(cx).command_bar.snippet_popover.is_none(),
                "popover stayed open: error={:?}, input_focused={:?}",
                shell
                    .read(cx)
                    .command_bar
                    .snippet_popover
                    .as_ref()
                    .and_then(|p| p.error.clone()),
                shell
                    .read(cx)
                    .command_bar
                    .snippet_popover
                    .as_ref()
                    .map(|p| p.variables[0].2.focus_handle(cx).is_focused(window)),
            );
        })
        .unwrap();
        let mut expected = vec![0x7f; 4];
        expected.extend_from_slice(b"\x1b[200~scp a.txt b.txt\x1b[201~");
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);

        // 5. Multiline non-last-line param -> Esc cancels popover and keeps original input
        type_and_tab("nlm", true, cx);
        let before = transport.writes.lock().len();
        cx.update_window(handle, |_, window, cx| {
            assert!(!shell.read(cx).snippets.library);
            assert!(window.find("terminal-snippet-popover").visible());
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).command_bar.snippet_popover.is_none());
            let view = shell.read(cx).panels[&id]
                .read(cx)
                .terminal_view()
                .unwrap()
                .clone();
            assert!(view.focus_handle(cx).is_focused(window));
        })
        .unwrap();
        assert_eq!(transport.writes.lock().len(), before);

        // 6. Locking vault immediately clears snippet popover
        type_and_tab("dup", true, cx);
        cx.update_window(handle, |_, window, cx| {
            assert!(shell.read(cx).command_bar.snippet_popover.is_some());
            vault.lock();
            shell.update(cx, |shell, cx| {
                shell.invalidate_library_drafts(window, cx);
            });
            window.render_frame(cx);
            assert!(shell.read(cx).command_bar.snippet_popover.is_none());
            assert!(window.try_find("terminal-snippet-popover").is_none());
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }
}
