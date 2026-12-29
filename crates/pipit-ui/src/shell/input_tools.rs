use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    LineEnding, SessionId, SessionKind, SessionMetadata, SessionState, SnippetSendAction,
    SnippetSendPlan, VaultStatus, is_multiline,
};
use pipit_terminal::TerminalSession;

use crate::design_tokens::{MODAL_WIDTH_LG_PX, MODAL_WIDTH_MD_PX, SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{inset_group_card, inset_group_divider, modal_header_title, modal_shell};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

/// Tracks in-flight terminal snippet expansions and line-by-line snippet deliveries.
pub(crate) struct CommandBar {
    pub(super) terminal_expansion: Option<pipit_terminal_gpui::SnippetExpansionRequest>,
    pub(super) invalid_expansion: bool,
    pub(super) snippet_lines: Option<SnippetLineOperation>,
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
        let footer = h_flex()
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
                            .on_click(
                                cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("sync-group-apply")
                            .small()
                            .primary()
                            .disabled(selected < 2)
                            .label(tr(lang, "Start Sync", "开始同步"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.apply_sync_group(window, cx)),
                            ),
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
        let text = record.render(&[]);
        if !is_multiline(&text) {
            return;
        }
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
                    && record.send_line_by_line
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
        if self.workspace_ui_locked() {
            return;
        }
        if !self.terminal_expansion_valid(&request) {
            return;
        }
        let record = self
            .snippet_index
            .read()
            .get_by_id(request.snippet_id)
            .cloned();
        let Some(record) = record else { return };
        let missing = record
            .parameters()
            .iter()
            .any(|(_, default)| default.is_none());
        if !self.can_leave_snippet_draft(window, cx) {
            return;
        }
        self.command_bar.terminal_expansion = Some(request);
        self.command_bar.invalid_expansion = false;
        self.enter_snippets_library(cx);
        self.select_snippet_record(record, window, cx);
        if !missing {
            self.fill_selected_snippet(window, cx);
        } else {
            self.focus_snippet_parameter(window, cx);
        }
        cx.notify();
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
        if missing_source || locked {
            self.command_bar = CommandBar::new(window, cx);
        }
        if let Some(request) = &self.command_bar.terminal_expansion
            && !self.terminal_expansion_valid(request)
        {
            self.command_bar.terminal_expansion = None;
            self.command_bar.invalid_expansion = true;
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
}
