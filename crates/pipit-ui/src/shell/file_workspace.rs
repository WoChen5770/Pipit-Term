use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Local};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SessionId};
use pipit_transport::{ConflictPolicy, SftpEntry, TransferOperation, TransferState};
use pipit_ui_controls::Button;

use super::drawers::{
    format_bytes, format_transfer_route, format_transfer_size_stats, format_transfer_time,
    target_matches_host_scope,
};
use super::file_transfers::{SftpUploadKind, TransferFilter, download_operation};
use super::session_tabs::session_host_address;
use super::sftp_browser::{
    SFTP_COL_MODE_WIDTH, SFTP_COL_MTIME_WIDTH, SFTP_COL_SIZE_WIDTH, effective_sftp_columns,
    file_entry_lucide_icon, format_mode_octal, format_mtime, sftp_entry_lucide_icon,
    sftp_path_crumbs, tabular_features, visible_sftp_path_crumbs,
};
use super::{ActiveContextMenu, ActiveModal, AppShell, DragPreview, ShellAsyncMessage};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, TERMINAL_STATUS_BAR_HEIGHT_PX};
use crate::i18n::tr;
use crate::smooth_scroll::{SmoothScrollExt, smooth_scroll_area};
use crate::ui_kit::{
    ProgressTone, StatusChip, modal_shell, progress_bar, protocol_badge, segmented_option,
    segmented_shell, small_input, status_chip,
};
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

#[derive(Clone, Copy)]
enum LocalCreateKind {
    File,
    Directory,
}

pub(super) struct FileWorkspace {
    target: Option<FileWorkspaceTarget>,
    pub(super) cwd: PathBuf,
    path: Entity<InputState>,
    query: Entity<InputState>,
    path_editing: bool,
    hidden: bool,
    creating: Option<LocalCreateKind>,
    create_name: Entity<InputState>,
    create_error: Option<String>,
    entries: Vec<LocalEntry>,
    local_scroll: UniformListScrollHandle,
    remote_scroll: UniformListScrollHandle,
    selected: HashSet<PathBuf>,
    pub(super) deferred_conflict: Option<uuid::Uuid>,
    upload_drag: Option<WeakEntity<DragPreview>>,
    download_drag: Option<WeakEntity<DragPreview>>,
    error: Option<String>,
    loading: bool,
    request_id: u64,
    edit_revision: u64,
    pending_revision: Option<u64>,
    pub(super) transfers_expanded: bool,
    pub(super) transfers_filter: TransferFilter,
    pub(super) transfers_current_host_only: bool,
    pub(super) transfers_visible_limit: usize,
    _path_events: Subscription,
    _query_observer: Subscription,
    _create_events: Subscription,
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
        let query_observer = cx.observe(&query, |shell, _, cx| {
            shell.files.reset_local_scroll();
            cx.notify();
        });
        let create_name = cx.new(|cx| InputState::new(window, cx));
        let create_events = cx.subscribe(&create_name, |shell, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && !input.read(cx).is_composing() {
                shell.submit_local_create(cx);
            }
        });
        Self {
            target: None,
            cwd,
            path,
            query,
            path_editing: false,
            hidden: false,
            creating: None,
            create_name,
            create_error: None,
            entries: Vec::new(),
            local_scroll: UniformListScrollHandle::new(),
            remote_scroll: UniformListScrollHandle::new(),
            selected: HashSet::new(),
            deferred_conflict: None,
            upload_drag: None,
            download_drag: None,
            error: None,
            loading: false,
            request_id: 0,
            edit_revision: 0,
            pending_revision: None,
            transfers_expanded: false,
            transfers_filter: TransferFilter::All,
            transfers_current_host_only: false,
            transfers_visible_limit: 100,
            _path_events: path_events,
            _query_observer: query_observer,
            _create_events: create_events,
        }
    }

    pub(super) fn session(&self) -> Option<SessionId> {
        match self.target {
            Some(FileWorkspaceTarget::Session(id)) => Some(id),
            _ => None,
        }
    }

    pub(super) fn refresh_placeholder(
        &self,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) {
        self.query.update(cx, |query, cx| {
            query.set_placeholder(tr(lang, "Filter…", "筛选…"), window, cx);
        });
    }

    pub(super) fn is_interacting(&self, window: &Window, cx: &App) -> bool {
        [&self.path, &self.query, &self.create_name]
            .iter()
            .any(|input| {
                let input = input.read(cx);
                input.is_composing() || input.focus_handle(cx).is_focused(window)
            })
    }

    pub(super) fn close(&mut self) {
        self.reset_scrolls();
        self.selected.clear();
        self.deferred_conflict = None;
        self.target = None;
        self.upload_drag = None;
        self.download_drag = None;
        self.creating = None;
        self.create_error = None;
    }

    fn reset_uniform_scroll(handle: &UniformListScrollHandle) {
        let mut state = handle.0.borrow_mut();
        state.deferred_scroll_to_item = None;
        state.base_handle.set_offset(point(px(0.0), px(0.0)));
    }

    fn normalize_uniform_scroll(handle: &UniformListScrollHandle) {
        let state = handle.0.borrow();
        let offset = state.base_handle.offset();
        if offset.y > px(0.0) {
            state.base_handle.set_offset(point(offset.x, px(0.0)));
        }
    }

    pub(super) fn reset_local_scroll(&mut self) {
        Self::reset_uniform_scroll(&self.local_scroll);
    }

    pub(super) fn reset_remote_scroll(&mut self) {
        Self::reset_uniform_scroll(&self.remote_scroll);
    }

    pub(super) fn reset_scrolls(&mut self) {
        self.reset_local_scroll();
        self.reset_remote_scroll();
    }

    fn local_directory_ready(&self) -> bool {
        !self.loading && self.error.is_none()
    }

    fn filter_query(&self, cx: &App) -> String {
        self.query.read(cx).value().trim().to_lowercase()
    }

    fn matches_entry(&self, entry: &LocalEntry, query: &str) -> bool {
        (self.hidden || !entry.name.starts_with('.')) && entry.matches_filter(query)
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

fn create_local_entry(directory: &Path, name: &str, kind: LocalCreateKind) -> Result<(), String> {
    let name = safe_download_name(name).ok_or_else(|| "Invalid file name".to_owned())?;
    let path = directory.join(name);
    match kind {
        LocalCreateKind::File => std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(|_| ()),
        LocalCreateKind::Directory => std::fs::create_dir(path),
    }
    .map_err(|error| error.to_string())
}

impl AppShell {
    fn begin_local_create(
        &mut self,
        kind: LocalCreateKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files.creating = Some(kind);
        self.files.create_error = None;
        let lang = self.lang();
        self.files.create_name.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(
                match kind {
                    LocalCreateKind::File => tr(lang, "File name", "文件名"),
                    LocalCreateKind::Directory => tr(lang, "Folder name", "文件夹名"),
                },
                window,
                cx,
            );
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn submit_local_create(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.files.creating else {
            return;
        };
        let name = self.files.create_name.read(cx).value().to_string();
        if safe_download_name(&name).is_none() {
            self.files.create_error = Some(
                tr(
                    self.lang(),
                    "Enter a valid file or folder name",
                    "请输入有效的文件或文件夹名称",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        match create_local_entry(&self.files.cwd, &name, kind) {
            Ok(()) => {
                self.files.creating = None;
                self.files.create_error = None;
                self.load_local_directory(self.files.cwd.clone(), cx);
            }
            Err(error) => {
                self.files.create_error = Some(error);
                cx.notify();
            }
        }
    }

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
        if let Some(session) = self.contextual_session()
            && self.open_adb_session_files(session, window, cx)
        {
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
        self.files.reset_scrolls();
        self.files.target = Some(target);
        self.files.upload_drag = None;
        self.files.download_drag = None;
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
        self.files.creating = None;
        self.files.create_error = None;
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
                let directory_changed = path != self.files.cwd;
                let keep_selection = !directory_changed;
                self.files.cwd = path;
                self.files.entries = entries;
                if directory_changed {
                    self.files.reset_local_scroll();
                }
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
                    self.files.path_editing = false;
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

    fn render_local_path(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.files.path_editing {
            return div()
                .flex_1()
                .min_w_0()
                .child(small_input(&self.files.path).id("files-local-path"))
                .into_any_element();
        }
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let crumbs = sftp_path_crumbs(&self.files.cwd.to_string_lossy());
        let (hidden, visible) = visible_sftp_path_crumbs(&crumbs);
        let last = visible.len().saturating_sub(1);
        let mut trail = h_flex()
            .id("files-local-path-breadcrumb")
            .flex_1()
            .min_w_0()
            .h(palette.style.control_h_sm())
            .items_center()
            .gap(px(1.0))
            .overflow_hidden();
        for (index, crumb) in visible.into_iter().enumerate() {
            if index > 0 {
                trail = trail.child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(11.0))
                        .text_color(palette.text_faint),
                );
            }
            if index == 1 && !hidden.is_empty() {
                let paths: Vec<_> = hidden.iter().map(|crumb| crumb.path.clone()).collect();
                let shell = cx.weak_entity();
                trail = trail
                    .child(
                        Button::new("files-local-crumb-overflow")
                            .ghost()
                            .xsmall()
                            .flex_shrink_0()
                            .icon(IconName::Ellipsis)
                            .accessibility_label(tr(lang, "More parent folders", "更多上级目录"))
                            .tooltip(tr(lang, "More parent folders", "更多上级目录"))
                            .dropdown_menu(move |menu, _, _| {
                                paths.iter().fold(menu, |menu, path| {
                                    let shell = shell.clone();
                                    let target = PathBuf::from(path);
                                    menu.item(PopupMenuItem::new(path.clone()).on_click(
                                        move |_, _, cx| {
                                            let _ = shell.update(cx, |shell, cx| {
                                                shell.load_local_directory(target.clone(), cx);
                                            });
                                        },
                                    ))
                                })
                            }),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(px(11.0))
                            .text_color(palette.text_faint),
                    );
            }
            let current = index == last;
            let mut element = h_flex()
                .id(SharedString::from(format!(
                    "files-local-crumb-{}",
                    crumb.path
                )))
                .min_w_0()
                .px(px(4.0))
                .h(px(22.0))
                .items_center()
                .rounded(palette.radius_badge())
                .text_size(palette.font_caption())
                .font_weight(if current {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if current {
                    palette.text_primary
                } else {
                    palette.text_secondary
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .child(crumb.label),
                );
            if !current {
                let target = PathBuf::from(crumb.path);
                element = element
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.hover).text_color(palette.text_primary))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.load_local_directory(target.clone(), cx);
                    }));
            }
            trail = trail.child(element.test_support());
        }
        trail.test_support().into_any_element()
    }

    fn selected_local_entries(&self, cx: &App) -> Vec<&LocalEntry> {
        if !self.files.local_directory_ready() {
            return vec![];
        }
        let query = self.files.filter_query(cx);
        self.files
            .entries
            .iter()
            .filter(|entry| {
                self.files.selected.contains(&entry.path) && self.files.matches_entry(entry, &query)
            })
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
        self.files.transfers_expanded = true;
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
        if session.is_none() && !matches!(self.active_modal, Some(ActiveModal::FileConflict { .. }))
        {
            self.files.deferred_conflict = None;
            return;
        }
        let jobs = self.transfer_manager.list();
        if let Some(ActiveModal::FileConflict { job, .. }) = &self.active_modal {
            if jobs.iter().any(|other| {
                other.id == job.id
                    && other.state == TransferState::Conflict
                    && !other.operation.is_stream()
                    && !other.operation.is_file_operation()
            }) {
                return;
            }
            self.active_modal = None;
        }
        let Some(job) = session.and_then(|session| {
            jobs.into_iter().find(|job| {
                job.target.session == session
                    && job.state == TransferState::Conflict
                    && !job.operation.is_stream()
                    && !job.operation.is_file_operation()
            })
        }) else {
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
        if job.id != job_id {
            return;
        }
        if policy == ConflictPolicy::Skip {
            self.transfer_manager.skip_conflict(job_id, *all);
        } else if !self
            .transfer_connection_for_target(&job.target)
            .is_some_and(|(target, connection)| {
                self.transfer_manager
                    .restart(job_id, &target, connection, Some(policy), *all)
            })
        {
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
        if job.id != job_id {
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
        let ready = self.transfer_connection_for_target(&job.target).is_some();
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
            .text_size(p.font_subtitle())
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
        let explanation = if lang.is_zh() {
            format!(
                "{}{}",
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
            )
        } else {
            format!(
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
            )
        };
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
            .text_size(p.font_item())
            .text_color(p.text_secondary)
            .child(
                div()
                    .text_size(p.font_body())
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
                    .font_family(ui_mono_font())
                    .text_size(p.font_caption())
                    .text_color(p.text_muted)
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
        FileWorkspace::normalize_uniform_scroll(&self.files.local_scroll);
        FileWorkspace::normalize_uniform_scroll(&self.files.remote_scroll);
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
        let row_h = p.style.row_height(32.0, 28.0);
        let toolbar_min_h = p.style.control_h_sm() * 2.0 + px(24.0);

        let header = h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .gap(px(transfer_controls_width))
            .py(px(16.0))
            .px(px(20.0))
            .child(
                crate::ui_kit::workspace_page_title(tr(lang, "File Transfer", "文件传输"), &p)
                    .flex_1(),
            )
            .when_some(host, |header, (name, address)| {
                let label = address
                    .as_ref()
                    .map_or_else(|| name.clone(), |address| format!("{name} · {address}"));
                header.child(
                    h_flex()
                        .id("files-remote-host")
                        .aria_label(label)
                        .flex_1()
                        .min_w_0()
                        .gap(px(SPACE_2))
                        .items_center()
                        .child(
                            div()
                                .id("files-remote-host-name")
                                .min_w_0()
                                .truncate()
                                .text_size(p.font_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(name)
                                .test_support(),
                        )
                        .when_some(address, |host, address| {
                            host.child(
                                div()
                                    .id("files-remote-host-address")
                                    .min_w_0()
                                    .truncate()
                                    .font_family(ui_mono_font())
                                    .text_size(p.font_caption())
                                    .text_color(p.text_muted)
                                    .child(address)
                                    .test_support(),
                            )
                        })
                        .test_support(),
                )
            });

        let query = self.files.filter_query(cx);
        let mut visible_indices = Vec::new();
        let mut file_count = 0usize;
        let mut folder_count = 0usize;
        for (idx, entry) in self.files.entries.iter().enumerate() {
            if self.files.matches_entry(entry, &query) {
                visible_indices.push(idx);
                if entry.is_file {
                    file_count += 1;
                }
                if entry.is_dir {
                    folder_count += 1;
                }
            }
        }
        let local_count = visible_indices.len();
        let drag_session = id.filter(|_| ready && self.files.local_directory_ready());
        let upload_dragging = can_upload
            && cx.has_active_drag()
            && self
                .files
                .upload_drag
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some();
        let download_dragging = ready
            && self.files.local_directory_ready()
            && cx.has_active_drag()
            && self
                .files
                .download_drag
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some();

        let local_parent = self.files.cwd.parent().map(Path::to_path_buf);
        let local_scroll_view: AnyElement =
            if self.files.loading || visible_indices.is_empty() {
                let mut local_list = v_flex().w_full().min_w_0().gap(px(2.0));
                if let Some(parent) = local_parent {
                    local_list = local_list.child(
                        h_flex()
                            .id("local-parent")
                            .w_full()
                            .h(row_h)
                            .overflow_hidden()
                            .px(px(8.0))
                            .gap(px(6.0))
                            .rounded(p.radius_control())
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(move |style| style.bg(p.hover))
                            .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
                                if event.click_count() >= 2 {
                                    shell.load_local_directory(parent.clone(), cx);
                                }
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.0))
                                    .items_center()
                                    .child(div().w(px(16.0)).flex_shrink_0())
                                    .child(
                                        Icon::new(IconName::FolderOpen)
                                            .xsmall()
                                            .text_color(p.accent_ink(p.card)),
                                    )
                                    .child(
                                        div()
                                            .text_size(p.font_item())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(".."),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(p.font_caption())
                                    .text_color(p.text_muted)
                                    .child(tr(lang, "Parent", "上级目录")),
                            )
                            .test_support(),
                    );
                }
                if self.files.loading {
                    local_list = local_list.child(
                        div()
                            .p(px(8.0))
                            .text_size(p.font_caption())
                            .text_color(p.text_muted)
                            .child(tr(lang, "Loading local directory…", "正在加载本地目录…")),
                    );
                } else {
                    let label = if self.files.entries.is_empty() {
                        tr(lang, "(Empty directory)", "（空目录）")
                    } else {
                        tr(lang, "No matching files", "没有匹配的文件")
                    };
                    local_list = local_list.child(
                        div()
                            .p(px(8.0))
                            .text_size(p.font_caption())
                            .text_color(p.text_muted)
                            .child(label),
                    );
                }
                div()
                    .id("files-local-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(8.0))
                    .overflow_y_scroll()
                    .child(local_list)
                    .smooth_y_scroll("files-local-scroll")
                    .into_any_element()
            } else {
                let has_parent = local_parent.is_some();
                let local_item_count = usize::from(has_parent) + visible_indices.len();
                smooth_scroll_area(
                    "files-local-scroll",
                    &self.files.local_scroll,
                    uniform_list(
                        "files-local-scroll",
                        local_item_count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                            let p = UiSemanticPalette::current(cx);
                            let lang = this.lang();
                            let row_h = p.style.row_height(32.0, 28.0);
                            let drag_shell = cx.weak_entity();
                            let mut items = Vec::with_capacity(range.len());
                            for ix in range {
                                if has_parent && ix == 0 {
                                    if let Some(parent) = local_parent.clone() {
                                        items.push(
                                    div()
                                        .w_full()
                                        .pb(px(2.0))
                                        .child(
                                            h_flex()
                                                .id("local-parent")
                                                .w_full()
                                                .h(row_h)
                                                .overflow_hidden()
                                                .px(px(8.0))
                                                .gap(px(6.0))
                                                .rounded(p.radius_control())
                                                .items_center()
                                                .justify_between()
                                                .cursor_pointer()
                                                .hover(move |style| style.bg(p.hover))
                                                .on_click(cx.listener(
                                                    move |shell, event: &ClickEvent, _, cx| {
                                                        if event.click_count() >= 2 {
                                                            shell.load_local_directory(
                                                                parent.clone(),
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .gap(px(6.0))
                                                        .items_center()
                                                        .child(div().w(px(16.0)).flex_shrink_0())
                                                        .child(
                                                            Icon::new(IconName::FolderOpen)
                                                                .xsmall()
                                                                .text_color(p.accent_ink(p.card)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(p.font_item())
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(p.text_primary)
                                                                .child(".."),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(p.font_caption())
                                                        .text_color(p.text_muted)
                                                        .child(tr(lang, "Parent", "上级目录")),
                                                )
                                                .test_support(),
                                        )
                                        .into_any_element(),
                                );
                                    }
                                    continue;
                                }
                                let Some(&entry_idx) =
                                    visible_indices.get(ix - usize::from(has_parent))
                                else {
                                    continue;
                                };
                                let Some(entry) = this.files.entries.get(entry_idx) else {
                                    continue;
                                };
                                let path = entry.path.clone();
                                let is_dir = entry.is_dir;
                                let (entry_icon, entry_icon_color) =
                                    file_entry_lucide_icon(&entry.name, is_dir, &p);
                                let selected = this.files.selected.contains(&path);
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
                                items.push(
                            div()
                                .w_full()
                                .pb(px(2.0))
                                .child(
                                    h_flex()
                                        .id(SharedString::from(format!(
                                            "local-entry-{}",
                                            entry.path.display()
                                        )))
                                        .w_full()
                                        .min_w_0()
                                        .h(row_h)
                                        .px(px(8.0))
                                        .gap(px(6.0))
                                        .items_center()
                                        .rounded(p.radius_control())
                                        .cursor_pointer()
                                        .when(selected, |row| row.bg(p.active_pill))
                                        .when(!selected, |row| {
                                            row.hover(move |row| row.bg(p.hover))
                                        })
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
                                                            .map(|name| {
                                                                name.to_string_lossy().into_owned()
                                                            })
                                                            .unwrap_or_else(|| {
                                                                drag.path.display().to_string()
                                                            });
                                                        let preview = cx.new(|_| {
                                                            DragPreview::new(preview_label)
                                                        });
                                                        if let Some(shell) = shell.upgrade() {
                                                            shell.update(cx, |shell, cx| {
                                                                if !shell
                                                                    .files
                                                                    .selected
                                                                    .contains(&drag.path)
                                                                {
                                                                    shell.files.selected =
                                                                        HashSet::from([
                                                                            drag.path.clone(),
                                                                        ]);
                                                                }
                                                                shell.files.upload_drag =
                                                                    Some(preview.downgrade());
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
                                            cx.listener(
                                                move |shell, event: &MouseDownEvent, window, cx| {
                                                    cx.stop_propagation();
                                                    if !shell
                                                        .files
                                                        .selected
                                                        .contains(&menu_entry.path)
                                                    {
                                                        shell.files.selected = HashSet::from([
                                                            menu_entry.path.clone(),
                                                        ]);
                                                    }
                                                    shell.context_menu_selected = 0;
                                                    shell.active_context_menu =
                                                        Some(ActiveContextMenu::LocalEntry {
                                                            entry: menu_entry.clone(),
                                                            position: event.position,
                                                            upload: shell
                                                                .files
                                                                .session()
                                                                .is_some_and(|id| {
                                                                    shell
                                                                        .ready_sftp_directory(id)
                                                                        .is_some()
                                                                })
                                                                && (menu_entry.is_file
                                                                    || menu_entry.is_dir),
                                                        });
                                                    window.focus(&shell.focus_handle, cx);
                                                    cx.notify();
                                                },
                                            ),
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
                                                        shell
                                                            .files
                                                            .selected
                                                            .insert(check_path.clone());
                                                    } else {
                                                        shell.files.selected.remove(&check_path);
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                        )
                                        .on_click(cx.listener(
                                            move |shell, event: &ClickEvent, _, cx| {
                                                if is_dir && event.click_count() >= 2 {
                                                    shell.load_local_directory(path.clone(), cx);
                                                } else {
                                                    shell.files.selected =
                                                        HashSet::from([path.clone()]);
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(8.0))
                                                .items_center()
                                                .overflow_hidden()
                                                .child(
                                                    Icon::new(entry_icon)
                                                        .xsmall()
                                                        .text_color(entry_icon_color),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .truncate()
                                                        .text_size(p.font_item())
                                                        .text_color(p.text_primary)
                                                        .child(entry.name.clone()),
                                                ),
                                        )
                                        .when(panel_width >= 290.0, |row| {
                                            row.child(local_cell_mono(size, 68.0, true, p))
                                        })
                                        .when(panel_width >= 370.0, |row| {
                                            row.child(local_cell(kind.to_owned(), 54.0, p))
                                        })
                                        .when(panel_width >= 460.0, |row| {
                                            row.child(local_cell_mono(modified, 92.0, true, p))
                                        })
                                        .test_support(),
                                )
                                .into_any_element(),
                        );
                            }
                            items
                        }),
                    )
                    .track_scroll(&self.files.local_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(8.0)),
                )
                .into_any_element()
            };
        let local_error = self.files.error.clone();
        let local_cwd = self.files.cwd.clone();
        let count_label = |count| {
            if lang.is_zh() {
                format!("{count} 项")
            } else {
                format!("{count} items")
            }
        };
        let create_shell = cx.weak_entity();
        let hidden_label = if self.files.hidden {
            tr(lang, "Hide Hidden Files", "不显示隐藏文件")
        } else {
            tr(lang, "Show Hidden Files", "显示隐藏文件")
        };
        let toggle_active_ink = p.accent_ink(p.canvas.blend(p.accent_soft));
        let local = v_flex()
            .id("files-local-panel")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .drag_over::<RemoteDrag>(move |style, drag, _, _| {
                if Some(drag.session) == id {
                    style.bg(p.accent.opacity(0.08))
                } else {
                    style
                }
            })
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
                v_flex()
                    .w_full()
                    .min_h(toolbar_min_h)
                    .flex_shrink_0()
                    .justify_center()
                    .p(px(8.0))
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .items_center()
                            .child(protocol_badge(tr(lang, "Local", "本地"), &p))
                            .child(self.render_local_path(cx))
                            .child(
                                Button::new("files-local-path-edit")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .tab_stop(true)
                                    .icon(if self.files.path_editing {
                                        Icon::new(IconName::Close)
                                    } else {
                                        Icon::new(LucideIcon::Pencil)
                                    })
                                    .accessibility_label(if self.files.path_editing {
                                        tr(lang, "Cancel Path Editing", "取消编辑路径")
                                    } else {
                                        tr(lang, "Edit Path", "编辑路径")
                                    })
                                    .tooltip(if self.files.path_editing {
                                        tr(lang, "Cancel Path Editing", "取消编辑路径")
                                    } else {
                                        tr(
                                            lang,
                                            "Edit path · Type a directory to jump",
                                            "编辑路径 · 手动输入目录跳转",
                                        )
                                    })
                                    .on_click(cx.listener(|shell, _, window, cx| {
                                        shell.files.path_editing = !shell.files.path_editing;
                                        if shell.files.path_editing {
                                            let value =
                                                shell.files.cwd.to_string_lossy().into_owned();
                                            shell.files.path.update(cx, |input, cx| {
                                                input.set_value(value, window, cx);
                                                input.focus(window, cx);
                                            });
                                        } else {
                                            window.focus(&shell.focus_handle, cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .w(px((panel_width * 0.26).clamp(72.0, 140.0)))
                                    .flex_shrink_0()
                                    .min_w_0()
                                    .child(
                                        small_input(&self.files.query)
                                            .id("files-local-filter-input"),
                                    ),
                            )
                            .child(
                                Button::new("files-local-refresh")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .icon(IconName::RefreshCw)
                                    .tooltip(tr(lang, "Refresh", "刷新"))
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        shell.load_local_directory(local_cwd.clone(), cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .items_center()
                            .child(
                                h_flex()
                                    .id("files-local-counts")
                                    .min_w_0()
                                    .gap(px(SPACE_2))
                                    .items_center()
                                    .font_features(tabular_features())
                                    .text_size(p.font_micro())
                                    .text_color(p.text_muted)
                                    .child(
                                        div()
                                            .id("files-local-total-count")
                                            .aria_label(count_label(local_count))
                                            .whitespace_nowrap()
                                            .child(count_label(local_count))
                                            .test_support(),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(px(3.0))
                                            .items_center()
                                            .child(Icon::new(IconName::File).xsmall())
                                            .child(
                                                div()
                                                    .id("files-local-file-count")
                                                    .aria_label(count_label(file_count))
                                                    .whitespace_nowrap()
                                                    .child(count_label(file_count))
                                                    .test_support(),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(px(3.0))
                                            .items_center()
                                            .child(Icon::new(IconName::Folder).xsmall())
                                            .child(
                                                div()
                                                    .id("files-local-folder-count")
                                                    .aria_label(count_label(folder_count))
                                                    .whitespace_nowrap()
                                                    .child(count_label(folder_count))
                                                    .test_support(),
                                            ),
                                    )
                                    .test_support(),
                            )
                            .child(div().flex_1().min_w_0())
                            .child(
                                Button::new("files-local-new")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .tab_stop(true)
                                    .icon(IconName::Plus)
                                    .label(tr(lang, "New", "新建"))
                                    .dropdown_menu(move |menu, _, _| {
                                        [
                                            (
                                                LocalCreateKind::File,
                                                tr(lang, "New File", "新建文件"),
                                            ),
                                            (
                                                LocalCreateKind::Directory,
                                                tr(lang, "New Folder", "新建文件夹"),
                                            ),
                                        ]
                                        .into_iter()
                                        .fold(
                                            menu,
                                            |menu, (kind, label)| {
                                                let shell = create_shell.clone();
                                                menu.item(PopupMenuItem::new(label).on_click(
                                                    move |_, window, cx| {
                                                        let _ = shell.update(cx, |shell, cx| {
                                                            shell.begin_local_create(
                                                                kind, window, cx,
                                                            );
                                                        });
                                                    },
                                                ))
                                            },
                                        )
                                    }),
                            )
                            .child(
                                Button::new("files-local-hidden")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .when(self.files.hidden, |button| {
                                        button.bg(p.accent_soft).text_color(toggle_active_ink)
                                    })
                                    .icon(
                                        Icon::new(if self.files.hidden {
                                            IconName::Eye
                                        } else {
                                            IconName::EyeOff
                                        })
                                        .xsmall()
                                        .when(self.files.hidden, |icon| {
                                            icon.text_color(toggle_active_ink)
                                        }),
                                    )
                                    .accessibility_label(hidden_label)
                                    .tooltip(hidden_label)
                                    .on_click(cx.listener(|shell, _, _, cx| {
                                        shell.files.hidden = !shell.files.hidden;
                                        shell.files.reset_local_scroll();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when_some(self.files.creating, |toolbar, kind| {
                        toolbar.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(SPACE_1))
                                .items_center()
                                .child(div().flex_1().min_w_0().child(
                                    small_input(&self.files.create_name).id("files-local-new-name"),
                                ))
                                .child(
                                    Button::new("files-local-create")
                                        .primary()
                                        .xsmall()
                                        .icon(IconName::Check)
                                        .label(match kind {
                                            LocalCreateKind::File => {
                                                tr(lang, "Create File", "创建文件")
                                            }
                                            LocalCreateKind::Directory => {
                                                tr(lang, "Create Folder", "创建文件夹")
                                            }
                                        })
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.submit_local_create(cx)
                                        })),
                                )
                                .child(
                                    Button::new("files-local-create-cancel")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .tooltip(tr(lang, "Cancel", "取消"))
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.files.creating = None;
                                            shell.files.create_error = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    .when_some(self.files.create_error.clone(), |toolbar, error| {
                        toolbar.child(
                            div()
                                .text_size(p.font_caption())
                                .text_color(p.danger_fg)
                                .child(error),
                        )
                    }),
            )
            .child(local_header(panel_width, lang, p))
            .when_some(local_error, |col, error| {
                col.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .text_size(p.font_caption())
                        .text_color(p.danger_fg)
                        .child(error),
                )
            })
            .child(local_scroll_view)
            .when(download_dragging, |panel| {
                panel.child(transfer_drop_overlay(
                    "files-download-hint",
                    IconName::ArrowDown,
                    tr(lang, "Drop here to download", "拖动到此处下载"),
                    &p,
                ))
            })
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
            .bg(p.bg_2)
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
                Some(id) if self.session_supports_sftp(id) => {
                    if let Some(st) = self.session_drawers.get(&id).filter(|st| st.ssh_conn.is_some()) {
                        let cwd = st.sftp_navigation.cwd.clone();
                        let parent_dir = if cwd == "/" {
                            "/".to_string()
                        } else {
                            let trimmed = cwd.trim_end_matches('/');
                            match trimmed.rfind('/') {
                                Some(0) | None => "/".to_string(),
                                Some(idx) => trimmed[..idx].to_string(),
                            }
                        };
                        let remote_entries = st.browser.entries(&st.sftp_entries, cx);
                        let can_transfer = st.sftp.is_some()
                            && st.sftp_navigation.pending.is_none()
                            && st.sftp_error.is_none();
                        let columns = self.sftp_columns(true);
                        let inner_width = (panel_width - 16.0).max(0.0);
                        let (show_size, show_permissions, show_modified) =
                            effective_sftp_columns(columns, inner_width);

                        let remote_scroll_view: AnyElement = if st.sftp_navigation.pending.is_some()
                            || st.sftp_error.is_some()
                            || remote_entries.is_empty()
                        {
                            let mut remote_list = v_flex().w_full().min_w_0().gap(px(2.0));
                            if st.sftp_navigation.pending.is_some() {
                                remote_list = remote_list.child(
                                    div()
                                        .p(px(8.0))
                                        .text_size(p.font_caption())
                                        .text_color(p.text_muted)
                                        .child(tr(
                                            lang,
                                            "Loading remote directory…",
                                            "正在加载远程目录…",
                                        )),
                                );
                            } else if let Some(ref err) = st.sftp_error {
                                remote_list = remote_list.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .p(px(8.0))
                                        .text_size(p.font_caption())
                                        .text_color(p.danger_fg)
                                        .child(err.clone()),
                                );
                            } else {
                                if cwd != "/" {
                                    let up_dir = parent_dir.clone();
                                    remote_list = remote_list.child(
                                        h_flex()
                                            .id("sftp-ent-parent")
                                            .w_full()
                                            .min_w_0()
                                            .h(row_h)
                                            .overflow_hidden()
                                            .px(px(8.0))
                                            .gap(px(6.0))
                                            .rounded(p.radius_control())
                                            .items_center()
                                            .justify_between()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(p.hover))
                                            .on_click(cx.listener(
                                                move |this, event: &ClickEvent, _, cx| {
                                                    if event.click_count() >= 2 {
                                                        this.navigate_sftp_dir_manually(
                                                            id,
                                                            up_dir.clone(),
                                                            cx,
                                                        );
                                                    }
                                                },
                                            ))
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap(px(6.0))
                                                    .items_center()
                                                    .child(div().w(px(16.0)).flex_shrink_0())
                                                    .child(
                                                        Icon::new(IconName::FolderOpen)
                                                            .xsmall()
                                                            .text_color(p.accent_ink(p.card)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(p.font_item())
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(p.text_primary)
                                                            .child(".."),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(p.font_caption())
                                                    .text_color(p.text_muted)
                                                    .child(tr(lang, "Parent", "上级目录")),
                                            )
                                            .test_support(),
                                    );
                                }
                                remote_list = remote_list.child(
                                    div()
                                        .p(px(8.0))
                                        .text_size(p.font_caption())
                                        .text_color(p.text_muted)
                                        .child(if st.sftp_entries.is_empty() {
                                            tr(lang, "(Empty directory)", "（空目录）")
                                        } else {
                                            tr(
                                                lang,
                                                "No matching files",
                                                "没有符合筛选条件的文件",
                                            )
                                        }),
                                );
                            }
                            div()
                                .id("files-remote-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .p(px(8.0))
                                .overflow_y_scroll()
                                .child(remote_list)
                                .smooth_y_scroll("files-remote-scroll")
                                .into_any_element()
                        } else {
                            let has_parent = cwd != "/";
                            let remote_item_count = usize::from(has_parent) + remote_entries.len();
                            smooth_scroll_area(
                                "files-remote-scroll",
                                &self.files.remote_scroll,
                                uniform_list(
                                    "files-remote-scroll",
                                    remote_item_count,
                                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                    let p = UiSemanticPalette::current(cx);
                                    let lang = this.lang();
                                    let row_h = p.style.row_height(32.0, 28.0);
                                    let drag_shell = cx.weak_entity();
                                    let mut items = Vec::with_capacity(range.len());
                                    for ix in range {
                                        if has_parent && ix == 0 {
                                            let up_dir = parent_dir.clone();
                                            items.push(
                                                div()
                                                    .w_full()
                                                    .pb(px(2.0))
                                                    .child(
                                                        h_flex()
                                                            .id("sftp-ent-parent")
                                                            .w_full()
                                                            .min_w_0()
                                                            .h(row_h)
                                                            .overflow_hidden()
                                                            .px(px(8.0))
                                                            .gap(px(6.0))
                                                            .rounded(p.radius_control())
                                                            .items_center()
                                                            .justify_between()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(p.hover))
                                                            .on_click(cx.listener(
                                                                move |this, event: &ClickEvent, _, cx| {
                                                                    if event.click_count() >= 2 {
                                                                        this.navigate_sftp_dir_manually(
                                                                            id,
                                                                            up_dir.clone(),
                                                                            cx,
                                                                        );
                                                                    }
                                                                },
                                                            ))
                                                            .child(
                                                                h_flex()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .gap(px(6.0))
                                                                    .items_center()
                                                                    .child(div().w(px(16.0)).flex_shrink_0())
                                                                    .child(
                                                                        Icon::new(IconName::FolderOpen)
                                                                            .xsmall()
                                                                            .text_color(p.accent_ink(p.card)),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(p.font_item())
                                                                            .font_weight(FontWeight::MEDIUM)
                                                                            .text_color(p.text_primary)
                                                                            .child(".."),
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .text_size(p.font_caption())
                                                                    .text_color(p.text_muted)
                                                                    .child(tr(lang, "Parent", "上级目录")),
                                                            )
                                                            .test_support(),
                                                    )
                                                    .into_any_element(),
                                            );
                                            continue;
                                        }
                                        let Some(entry) = remote_entries.get(ix - usize::from(has_parent))
                                        else {
                                            continue;
                                        };
                                        let remote_drag_shell = drag_shell.clone();
                                        let e_path = entry.path.clone();
                                        let ctx_entry = entry.clone();
                                        let dbl_entry = entry.clone();
                                        let e_is_dir = entry.is_dir;
                                        let is_selected = this
                                            .session_drawers
                                            .get(&id)
                                            .is_some_and(|st| st.browser.checked.contains(&entry.path));
                                        let check_entry = entry.clone();
                                        let (icon_name, icon_color) = sftp_entry_lucide_icon(entry, &p);
                                        let size_str = if e_is_dir {
                                            "—".to_string()
                                        } else {
                                            format_bytes(entry.size)
                                        };
                                        let mode_str = entry
                                            .permissions
                                            .map(format_mode_octal)
                                            .unwrap_or_else(|| "—".to_owned());
                                        let mtime_str = format_mtime(entry.mtime);

                                        items.push(
                                            div()
                                                .w_full()
                                                .pb(px(2.0))
                                                .child(
                                                    h_flex()
                                                        .id(SharedString::from(format!("sftp-ent-{}", entry.path)))
                                                        .w_full()
                                                        .min_w_0()
                                                        .h(row_h)
                                                        .overflow_hidden()
                                                        .px(px(8.0))
                                                        .gap(px(6.0))
                                                        .rounded(p.radius_control())
                                                        .items_center()
                                                        .cursor_pointer()
                                                        .when(is_selected, |el| el.bg(p.active_pill))
                                                        .when(!is_selected, |el| el.hover(move |s| s.bg(p.hover)))
                                                        .on_drag(
                                                            RemoteDrag {
                                                                session: id,
                                                                entry: entry.clone(),
                                                            },
                                                            move |drag, _, _, cx| {
                                                                let preview_label =
                                                                    if drag.entry.name.trim().is_empty() {
                                                                        drag.entry.path.clone()
                                                                    } else {
                                                                        drag.entry.name.clone()
                                                                    };
                                                                let preview =
                                                                    cx.new(|_| DragPreview::new(preview_label));
                                                                if let Some(shell) = remote_drag_shell.upgrade() {
                                                                    shell.update(cx, |shell, cx| {
                                                                        shell.files.download_drag =
                                                                            Some(preview.downgrade());
                                                                        cx.notify();
                                                                    });
                                                                }
                                                                preview
                                                            },
                                                        )
                                                        .on_mouse_down(
                                                            MouseButton::Right,
                                                            cx.listener(
                                                                move |this, event: &MouseDownEvent, window, cx| {
                                                                    cx.stop_propagation();
                                                                    this.select_sftp_entry(
                                                                        id,
                                                                        ctx_entry.clone(),
                                                                        cx,
                                                                    );
                                                                    this.context_menu_selected = 0;
                                                                    this.active_context_menu =
                                                                        Some(ActiveContextMenu::SftpEntry {
                                                                            session_id: id,
                                                                            entry: ctx_entry.clone(),
                                                                            position: event.position,
                                                                        });
                                                                    window.focus(&this.focus_handle, cx);
                                                                    cx.notify();
                                                                },
                                                            ),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, event: &ClickEvent, window, cx| {
                                                                if e_is_dir && event.click_count() >= 2 {
                                                                    this.navigate_sftp_dir_manually(
                                                                        id,
                                                                        e_path.clone(),
                                                                        cx,
                                                                    );
                                                                } else if !e_is_dir && event.click_count() >= 2 {
                                                                    this.open_remote_editor(
                                                                        id, &dbl_entry, false, window, cx,
                                                                    );
                                                                } else {
                                                                    this.select_sftp_entry(
                                                                        id,
                                                                        dbl_entry.clone(),
                                                                        cx,
                                                                    );
                                                                }
                                                            },
                                                        ))
                                                        .child(
                                                            Checkbox::new(SharedString::from(format!(
                                                                "remote-check-{}",
                                                                entry.path
                                                            )))
                                                            .small()
                                                            .accessibility_label(entry.name.clone())
                                                            .checked(is_selected)
                                                            .on_change(cx.listener(
                                                                move |shell, checked: &bool, _, cx| {
                                                                    cx.stop_propagation();
                                                                    if let Some(state) =
                                                                        shell.session_drawers.get_mut(&id)
                                                                    {
                                                                        let browser = &mut state.browser;
                                                                        if *checked {
                                                                            browser
                                                                                .checked
                                                                                .insert(check_entry.path.clone());
                                                                        } else {
                                                                            browser
                                                                                .checked
                                                                                .remove(&check_entry.path);
                                                                        }
                                                                        browser.selected = None;
                                                                        cx.notify();
                                                                    }
                                                                },
                                                            )),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .flex_1()
                                                                .min_w(px(72.0))
                                                                .gap(px(6.0))
                                                                .items_center()
                                                                .overflow_hidden()
                                                                .child(
                                                                    div().flex_shrink_0().child(
                                                                        Icon::new(icon_name)
                                                                            .xsmall()
                                                                            .text_color(icon_color),
                                                                    ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .whitespace_nowrap()
                                                                        .truncate()
                                                                        .text_size(p.font_item())
                                                                        .text_color(p.text_primary)
                                                                        .child(entry.name.clone()),
                                                                ),
                                                        )
                                                        .when(show_size, |el| {
                                                            el.child(local_cell_mono(
                                                                size_str,
                                                                SFTP_COL_SIZE_WIDTH,
                                                                true,
                                                                p,
                                                            ))
                                                        })
                                                        .when(show_permissions, |el| {
                                                            el.child(
                                                                h_flex()
                                                                    .w(px(SFTP_COL_MODE_WIDTH))
                                                                    .flex_shrink_0()
                                                                    .justify_center()
                                                                    .child(
                                                                        div()
                                                                            .whitespace_nowrap()
                                                                            .font_family(ui_mono_font())
                                                                            .font_features(tabular_features())
                                                                            .text_size(p.font_caption())
                                                                            .text_color(p.text_muted)
                                                                            .child(mode_str),
                                                                    ),
                                                            )
                                                        })
                                                        .when(show_modified, |el| {
                                                            el.child(local_cell_mono(
                                                                mtime_str,
                                                                SFTP_COL_MTIME_WIDTH,
                                                                true,
                                                                p,
                                                            ))
                                                        })
                                                        .test_support(),
                                                )
                                                .into_any_element(),
                                        );
                                    }
                                    items
                                }),
                                )
                                .track_scroll(&self.files.remote_scroll)
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .p(px(8.0)),
                            )
                            .into_any_element()
                        };

                        v_flex()
                            .id("sftp-transfer-drop")
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .w_full()
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_h(toolbar_min_h)
                                    .flex_shrink_0()
                                    .justify_center()
                                    .p(px(8.0))
                                    .child(self.render_sftp_controls(id, st, can_transfer, true, cx)),
                            )
                            .child(self.render_sftp_table_header_in(
                                id,
                                &st.browser,
                                columns,
                                inner_width,
                                true,
                                cx,
                            ))
                            .child(remote_scroll_view)
                            .into_any_element()
                    } else {
                        div()
                            .id("files-remote-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .p(px(8.0))
                            .overflow_y_scroll()
                            .child(self.render_sftp_drawer_with_width(Some(id), panel_width, true, cx))
                            .smooth_y_scroll("files-remote-scroll")
                            .into_any_element()
                    }
                }
                Some(id) => {
                    let protocol = self
                        .session_drawers
                        .get(&id)
                        .and_then(|st| st.effective_file_transfer_protocol());
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .p(px(16.0))
                        .gap(px(8.0))
                        .when_some(protocol, |panel, protocol| {
                            panel.child(protocol_badge(protocol.label(), &p))
                        })
                        .child(
                            div()
                                .text_size(p.font_caption())
                                .text_color(p.text_muted)
                                .child(tr(
                                    lang,
                                    "Waiting for the SSH connection…",
                                    "正在等待 SSH 连接…",
                                )),
                        )
                        .when_some(self.render_ssh_status(id, cx), |panel, status| {
                            panel.child(status)
                        })
                        .into_any_element()
                }
                None => v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .gap(px(SPACE_2))
                    .p(px(24.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(36.0))
                            .rounded(p.radius_control())
                            .bg(p.accent_soft)
                            .border_1()
                            .border_color(p.accent_line)
                            .child(
                                Icon::new(IconName::FolderOpen)
                                    .small()
                                    .text_color(p.accent_ink(p.bg_1.blend(p.accent_soft))),
                            ),
                    )
                    .child(
                        div()
                            .text_size(p.font_body())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(tr(lang, "No SSH host selected", "未选择 SSH 主机")),
                    )
                    .child(
                        div()
                            .max_w(px(320.0))
                            .text_center()
                            .text_size(p.font_caption())
                            .line_height(p.style.line_height(17.5))
                            .text_color(p.text_muted)
                            .child(tr(
                                lang,
                                "Choose a saved SSH host to browse remote files and transfer between your computer and the server.",
                                "选择已保存的 SSH 主机，即可浏览远端文件并在本机与服务器之间传输。",
                            )),
                    )
                    .child(
                        Button::new("files-choose-host")
                            .small()
                            .outline()
                            .label(tr(lang, "Choose SSH Host", "选择主机"))
                            .accessibility_label(tr(lang, "Choose SSH Host", "选择 SSH 主机"))
                            .tab_stop(true)
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.open_remote_files_picker(window, cx);
                            })),
                    )
                    .into_any_element(),
            })
            .when(upload_dragging, |panel| {
                panel.child(transfer_drop_overlay(
                    "files-upload-hint",
                    IconName::ArrowUp,
                    tr(lang, "Drop here to upload", "拖动到此处上传"),
                    &p,
                ))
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
            .child(self.render_workspace_transfers_panel(id, &p, cx))
            .child(
                h_flex()
                    .w_full()
                    .h(px(TERMINAL_STATUS_BAR_HEIGHT_PX))
                    .flex_shrink_0()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .items_center()
                    .bg(p.status_bar)
                    .when(p.status_bar == p.canvas, |bar| {
                        bar.border_t_1().border_color(p.border_hairline)
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(if ready { p.success_dot } else { p.text_muted }),
                            )
                            .child(
                                div()
                                    .text_size(p.font_micro())
                                    .text_color(if ready { p.success_fg } else { p.text_muted })
                                    .child(if ready {
                                        tr(lang, "Connected", "已连接")
                                    } else {
                                        tr(lang, "Not connected", "未连接")
                                    }),
                            ),
                    )
                    .when(self.files.deferred_conflict.is_some(), |bar| {
                        bar.child(
                            Button::new("files-conflict-resume")
                                .xsmall()
                                .primary()
                                .label(tr(lang, "Resolve conflict", "处理冲突"))
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.files.deferred_conflict = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(
                        !local_selection.is_empty() || !remote_selection.is_empty(),
                        |bar| {
                            bar.child(
                                div()
                                    .text_size(p.font_micro())
                                    .text_color(p.text_muted)
                                    .child(format!(
                                        "{} {} · {} {}",
                                        tr(lang, "Local selected", "本地已选"),
                                        local_selection.len(),
                                        tr(lang, "Remote selected", "远端已选"),
                                        remote_selection.len()
                                    )),
                            )
                        },
                    ),
            )
            .test_support()
    }
}

fn transfer_drop_overlay(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    p: &UiSemanticPalette,
) -> AnyElement {
    div()
        .id(id)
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
                .border_1()
                .border_color(p.border_strong)
                .shadow_md()
                .text_color(p.accent_ink(p.popover))
                .text_size(p.font_body())
                .child(Icon::new(icon).small())
                .child(label),
        )
        .test_support()
        .into_any_element()
}

fn local_cell(value: String, width: f32, p: UiSemanticPalette) -> Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .text_size(p.font_caption())
        .text_color(p.text_muted)
        .child(value)
}

fn local_cell_mono(value: String, width: f32, align_right: bool, p: UiSemanticPalette) -> Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .font_family(ui_mono_font())
        .font_features(tabular_features())
        .text_size(p.font_caption())
        .text_color(p.text_muted)
        .when(align_right, |el| el.text_right())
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
        .px(px(16.0))
        .gap(px(6.0))
        .items_center()
        .flex_shrink_0()
        .bg(p.bg_2)
        .text_size(p.font_micro())
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_muted)
        .child(div().w(px(16.0)).flex_shrink_0())
        .child(div().flex_1().min_w_0().child(tr(lang, "Name", "名称")))
        .when(width >= 290.0, |row| {
            row.child(
                div()
                    .w(px(68.0))
                    .flex_shrink_0()
                    .text_right()
                    .child(tr(lang, "Size", "大小")),
            )
        })
        .when(width >= 370.0, |row| {
            row.child(
                div()
                    .w(px(54.0))
                    .flex_shrink_0()
                    .child(tr(lang, "Type", "类型")),
            )
        })
        .when(width >= 460.0, |row| {
            row.child(div().w(px(92.0)).flex_shrink_0().text_right().child(tr(
                lang,
                "Modified",
                "修改时间",
            )))
        })
}

impl AppShell {
    fn render_workspace_transfers_panel(
        &self,
        current_session: Option<SessionId>,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let current_scope = current_session.map(|session| {
            let destination = self
                .registry
                .get(session)
                .and_then(|handle| handle.metadata().destination);
            (session, destination)
        });
        let scope_active = self.files.transfers_current_host_only && current_scope.is_some();
        let filter_scope = if scope_active {
            current_scope.clone()
        } else {
            None
        };
        let all_jobs = self.transfer_manager.list();
        let scoped_jobs: Vec<_> = all_jobs
            .into_iter()
            .filter(|job| target_matches_host_scope(&job.target, filter_scope.as_ref()))
            .collect();
        let active_count = scoped_jobs
            .iter()
            .filter(|job| job.state.is_active())
            .count();
        let attention_count = scoped_jobs
            .iter()
            .filter(|job| TransferFilter::Attention.matches(&job.state))
            .count();
        let speed_bps: u64 = scoped_jobs
            .iter()
            .filter(|job| job.state.is_active())
            .map(|job| job.bytes_per_second)
            .sum();
        let expanded = self.files.transfers_expanded;
        let has_completed = scoped_jobs.iter().any(|job| job.state.can_clear());
        let clear_scope = filter_scope;

        let mut visible_jobs: Vec<_> = scoped_jobs
            .iter()
            .filter(|job| self.files.transfers_filter.matches(&job.state))
            .collect();
        visible_jobs.sort_by_key(|job| !job.state.is_active());
        let visible_limit = self.files.transfers_visible_limit;
        let remaining_count = visible_jobs.len().saturating_sub(visible_limit);

        let bar = h_flex()
            .id("files-transfers-toggle")
            .w_full()
            .h(px(34.0))
            .flex_shrink_0()
            .px(px(12.0))
            .gap(px(SPACE_2))
            .items_center()
            .bg(palette.bg_2)
            .border_t_1()
            .border_color(palette.border_hairline)
            .cursor_pointer()
            .hover(|s| s.bg(palette.hover))
            .on_click(cx.listener(|this, _, _, cx| {
                this.files.transfers_expanded = !this.files.transfers_expanded;
                cx.notify();
            }))
            .test_support()
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronUp
                })
                .xsmall()
                .text_color(palette.text_muted),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .text_size(palette.font_caption())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(
                        Icon::new(LucideIcon::ArrowUpDown)
                            .xsmall()
                            .text_color(palette.accent_ink(palette.bg_2)),
                    )
                    .child(tr(lang, "Transfers", "传输记录")),
            )
            .child(status_chip(
                format!("{} {active_count}", tr(lang, "Active", "进行中")),
                if active_count > 0 {
                    StatusChip::Accent
                } else {
                    StatusChip::Neutral
                },
                palette,
            ))
            .when(attention_count > 0, |row| {
                row.child(status_chip(
                    format!("{} {attention_count}", tr(lang, "Issues", "待处理")),
                    StatusChip::Warn,
                    palette,
                ))
            })
            .when(active_count > 0, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .font_family(ui_mono_font())
                        .font_features(tabular_features())
                        .text_size(palette.font_micro())
                        .text_color(palette.text_secondary)
                        .child(format!("{}/s", format_bytes(speed_bps))),
                )
            })
            .child(div().flex_1().min_w_0())
            .when(!expanded, |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(format!(
                            "{} {}",
                            scoped_jobs.len(),
                            tr(lang, "records", "条记录")
                        ))
                        .child(tr(lang, "Expand", "展开")),
                )
            })
            .when(expanded, |row| {
                row.child(
                    h_flex()
                        .id("files-transfers-toolbar-controls")
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            segmented_shell(palette).children(
                                [
                                    (TransferFilter::All, tr(lang, "All", "全部")),
                                    (TransferFilter::Active, tr(lang, "Active", "进行中")),
                                    (TransferFilter::Attention, tr(lang, "Issues", "待处理")),
                                    (TransferFilter::History, tr(lang, "History", "历史")),
                                ]
                                .into_iter()
                                .enumerate()
                                .map(|(index, (filter, label))| {
                                    segmented_option(
                                        SharedString::from(format!(
                                            "files-transfers-filter-{index}"
                                        )),
                                        label,
                                        self.files.transfers_filter == filter,
                                        palette,
                                    )
                                    .px(px(6.0))
                                    .test_support()
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.files.transfers_filter = filter;
                                            this.files.transfers_visible_limit = 100;
                                            cx.notify();
                                        },
                                    ))
                                }),
                            ),
                        )
                        .child(
                            Checkbox::new("files-transfers-current-host-only")
                                .small()
                                .disabled(current_scope.is_none())
                                .label(tr(lang, "Current host only", "仅当前主机"))
                                .checked(self.files.transfers_current_host_only)
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.files.transfers_current_host_only = *checked;
                                    this.files.transfers_visible_limit = 100;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("files-transfers-clear-completed")
                                .ghost()
                                .xsmall()
                                .disabled(!has_completed)
                                .label(tr(lang, "Clear completed", "清除已完成"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.transfer_manager.clear_completed_matching(|target| {
                                        target_matches_host_scope(target, clear_scope.as_ref())
                                    });
                                    cx.notify();
                                })),
                        ),
                )
            });

        if !expanded {
            return bar.into_any_element();
        }

        let header_row = h_flex()
            .w_full()
            .h(px(26.0))
            .flex_shrink_0()
            .px(px(12.0))
            .gap(px(8.0))
            .items_center()
            .bg(palette.bg_1)
            .text_size(palette.font_micro())
            .text_color(palette.text_muted)
            .child(
                div()
                    .w(px(180.0))
                    .flex_shrink_0()
                    .child(tr(lang, "File", "文件")),
            )
            .child(div().flex_1().min_w_0().child(tr(lang, "Path", "路径")))
            .child(
                div()
                    .w(px(150.0))
                    .flex_shrink_0()
                    .child(tr(lang, "Host", "主机")),
            )
            .child(div().w(px(148.0)).flex_shrink_0().child(tr(
                lang,
                "Size / Progress",
                "大小 / 进度",
            )))
            .child(
                div()
                    .w(px(86.0))
                    .flex_shrink_0()
                    .child(tr(lang, "Time", "时间")),
            )
            .child(
                div()
                    .w(px(72.0))
                    .flex_shrink_0()
                    .child(tr(lang, "Status", "状态")),
            )
            .child(
                div()
                    .w(px(164.0))
                    .flex_shrink_0()
                    .text_right()
                    .child(tr(lang, "Actions", "操作")),
            );

        let mut rows = v_flex().w_full().min_w_0();
        if visible_jobs.is_empty() {
            rows = rows.child(
                h_flex()
                    .w_full()
                    .py(px(24.0))
                    .items_center()
                    .justify_center()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(if scoped_jobs.is_empty() {
                        if scope_active {
                            tr(
                                lang,
                                "No transfers for this host.",
                                "当前主机暂无传输记录。",
                            )
                        } else {
                            tr(lang, "No transfer records yet.", "暂无传输记录。")
                        }
                    } else {
                        tr(lang, "No matching transfers.", "没有匹配的传输记录。")
                    }),
            );
        } else {
            let mono_font = ui_mono_font();
            let tooltip_text_size = palette.font_micro();
            for job in visible_jobs.into_iter().take(visible_limit) {
                let id = job.id;
                let is_active = job.state.is_active();
                let is_conflict = job.state == TransferState::Conflict;
                let upload = job.operation.is_upload();
                let can_retry = !is_active
                    && !job.state.is_complete()
                    && !job.operation.is_stream()
                    && !job.operation.is_file_operation();
                let can_resume = job.can_resume();
                let can_pause_job =
                    is_active && !job.operation.is_stream() && !job.operation.is_file_operation();
                let can_cancel_saved = !is_active
                    && !job.state.is_complete()
                    && (can_resume && !job.operation.is_stream()
                        || matches!(job.state, TransferState::Failed(_)));
                let direction_icon = if job.operation.is_file_operation() {
                    IconName::FileText
                } else if upload {
                    IconName::ArrowUp
                } else {
                    IconName::ArrowDown
                };
                let filename = job.operation.filename();
                let filename_tooltip = filename.clone();
                let (route, route_tooltip_lines) = format_transfer_route(&job.operation, lang);
                let copy_route = route.clone();
                let route_tooltip_aria = route_tooltip_lines.join(" | ");
                let local_path = match &job.operation {
                    TransferOperation::Download { local, .. }
                    | TransferOperation::DownloadDirectory { local, .. }
                        if job.state.is_complete() =>
                    {
                        Some(local.clone())
                    }
                    TransferOperation::Upload { local, .. }
                    | TransferOperation::UploadDirectory { local, .. } => Some(local.clone()),
                    _ => None,
                };
                let target_address = job.target.destination.address.trim();
                let target_title = job.target.title.trim();
                let host_display = if target_address.is_empty() {
                    target_title.to_owned()
                } else {
                    target_address.to_owned()
                };
                let host_tooltip_lines = if !target_address.is_empty()
                    && !target_title.is_empty()
                    && target_title != target_address
                {
                    vec![target_address.to_owned(), target_title.to_owned()]
                } else {
                    vec![host_display.clone()]
                };
                let host_tooltip_aria = host_tooltip_lines.join(" · ");
                let time_display = job
                    .updated_at_ms
                    .or(job.created_at_ms)
                    .and_then(format_transfer_time);
                let (state_label, state_tone) = match &job.state {
                    TransferState::Queued => (tr(lang, "Queued", "排队中"), StatusChip::Neutral),
                    TransferState::Running => (tr(lang, "In progress", "进行中"), StatusChip::Warn),
                    TransferState::Conflict => {
                        (tr(lang, "Conflict", "文件冲突"), StatusChip::Error)
                    }
                    TransferState::Completed { warning, .. } => (
                        tr(lang, "Completed", "已完成"),
                        if warning.is_some() {
                            StatusChip::Warn
                        } else {
                            StatusChip::Ok
                        },
                    ),
                    TransferState::Skipped => (tr(lang, "Skipped", "已跳过"), StatusChip::Neutral),
                    TransferState::Paused => (tr(lang, "Paused", "已暂停"), StatusChip::Warn),
                    TransferState::Cancelled => {
                        (tr(lang, "Cancelled", "已取消"), StatusChip::Neutral)
                    }
                    TransferState::Interrupted => {
                        (tr(lang, "Interrupted", "已中断"), StatusChip::Error)
                    }
                    TransferState::Failed(_) => (tr(lang, "Failed", "失败"), StatusChip::Error),
                };
                let percent = if job.bytes_total > 0 {
                    (job.bytes_done as f32 / job.bytes_total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let size_stats = format_transfer_size_stats(job, is_active, percent);
                let cancel_target = job.target.clone();
                let retry_target = job.target.clone();
                let overwrite_target = job.target.clone();

                let row = h_flex()
                    .id(SharedString::from(format!("files-transfer-row-{id}")))
                    .w_full()
                    .min_h(px(32.0))
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(3.0))
                    .gap(px(8.0))
                    .items_center()
                    .border_b_1()
                    .border_color(palette.border_hairline)
                    .hover(|s| s.bg(palette.hover))
                    .test_support()
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("files-transfer-name-{id}")))
                            .w(px(180.0))
                            .min_w_0()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.0))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(
                                    filename_tooltip.clone(),
                                )
                                .build(window, cx)
                            })
                            .child(Icon::new(direction_icon).xsmall().text_color(
                                if job.operation.is_file_operation() {
                                    palette.text_muted
                                } else if upload {
                                    palette.info_dot
                                } else {
                                    palette.success_dot
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_primary)
                                    .child(filename),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("files-transfer-route-{id}")))
                            .aria_label(route_tooltip_aria.clone())
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .font_family(mono_font)
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .tooltip(move |window, cx| {
                                let lines = route_tooltip_lines.clone();
                                let aria = route_tooltip_aria.clone();
                                gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                                    v_flex()
                                        .id(SharedString::from(format!(
                                            "files-transfer-route-tooltip-{id}"
                                        )))
                                        .aria_label(aria.clone())
                                        .max_w(px(560.0))
                                        .gap(px(2.0))
                                        .font_family(mono_font)
                                        .text_size(tooltip_text_size)
                                        .children(
                                            lines
                                                .iter()
                                                .cloned()
                                                .map(|line| div().whitespace_normal().child(line)),
                                        )
                                        .test_support()
                                })
                                .build(window, cx)
                            })
                            .child(route),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("files-transfer-host-{id}")))
                            .aria_label(host_display.clone())
                            .test_support()
                            .w(px(150.0))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .font_family(mono_font)
                            .text_size(palette.font_micro())
                            .text_color(palette.text_secondary)
                            .tooltip(move |window, cx| {
                                let lines = host_tooltip_lines.clone();
                                let aria = host_tooltip_aria.clone();
                                gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                                    v_flex()
                                        .id(SharedString::from(format!(
                                            "files-transfer-host-tooltip-{id}"
                                        )))
                                        .aria_label(aria.clone())
                                        .max_w(px(460.0))
                                        .gap(px(2.0))
                                        .text_size(tooltip_text_size)
                                        .children(
                                            lines
                                                .iter()
                                                .cloned()
                                                .map(|line| div().whitespace_normal().child(line)),
                                        )
                                        .test_support()
                                })
                                .build(window, cx)
                            })
                            .child(host_display),
                    )
                    .child(
                        v_flex()
                            .w(px(148.0))
                            .flex_shrink_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!("files-transfer-stats-{id}")))
                                    .aria_label(size_stats.clone())
                                    .test_support()
                                    .font_family(mono_font)
                                    .font_features(tabular_features())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .child(if is_active && job.bytes_per_second > 0 {
                                        format!(
                                            "{size_stats} · {}/s",
                                            format_bytes(job.bytes_per_second)
                                        )
                                    } else {
                                        size_stats
                                    }),
                            )
                            .when(job.bytes_total > 0 && is_active, |col| {
                                col.child(progress_bar(percent, ProgressTone::Default, palette))
                            }),
                    )
                    .child(match time_display {
                        Some((compact_time, full_time)) => div()
                            .id(SharedString::from(format!("files-transfer-time-{id}")))
                            .aria_label(full_time.clone())
                            .test_support()
                            .w(px(86.0))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .font_family(mono_font)
                            .font_features(tabular_features())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(full_time.clone())
                                    .build(window, cx)
                            })
                            .child(compact_time)
                            .into_any_element(),
                        None => div()
                            .w(px(86.0))
                            .flex_shrink_0()
                            .text_size(palette.font_micro())
                            .text_color(palette.text_faint)
                            .child("—")
                            .into_any_element(),
                    })
                    .child(
                        div()
                            .w(px(72.0))
                            .flex_shrink_0()
                            .child(status_chip(state_label, state_tone, palette)),
                    )
                    .child(
                        h_flex()
                            .w(px(164.0))
                            .flex_shrink_0()
                            .justify_end()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                Button::new(SharedString::from(format!(
                                    "files-transfer-copy-{id}"
                                )))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(tr(lang, "Copy paths", "复制传输路径"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_route.clone(),
                                    ));
                                })),
                            )
                            .when_some(local_path, |el, path| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "files-transfer-show-{id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::FolderOpen)
                                    .tooltip(tr(lang, "Show in folder", "在文件夹中显示"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.reveal_path(&path);
                                    })),
                                )
                            })
                            .when(can_pause_job, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "files-transfer-pause-{id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label(tr(lang, "Pause", "暂停"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.transfer_manager.pause_job(id);
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(
                                is_active
                                    && !(job.operation.is_file_operation()
                                        && job.state == TransferState::Running),
                                |el| {
                                    el.child(
                                        Button::new(SharedString::from(format!(
                                            "files-transfer-cancel-{id}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .label(tr(lang, "Cancel", "取消"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.transfer_manager.cancel(id);
                                            cx.notify();
                                        })),
                                    )
                                },
                            )
                            .when(can_cancel_saved, |el| {
                                let cancel_target = cancel_target.clone();
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "files-transfer-cancel-saved-{id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label(tr(lang, "Cancel", "取消"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let conn = this
                                            .transfer_connection_for_target(&cancel_target)
                                            .map(|(_, c)| c);
                                        this.transfer_manager.cancel_with_connection(id, conn);
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(is_conflict, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "files-transfer-skip-{id}"
                                    )))
                                    .outline()
                                    .xsmall()
                                    .label(tr(lang, "Skip", "跳过"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.transfer_manager.skip_conflict(id, false);
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "files-transfer-overwrite-{id}"
                                    )))
                                    .danger()
                                    .xsmall()
                                    .label(tr(lang, "Overwrite", "覆盖"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let Some((target, connection)) = this
                                            .transfer_connection_for_target(&overwrite_target)
                                        else {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Open a matching SSH session to continue this transfer.",
                                                    "请打开对应的 SSH 会话后继续此传输。",
                                                )
                                                .into(),
                                            );
                                            cx.notify();
                                            return;
                                        };
                                        if !this.transfer_manager.restart(
                                            id,
                                            &target,
                                            connection,
                                            Some(ConflictPolicy::Overwrite),
                                            false,
                                        ) {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Could not restart transfer.",
                                                    "无法重新开始传输。",
                                                )
                                                .into(),
                                            );
                                        }
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(can_retry && !is_conflict, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "files-transfer-retry-{id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label(if can_resume {
                                        tr(lang, "Resume", "继续")
                                    } else {
                                        tr(lang, "Retry", "重试")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let Some((target, connection)) =
                                            this.transfer_connection_for_target(&retry_target)
                                        else {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Open a matching SSH session to continue this transfer.",
                                                    "请打开对应的 SSH 会话后继续此传输。",
                                                )
                                                .into(),
                                            );
                                            cx.notify();
                                            return;
                                        };
                                        if !this.transfer_manager.restart(
                                            id,
                                            &target,
                                            connection,
                                            None,
                                            false,
                                        ) {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Could not restart transfer.",
                                                    "无法重新开始传输。",
                                                )
                                                .into(),
                                            );
                                        }
                                        cx.notify();
                                    })),
                                )
                            }),
                    );
                rows = rows.child(row);
            }
            if remaining_count > 0 {
                rows = rows.child(
                    div().p(px(SPACE_2)).child(
                        Button::new("files-transfers-load-older")
                            .outline()
                            .small()
                            .w_full()
                            .label(format!(
                                "{} · {remaining_count}",
                                tr(lang, "Load older transfers", "加载更早的记录")
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files.transfers_visible_limit =
                                    this.files.transfers_visible_limit.saturating_add(100);
                                cx.notify();
                            })),
                    ),
                );
            }
        }

        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(bar)
            .child(header_row)
            .child(
                div()
                    .id("files-transfers-scroll")
                    .w_full()
                    .h(px(196.0))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .bg(palette.bg_0)
                    .child(rows)
                    .smooth_y_scroll("files-transfers-scroll"),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppShell, FileWorkspace, FileWorkspaceTarget, LocalCreateKind, create_local_entry,
        normalize_local_path, read_local_directory, resolve_local_path,
    };
    use crate::shell::ActiveModal;
    use crate::shell::ActiveWorkspaceView;
    use crate::shell::drawers::SessionDrawerState;
    use crate::shell::sftp_browser::SftpBrowser;
    use crate::themes::ThemeRegistry;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, SharedString, TestAppContext, UniformListScrollHandle, WindowOptions, point, px,
    };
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
    fn uniform_scroll_helpers_clear_stale_offsets() {
        let handle = UniformListScrollHandle::new();
        handle
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(12.0), px(36.0)));
        FileWorkspace::normalize_uniform_scroll(&handle);
        assert_eq!(handle.0.borrow().base_handle.offset().y, px(0.0));

        handle.scroll_to_item(1, gpui_kit::ScrollStrategy::Top);
        handle
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(4.0), px(-48.0)));
        FileWorkspace::reset_uniform_scroll(&handle);
        let state = handle.0.borrow();
        assert_eq!(state.base_handle.offset(), point(px(0.0), px(0.0)));
        assert!(state.deferred_scroll_to_item.is_none());
    }

    #[test]
    fn local_creation_never_overwrites_or_escapes_the_directory() {
        let directory = tempfile::tempdir().unwrap();
        create_local_entry(directory.path(), "draft.txt", LocalCreateKind::File).unwrap();
        create_local_entry(directory.path(), "folder", LocalCreateKind::Directory).unwrap();
        assert!(directory.path().join("draft.txt").is_file());
        assert!(directory.path().join("folder").is_dir());
        std::fs::write(directory.path().join("draft.txt"), "keep").unwrap();
        assert!(create_local_entry(directory.path(), "draft.txt", LocalCreateKind::File).is_err());
        assert_eq!(
            std::fs::read_to_string(directory.path().join("draft.txt")).unwrap(),
            "keep"
        );
        assert!(
            create_local_entry(directory.path(), "folder", LocalCreateKind::Directory).is_err()
        );
        for name in ["", ".", "..", "../outside", "folder/file", "folder\\file"] {
            assert!(create_local_entry(directory.path(), name, LocalCreateKind::File).is_err());
        }
    }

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
        std::fs::write(dir.path().join(".hidden.txt"), b"hidden").unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| settings.language = pipit_core::AppLanguage::En)
            .unwrap();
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
            assert!(window.try_find("workspace-utility-rail").is_none());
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
            assert!(window.try_find("files-download-hint").is_none());
            let path = window.find("files-local-path-breadcrumb").bounds();
            let filter = window.find("files-local-filter-input").bounds();
            assert!((path.center().y - filter.center().y).abs() <= gpui_kit::px(1.0));
            assert!(path.right() <= filter.left());
            assert!(window.find("files-local-hidden").bounds().top() >= path.bottom());
            let counts = window.find("files-local-counts").bounds();
            let new = window.find("files-local-new").bounds();
            let hidden = window.find("files-local-hidden").bounds();
            assert!(counts.right() <= new.left());
            assert!(new.right() <= hidden.left());
            assert!((counts.center().y - hidden.center().y).abs() <= gpui_kit::px(1.0));
            window.click("files-local-path-edit", cx);
            assert!(window.find("files-local-path").visible());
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
            let name = window.find("files-remote-host-name").bounds();
            let address = window.find("files-remote-host-address").bounds();
            assert!(name.right() <= address.left());
            assert!((name.center().y - address.center().y).abs() <= gpui_kit::px(1.0));
            assert_eq!(window.find("files-local-path").value(), Some("draft"));
            let hidden = SharedString::from(format!(
                "local-entry-{}",
                dir.path().join(".hidden.txt").display()
            ));
            assert!(window.try_find(hidden.clone()).is_none());
            window.click("files-local-hidden", cx);
            assert!(window.find(hidden.clone()).visible());
            window.click("files-local-hidden", cx);
            assert!(window.try_find(hidden).is_none());
            let row = SharedString::from(format!(
                "local-entry-{}",
                dir.path().join("one.txt").display()
            ));
            window.click("local-parent", cx);
            assert_eq!(shell.read(cx).files.cwd, dir.path());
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
            assert_eq!(
                window.find("files-local-total-count").label(),
                Some("1 items")
            );
            assert_eq!(
                window.find("files-local-file-count").label(),
                Some("1 items")
            );
            assert_eq!(
                window.find("files-local-folder-count").label(),
                Some("0 items")
            );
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
    fn local_new_menu_creates_files_and_folders(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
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
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, _| {
                shell.files.cwd = directory.path().to_path_buf()
            });
            window.render_frame(cx);
            window.click("rail-files", cx);
        })
        .unwrap();
        cx.run_until_parked();
        for (item, name) in [(0, "created.txt"), (1, "created-folder")] {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.click("files-local-new", cx);
                assert!(window.find("popup-menu").visible());
                for _ in 0..=item {
                    window.press("down", cx);
                }
                window.press("enter", cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("files-local-new-name").visible());
                shell.update(cx, |shell, cx| {
                    shell
                        .files
                        .create_name
                        .update(cx, |input, cx| input.set_value(name, window, cx));
                });
                window.render_frame(cx);
                window.click("files-local-create", cx);
                assert!(directory.path().join(name).exists());
                assert!(shell.read(cx).files.creating.is_none());
            })
            .unwrap();
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn sftp_drawer_conflict_prompts_and_cancels_upload(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| settings.language = pipit_core::AppLanguage::En)
            .unwrap();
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

    #[gpui_kit::test]
    fn workspace_transfers_panel_starts_collapsed_and_supports_current_host_filter(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault
            .initialize("workspace transfer summary fixture")
            .unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = pipit_core::AppLanguage::ZhCn;
                settings.reduce_motion = true;
            })
            .unwrap();
        struct IdleTerminal;
        impl pipit_core::TerminalTransport for IdleTerminal {
            fn protocol_label(&self) -> &'static str {
                "SSH"
            }
            fn write(&self, _: &[u8]) -> pipit_core::CoreResult<()> {
                Ok(())
            }
            fn resize(&self, _: TerminalSize) -> pipit_core::CoreResult<()> {
                Ok(())
            }
            fn take_output_rx(
                &self,
            ) -> Option<tokio::sync::mpsc::Receiver<pipit_core::TransportOutput>> {
                None
            }
            fn close(&self) -> pipit_core::CoreResult<()> {
                Ok(())
            }
        }

        let registry = Arc::new(SessionRegistry::new());
        let dest_a = SessionDestination {
            host_profile_id: Some(Uuid::new_v4()),
            address: "root@10.0.0.1:22".into(),
            temporary_ssh: false,
        };
        let dest_b = SessionDestination {
            host_profile_id: Some(Uuid::new_v4()),
            address: "root@10.0.0.2:22".into(),
            temporary_ssh: false,
        };

        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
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
        let (id_a, id_b) = cx
            .update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.mount_terminal_transport(
                        "host-a".into(),
                        None,
                        None,
                        Arc::new(IdleTerminal),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    let id_a = shell.active_session.unwrap();
                    shell.mount_terminal_transport(
                        "host-b".into(),
                        None,
                        None,
                        Arc::new(IdleTerminal),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    let id_b = shell.active_session.unwrap();
                    (id_a, id_b)
                })
            })
            .unwrap();
        registry
            .update_metadata(id_a, |meta: &mut SessionMetadata| {
                meta.destination = Some(dest_a.clone());
            })
            .unwrap();
        registry
            .update_metadata(id_b, |meta: &mut SessionMetadata| {
                meta.destination = Some(dest_b.clone());
            })
            .unwrap();

        let job_a = Uuid::new_v4();
        let job_b = Uuid::new_v4();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let history = dir.path().join("workspace-transfers.json");
        std::fs::write(
            &history,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "jobs": [
                    {
                        "id": job_a,
                        "batch": Uuid::new_v4(),
                        "target": {
                            "session": id_a,
                            "title": "host-a",
                            "destination": dest_a,
                        },
                        "operation": TransferOperation::Upload {
                            local: dir.path().join("alpha.jar"),
                            remote: "/data/alpha.jar".into(),
                        },
                        "state": TransferState::Failed("network reset".into()),
                        "bytes_done": 0,
                        "bytes_total": 12_345_678,
                        "created_at_ms": now_ms,
                        "updated_at_ms": now_ms,
                        "generation": 1,
                    },
                    {
                        "id": job_b,
                        "batch": Uuid::new_v4(),
                        "target": {
                            "session": id_b,
                            "title": "host-b",
                            "destination": dest_b,
                        },
                        "operation": TransferOperation::Download {
                            remote: "/data/beta.log".into(),
                            local: dir.path().join("beta.log"),
                            size: 2048,
                        },
                        "state": TransferState::Completed { destination: String::new(), warning: None },
                        "bytes_done": 2048,
                        "bytes_total": 2048,
                        "created_at_ms": now_ms,
                        "updated_at_ms": now_ms,
                        "generation": 1,
                    }
                ],
            }))
            .unwrap(),
        )
        .unwrap();
        let manager = Arc::new(TransferManager::open(history, 2, runtime.handle().clone()));
        let row_a: SharedString = format!("files-transfer-row-{job_a}").into();
        let row_b: SharedString = format!("files-transfer-row-{job_b}").into();
        let host_a_id: SharedString = format!("files-transfer-host-{job_a}").into();
        let stats_a_id: SharedString = format!("files-transfer-stats-{job_a}").into();
        let time_a_id: SharedString = format!("files-transfer-time-{job_a}").into();

        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.transfer_manager = manager;
                shell.select_session_tab(id_a, window, cx);
                shell.show_remote_files_workspace(id_a, cx);
                cx.notify();
            });
            window.render_frame(cx);
            // Starts collapsed as a compact summary bar.
            assert!(window.find("files-transfers-toggle").visible());
            assert!(window.try_find("files-transfers-scroll").is_none());

            // Expanding shows records from ALL hosts by default.
            window.click("files-transfers-toggle", cx);
            window.render_frame(cx);
            assert!(window.find("files-transfers-scroll").visible());
            assert!(window.find(row_a.clone()).visible());
            assert!(window.find(row_b.clone()).visible());
            assert_eq!(window.find(host_a_id).label(), Some("root@10.0.0.1:22"));
            assert_eq!(window.find(stats_a_id).label(), Some("11.8 MB"));
            assert!(window.find(time_a_id).visible());

            // Toggling "仅当前主机" filters strictly to host-a.
            shell.update(cx, |shell, cx| {
                shell.files.transfers_current_host_only = true;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find(row_a.clone()).visible());
            assert!(window.try_find(row_b.clone()).is_none());

            // Unchecking restores all hosts.
            shell.update(cx, |shell, cx| {
                shell.files.transfers_current_host_only = false;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find(row_a.clone()).visible());
            assert!(window.find(row_b.clone()).visible());
            let cancel_id: SharedString = format!("files-transfer-cancel-saved-{job_a}").into();
            assert!(window.find(cancel_id.clone()).visible());
            window.click(cancel_id, cx);
            window.render_frame(cx);
            assert_eq!(
                shell
                    .read(cx)
                    .transfer_manager
                    .list()
                    .into_iter()
                    .find(|job| job.id == job_a)
                    .unwrap()
                    .state,
                TransferState::Cancelled
            );
            window.click("files-transfers-clear-completed", cx);
            window.render_frame(cx);
            assert!(window.try_find(row_a).is_none());
            assert!(window.try_find(row_b).is_none());
            assert!(shell.read(cx).transfer_manager.list().is_empty());

            window.remove_window();
        })
        .unwrap();
    }
}
