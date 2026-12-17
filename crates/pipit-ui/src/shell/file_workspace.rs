use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Local};
use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SessionId};
use pipit_transport::{ConflictPolicy, SftpEntry, TransferOperation, TransferState};

use super::drawers::format_bytes;
use super::file_transfers::{SftpUploadKind, download_operation};
use super::session_tabs::session_host_address;
use super::{ActiveContextMenu, ActiveModal, AppShell, DragPreview, ShellAsyncMessage};
use crate::i18n::tr;
use crate::ui_kit::{modal_shell, small_input};
use crate::ui_theme::UiSemanticPalette;
use gpui_kit::component::checkbox::Checkbox;
use pipit_transport::safe_download_name;
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub(crate) struct LocalEntry {
    path: PathBuf,
    pub(super) name: String,
    pub(super) is_dir: bool,
    is_file: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl LocalEntry {
    fn matches_filter(&self, query: &str) -> bool {
        query.is_empty() || self.name.to_lowercase().contains(query)
    }
}

#[derive(Clone)]
pub(super) struct RemoteDrag {
    pub session: SessionId,
    pub entry: SftpEntry,
}

#[derive(Clone)]
struct LocalDrag {
    session: SessionId,
    path: PathBuf,
}

#[derive(Clone, Copy)]
enum FileWorkspaceTarget {
    ChooseHost,
    Session(SessionId),
}

pub(super) struct FileWorkspace {
    target: Option<FileWorkspaceTarget>,
    pub(super) cwd: PathBuf,
    path: Entity<InputState>,
    query: Entity<InputState>,
    entries: Vec<LocalEntry>,
    selected: HashSet<PathBuf>,
    pub(super) deferred_conflict: Option<uuid::Uuid>,
    upload_drag: Option<WeakEntity<DragPreview>>,
    error: Option<String>,
    loading: bool,
    request_id: u64,
    edit_revision: u64,
    pending_revision: Option<u64>,
    _path_events: Subscription,
    _query_observer: Subscription,
}

impl FileWorkspace {
    pub fn new(lang: ResolvedLanguage, window: &mut Window, cx: &mut Context<AppShell>) -> Self {
        let cwd = dirs::home_dir()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let path = cx.new(|cx| {
            InputState::new(window, cx).default_value(cwd.to_string_lossy().into_owned())
        });
        let path_events = cx.subscribe(&path, |shell, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                shell.files.edit_revision = shell.files.edit_revision.wrapping_add(1);
            }
            InputEvent::PressEnter { .. } if !input.read(cx).is_composing() => {
                let value = input.read(cx).value().to_string();
                if !value.is_empty() {
                    let target = resolve_local_path(&shell.files.cwd, &value);
                    shell.load_local_directory(target, cx);
                }
            }
            _ => {}
        });
        let query =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr(lang, "Filter…", "筛选…")));
        let query_observer = cx.observe(&query, |_, _, cx| cx.notify());
        Self {
            target: None,
            cwd,
            path,
            query,
            entries: Vec::new(),
            selected: HashSet::new(),
            deferred_conflict: None,
            upload_drag: None,
            error: None,
            loading: false,
            request_id: 0,
            edit_revision: 0,
            pending_revision: None,
            _path_events: path_events,
            _query_observer: query_observer,
        }
    }

    pub(super) fn session(&self) -> Option<SessionId> {
        match self.target {
            Some(FileWorkspaceTarget::Session(id)) => Some(id),
            _ => None,
        }
    }

    pub(super) fn is_interacting(&self, window: &Window, cx: &App) -> bool {
        [&self.path, &self.query].iter().any(|input| {
            let input = input.read(cx);
            input.is_composing() || input.focus_handle(cx).is_focused(window)
        })
    }

    pub(super) fn close(&mut self) {
        self.selected.clear();
        self.deferred_conflict = None;
        self.target = None;
        self.upload_drag = None;
    }

    fn local_directory_ready(&self) -> bool {
        !self.loading && self.error.is_none()
    }

    fn filter_query(&self, cx: &App) -> String {
        self.query.read(cx).value().trim().to_lowercase()
    }
}

fn resolve_local_path(cwd: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn normalize_local_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn read_local_directory(path: &Path) -> Result<Vec<LocalEntry>, String> {
    let read_dir = std::fs::read_dir(path).map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| error.to_string())?;
        let metadata = entry.metadata().ok();
        entries.push(LocalEntry {
            path: entry.path(),
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir: metadata.as_ref().is_some_and(|metadata| metadata.is_dir()),
            is_file: metadata.as_ref().is_some_and(|metadata| metadata.is_file()),
            size: metadata.as_ref().map_or(0, |metadata| metadata.len()),
            modified: metadata.and_then(|metadata| metadata.modified().ok()),
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

impl AppShell {
    pub(super) fn file_workspace_visible(&self) -> bool {
        !self.workspace_ui_locked()
            && self.files.target.is_some()
            && self.files.session().is_none_or(|id| {
                self.contextual_session() == Some(id) && !self.session_is_locked(id)
            })
            && !self.notes.library
            && !self.snippets.library
    }

    /// Session whose file surface is currently visible (file workspace or left SFTP drawer).
    pub(super) fn visible_transfer_session(&self) -> Option<SessionId> {
        if self.file_workspace_visible() {
            return self.files.session();
        }
        let active = self.active_session?;
        if !matches!(self.active_view, super::ActiveWorkspaceView::Session(_)) {
            return None;
        }
        let drawer_sid = self.sftp_drawer_session(active);
        self.session_drawers
            .get(&drawer_sid)
            .is_some_and(|state| state.sftp_visible)
            .then_some(drawer_sid)
    }

    pub(super) fn open_remote_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        if self.file_workspace_visible() {
            return;
        }
        let session = self.contextual_session().filter(|id| {
            !self.notes.library
                && !self.snippets.library
                && !self.session_is_locked(*id)
                && (self.is_live_ssh(*id) || self.session_supports_sftp(*id))
        });
        match session {
            Some(id) => self.show_remote_files_workspace(id, cx),
            None => self.show_file_workspace(FileWorkspaceTarget::ChooseHost, cx),
        }
        window.focus(&self.focus_handle, cx);
    }

    pub(super) fn show_remote_files_workspace(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        self.show_file_workspace(FileWorkspaceTarget::Session(id), cx);
        if self
            .session_drawers
            .get(&id)
            .is_some_and(|state| state.sftp.is_none())
        {
            self.ensure_active_drawer_ready(cx);
        }
    }

    fn show_file_workspace(&mut self, target: FileWorkspaceTarget, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        if self.active_view == super::ActiveWorkspaceView::Settings {
            self.active_view = super::ActiveWorkspaceView::HostsHome;
        }
        self.files.selected.clear();
        self.files.target = Some(target);
        self.files.upload_drag = None;
        self.notes.library = false;
        self.snippets.library = false;
        self.active_right_tool = None;
        self.load_local_directory(self.files.cwd.clone(), cx);
    }

    pub(super) fn load_local_directory(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let path = normalize_local_path(&path);
        self.files.request_id = self.files.request_id.wrapping_add(1);
        let request_id = self.files.request_id;
        let input = self.files.path.read(cx);
        self.files.pending_revision = (!input.is_composing()
            && (path != self.files.cwd
                || input.value().as_ref() == self.files.cwd.to_string_lossy()))
        .then_some(self.files.edit_revision);
        self.files.loading = true;
        self.files.error = None;
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn_blocking(move || {
            let result = read_local_directory(&path);
            let _ = tx.send_blocking(ShellAsyncMessage::LocalDirectoryLoaded {
                request_id,
                path,
                result,
            });
        });
        cx.notify();
    }

    pub(super) fn complete_local_directory(
        &mut self,
        request_id: u64,
        path: PathBuf,
        result: Result<Vec<LocalEntry>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if request_id != self.files.request_id {
            return;
        }
        self.files.loading = false;
        match result {
            Ok(entries) => {
                let keep_selection = path == self.files.cwd;
                self.files.cwd = path;
                self.files.entries = entries;
                if keep_selection {
                    self.files.selected = self
                        .files
                        .entries
                        .iter()
                        .filter(|e| self.files.selected.contains(&e.path))
                        .map(|e| e.path.clone())
                        .collect();
                } else {
                    self.files.selected.clear();
                }
                self.files.error = None;
                if self.files.pending_revision.take() == Some(self.files.edit_revision)
                    && !self.files.path.read(cx).is_composing()
                {
                    let value = self.files.cwd.to_string_lossy().into_owned();
                    self.files
                        .path
                        .update(cx, |input, cx| input.set_value(value, window, cx));
                }
            }
            Err(error) => {
                self.files.pending_revision = None;
                self.files.error = Some(error);
            }
        }
        cx.notify();
    }

    pub(super) fn run_local_menu_action(
        &mut self,
        entry: &LocalEntry,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        match index {
            0 if entry.is_dir => self.load_local_directory(entry.path.clone(), cx),
            0 => cx.open_with_system(&entry.path),
            1 => cx.reveal_path(&entry.path),
            2 => cx.write_to_clipboard(ClipboardItem::new_string(entry.path.display().to_string())),
            3 => {
                if let Some(id) = self.files.session()
                    && self.files.selected.contains(&entry.path)
                {
                    self.upload_selection(id, None, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn selected_local_entries(&self, cx: &App) -> Vec<&LocalEntry> {
        if !self.files.local_directory_ready() {
            return vec![];
        }
        let query = self.files.filter_query(cx);
        self.files
            .entries
            .iter()
            .filter(|e| self.files.selected.contains(&e.path) && e.matches_filter(&query))
            .collect()
    }

    pub(super) fn upload_selection(
        &mut self,
        id: SessionId,
        kind: Option<SftpUploadKind>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.files.session() != Some(id) {
            return false;
        }
        let entries = self.selected_local_entries(cx);
        if entries.is_empty()
            || entries.iter().any(|e| match kind {
                Some(SftpUploadKind::Files) => !e.is_file,
                Some(SftpUploadKind::Folder) => !e.is_dir,
                None => !e.is_file && !e.is_dir,
            })
        {
            return false;
        }
        let Some(directory) = self.ready_sftp_directory(id) else {
            return false;
        };
        let Some((target, connection)) = self.transfer_connection(id) else {
            return false;
        };
        let paths: Vec<_> = entries
            .into_iter()
            .map(|e| {
                (
                    e.path.clone(),
                    if e.is_dir {
                        SftpUploadKind::Folder
                    } else {
                        SftpUploadKind::Files
                    },
                )
            })
            .collect();
        self.enqueue_uploads(target, connection, &directory, paths, cx);
        true
    }

    fn selected_remote_entries(&self, cx: &App) -> Vec<&SftpEntry> {
        let Some(state) = self
            .files
            .session()
            .and_then(|id| self.session_drawers.get(&id))
        else {
            return vec![];
        };
        state.browser.visible_selection(&state.sftp_entries, cx)
    }

    fn upload_local_files(&mut self, id: SessionId, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.files.session() != Some(id) {
            return;
        }
        let Some(directory) = self.ready_sftp_directory(id) else {
            return;
        };
        self.drop_sftp_upload(id, &directory, paths, cx);
    }

    fn download_remote_entries(
        &mut self,
        id: SessionId,
        entries: Vec<SftpEntry>,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty()
            || self.files.session() != Some(id)
            || !self.files.local_directory_ready()
            || self.ready_sftp_directory(id).is_none()
        {
            return;
        }
        let Some((target, connection)) = self.transfer_connection(id) else {
            return;
        };
        let mut operations = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(name) = safe_download_name(&entry.name) else {
                self.toast_message = Some(
                    tr(
                        self.lang(),
                        "The remote filename is invalid on this computer.",
                        "远端文件名在本机无效。",
                    )
                    .into(),
                );
                cx.notify();
                return;
            };
            let local = self.files.cwd.join(name);
            operations.push(download_operation(entry, local));
        }
        self.transfer_manager
            .enqueue(target, &connection, operations);
        cx.notify();
    }

    pub(super) fn sync_file_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .active_modal
            .as_ref()
            .is_some_and(|m| !matches!(m, ActiveModal::FileConflict { .. }))
        {
            return;
        }
        let session = self.visible_transfer_session();
        let jobs = session
            .map(|_| self.transfer_manager.list())
            .unwrap_or_default();
        let mut conflicts = jobs.into_iter().filter(|job| {
            Some(job.target.session) == session
                && job.state == TransferState::Conflict
                && !job.operation.is_stream()
                && !job.operation.is_file_operation()
        });
        if let Some(ActiveModal::FileConflict { job, .. }) = &self.active_modal {
            if conflicts.clone().any(|other| other.id == job.id) {
                return;
            }
            self.active_modal = None;
        }
        let Some(job) = conflicts.next() else {
            self.files.deferred_conflict = None;
            return;
        };
        if self.files.deferred_conflict == Some(job.id) || self.active_context_menu.is_some() {
            return;
        }
        self.files.deferred_conflict = None;
        self.active_modal = Some(ActiveModal::FileConflict {
            job: Box::new(job),
            all: false,
        });
        window.focus(&self.focus_handle, cx);
    }

    fn resolve_file_conflict(
        &mut self,
        job_id: uuid::Uuid,
        policy: ConflictPolicy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveModal::FileConflict { job, all }) = &self.active_modal else {
            return;
        };
        if job.id != job_id || self.visible_transfer_session() != Some(job.target.session) {
            return;
        }
        if policy == ConflictPolicy::Skip {
            self.transfer_manager.skip_conflict(job_id, *all);
        } else if !self.transfer_connection(job.target.session).is_some_and(
            |(target, connection)| {
                self.transfer_manager
                    .restart(job_id, &target, connection, Some(policy), *all)
            },
        ) {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Could not restart transfer.",
                    "无法重新开始传输。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        self.active_modal = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn cancel_file_conflict(
        &mut self,
        job_id: uuid::Uuid,
        all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveModal::FileConflict { job, .. }) = &self.active_modal else {
            return;
        };
        if job.id != job_id || self.visible_transfer_session() != Some(job.target.session) {
            return;
        }
        let batch = job.batch;
        let ids: Vec<_> = self
            .transfer_manager
            .list()
            .into_iter()
            .filter(|candidate| {
                (candidate.id == job_id || (all && candidate.batch == batch))
                    && !candidate.state.is_complete()
                    && candidate.state != TransferState::Cancelled
            })
            .map(|candidate| candidate.id)
            .collect();
        for id in ids {
            self.transfer_manager.cancel(id);
        }
        self.active_modal = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn render_file_conflict(
        &self,
        job: &pipit_transport::TransferJob,
        all: bool,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let p = UiSemanticPalette::current(cx);
        let job_id = job.id;
        let ready = self.transfer_connection(job.target.session).is_some();
        let folder = |op: &TransferOperation| {
            matches!(
                op,
                TransferOperation::UploadDirectory { .. }
                    | TransferOperation::DownloadDirectory { .. }
            )
        };
        let replaces_folder = folder(&job.operation)
            || (all
                && self.transfer_manager.list().iter().any(|other| {
                    other.batch == job.batch
                        && !other.state.is_complete()
                        && folder(&other.operation)
                }));
        let target = match &job.operation {
            TransferOperation::Upload { remote, .. }
            | TransferOperation::UploadDirectory { remote, .. } => remote.clone(),
            TransferOperation::Download { local, .. }
            | TransferOperation::DownloadDirectory { local, .. } => local.display().to_string(),
            _ => unreachable!(),
        };
        let header = h_flex()
            .items_center()
            .gap(px(8.))
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                Icon::new(if folder(&job.operation) {
                    IconName::Folder
                } else {
                    IconName::FileText
                })
                .small()
                .text_color(p.warning_dot),
            )
            .child(if job.operation.is_upload() {
                tr(lang, "Item already exists on server", "远端已有同名项")
            } else {
                tr(lang, "Item already exists locally", "本地已有同名项")
            });
        let cancel_note = if job.operation.is_upload() {
            tr(lang, "Cancel stops this upload.", "取消会停止本次上传。")
        } else {
            tr(lang, "Cancel stops this download.", "取消会停止本次下载。")
        };
        let explanation = format!(
            "{} {}",
            if replaces_folder {
                tr(
                    lang,
                    "Overwrite replaces the entire existing folder. Skip keeps the existing folder and skips this transfer.",
                    "覆盖将替换整个同名文件夹及其内容。跳过会保留原文件夹并跳过本次传输。",
                )
            } else {
                tr(
                    lang,
                    "Overwrite replaces the existing file. Skip keeps the existing file and skips this transfer.",
                    "覆盖将替换原文件。跳过会保留原文件并跳过本次传输。",
                )
            },
            cancel_note
        );
        let apply_all = Checkbox::new("files-conflict-all")
            .label(tr(lang, "Apply to all in this transfer", "本次全部"))
            .tab_stop(true)
            .checked(all)
            .on_change(cx.listener(move |shell, checked: &bool, _, cx| {
                if let Some(ActiveModal::FileConflict { job, all }) = &mut shell.active_modal
                    && job.id == job_id
                {
                    *all = *checked;
                    cx.notify();
                }
            }));
        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .text_xs()
            .text_color(p.text_secondary)
            .child(
                div()
                    .text_sm()
                    .text_color(p.text_primary)
                    .font_weight(FontWeight::MEDIUM)
                    .child(job.operation.filename()),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .truncate()
                    .child(target),
            )
            .child(explanation)
            .child(apply_all);
        let cancel_label = if job.operation.is_upload() {
            tr(lang, "Cancel Upload", "取消上传")
        } else {
            tr(lang, "Cancel Download", "取消下载")
        };
        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(8.))
            .child(
                Button::new("files-conflict-cancel")
                    .small()
                    .tab_stop(true)
                    .outline()
                    .label(cancel_label)
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.cancel_file_conflict(job_id, all, window, cx)
                    })),
            )
            .child(
                Button::new("files-conflict-skip")
                    .small()
                    .tab_stop(true)
                    .outline()
                    .label(tr(lang, "Skip", "跳过"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.resolve_file_conflict(job_id, ConflictPolicy::Skip, window, cx)
                    })),
            )
            .child(
                Button::new("files-conflict-overwrite")
                    .small()
                    .tab_stop(true)
                    .danger()
                    .disabled(!ready)
                    .label(tr(lang, "Overwrite", "覆盖"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.resolve_file_conflict(job_id, ConflictPolicy::Overwrite, window, cx)
                    })),
            );
        modal_shell(
            "files-conflict-scroll",
            px(440.),
            viewport,
            &p,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    pub(super) fn render_file_workspace(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let id = self.files.session();
        let ready = id.is_some_and(|id| {
            self.ready_sftp_directory(id).is_some() && self.transfer_connection(id).is_some()
        });
        let local_selection = self.selected_local_entries(cx);
        let remote_selection = self.selected_remote_entries(cx);

        let can_upload = ready
            && !local_selection.is_empty()
            && local_selection.iter().all(|e| e.is_file || e.is_dir);
        let can_download =
            ready && self.files.local_directory_ready() && !remote_selection.is_empty();
        let host = id.and_then(|id| self.registry.get(id)).map(|session| {
            let metadata = session.metadata();
            let address = session_host_address(&metadata).map(str::to_owned);
            let name = metadata
                .destination
                .as_ref()
                .and_then(|destination| destination.host_profile_id)
                .and_then(|id| self.vault.get_host(id).ok())
                .map_or(metadata.title, |host| host.name);
            (name, address)
        });
        let transfer_controls_width = 54.0;
        let panel_width = ((width - transfer_controls_width) / 2.0).max(160.0);

        let header = h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .gap(px(transfer_controls_width))
            .py(px(20.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(28.0))
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(tr(lang, "File Transfer Window", "文件传输窗口")),
            )
            .when_some(host, |header, (name, address)| {
                let label = address
                    .as_ref()
                    .map_or_else(|| name.clone(), |address| format!("{name} · {address}"));
                header.child(
                    v_flex()
                        .id("files-remote-host")
                        .aria_label(label)
                        .flex_1()
                        .min_w_0()
                        .px(px(10.0))
                        .gap(px(4.0))
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(name),
                        )
                        .when_some(address, |host, address| {
                            host.child(
                                div()
                                    .truncate()
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(address),
                            )
                        })
                        .test_support(),
                )
            });

        let query = self.files.filter_query(cx);
        let mut entries = self
            .files
            .entries
            .iter()
            .filter(|entry| entry.matches_filter(&query))
            .peekable();
        let drag_session = id.filter(|_| ready && self.files.local_directory_ready());
        let upload_dragging = can_upload
            && cx.has_active_drag()
            && self
                .files
                .upload_drag
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some();
        let drag_shell = cx.weak_entity();

        let mut local_list = v_flex().w_full().min_w_0();
        if let Some(parent) = self.files.cwd.parent().map(Path::to_path_buf) {
            local_list = local_list.child(
                h_flex()
                    .id("local-parent")
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .items_center()
                    .gap(px(8.0))
                    .cursor_pointer()
                    .hover(move |style| style.bg(p.hover))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.load_local_directory(parent.clone(), cx)
                    }))
                    .child(
                        Icon::new(IconName::FolderOpen)
                            .xsmall()
                            .text_color(p.accent),
                    )
                    .child(div().text_xs().child("..")),
            );
        }
        if self.files.loading {
            local_list = local_list.child(
                div()
                    .p(px(10.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(tr(lang, "Loading local directory…", "正在加载本地目录…")),
            );
        } else if entries.peek().is_none() {
            let label = if self.files.entries.is_empty() {
                tr(lang, "(Empty directory)", "（空目录）")
            } else {
                tr(lang, "No matching files", "没有匹配的文件")
            };
            local_list = local_list.child(
                div()
                    .p(px(10.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(label),
            );
        }
        for entry in entries {
            let path = entry.path.clone();
            let is_dir = entry.is_dir;
            let selected = self.files.selected.contains(&path);
            let menu_entry = entry.clone();
            let check_path = path.clone();
            let modified = entry
                .modified
                .map(|time| {
                    DateTime::<Local>::from(time)
                        .format("%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_else(|| "—".into());
            let size = if is_dir {
                "—".into()
            } else {
                format_bytes(entry.size)
            };
            let kind = if is_dir {
                tr(lang, "Folder", "目录")
            } else {
                tr(lang, "File", "文件")
            };
            local_list =
                local_list.child(
                    h_flex()
                        .id(SharedString::from(format!(
                            "local-entry-{}",
                            entry.path.display()
                        )))
                        .w_full()
                        .min_w_0()
                        .h(px(32.0))
                        .px(px(10.0))
                        .gap(px(6.0))
                        .items_center()
                        .rounded(p.radius_control())
                        .cursor_pointer()
                        .when(selected, |row| row.bg(p.active_pill))
                        .hover(move |row| row.bg(p.hover))
                        .when_some(
                            drag_session.filter(|_| entry.is_file || entry.is_dir),
                            |row, session| {
                                let shell = drag_shell.clone();
                                row.on_drag(
                                    LocalDrag {
                                        session,
                                        path: path.clone(),
                                    },
                                    move |drag, _, _, cx| {
                                        let preview_label = drag
                                            .path
                                            .file_name()
                                            .map(|name| name.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| drag.path.display().to_string());
                                        let preview = cx.new(|_| DragPreview::new(preview_label));
                                        if let Some(shell) = shell.upgrade() {
                                            shell.update(cx, |shell, cx| {
                                                if !shell.files.selected.contains(&drag.path) {
                                                    shell.files.selected =
                                                        HashSet::from([drag.path.clone()]);
                                                }
                                                shell.files.upload_drag = Some(preview.downgrade());
                                                cx.notify();
                                            });
                                        }
                                        preview
                                    },
                                )
                            },
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |shell, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if !shell.files.selected.contains(&menu_entry.path) {
                                    shell.files.selected = HashSet::from([menu_entry.path.clone()]);
                                }
                                shell.context_menu_selected = 0;
                                shell.active_context_menu =
                                    Some(ActiveContextMenu::LocalEntry {
                                        entry: menu_entry.clone(),
                                        position: event.position,
                                        upload: shell.files.session().is_some_and(|id| {
                                            shell.ready_sftp_directory(id).is_some()
                                        }) && (menu_entry.is_file || menu_entry.is_dir),
                                    });
                                window.focus(&shell.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            Checkbox::new(SharedString::from(format!(
                                "local-check-{}",
                                entry.path.display()
                            )))
                            .small()
                            .checked(selected)
                            .accessibility_label(entry.name.clone())
                            .on_change(cx.listener(
                                move |shell, checked: &bool, _, cx| {
                                    cx.stop_propagation();
                                    if *checked {
                                        shell.files.selected.insert(check_path.clone());
                                    } else {
                                        shell.files.selected.remove(&check_path);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
                            if is_dir && event.click_count() >= 2 {
                                shell.load_local_directory(path.clone(), cx);
                            } else {
                                shell.files.selected = HashSet::from([path.clone()]);
                                cx.notify();
                            }
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(8.0))
                                .items_center()
                                .overflow_hidden()
                                .child(
                                    Icon::new(if is_dir {
                                        IconName::Folder
                                    } else {
                                        IconName::FileText
                                    })
                                    .xsmall()
                                    .text_color(if is_dir { p.accent } else { p.text_muted }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .truncate()
                                        .text_xs()
                                        .child(entry.name.clone()),
                                ),
                        )
                        .when(panel_width >= 290.0, |row| {
                            row.child(local_cell(size, 68.0, p))
                        })
                        .when(panel_width >= 370.0, |row| {
                            row.child(local_cell(kind.to_owned(), 54.0, p))
                        })
                        .when(panel_width >= 460.0, |row| {
                            row.child(local_cell(modified, 92.0, p))
                        })
                        .test_support(),
                );
        }
        let local_error = self.files.error.clone();
        let local = v_flex()
            .id("files-local-panel")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .on_drop(cx.listener(move |shell, drag: &RemoteDrag, _, cx| {
                let selected = shell.selected_remote_entries(cx);
                let entries = if selected.iter().any(|entry| entry.path == drag.entry.path) {
                    selected.into_iter().cloned().collect()
                } else {
                    vec![drag.entry.clone()]
                };
                shell.download_remote_entries(drag.session, entries, cx);
            }))
            .child(
                h_flex()
                    .w_full()
                    .h(px(52.0))
                    .px(px(12.0))
                    .gap(px(8.0))
                    .items_center()
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(tr(lang, "Local", "本地")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(small_input(&self.files.path).id("files-local-path")),
                    )
                    .child(
                        div()
                            .w(relative(0.32))
                            .min_w_0()
                            .child(small_input(&self.files.query).id("files-local-filter-input")),
                    ),
            )
            .child(local_header(panel_width, lang, p))
            .when_some(local_error, |col, error| {
                col.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .text_xs()
                        .text_color(p.danger_fg)
                        .child(error),
                )
            })
            .child(
                div()
                    .id("files-local-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(8.0))
                    .overflow_y_scroll()
                    .child(local_list),
            )
            .test_support();

        let upload_label = tr(lang, "Upload selection", "上传选中项");
        let download_label = tr(lang, "Download selection", "下载选中项");
        let controls = v_flex()
            .w(px(transfer_controls_width))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .border_x_1()
            .border_color(p.border_hairline)
            .child(
                Button::new("files-transfer-upload")
                    .small()
                    .outline()
                    .icon(IconName::ChevronRight)
                    .accessibility_label(upload_label)
                    .tooltip(upload_label)
                    .tab_stop(true)
                    .disabled(!can_upload)
                    .on_click(cx.listener(|shell, _, _, cx| {
                        if let Some(id) = shell.files.session() {
                            shell.upload_selection(id, None, cx);
                        }
                    })),
            )
            .child(
                Button::new("files-transfer-download")
                    .small()
                    .outline()
                    .icon(IconName::ChevronLeft)
                    .accessibility_label(download_label)
                    .tooltip(download_label)
                    .tab_stop(true)
                    .disabled(!can_download)
                    .on_click(cx.listener(|shell, _, _, cx| {
                        if let Some(id) = shell.files.session() {
                            let entries = shell
                                .selected_remote_entries(cx)
                                .into_iter()
                                .cloned()
                                .collect();
                            shell.download_remote_entries(id, entries, cx);
                        }
                    })),
            );

        let remote = v_flex()
            .id("files-remote-panel")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|shell, event: &MouseDownEvent, window, cx| {
                    let Some(id) = shell.files.session() else {
                        return;
                    };
                    let Some(directory) = shell.ready_sftp_directory(id) else {
                        return;
                    };
                    cx.stop_propagation();
                    shell.context_menu_selected = 0;
                    shell.active_context_menu = Some(ActiveContextMenu::SftpBlank {
                        session_id: id,
                        directory,
                        position: event.position,
                    });
                    window.focus(&shell.focus_handle, cx);
                    cx.notify();
                }),
            )
            .when_some(id.filter(|_| ready), |panel, id| {
                panel
                    .on_drop(cx.listener(move |shell, drag: &LocalDrag, _, cx| {
                        if drag.session == id && shell.files.selected.contains(&drag.path) {
                            shell.upload_selection(id, None, cx);
                        }
                    }))
                    .on_drop(cx.listener(move |shell, paths: &ExternalPaths, _, cx| {
                        let files: Vec<_> = paths
                            .paths()
                            .iter()
                            .filter(|path| path.is_file())
                            .cloned()
                            .collect();
                        shell.upload_local_files(id, files, cx);
                    }))
            })
            .child(match id {
                Some(id) if self.session_supports_sftp(id) => div()
                    .id("files-remote-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(10.0))
                    .overflow_y_scroll()
                    .child(self.render_sftp_drawer_with_width(Some(id), panel_width, true, cx))
                    .into_any_element(),
                Some(id) => v_flex()
                    .flex_1()
                    .min_w_0()
                    .p(px(16.0))
                    .gap(px(8.0))
                    .child(div().text_xs().text_color(p.accent).child("SFTP"))
                    .child(div().text_xs().text_color(p.text_muted).child(tr(
                        lang,
                        "Waiting for the SSH connection…",
                        "正在等待 SSH 连接…",
                    )))
                    .when_some(self.render_ssh_status(id, cx), |panel, status| {
                        panel.child(status)
                    })
                    .into_any_element(),
                None => v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .child(div().text_sm().text_color(p.text_muted).child(tr(
                        lang,
                        "Server files",
                        "服务器文件",
                    )))
                    .child(
                        Button::new("files-choose-host")
                            .small()
                            .outline()
                            .label(tr(lang, "Choose SSH Host", "选择 SSH 主机"))
                            .tab_stop(true)
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.open_remote_files_picker(window, cx);
                            })),
                    )
                    .into_any_element(),
            })
            .when(upload_dragging, |panel| {
                panel.child(
                    div()
                        .id("files-upload-hint")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_dashed()
                        .border_color(p.accent)
                        .bg(p.accent.opacity(0.08))
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .items_center()
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(p.radius_control())
                                .bg(p.popover)
                                .text_color(p.accent)
                                .text_sm()
                                .child(Icon::new(IconName::ArrowUp).small())
                                .child(tr(lang, "Drop here to upload", "拖动到此处上传")),
                        )
                        .test_support(),
                )
            })
            .test_support();

        v_flex()
            .id("remote-files-workspace")
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|shell, hovered, _, cx| {
                shell.set_sftp_auto_refresh_hover(
                    super::sftp_auto_refresh::SftpRefreshSurface::Workspace,
                    *hovered,
                    cx,
                );
            }))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(p.bg_1)
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(local)
                    .child(controls)
                    .child(remote),
            )
            .when_some(id, |view, id| {
                view.child(self.render_sftp_transfer_summary(id, &p, cx))
            })
            .child(
                h_flex()
                    .w_full()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .items_center()
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .child(
                        div()
                            .text_xs()
                            .text_color(if ready { p.success_fg } else { p.text_muted })
                            .child(if ready {
                                tr(lang, "Connected", "已连接")
                            } else {
                                tr(lang, "Not connected", "未连接")
                            }),
                    )
                    .when(self.files.deferred_conflict.is_some(), |bar| {
                        bar.child(
                            Button::new("files-conflict-resume")
                                .xsmall()
                                .primary()
                                .label(tr(lang, "Resolve conflict", "处理同名项"))
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.files.deferred_conflict = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(
                        !local_selection.is_empty() || !remote_selection.is_empty(),
                        |bar| {
                            bar.child(div().text_xs().text_color(p.text_muted).child(format!(
                                "{} {} · {} {}",
                                tr(lang, "Local selected", "本地已选"),
                                local_selection.len(),
                                tr(lang, "Remote selected", "远端已选"),
                                remote_selection.len()
                            )))
                        },
                    ),
            )
            .test_support()
    }
}

fn local_cell(value: String, width: f32, p: UiSemanticPalette) -> Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .text_xs()
        .text_color(p.text_muted)
        .child(value)
}

fn local_header(
    width: f32,
    lang: pipit_core::ResolvedLanguage,
    p: UiSemanticPalette,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .h(px(28.0))
        .px(px(18.0))
        .gap(px(6.0))
        .items_center()
        .flex_shrink_0()
        .border_b_1()
        .border_color(p.border_hairline)
        .text_xs()
        .text_color(p.text_muted)
        .child(div().flex_1().min_w_0().child(tr(lang, "Name", "名称")))
        .when(width >= 290.0, |row| {
            row.child(local_cell(tr(lang, "Size", "大小").into(), 68.0, p))
        })
        .when(width >= 370.0, |row| {
            row.child(local_cell(tr(lang, "Type", "类型").into(), 54.0, p))
        })
        .when(width >= 460.0, |row| {
            row.child(local_cell(tr(lang, "Modified", "修改时间").into(), 92.0, p))
        })
}

#[cfg(test)]
mod tests {
    use super::{
        AppShell, FileWorkspaceTarget, normalize_local_path, read_local_directory,
        resolve_local_path,
    };
    use crate::shell::ActiveModal;
    use crate::shell::ActiveWorkspaceView;
    use crate::shell::drawers::SessionDrawerState;
    use crate::shell::sftp_browser::SftpBrowser;
    use crate::themes::ThemeRegistry;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, SharedString, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::{
        SessionDestination, SessionId, SessionMetadata, SessionRegistry, SettingsStore,
        TerminalSize,
    };
    use pipit_transport::{
        SshShell, TransferManager, TransferOperation, TransferState, TransferTarget,
    };
    use pipit_vault::VaultService;
    use std::sync::Arc;
    use uuid::Uuid;

    #[test]
    fn local_listing_orders_folders_first_and_resolves_parent_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        std::fs::write(dir.path().join("b.txt"), b"hello").unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        let entries = read_local_directory(dir.path()).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["folder", "a.txt", "b.txt"]
        );
        assert!(entries[0].is_dir);
        assert_eq!(entries[2].size, 5);
        assert_eq!(
            normalize_local_path(&resolve_local_path(&dir.path().join("folder"), "..")),
            dir.path()
        );
        assert!(read_local_directory(&dir.path().join("missing")).is_err());
    }

    #[gpui_kit::test]
    fn file_workspace_displays_two_panes_and_keeps_path_drafts(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one.txt"), b"data").unwrap();
        std::fs::write(dir.path().join("two.txt"), b"another file").unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let id = SessionId::new();
        let history = dir.path().join("conflicts.json");
        let job_id = Uuid::new_v4();
        std::fs::write(
            &history,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "jobs": [{
                    "id": job_id,
                    "batch": Uuid::new_v4(),
                    "target": TransferTarget {
                        session: id,
                        title: "Fixture".into(),
                        destination: SessionDestination {
                            host_profile_id: None,
                            address: "fixture".into(),
                            temporary_ssh: true,
                        },
                    },
                    "operation": TransferOperation::Download {
                        local: dir.path().join("one.txt"),
                        remote: "/one.txt".into(),
                        size: 4,
                    },
                    "state": TransferState::Conflict,
                    "bytes_done": 0,
                    "bytes_total": 4,
                    "generation": 1,
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let conflicts = Arc::new(TransferManager::open(history, 1, runtime.handle().clone()));
        assert_eq!(conflicts.list()[0].state, TransferState::Conflict);
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, _| shell.files.cwd = dir.path().to_path_buf());
            window.render_frame(cx);
            window.click("rail-files", cx);
            assert!(window.find("files-local-panel").visible());
            assert!(window.find("files-remote-panel").visible());
            assert!(window.find("files-transfer-upload").visible());
            assert!(window.find("files-transfer-download").visible());
            assert_eq!(window.find("files-transfer-upload").disabled(), Some(true));
            assert_eq!(
                window.find("files-transfer-download").disabled(),
                Some(true)
            );
            assert!(window.try_find("files-refresh").is_none());
            assert!(window.try_find("files-local-upload-drop").is_none());
            assert!(window.try_find("files-upload-hint").is_none());
            assert_eq!(
                window.find("files-local-path").bounds().center().y,
                window.find("files-local-filter-input").bounds().center().y
            );
            assert!(shell.read(cx).active_modal.is_none());
            window.click("files-choose-host", cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::QuickConnect {
                    open_files: true,
                    ..
                })
            ));
            shell.update(cx, |shell, cx| shell.dismiss_modal(window, cx));
            window.render_frame(cx);
            assert!(window.find("files-choose-host").visible());

            shell.update(cx, |shell, cx| {
                let mut metadata = SessionMetadata::new_terminal(id, "Fixture host", "SSH");
                metadata.destination = Some(SessionDestination {
                    host_profile_id: None,
                    address: "operator@192.0.2.10:2222".into(),
                    temporary_ssh: true,
                });
                shell
                    .registry
                    .register_terminal(
                        metadata,
                        Arc::new(SshShell::new(TerminalSize::default())),
                        None,
                    )
                    .unwrap();
                shell.active_view = super::super::ActiveWorkspaceView::Session(id);
                shell.active_session = Some(id);
                shell.files.target = Some(FileWorkspaceTarget::Session(id));
                shell.files.cwd = dir.path().to_path_buf();
                shell.files.entries = read_local_directory(dir.path()).unwrap();
                shell.files.request_id = 1;
                shell.files.path.update(cx, |input, cx| {
                    input.set_value("draft".to_owned(), window, cx)
                });
                shell.files.pending_revision = None;
                shell.complete_local_directory(
                    1,
                    dir.path().to_path_buf(),
                    read_local_directory(dir.path()),
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
            let local = window.find("files-local-panel").bounds();
            let remote = window.find("files-remote-panel").bounds();
            assert!(local.left() < remote.left());
            assert_eq!(
                window.find("files-remote-host").label(),
                Some("Fixture host · 192.0.2.10")
            );
            assert_eq!(window.find("files-local-path").value(), Some("draft"));
            let row = SharedString::from(format!(
                "local-entry-{}",
                dir.path().join("one.txt").display()
            ));
            window.click(row.clone(), cx);
            assert_eq!(
                shell.read(cx).files.selected,
                std::collections::HashSet::from([dir.path().join("one.txt")])
            );
            let check = SharedString::from(format!(
                "local-check-{}",
                dir.path().join("two.txt").display()
            ));
            window.click(check.clone(), cx);
            assert_eq!(shell.read(cx).selected_local_entries(cx).len(), 2);
            window.click(check, cx);
            assert_eq!(shell.read(cx).selected_local_entries(cx)[0].name, "one.txt");
            window.click("files-local-filter-input", cx);
            window.input("TWO", cx);
            window.render_frame(cx);
            assert!(window.try_find(row).is_none());
            let matching_row = SharedString::from(format!(
                "local-entry-{}",
                dir.path().join("two.txt").display()
            ));
            assert!(window.find(matching_row).visible());
            assert!(shell.read(cx).selected_local_entries(cx).is_empty());
            assert_eq!(window.find("files-local-path").value(), Some("draft"));
            shell.update(cx, |shell, cx| {
                shell.transfer_manager = conflicts.clone();
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("files-conflict-cancel").visible());
            assert!(window.find("files-conflict-skip").visible());
            assert!(window.find("files-conflict-overwrite").visible());
            window.click("files-conflict-all", cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::FileConflict { all: true, .. })
            ));
            window.press("escape", cx);
            window.render_frame(cx);
            assert_eq!(conflicts.list()[0].state, TransferState::Conflict);
            window.click("files-conflict-resume", cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::FileConflict { all: false, .. })
            ));
            window.click("files-conflict-skip", cx);
            assert_eq!(conflicts.list()[0].state, TransferState::Skipped);
            assert!(window.try_find("files-conflict-skip").is_none());
            shell.update(cx, |shell, cx| {
                shell.complete_local_directory(
                    0,
                    dir.path().join("obsolete"),
                    Ok(Vec::new()),
                    window,
                    cx,
                );
                assert_eq!(shell.files.cwd, dir.path());
                shell.focus_hosts_home(window, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("remote-files-workspace").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn sftp_drawer_conflict_prompts_and_cancels_upload(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let id = SessionId::new();
        let history = dir.path().join("conflicts.json");
        let job_id = Uuid::new_v4();
        std::fs::write(
            &history,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "jobs": [{
                    "id": job_id,
                    "batch": Uuid::new_v4(),
                    "target": TransferTarget {
                        session: id,
                        title: "Fixture".into(),
                        destination: SessionDestination {
                            host_profile_id: None,
                            address: "fixture".into(),
                            temporary_ssh: true,
                        },
                    },
                    "operation": TransferOperation::Upload {
                        local: dir.path().join("trade-center.jar"),
                        remote: "/data01/stdsv/jar/trade-center.jar".into(),
                    },
                    "state": TransferState::Conflict,
                    "bytes_done": 0,
                    "bytes_total": 1024,
                    "generation": 1,
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let conflicts = Arc::new(TransferManager::open(history, 1, runtime.handle().clone()));
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let browser = SftpBrowser::new(id, shell.lang(), window, cx);
                let mut state = SessionDrawerState::new(None, false, browser);
                state.sftp_visible = true;
                shell.session_drawers.insert(id, state);
                shell.active_view = ActiveWorkspaceView::Session(id);
                shell.active_session = Some(id);
                shell.transfer_manager = conflicts.clone();
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("files-conflict-cancel").visible());
            assert!(window.find("files-conflict-skip").visible());
            assert!(window.find("files-conflict-overwrite").visible());
            assert_eq!(
                window.find("files-conflict-cancel").label(),
                Some("Cancel Upload")
            );
            window.click("files-conflict-cancel", cx);
        })
        .unwrap();
        assert_eq!(conflicts.list()[0].state, TransferState::Cancelled);
        assert!(cx.update(|cx| shell.read(cx).active_modal.is_none()));
    }
}
