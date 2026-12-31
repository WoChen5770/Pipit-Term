use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{Editor, EditorState, GutterStyle, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SessionId};
use pipit_transport::{
    LocalEditWatcher, MAX_EDIT_BYTES, RemoteEditPolicy, RemoteText, SftpEntry, SftpRevision,
    SftpService, TransferError,
};
use pipit_ui_controls::Button;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::editor_window::{EditorOpenRequest, EditorWindowManager, readonly_from_permissions};
use super::sftp_browser::{tabular_features, valid_component};
use super::{ActiveModal, AppShell, ShellAsyncMessage};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{StatusChip, modal_shell, small_input, status_chip, truncate_text};
use crate::ui_theme::UiSemanticPalette;

struct LocalDocument {
    _watcher: LocalEditWatcher,
    _directory: tempfile::TempDir,
    path: PathBuf,
}

pub(super) struct RemoteEditor {
    session: SessionId,
    remote: String,
    service: Arc<SftpService>,
    revision: Option<SftpRevision>,
    buffer: Option<Entity<EditorState>>,
    external: Option<LocalDocument>,
    copy_name: Entity<InputState>,
    busy: bool,
    pending: bool,
    conflict: bool,
    status: Option<String>,
    status_is_error: bool,
    /// Cached line count for the read-only gutter (`EditorState` exposes no text accessor).
    line_count: usize,
    cancel: CancellationToken,
}

impl Drop for RemoteEditor {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(crate) enum EditorEvent {
    Opened {
        id: Uuid,
        result: Result<RemoteText, TransferError>,
    },
    Modified(Uuid),
    Saved {
        id: Uuid,
        destination: String,
        result: Result<(SftpRevision, Option<String>), TransferError>,
    },
}

#[derive(Clone, Copy)]
enum Save {
    Check,
    Overwrite,
    Copy,
}

impl AppShell {
    pub(super) fn open_remote_editor(
        &mut self,
        session: SessionId,
        entry: &SftpEntry,
        external: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !external {
            let Some(service) = self
                .session_drawers
                .get(&session)
                .and_then(|state| state.sftp.clone())
            else {
                return;
            };
            let address = self
                .registry
                .get(session)
                .and_then(|handle| handle.metadata().destination)
                .map(|destination| destination.address);
            let request = EditorOpenRequest::new(
                session,
                address,
                entry.path.clone(),
                readonly_from_permissions(entry.permissions),
                service,
            );
            if EditorWindowManager::open(request, cx) {
                return;
            }
        }
        if let Some((&id, edit)) = self.remote_editors.iter().find(|(_, edit)| {
            edit.session == session
                && edit.remote == entry.path
                && edit.buffer.is_none() == external
        }) {
            if let Some(local) = &edit.external
                && !edit.conflict
            {
                self.toast_message = launch_editor(
                    &self.settings.ssh_defaults.external_editor_command,
                    &local.path,
                    self.lang(),
                    cx,
                )
                .err();
            }
            self.active_modal = Some(ActiveModal::RemoteEditor(id));
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        let Some(service) = self
            .session_drawers
            .get(&session)
            .and_then(|state| state.sftp.clone())
        else {
            return;
        };
        let id = Uuid::new_v4();
        let lang = self.lang();
        let copy_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "New filename", "新文件名"))
        });
        let buffer = (!external).then(|| {
            cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(editor_language_for_path(&entry.path))
                    .searchable(true)
                    .replaceable(true)
            })
        });
        let remote = entry.path.clone();
        let cancel = CancellationToken::new();
        self.remote_editors.insert(
            id,
            RemoteEditor {
                session,
                remote: remote.clone(),
                service: service.clone(),
                buffer,
                revision: None,
                copy_name,
                external: None,
                busy: true,
                pending: false,
                conflict: false,
                status: None,
                status_is_error: false,
                line_count: 0,
                cancel: cancel.clone(),
            },
        );
        self.active_modal = Some(ActiveModal::RemoteEditor(id));
        window.focus(&self.focus_handle, cx);
        cx.notify();
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = tokio::select! {
                _ = cancel.cancelled() => Err(TransferError::Cancelled),
                res = service.read_text(&remote) => res,
            };
            let _ = tx
                .send(ShellAsyncMessage::RemoteEditor(EditorEvent::Opened {
                    id,
                    result,
                }))
                .await;
        });
    }

    pub(super) fn dismiss_remote_editor(&mut self, id: Uuid) {
        if self.remote_editors.get(&id).is_some_and(|edit| {
            let saving_inline = edit.buffer.is_some() && edit.busy && edit.revision.is_some();
            !saving_inline && (edit.buffer.is_some() || edit.external.is_none())
        }) {
            self.remote_editors.remove(&id);
        }
    }

    pub(super) fn close_remote_editors(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ActiveModal::RemoteEditor(id)) = self.active_modal.as_ref()
            && self
                .remote_editors
                .get(id)
                .is_some_and(|edit| edit.session == session)
        {
            self.dismiss_modal(window, cx);
        }
        self.remote_editors
            .retain(|_, edit| edit.session != session);
        EditorWindowManager::close_session(session, cx);
    }

    pub(super) fn handle_remote_editor(
        &mut self,
        event: EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        match event {
            EditorEvent::Opened { id, result } => {
                let Some(edit) = self.remote_editors.get_mut(&id) else {
                    return;
                };
                edit.busy = false;
                match result {
                    Ok(doc) => {
                        edit.revision = Some(doc.revision);
                        edit.line_count = doc.text.lines().count();
                        if let Some(buffer) = &edit.buffer {
                            buffer.update(cx, |state, cx| state.set_value(doc.text, window, cx));
                            if matches!(self.active_modal, Some(ActiveModal::RemoteEditor(active)) if active == id)
                            {
                                window.focus(&buffer.focus_handle(cx), cx);
                            }
                        } else {
                            let tx = self.async_tx.clone();
                            match local_document(&edit.remote, &doc.text, move |_| {
                                let _ = tx.send_blocking(ShellAsyncMessage::RemoteEditor(
                                    EditorEvent::Modified(id),
                                ));
                            })
                            .and_then(|local| {
                                launch_editor(
                                    &self.settings.ssh_defaults.external_editor_command,
                                    &local.path,
                                    lang,
                                    cx,
                                )?;
                                Ok(local)
                            }) {
                                Ok(local) => edit.external = Some(local),
                                Err(error) => {
                                    edit.revision = None;
                                    edit.status = Some(error);
                                    edit.status_is_error = true;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        edit.status = Some(error.to_string());
                        edit.status_is_error = true;
                    }
                }
            }
            EditorEvent::Modified(id) => {
                if self.workspace_ui_locked() {
                    if let Some(edit) = self.remote_editors.get_mut(&id) {
                        edit.status = Some(
                            tr(
                                lang,
                                "Local file changed while workspace is locked (auto-upload paused).",
                                "工作台锁定期间检测到本地文件修改（已暂停自动上传）。",
                            )
                            .into(),
                        );
                    }
                    cx.notify();
                    return;
                }
                if !self.settings.ssh_defaults.sftp_auto_upload_on_save {
                    if let Some(edit) = self.remote_editors.get_mut(&id) {
                        edit.status = Some(
                            tr(
                                lang,
                                "Local file changed (auto-upload on save is disabled).",
                                "本地文件已修改（已关闭保存后自动上传）。",
                            )
                            .into(),
                        );
                    }
                    cx.notify();
                    return;
                }
                if let Some(edit) = self.remote_editors.get_mut(&id) {
                    if edit.busy {
                        edit.pending = true;
                    } else if !edit.conflict {
                        self.save_remote_editor(id, Save::Check, cx);
                    }
                }
            }
            EditorEvent::Saved {
                id,
                destination,
                result,
            } => {
                let modal_open = matches!(self.active_modal, Some(ActiveModal::RemoteEditor(active)) if active == id);
                let Some(edit) = self.remote_editors.get_mut(&id) else {
                    return;
                };
                let is_inline = edit.buffer.is_some();
                edit.busy = false;
                match result {
                    Ok((revision, warning)) => {
                        edit.remote = destination;
                        edit.revision = Some(revision);
                        edit.conflict = false;
                        edit.status_is_error = false;
                        let message = warning.unwrap_or_else(|| {
                            tr(lang, "Saved to remote host", "已保存到远端主机").into()
                        });
                        edit.status = Some(message.clone());
                        let session = edit.session;
                        let directory = edit
                            .remote
                            .rsplit_once('/')
                            .map(
                                |(directory, _)| {
                                    if directory.is_empty() { "/" } else { directory }
                                },
                            )
                            .map(str::to_owned);
                        let pending = std::mem::take(&mut edit.pending);
                        if let Some(directory) = directory {
                            self.refresh_sftp_directory(session, &directory, cx);
                        }
                        if !modal_open && is_inline {
                            self.toast_message = Some(message);
                            self.remote_editors.remove(&id);
                        } else if pending {
                            self.save_remote_editor(id, Save::Check, cx);
                        }
                    }
                    Err(error) => {
                        edit.pending = false;
                        let was_conflict = edit.conflict;
                        edit.conflict |= matches!(error, TransferError::RemoteChanged);
                        let is_conflict = edit.conflict;
                        if is_conflict
                            && !was_conflict
                            && edit.copy_name.read(cx).value().is_empty()
                        {
                            let suggested = default_remote_copy_name(&edit.remote);
                            edit.copy_name.update(cx, |input, cx| {
                                input.set_value(suggested, window, cx);
                            });
                        }
                        let is_external = edit.external.is_some();
                        edit.status_is_error = true;
                        edit.status = Some(error.to_string());
                        if is_external {
                            self.toast_message = Some(if is_conflict {
                                tr(lang, "Remote file changed. Reopen the external editor controls to resolve it.", "远端文件已更改。请重新打开外部编辑器操作面板处理冲突。").into()
                            } else {
                                error.to_string()
                            });
                        } else if !modal_open && is_inline {
                            self.toast_message = Some(error.to_string());
                            self.remote_editors.remove(&id);
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    fn save_remote_editor(&mut self, id: Uuid, decision: Save, cx: &mut Context<Self>) {
        let lang = self.lang();
        let Some(edit) = self.remote_editors.get_mut(&id) else {
            return;
        };
        let Some(revision) = edit.revision else {
            return;
        };
        if edit.busy || (edit.conflict && matches!(decision, Save::Check)) {
            return;
        }
        let (destination, policy) = match decision {
            Save::Check => (edit.remote.clone(), RemoteEditPolicy::IfUnchanged(revision)),
            Save::Overwrite => (edit.remote.clone(), RemoteEditPolicy::Replace(revision)),
            Save::Copy => {
                let name = edit.copy_name.read(cx).value();
                if !valid_component(name.as_ref())
                    || edit.remote.rsplit('/').next() == Some(name.as_ref())
                {
                    edit.status = Some(
                        tr(lang, "Enter a different filename.", "请输入不同的文件名。").into(),
                    );
                    edit.status_is_error = true;
                    cx.notify();
                    return;
                }
                let prefix = edit
                    .remote
                    .rsplit_once('/')
                    .map_or(String::new(), |(directory, _)| format!("{directory}/"));
                (format!("{prefix}{name}"), RemoteEditPolicy::Create)
            }
        };
        let buffer = edit
            .buffer
            .as_ref()
            .map(|state| state.read(cx).value().to_string());
        let local = edit.external.as_ref().map(|doc| doc.path.clone());
        edit.busy = true;
        edit.status = None;
        edit.status_is_error = false;
        let service = edit.service.clone();
        let cancel = edit.cancel.clone();
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = async {
                let text = match (buffer, local) {
                    (Some(text), _) => text,
                    (None, Some(local)) => {
                        let file = tokio::fs::File::open(local)
                            .await
                            .map_err(|error| TransferError::Failed(error.to_string()))?;
                        let meta = file
                            .metadata()
                            .await
                            .map_err(|error| TransferError::Failed(error.to_string()))?;
                        if meta.len() > MAX_EDIT_BYTES {
                            return Err(TransferError::Failed(if lang.is_zh() {
                                format!("文件超过 {MAX_EDIT_BYTES} 字节的远端编辑限制")
                            } else {
                                format!(
                                    "File exceeds the {MAX_EDIT_BYTES} byte remote editing limit"
                                )
                            }));
                        }
                        let mut text = String::new();
                        file.take(MAX_EDIT_BYTES.saturating_add(1))
                            .read_to_string(&mut text)
                            .await
                            .map_err(|error| TransferError::Failed(error.to_string()))?;
                        if (text.len() as u64) > MAX_EDIT_BYTES {
                            return Err(TransferError::Failed(if lang.is_zh() {
                                format!("文件超过 {MAX_EDIT_BYTES} 字节的远端编辑限制")
                            } else {
                                format!(
                                    "File exceeds the {MAX_EDIT_BYTES} byte remote editing limit"
                                )
                            }));
                        }
                        text
                    }
                    _ => return Err(TransferError::Cancelled),
                };
                service.save_text(&destination, &text, policy, cancel).await
            }
            .await;
            let _ = tx
                .send(ShellAsyncMessage::RemoteEditor(EditorEvent::Saved {
                    id,
                    destination,
                    result,
                }))
                .await;
        });
        cx.notify();
    }

    pub(super) fn render_remote_editor(
        &self,
        id: Uuid,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(edit) = self.remote_editors.get(&id) else {
            return div().into_any_element();
        };
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let address = self
            .registry
            .get(edit.session)
            .and_then(|session| session.metadata().destination)
            .map(|destination| destination.address);
        let readonly = edit.revision.is_none();
        let (file_name, directory) = split_remote_path(&edit.remote);

        let mut meta_row = h_flex()
            .min_w_0()
            .gap(px(SPACE_1))
            .font_family(ui_mono_font())
            .font_features(tabular_features())
            .text_size(palette.font_micro())
            .text_color(palette.text_muted);
        if !directory.is_empty() {
            meta_row = meta_row.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .child(directory.to_owned()),
            );
        }
        if let Some(address) = address {
            if !directory.is_empty() {
                meta_row = meta_row.child(div().flex_shrink_0().child("·"));
            }
            meta_row = meta_row.child(div().flex_shrink_0().child(address));
        }
        let mut header =
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(SPACE_2))
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(26.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(palette.radius_badge())
                        .bg(palette.accent_soft)
                        .child(Icon::new(IconName::FileText).xsmall().text_color(
                            palette.accent_ink(palette.card.blend(palette.accent_soft)),
                        )),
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
                                .font_family(ui_mono_font())
                                .text_size(palette.font_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(file_name.to_owned()),
                        )
                        .child(meta_row),
                );
        if readonly && !edit.busy {
            header = header.child(status_chip(
                tr(lang, "Read-only", "只读"),
                StatusChip::Warn,
                &palette,
            ));
        }

        let mut body = v_flex().w_full().min_w_0().gap(px(SPACE_2));
        if let Some(buffer) = &edit.buffer {
            let search = buffer.clone();
            let language = editor_language_for_path(&edit.remote);
            let row_height = f32::from(palette.font_body()) * 1.5;
            let max_editor_height = (f32::from(viewport.height) - 300.0).clamp(160.0, 420.0);
            let editor_height = if edit.busy && readonly {
                max_editor_height.min(280.0)
            } else {
                ((edit.line_count.max(1) as f32) * row_height + 32.0)
                    .clamp(160.0, max_editor_height)
            };
            let editor = Editor::new(buffer)
                .appearance(false)
                .bordered(false)
                .flex_1()
                .h_full()
                .min_h_0()
                .readonly(readonly)
                .font_family(ui_mono_font())
                .text_size(palette.font_body())
                .text_color(palette.text_primary)
                .gutter_style(
                    GutterStyle::default()
                        .with_gap(px(SPACE_2))
                        .with_line_number_color(palette.text_faint)
                        .with_active_line_number_color(palette.text_muted)
                        .with_line_number_font_family(ui_mono_font())
                        .with_line_number_font_size(palette.font_caption()),
                )
                .aria_label(tr(lang, "Remote file contents", "远程文件内容"));
            body = body.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .rounded(palette.radius_control())
                    .bg(palette.card)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .h(palette.style.control_h_sm())
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .pl(px(SPACE_1))
                            .pr(px(SPACE_2))
                            .border_b_1()
                            .border_color(palette.border_hairline)
                            .child(
                                Button::new("remote-find")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Search)
                                    .label(tr(lang, "Find and Replace", "查找替换"))
                                    .disabled(readonly)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        search.update(cx, |state, cx| state.open_search(true, cx));
                                    })),
                            )
                            .child(div().flex_1().min_w_0())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_faint)
                                    .child(editor_language_label(language)),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .min_w_0()
                            .h(px(editor_height))
                            .overflow_hidden()
                            .child(v_flex().size_full().overflow_hidden().child(editor))
                            .when(edit.busy && readonly, |wrap| {
                                wrap.child(
                                    h_flex()
                                        .absolute()
                                        .inset_0()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(SPACE_2))
                                        .bg(palette.card.opacity(0.92))
                                        .text_size(palette.font_item())
                                        .text_color(palette.text_muted)
                                        .child(Spinner::new().small().color(palette.accent))
                                        .child(tr(lang, "Reading file…", "正在读取文件…")),
                                )
                            }),
                    ),
            );
        } else if edit.external.is_some() && !edit.conflict {
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_2))
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .border_1()
                    .border_color(palette.border_hairline)
                    .text_size(palette.font_item())
                    .text_color(palette.text_secondary)
                    .child(
                        Icon::new(IconName::ExternalLink)
                            .xsmall()
                            .text_color(palette.accent_ink(palette.bg_2)),
                    )
                    .child(truncate_text(tr(
                        lang,
                        "Saving in your external editor updates this file.",
                        "在外部编辑器中保存即可更新此文件。",
                    ))),
            );
        }
        if edit.conflict {
            body = body.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_1))
                    .p(px(SPACE_2))
                    .rounded(palette.radius_control())
                    .bg(palette.danger_bg)
                    .border_1()
                    .border_color(palette.danger_dot.opacity(0.55))
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(SPACE_1))
                            .text_size(palette.font_item())
                            .text_color(palette.danger_fg)
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .flex_shrink_0()
                                    .mt(px(2.0))
                                    .text_color(palette.danger_fg),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .line_height(palette.style.line_height(18.0))
                                    .child(tr(
                                        lang,
                                        "The remote file changed. Save a copy with a new name or overwrite it.",
                                        "远端文件已更改，你可以另存为副本或直接覆盖远端文件。",
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(div().flex_1().min_w_0().child(small_input(&edit.copy_name)))
                            .child(
                                Button::new("remote-save-copy")
                                    .outline()
                                    .small()
                                    .label(tr(lang, "Save Copy", "另存为"))
                                    .disabled(edit.busy)
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        shell.save_remote_editor(id, Save::Copy, cx)
                                    })),
                            ),
                    ),
            );
        }

        let (status_icon, status_color, status_label) = if edit.busy {
            (
                None,
                palette.text_muted,
                Some(
                    if readonly {
                        tr(lang, "Loading file…", "正在读取文件…")
                    } else {
                        tr(lang, "Saving file…", "正在保存文件…")
                    }
                    .to_owned(),
                ),
            )
        } else if let Some(status) = &edit.status {
            let is_err = edit.status_is_error || edit.conflict;
            (
                Some(if is_err {
                    IconName::TriangleAlert
                } else {
                    IconName::CircleCheck
                }),
                if is_err {
                    palette.danger_fg
                } else {
                    palette.success_fg
                },
                Some(status.clone()),
            )
        } else {
            (None, palette.text_faint, None)
        };
        let mut footer_info = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_1))
            .text_size(palette.font_micro())
            .text_color(status_color);
        if edit.busy {
            footer_info = footer_info.child(Spinner::new().xsmall().color(palette.accent));
        } else if let Some(icon) = status_icon {
            footer_info = footer_info.child(Icon::new(icon).xsmall().text_color(status_color));
        }
        if let Some(label) = status_label {
            footer_info = footer_info.child(truncate_text(label));
        }
        let decision = if edit.conflict {
            Save::Overwrite
        } else {
            Save::Check
        };
        let footer = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_2))
            .child(footer_info)
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(ui_mono_font())
                    .font_features(tabular_features())
                    .text_size(palette.font_micro())
                    .text_color(palette.text_faint)
                    .child("UTF-8"),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(SPACE_1))
                    .child(
                        Button::new("remote-editor-close")
                            .ghost()
                            .small()
                            .label(tr(lang, "Close", "关闭"))
                            .on_click(
                                cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx)),
                            ),
                    )
                    .child({
                        let save_button = Button::new("remote-editor-save");
                        let save_button = if edit.conflict {
                            save_button.danger()
                        } else {
                            save_button.primary()
                        };
                        save_button
                            .small()
                            .icon(IconName::Check)
                            .label(if edit.conflict {
                                tr(lang, "Overwrite Remote File", "覆盖远端")
                            } else {
                                tr(lang, "Save", "保存")
                            })
                            .disabled(edit.busy || edit.revision.is_none())
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                shell.save_remote_editor(id, decision, cx)
                            }))
                    }),
            );
        modal_shell(
            "remote-editor",
            px(720.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }
}

/// Splits a remote path into the file name (modal title) and its parent directory.
pub(super) fn split_remote_path(remote: &str) -> (&str, &str) {
    let trimmed = remote.trim_end_matches('/');
    if trimmed.is_empty() {
        return (remote, "");
    }
    match trimmed.rsplit_once('/') {
        Some(("", name)) => (name, "/"),
        Some((directory, name)) => (name, directory),
        None => (trimmed, ""),
    }
}

/// Picks the gpui-component highlighter language for a remote path.
pub(super) fn editor_language_for_path(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if matches!(name.as_str(), "dockerfile" | "containerfile") {
        return "dockerfile";
    }
    if matches!(name.as_str(), "makefile" | "gnumakefile") {
        return "make";
    }
    if matches!(
        name.as_str(),
        ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" | ".profile" | ".env"
    ) {
        return "bash";
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .unwrap_or("");
    match extension {
        "sh" | "bash" | "zsh" | "ksh" => "bash",
        "fish" => "fish",
        "json" | "jsonc" | "json5" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "ini" | "cfg" | "conf" | "properties" => "ini",
        "rs" => "rust",
        "py" | "pyi" => "python",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" | "tsx" => "typescript",
        "md" | "mdx" | "markdown" => "markdown",
        "html" | "htm" => "html",
        "css" | "scss" | "less" => "css",
        "xml" | "svg" => "xml",
        "sql" => "sql",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "php" => "php",
        "rb" => "ruby",
        "lua" => "lua",
        "pl" | "pm" => "perl",
        "diff" | "patch" => "diff",
        _ => "plaintext",
    }
}

pub(super) fn editor_language_label(language: &str) -> &'static str {
    match language {
        "bash" => "Shell",
        "fish" => "Fish",
        "json" => "JSON",
        "yaml" => "YAML",
        "toml" => "TOML",
        "ini" => "INI",
        "rust" => "Rust",
        "python" => "Python",
        "javascript" => "JavaScript",
        "typescript" => "TypeScript",
        "markdown" => "Markdown",
        "html" => "HTML",
        "css" => "CSS",
        "xml" => "XML",
        "sql" => "SQL",
        "c" => "C",
        "cpp" => "C++",
        "go" => "Go",
        "java" => "Java",
        "kotlin" => "Kotlin",
        "php" => "PHP",
        "ruby" => "Ruby",
        "lua" => "Lua",
        "perl" => "Perl",
        "diff" => "Diff",
        "dockerfile" => "Dockerfile",
        "make" => "Makefile",
        _ => "Text",
    }
}

fn local_document(
    remote: &str,
    text: &str,
    on_modified: impl Fn(PathBuf) + Send + 'static,
) -> Result<LocalDocument, String> {
    let directory = tempfile::Builder::new()
        .prefix("pipit-edit-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
    }
    let name = remote
        .rsplit('/')
        .next()
        .filter(|name| valid_component(name))
        .unwrap_or("remote.txt");
    let path = directory.path().join(name);
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| error.to_string())?;
        file.write_all(text.as_bytes())
            .map_err(|error| error.to_string())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, text).map_err(|error| error.to_string())?;
    }
    let watcher = LocalEditWatcher::watch(path.clone(), Duration::from_millis(400), on_modified)
        .map_err(|error| error.to_string())?;
    Ok(LocalDocument {
        _watcher: watcher,
        _directory: directory,
        path,
    })
}

fn default_remote_copy_name(remote: &str) -> String {
    let (file_name, _) = split_remote_path(remote);
    match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}-copy.{extension}"),
        _ => format!("{file_name}-copy"),
    }
}

fn launch_editor(
    command: &str,
    path: &Path,
    lang: ResolvedLanguage,
    cx: &App,
) -> Result<(), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        cx.open_with_system(path);
        return Ok(());
    }
    let direct_path = Path::new(trimmed);
    let mut child = if direct_path.exists() {
        #[cfg(target_os = "macos")]
        if direct_path.is_dir()
            && direct_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            std::process::Command::new("/usr/bin/open")
                .arg("-a")
                .arg(direct_path)
                .arg(path)
                .spawn()
                .map_err(|error| error.to_string())?
        } else {
            std::process::Command::new(direct_path)
                .arg(path)
                .spawn()
                .map_err(|error| error.to_string())?
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::process::Command::new(direct_path)
                .arg(path)
                .spawn()
                .map_err(|error| error.to_string())?
        }
    } else {
        let words = shell_words::split(trimmed).map_err(|error| error.to_string())?;
        let (program, args) = words.split_first().ok_or_else(|| {
            tr(
                lang,
                "Set a valid editor command",
                "请设置有效的外部编辑器命令",
            )
            .to_owned()
        })?;
        std::process::Command::new(program)
            .args(args)
            .arg(path)
            .spawn()
            .map_err(|error| error.to_string())?
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{editor_language_for_path, editor_language_label, split_remote_path};

    #[test]
    fn remote_path_splits_into_title_and_directory() {
        assert_eq!(
            split_remote_path("/root/app/server.conf"),
            ("server.conf", "/root/app")
        );
        assert_eq!(split_remote_path("/etc/hosts"), ("hosts", "/etc"));
        assert_eq!(split_remote_path("notes.txt"), ("notes.txt", ""));
        assert_eq!(split_remote_path("/single"), ("single", "/"));
    }

    #[test]
    fn editor_language_follows_remote_file_extension() {
        assert_eq!(editor_language_for_path("/root/.bashrc"), "bash");
        assert_eq!(editor_language_for_path("/etc/app/config.yaml"), "yaml");
        assert_eq!(editor_language_for_path("/etc/nginx/nginx.conf"), "ini");
        assert_eq!(editor_language_for_path("/srv/Dockerfile"), "dockerfile");
        assert_eq!(editor_language_for_path("/root/script.sh"), "bash");
        assert_eq!(editor_language_for_path("/root/unknown.bin"), "plaintext");
        assert_eq!(editor_language_label("bash"), "Shell");
        assert_eq!(editor_language_label("plaintext"), "Text");
    }
}
