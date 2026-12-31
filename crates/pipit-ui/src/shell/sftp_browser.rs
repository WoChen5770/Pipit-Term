use std::sync::Arc;

use chrono::{DateTime, Local};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{ResolvedLanguage, SessionId, SftpColumnsSettings};
use pipit_terminal::TerminalSession;
use pipit_transport::{RemoteFileOperation, SftpEntry, TransferOperation};
use pipit_ui_controls::Button;

use super::drawers::{SessionDrawerState, shell_escape};
use super::file_transfers::SftpUploadKind;
use super::sftp_auto_refresh::SftpAutoRefresh;
use super::{ActiveModal, AppShell};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{ConfirmAction, ConfirmTone, modal_header_title, modal_shell, small_input};
use crate::ui_theme::UiSemanticPalette;

/// Monospace tabular-numeral font features shared by SFTP size / perms / mtime cells.
pub(super) fn tabular_features() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

pub(super) const SFTP_COL_NAME_MIN_WIDTH: f32 = 96.0;
pub(super) const SFTP_COL_SIZE_WIDTH: f32 = 64.0;
pub(super) const SFTP_COL_MODE_WIDTH: f32 = 44.0;
pub(super) const SFTP_COL_MTIME_WIDTH: f32 = 88.0;

/// Compute which optional columns fit while always preserving a readable Name column.
pub(super) fn effective_sftp_columns(
    cols: &SftpColumnsSettings,
    panel_width: f32,
) -> (bool, bool, bool) {
    // Subtract outer scroll padding (20px) and row horizontal padding (12px).
    let available = (panel_width - 32.0).max(0.0);
    let mut budget = (available - SFTP_COL_NAME_MIN_WIDTH).max(0.0);

    let show_size = if cols.show_size && budget >= SFTP_COL_SIZE_WIDTH + 6.0 {
        budget -= SFTP_COL_SIZE_WIDTH + 6.0;
        true
    } else {
        false
    };
    let show_permissions = if cols.show_permissions && budget >= SFTP_COL_MODE_WIDTH + 6.0 {
        budget -= SFTP_COL_MODE_WIDTH + 6.0;
        true
    } else {
        false
    };
    let show_modified = cols.show_modified && budget >= SFTP_COL_MTIME_WIDTH + 6.0;
    (show_size, show_permissions, show_modified)
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
pub(super) enum FileSort {
    #[default]
    Name,
    Size,
    Modified,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum FileAction {
    CreateFile,
    CreateDirectory,
    Rename,
}

fn sftp_menu_item(
    shell: &WeakEntity<AppShell>,
    label: &'static str,
    select: impl Fn(&mut AppShell, &mut Window, &mut Context<AppShell>) + 'static,
) -> PopupMenuItem {
    let shell = shell.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = shell.update(cx, |shell, cx| select(shell, window, cx));
    })
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum SftpMenuAction {
    OpenDir,
    EditText,
    OpenExternal,
    Download,
    CdInTerminal,
    InsertPath,
    CopyPath,
    Rename,
    Permissions,
    Delete,
}

impl SftpMenuAction {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::OpenDir => "sftp-ctx-open-dir",
            Self::EditText => "sftp-ctx-edit-text",
            Self::OpenExternal => "sftp-ctx-open-ext",
            Self::Download => "sftp-ctx-download",
            Self::CdInTerminal => "sftp-ctx-cd",
            Self::InsertPath => "sftp-ctx-insert-path",
            Self::CopyPath => "sftp-ctx-copy-path",
            Self::Rename => "sftp-ctx-rename",
            Self::Permissions => "sftp-ctx-permissions",
            Self::Delete => "sftp-ctx-delete",
        }
    }

    pub(super) fn label(self, lang: ResolvedLanguage) -> &'static str {
        match self {
            Self::OpenDir => tr(lang, "Open Directory", "打开目录"),
            Self::EditText => tr(lang, "Edit Text", "内置编辑"),
            Self::OpenExternal => tr(lang, "Open in External Editor", "外部编辑器打开"),
            Self::Download => tr(lang, "Download", "下载"),
            Self::CdInTerminal => tr(lang, "Open in Terminal (cd)", "在终端进入目录"),
            Self::InsertPath => tr(lang, "Insert Path in Terminal", "插入路径到终端"),
            Self::CopyPath => tr(lang, "Copy Path", "复制路径"),
            Self::Rename => tr(lang, "Rename", "重命名"),
            Self::Permissions => tr(lang, "Permissions…", "修改权限…"),
            Self::Delete => tr(lang, "Delete…", "删除…"),
        }
    }

    pub(super) fn is_danger(self) -> bool {
        matches!(self, Self::Delete)
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::OpenDir => IconName::FolderOpen,
            Self::EditText => IconName::FileText,
            Self::OpenExternal => IconName::ExternalLink,
            Self::Download => IconName::ArrowDown,
            Self::CdInTerminal | Self::InsertPath => IconName::SquareTerminal,
            Self::CopyPath => IconName::Copy,
            Self::Rename => IconName::Replace,
            Self::Permissions => IconName::Settings,
            Self::Delete => IconName::Delete,
        }
    }

    #[allow(dead_code)]
    pub(super) fn lucide_icon(self) -> LucideIcon {
        match self {
            Self::OpenDir => LucideIcon::FolderOpen,
            Self::EditText => LucideIcon::FileText,
            Self::OpenExternal => LucideIcon::ExternalLink,
            Self::Download => LucideIcon::ArrowDown,
            Self::CdInTerminal | Self::InsertPath => LucideIcon::SquareTerminal,
            Self::CopyPath => LucideIcon::Copy,
            Self::Rename => LucideIcon::Pencil,
            Self::Permissions => LucideIcon::Settings,
            Self::Delete => LucideIcon::Delete,
        }
    }

    pub(super) fn group(self) -> u8 {
        match self {
            Self::OpenDir | Self::EditText | Self::OpenExternal | Self::Download => 0,
            Self::CdInTerminal | Self::InsertPath | Self::CopyPath => 1,
            Self::Rename | Self::Permissions => 2,
            Self::Delete => 3,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum SftpBlankMenuAction {
    NewFile,
    NewFolder,
    Upload,
    CdInTerminal,
    CopyPath,
    Refresh,
    ToggleHidden,
    ToggleFollow,
}

impl SftpBlankMenuAction {
    pub(super) const ALL: [Self; 8] = [
        Self::NewFile,
        Self::NewFolder,
        Self::Upload,
        Self::CdInTerminal,
        Self::CopyPath,
        Self::Refresh,
        Self::ToggleHidden,
        Self::ToggleFollow,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::NewFile => "sftp-blank-new-file",
            Self::NewFolder => "sftp-blank-new-folder",
            Self::Upload => "sftp-blank-upload",
            Self::CdInTerminal => "sftp-blank-cd",
            Self::CopyPath => "sftp-blank-copy-path",
            Self::Refresh => "sftp-blank-refresh",
            Self::ToggleHidden => "sftp-blank-toggle-hidden",
            Self::ToggleFollow => "sftp-blank-toggle-follow",
        }
    }

    pub(super) fn label(
        self,
        lang: ResolvedLanguage,
        show_hidden: bool,
        follow_cwd: bool,
    ) -> &'static str {
        match self {
            Self::NewFile => tr(lang, "New File", "新建文件"),
            Self::NewFolder => tr(lang, "New Folder", "新建文件夹"),
            Self::Upload => tr(lang, "Upload Files Here…", "上传文件到此目录…"),
            Self::CdInTerminal => tr(
                lang,
                "Open Directory in Terminal (cd)",
                "在终端进入当前目录",
            ),
            Self::CopyPath => tr(lang, "Copy Directory Path", "复制当前路径"),
            Self::Refresh => tr(lang, "Refresh", "刷新目录"),
            Self::ToggleHidden => {
                if show_hidden {
                    tr(lang, "Hide Hidden Files", "不显示隐藏文件")
                } else {
                    tr(lang, "Show Hidden Files", "显示隐藏文件")
                }
            }
            Self::ToggleFollow => {
                if follow_cwd {
                    tr(lang, "Disable Follow Terminal Path", "关闭跟随终端路径")
                } else {
                    tr(lang, "Follow Terminal Path", "跟随终端路径")
                }
            }
        }
    }

    pub(super) fn icon(self, show_hidden: bool) -> IconName {
        match self {
            Self::NewFile => IconName::FileText,
            Self::NewFolder => IconName::Folder,
            Self::Upload => IconName::ArrowUp,
            Self::CdInTerminal => IconName::SquareTerminal,
            Self::CopyPath => IconName::Copy,
            Self::Refresh => IconName::RefreshCw,
            Self::ToggleHidden => {
                if show_hidden {
                    IconName::EyeOff
                } else {
                    IconName::Eye
                }
            }
            Self::ToggleFollow => IconName::FolderOpen,
        }
    }

    pub(super) fn group(self) -> u8 {
        match self {
            Self::NewFile | Self::NewFolder | Self::Upload => 0,
            Self::CdInTerminal | Self::CopyPath => 1,
            Self::Refresh | Self::ToggleHidden | Self::ToggleFollow => 2,
        }
    }
}

pub(super) fn sftp_menu_actions(entry: &SftpEntry) -> Vec<SftpMenuAction> {
    let mut actions = Vec::new();
    if entry.is_dir {
        actions.push(SftpMenuAction::OpenDir);
        actions.push(SftpMenuAction::Download);
        actions.push(SftpMenuAction::CdInTerminal);
    } else {
        actions.push(SftpMenuAction::EditText);
        actions.push(SftpMenuAction::OpenExternal);
        actions.push(SftpMenuAction::Download);
        actions.push(SftpMenuAction::InsertPath);
    }
    actions.push(SftpMenuAction::CopyPath);
    actions.push(SftpMenuAction::Rename);
    if entry.permissions.is_some() {
        actions.push(SftpMenuAction::Permissions);
    }
    actions.push(SftpMenuAction::Delete);
    actions
}

pub(super) struct SftpBrowser {
    pub(super) auto_refresh: SftpAutoRefresh,
    query: Entity<InputState>,
    name: Entity<InputState>,
    pub(super) path: Entity<InputState>,
    path_editing: bool,
    path_edit_revision: u64,
    pending_path_revision: Option<u64>,
    pub(super) checked: std::collections::HashSet<String>,
    pub(super) selected: Option<SftpEntry>,
    editing: Option<FileAction>,
    pub(super) sort: FileSort,
    pub(super) sort_asc: bool,
    pub(super) hidden: bool,
    columns_open: bool,
    _query_observer: Subscription,
    _path_subscription: Subscription,
    _name_subscription: Subscription,
}

impl SftpBrowser {
    pub(super) fn new(
        id: SessionId,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let query =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr(lang, "Filter…", "筛选…")));
        let name = cx.new(|cx| InputState::new(window, cx));
        let path = cx.new(|cx| InputState::new(window, cx).default_value("/"));
        let observer = cx.observe(&query, |shell, _, cx| {
            shell.files.reset_remote_scroll();
            cx.notify();
        });
        let path_subscription = cx.subscribe_in(
            &path,
            window,
            move |shell, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(state) = shell.session_drawers.get_mut(&id) {
                        state.browser.path_edit_revision =
                            state.browser.path_edit_revision.wrapping_add(1);
                    }
                }
                InputEvent::PressEnter { .. } => {
                    let input = input.read(cx);
                    if !input.is_composing() {
                        let value = input.value().to_string();
                        shell.submit_sftp_path(id, &value, cx);
                    }
                }
                InputEvent::Blur => {
                    shell.cancel_sftp_path_edit(id, window, cx);
                }
                InputEvent::Focus => {}
            },
        );
        let name_subscription = cx.subscribe_in(
            &name,
            window,
            move |shell, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event
                    && !input.read(cx).is_composing()
                    && let Some(action) = shell
                        .session_drawers
                        .get(&id)
                        .and_then(|state| state.browser.editing)
                {
                    shell.submit_file_action(id, action, window, cx);
                }
            },
        );
        Self {
            auto_refresh: SftpAutoRefresh::new(cx.background_executor().now()),
            query,
            name,
            path,
            path_editing: false,
            path_edit_revision: 0,
            pending_path_revision: None,
            checked: Default::default(),
            selected: None,
            editing: None,
            sort: FileSort::Name,
            sort_asc: true,
            hidden: false,
            columns_open: false,
            _query_observer: observer,
            _path_subscription: path_subscription,
            _name_subscription: name_subscription,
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

    /// Remember whether a completed request may replace the current path draft.
    pub(super) fn begin_path_sync(&mut self, cwd: &str, manual: bool, cx: &App) {
        let input = self.path.read(cx);
        self.pending_path_revision = (!input.is_composing()
            && (manual || input.value().as_ref() == cwd))
            .then_some(self.path_edit_revision);
    }

    pub(super) fn complete_path_sync(
        &mut self,
        cwd: &str,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> bool {
        let unchanged = self.pending_path_revision.take() == Some(self.path_edit_revision);
        let input = self.path.read(cx);
        let synced = unchanged && !input.is_composing();
        if synced && input.value().as_ref() != cwd {
            self.path
                .update(cx, |input, cx| input.set_value(cwd.to_owned(), window, cx));
        }
        let ended_editing = synced && self.path_editing;
        if ended_editing {
            self.path_editing = false;
        }
        ended_editing
    }

    pub(super) fn cancel_path_sync(&mut self) {
        self.pending_path_revision = None;
    }

    pub(super) fn toggle_sort(&mut self, column: FileSort) {
        if self.sort == column {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort = column;
            self.sort_asc = matches!(column, FileSort::Name);
        }
    }

    fn matches_filter(&self, entry: &SftpEntry, query: &str) -> bool {
        (self.hidden || !entry.name.starts_with('.'))
            && (query.is_empty() || entry.name.to_lowercase().contains(query))
    }

    pub(super) fn visible_selection<'a>(
        &self,
        source: &'a [SftpEntry],
        cx: &App,
    ) -> Vec<&'a SftpEntry> {
        let query = self.query.read(cx).value().to_lowercase();
        source
            .iter()
            .filter(|e| self.checked.contains(&e.path) && self.matches_filter(e, &query))
            .collect()
    }

    pub(super) fn entries(&self, source: &[SftpEntry], cx: &App) -> Vec<SftpEntry> {
        let query = self.query.read(cx).value().to_lowercase();
        let mut entries: Vec<_> = source
            .iter()
            .filter(|entry| self.matches_filter(entry, &query))
            .cloned()
            .collect();
        entries.sort_by(|left, right| {
            let dir_ord = right.is_dir.cmp(&left.is_dir);
            let field_ord = match self.sort {
                FileSort::Name => cmp_name_case_insensitive(&left.name, &right.name),
                FileSort::Size => left.size.cmp(&right.size),
                FileSort::Modified => left.mtime.cmp(&right.mtime),
            };
            let field_ord = if self.sort_asc {
                field_ord
            } else {
                field_ord.reverse()
            };
            dir_ord
                .then(field_ord)
                .then_with(|| left.name.cmp(&right.name))
        });
        entries
    }

    pub(super) fn clear_selection(&mut self) {
        self.checked.clear();
        self.selected = None;
        self.editing = None;
    }

    pub(super) fn is_interacting(&self, cwd: &str, window: &Window, cx: &App) -> bool {
        self.path_editing
            || self.editing.is_some()
            || self.columns_open
            || [&self.path, &self.query, &self.name].iter().any(|input| {
                let input = input.read(cx);
                input.is_composing() || input.focus_handle(cx).is_focused(window)
            })
            || self.path.read(cx).value().as_ref() != cwd
    }

    pub(super) fn reconcile_selection(&mut self, entries: &[SftpEntry]) {
        let paths: std::collections::HashSet<_> = entries.iter().map(|entry| &entry.path).collect();
        self.checked.retain(|path| paths.contains(path));
        self.selected = self.selected.as_ref().and_then(|selected| {
            entries
                .iter()
                .find(|entry| entry.path == selected.path)
                .cloned()
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SftpPathInputError {
    EmptyOrInvalid,
    UnknownHome,
}

fn resolve_sftp_path_input(
    value: &str,
    cwd: &str,
    remote_home: Option<&str>,
) -> Result<String, SftpPathInputError> {
    // Leading and trailing spaces can be part of a remote filename.
    if value.is_empty() || value.contains('\0') {
        return Err(SftpPathInputError::EmptyOrInvalid);
    }
    if value.starts_with('/') {
        return Ok(value.to_owned());
    }
    if value == "~" || value.starts_with("~/") {
        let home = remote_home.ok_or(SftpPathInputError::UnknownHome)?;
        return if value == "~" {
            Ok(home.to_owned())
        } else {
            Ok(format!("{}/{}", home.trim_end_matches('/'), &value[2..]))
        };
    }
    Ok(format!("{}/{}", cwd.trim_end_matches('/'), value))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SftpPathCrumb {
    pub(super) label: String,
    pub(super) path: String,
}

/// Split an absolute remote directory into clickable breadcrumb segments.
pub(super) fn sftp_path_crumbs(cwd: &str) -> Vec<SftpPathCrumb> {
    if !cwd.starts_with('/') {
        let trimmed = cwd.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        return vec![SftpPathCrumb {
            label: trimmed.to_owned(),
            path: trimmed.to_owned(),
        }];
    }
    let mut crumbs = vec![SftpPathCrumb {
        label: "/".to_owned(),
        path: "/".to_owned(),
    }];
    let mut prefix = String::new();
    for segment in cwd.split('/').filter(|part| !part.is_empty()) {
        prefix.push('/');
        prefix.push_str(segment);
        crumbs.push(SftpPathCrumb {
            label: segment.to_owned(),
            path: prefix.clone(),
        });
    }
    crumbs
}

const SFTP_PATH_VISIBLE_TAIL: usize = 3;
const SFTP_PATH_ALL_VISIBLE_LIMIT: usize = 4;

/// Keep the current directory and its closest ancestors visible, collapsing the rest behind `…`.
pub(super) fn visible_sftp_path_crumbs(
    crumbs: &[SftpPathCrumb],
) -> (Vec<SftpPathCrumb>, Vec<SftpPathCrumb>) {
    if crumbs.len() <= SFTP_PATH_ALL_VISIBLE_LIMIT + 1 {
        return (Vec::new(), crumbs.to_vec());
    }
    let tail_start = crumbs.len() - SFTP_PATH_VISIBLE_TAIL;
    let hidden = crumbs[1..tail_start].to_vec();
    let mut visible = Vec::with_capacity(SFTP_PATH_VISIBLE_TAIL + 1);
    visible.push(crumbs[0].clone());
    visible.extend_from_slice(&crumbs[tail_start..]);
    (hidden, visible)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileEntryIconKind {
    Folder,
    Symlink,
    Config,
    Script,
    Code,
    Archive,
    Image,
    Binary,
    Document,
    File,
}

fn file_entry_icon_kind(name: &str, is_dir: bool, is_symlink: bool) -> FileEntryIconKind {
    if is_dir {
        return FileEntryIconKind::Folder;
    }
    if is_symlink {
        return FileEntryIconKind::Symlink;
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "dockerfile" | "makefile" | "cmakelists.txt" | "vagrantfile" | "justfile"
    ) {
        return FileEntryIconKind::Config;
    }
    let ext = lower.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    match ext {
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" => FileEntryIconKind::Script,
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "java" | "c" | "cpp" | "cc" | "h"
        | "hpp" | "rb" | "php" | "sql" | "html" | "css" | "scss" | "vue" | "svelte" | "lua"
        | "kt" | "swift" => FileEntryIconKind::Code,
        "json" | "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "env" | "xml"
        | "properties" | "service" | "socket" => FileEntryIconKind::Config,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" | "deb" | "rpm"
        | "jar" | "war" => FileEntryIconKind::Archive,
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" | "bmp" => FileEntryIconKind::Image,
        "db" | "sqlite" | "sqlite3" | "iso" | "img" | "bin" | "exe" | "so" | "dll" => {
            FileEntryIconKind::Binary
        }
        "md" | "txt" | "log" | "csv" | "tsv" => FileEntryIconKind::Document,
        _ => FileEntryIconKind::File,
    }
}

fn file_entry_icon_names(kind: FileEntryIconKind) -> (IconName, LucideIcon) {
    match kind {
        FileEntryIconKind::Folder => (IconName::Folder, LucideIcon::Folder),
        FileEntryIconKind::Symlink => (IconName::ExternalLink, LucideIcon::ExternalLink),
        FileEntryIconKind::Config => (IconName::Settings, LucideIcon::Settings),
        FileEntryIconKind::Script => (IconName::SquareTerminal, LucideIcon::SquareTerminal),
        FileEntryIconKind::Code => (IconName::FileText, LucideIcon::FileText),
        FileEntryIconKind::Archive => (IconName::Inbox, LucideIcon::Inbox),
        FileEntryIconKind::Image => (IconName::Palette, LucideIcon::Palette),
        FileEntryIconKind::Binary => (IconName::HardDrive, LucideIcon::HardDrive),
        FileEntryIconKind::Document => (IconName::FileText, LucideIcon::FileText),
        FileEntryIconKind::File => (IconName::File, LucideIcon::File),
    }
}

fn file_entry_icon_color(kind: FileEntryIconKind, palette: &UiSemanticPalette) -> Hsla {
    match kind {
        FileEntryIconKind::Folder => palette.accent,
        FileEntryIconKind::Symlink => palette.info_fg,
        FileEntryIconKind::Config => palette.warning_fg,
        FileEntryIconKind::Script => palette.success_fg,
        FileEntryIconKind::Code | FileEntryIconKind::Image => palette.accent_ink(palette.card),
        FileEntryIconKind::Archive => palette.danger_fg,
        FileEntryIconKind::Binary | FileEntryIconKind::Document => palette.text_secondary,
        FileEntryIconKind::File => palette.text_muted,
    }
}

fn sftp_entry_icon_kind(entry: &SftpEntry) -> FileEntryIconKind {
    let is_symlink = entry
        .permissions
        .is_some_and(|mode| (mode & 0o170000) == 0o120000);
    file_entry_icon_kind(&entry.name, entry.is_dir, is_symlink)
}

pub(super) fn file_entry_lucide_icon(
    name: &str,
    is_dir: bool,
    palette: &UiSemanticPalette,
) -> (LucideIcon, Hsla) {
    let kind = file_entry_icon_kind(name, is_dir, false);
    let (_, icon) = file_entry_icon_names(kind);
    (icon, file_entry_icon_color(kind, palette))
}

pub(super) fn sftp_entry_lucide_icon(
    entry: &SftpEntry,
    palette: &UiSemanticPalette,
) -> (LucideIcon, Hsla) {
    let kind = sftp_entry_icon_kind(entry);
    let (_, icon) = file_entry_icon_names(kind);
    (icon, file_entry_icon_color(kind, palette))
}

pub(super) fn sftp_entry_icon(entry: &SftpEntry, palette: &UiSemanticPalette) -> (IconName, Hsla) {
    let kind = sftp_entry_icon_kind(entry);
    let (icon, _) = file_entry_icon_names(kind);
    (icon, file_entry_icon_color(kind, palette))
}

pub(super) fn format_mode_octal(mode: u32) -> String {
    format!("{:04o}", mode & 0o7777)
}

pub(super) fn format_mode_symbolic(mode: u32) -> String {
    let mut out = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        out.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    out
}

pub(super) fn format_mtime(mtime: Option<u32>) -> String {
    let Some(secs) = mtime.map(i64::from) else {
        return "-".to_owned();
    };
    DateTime::from_timestamp(secs, 0)
        .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_owned())
}

impl AppShell {
    fn begin_sftp_path_edit(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.session_drawers.get_mut(&id) else {
            return;
        };
        let cwd = state.sftp_navigation.cwd.clone();
        state.browser.path_editing = true;
        state.browser.pending_path_revision = None;
        if state.browser.path.read(cx).value().as_ref() != cwd {
            state
                .browser
                .path
                .update(cx, |input, cx| input.set_value(cwd, window, cx));
        }
        let input = state.browser.path.clone();
        window.focus(&input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn cancel_sftp_path_edit(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.session_drawers.get_mut(&id) else {
            return;
        };
        if !state.browser.path_editing {
            return;
        }
        state.browser.path_editing = false;
        state.browser.pending_path_revision = None;
        let cwd = state.sftp_navigation.cwd.clone();
        if state.browser.path.read(cx).value().as_ref() != cwd {
            state
                .browser
                .path
                .update(cx, |input, cx| input.set_value(cwd, window, cx));
        }
        cx.notify();
    }

    pub(super) fn handle_sftp_path_edit_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "escape" {
            return false;
        }
        let editing = self.session_drawers.iter().find_map(|(id, state)| {
            (state.browser.path_editing
                && state
                    .browser
                    .path
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window))
            .then_some(*id)
        });
        let Some(id) = editing else {
            return false;
        };
        if self
            .session_drawers
            .get(&id)
            .is_some_and(|state| state.browser.path.read(cx).is_composing())
        {
            return false;
        }
        self.cancel_sftp_path_edit(id, window, cx);
        self.restore_workspace_focus(window, cx);
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn submit_sftp_path(&mut self, id: SessionId, value: &str, cx: &mut Context<Self>) {
        let Some(state) = self.session_drawers.get(&id) else {
            return;
        };
        let target = resolve_sftp_path_input(
            value,
            &state.sftp_navigation.cwd,
            state.remote_home.as_deref(),
        );
        match target {
            Ok(path) => self.navigate_sftp_dir_manually(id, path, cx),
            Err(error) => {
                self.toast_message = Some(
                    match error {
                        SftpPathInputError::EmptyOrInvalid => {
                            tr(self.lang(), "Enter a directory path.", "请输入目录路径。")
                        }
                        SftpPathInputError::UnknownHome => tr(
                            self.lang(),
                            "The remote home directory is not available yet.",
                            "暂时无法确定远程主目录。",
                        ),
                    }
                    .to_owned(),
                );
                cx.notify();
            }
        }
    }

    pub(super) fn refresh_sftp_directory(
        &mut self,
        id: SessionId,
        directory: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(has_sftp) = self.session_drawers.get(&id).and_then(|state| {
            (state.sftp_navigation.cwd == directory && state.sftp_navigation.pending.is_none())
                .then_some(state.sftp.is_some())
        }) else {
            return;
        };
        if has_sftp {
            self.start_silent_sftp_refresh(id, cx);
        } else {
            self.load_sftp_dir(id, None, cx);
        }
    }

    pub(super) fn send_sftp_path(
        &mut self,
        id: SessionId,
        path: &str,
        change_dir: bool,
        cx: &mut Context<Self>,
    ) {
        if path.chars().any(char::is_control) {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "This path contains terminal control characters.",
                    "此路径含有终端控制字符。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let escaped = shell_escape(path);
        let text = if change_dir {
            format!("cd {escaped}\r")
        } else {
            format!("{escaped} ")
        };
        if let Some(terminal) = self
            .registry
            .get(id)
            .and_then(|session| session.runtime_as::<TerminalSession>())
            && let Err(error) = terminal.write_input(text.as_bytes())
        {
            self.toast_message = Some(error.to_string());
        }
        cx.notify();
    }

    pub(super) fn select_sftp_entry(
        &mut self,
        id: SessionId,
        entry: SftpEntry,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.session_drawers.get_mut(&id) {
            state.browser.checked.clear();
            state.browser.checked.insert(entry.path.clone());
            state.browser.selected = Some(entry);
            state.browser.editing = None;
        }
        cx.notify();
    }

    pub(super) fn run_sftp_menu_action(
        &mut self,
        id: SessionId,
        entry: SftpEntry,
        action: SftpMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_sftp_entry(id, entry.clone(), cx);
        match action {
            SftpMenuAction::OpenDir => self.navigate_sftp_dir_manually(id, entry.path, cx),
            SftpMenuAction::EditText => self.open_remote_editor(id, &entry, false, window, cx),
            SftpMenuAction::OpenExternal => self.open_remote_editor(id, &entry, true, window, cx),
            SftpMenuAction::Download => self.choose_sftp_download(id, entry, cx),
            SftpMenuAction::CdInTerminal => {
                self.send_sftp_path(id, &entry.path, true, cx);
                self.restore_workspace_focus(window, cx);
            }
            SftpMenuAction::InsertPath => {
                self.send_sftp_path(id, &entry.path, false, cx);
                self.restore_workspace_focus(window, cx);
            }
            SftpMenuAction::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(entry.path));
                self.toast_message = Some(tr(self.lang(), "Path copied", "路径已复制").into());
                cx.notify();
            }
            SftpMenuAction::Rename => self.begin_file_action(id, FileAction::Rename, window, cx),
            SftpMenuAction::Permissions => self.open_sftp_permissions_modal(id, entry, window, cx),
            SftpMenuAction::Delete => self.confirm_sftp_delete(id, window, cx),
        }
    }

    pub(super) fn run_sftp_blank_menu_action(
        &mut self,
        id: SessionId,
        directory: String,
        action: SftpBlankMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SftpBlankMenuAction::NewFile => {
                self.begin_file_action(id, FileAction::CreateFile, window, cx);
            }
            SftpBlankMenuAction::NewFolder => {
                self.begin_file_action(id, FileAction::CreateDirectory, window, cx);
            }
            SftpBlankMenuAction::Upload => {
                self.choose_sftp_upload(id, directory, SftpUploadKind::Files, cx);
            }
            SftpBlankMenuAction::CdInTerminal => {
                self.send_sftp_path(id, &directory, true, cx);
                self.restore_workspace_focus(window, cx);
            }
            SftpBlankMenuAction::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(directory));
                self.toast_message =
                    Some(tr(self.lang(), "Directory path copied", "目录路径已复制").into());
                cx.notify();
            }
            SftpBlankMenuAction::Refresh => {
                self.load_sftp_dir(id, None, cx);
            }
            SftpBlankMenuAction::ToggleHidden => {
                if let Some(state) = self.session_drawers.get_mut(&id) {
                    state.browser.hidden = !state.browser.hidden;
                }
                self.files.reset_remote_scroll();
                cx.notify();
            }
            SftpBlankMenuAction::ToggleFollow => {
                self.toggle_sftp_follow_cwd(id, cx);
            }
        }
    }

    pub(super) fn open_sftp_permissions_modal(
        &mut self,
        session_id: SessionId,
        entry: SftpEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = entry.permissions.unwrap_or(0o644) & 0o7777;
        let initial = format_mode_octal(mode);
        let mode_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0755")
                .default_value(initial)
        });
        let sub = cx.subscribe(&mode_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let raw = input.read(cx).value().to_string();
                if let Some(parsed) = parse_mode(&raw)
                    && let Some(ActiveModal::SftpPermissions { mode, .. }) =
                        this.active_modal.as_mut()
                {
                    *mode = parsed & 0o7777;
                    cx.notify();
                }
            }
        });
        window.focus(&mode_input.focus_handle(cx), cx);
        self.active_modal = Some(ActiveModal::SftpPermissions {
            session_id,
            entry,
            mode,
            mode_input,
            _sub: sub,
        });
        cx.notify();
    }

    pub(super) fn render_sftp_permissions_modal(
        &self,
        session_id: SessionId,
        entry: &SftpEntry,
        mode: u32,
        mode_input: &Entity<InputState>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let header = v_flex()
            .gap(px(2.0))
            .child(modal_header_title(
                tr(lang, "Edit Permissions", "修改权限"),
                &palette,
            ))
            .child(
                div()
                    .text_size(palette.font_caption())
                    .truncate()
                    .font_family(ui_mono_font())
                    .text_color(palette.text_muted)
                    .child(entry.path.clone()),
            );

        let rows = [
            (tr(lang, "Owner", "所有者"), 6u32),
            (tr(lang, "Group", "所属组"), 3u32),
            (tr(lang, "Other", "其他用户"), 0u32),
        ];
        let perms = [
            (tr(lang, "Read (4)", "读 (4)"), 4u32),
            (tr(lang, "Write (2)", "写 (2)"), 2u32),
            (tr(lang, "Exec (1)", "执行 (1)"), 1u32),
        ];

        let mut matrix = v_flex()
            .w_full()
            .rounded(palette.radius_control())
            .bg(palette.card)
            .border_1()
            .border_color(palette.border_subtle)
            .p(px(10.0))
            .gap(px(8.0));

        // Column labels
        matrix = matrix.child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(8.0))
                .child(div().w(px(76.0)))
                .children(perms.iter().map(|(label, _)| {
                    div()
                        .flex_1()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .child(*label)
                })),
        );

        for (row_idx, (role_label, shift)) in rows.into_iter().enumerate() {
            matrix = matrix.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(76.0))
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(role_label),
                    )
                    .children(perms.iter().enumerate().map(|(col_idx, (_, bit))| {
                        let mask = bit << shift;
                        let checked = (mode & mask) != 0;
                        let cell_id = row_idx * 3 + col_idx;
                        h_flex()
                            .id(("sftp-perm-bit", cell_id))
                            .flex_1()
                            .items_center()
                            .cursor_pointer()
                            .hover(|el| el.opacity(0.85))
                            .child(
                                div()
                                    .size(px(18.0))
                                    .rounded(palette.radius_badge())
                                    .flex()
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
                                        palette.sidebar
                                    })
                                    .when(checked, |box_el| {
                                        box_el.child(
                                            Icon::new(IconName::Check)
                                                .xsmall()
                                                .text_color(palette.accent_fg),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                if let Some(ActiveModal::SftpPermissions {
                                    mode, mode_input, ..
                                }) = shell.active_modal.as_mut()
                                {
                                    *mode ^= mask;
                                    let formatted = format_mode_octal(*mode);
                                    mode_input.update(cx, |input, cx| {
                                        input.set_value(formatted, window, cx)
                                    });
                                    cx.notify();
                                }
                            }))
                    })),
            );
        }

        let presets = [(0o755u32, "0755"), (0o644u32, "0644"), (0o600u32, "0600")];
        let body =
            v_flex()
                .w_full()
                .gap(px(10.0))
                .child(matrix)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(palette.font_item())
                                .text_color(palette.text_secondary)
                                .child(tr(lang, "Octal", "八进制")),
                        )
                        .child(
                            div()
                                .w(px(90.0))
                                .child(small_input(mode_input).font_family(ui_mono_font())),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(palette.radius_badge())
                                .bg(palette.card)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .font_family(ui_mono_font())
                                .text_size(palette.font_caption())
                                .text_color(palette.text_secondary)
                                .child(format_mode_symbolic(mode)),
                        ),
                )
                .child(h_flex().w_full().justify_end().gap(px(4.0)).children(
                    presets.into_iter().map(|(preset_mode, label)| {
                        Button::new(SharedString::from(format!("sftp-perm-preset-{label}")))
                            .xsmall()
                            .map(|btn| {
                                if (mode & 0o7777) == preset_mode {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .label(label)
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                if let Some(ActiveModal::SftpPermissions {
                                    mode, mode_input, ..
                                }) = shell.active_modal.as_mut()
                                {
                                    *mode = preset_mode;
                                    let formatted = format_mode_octal(preset_mode);
                                    mode_input.update(cx, |input, cx| {
                                        input.set_value(formatted, window, cx)
                                    });
                                    cx.notify();
                                }
                            }))
                    }),
                ));

        let target_path = entry.path.clone();
        let footer = h_flex()
            .justify_end()
            .gap(px(6.0))
            .child(
                Button::new("sftp-perm-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("sftp-perm-apply")
                    .primary()
                    .small()
                    .label(tr(lang, "Apply", "应用权限"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        let parsed = match &shell.active_modal {
                            Some(ActiveModal::SftpPermissions { mode_input, .. }) => {
                                parse_mode(&mode_input.read(cx).value())
                            }
                            _ => None,
                        };
                        let Some(final_mode) = parsed else {
                            shell.toast_message = Some(
                                tr(
                                    shell.lang(),
                                    "Enter three or four octal permission digits.",
                                    "请输入三或四位八进制权限。",
                                )
                                .into(),
                            );
                            cx.notify();
                            return;
                        };
                        if let Some((target, connection)) = shell.transfer_connection(session_id) {
                            shell.transfer_manager.enqueue(
                                target,
                                &connection,
                                [TransferOperation::File(RemoteFileOperation::Permissions {
                                    path: target_path.clone(),
                                    mode: final_mode,
                                })],
                            );
                            cx.notify();
                        }
                        shell.dismiss_modal(window, cx);
                    })),
            );

        modal_shell(
            "sftp-permissions-modal",
            px(440.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    pub(super) fn render_sftp_controls(
        &self,
        id: SessionId,
        state: &SessionDrawerState,
        ready: bool,
        workspace: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let browser = &state.browser;
        let protocol = state.effective_file_transfer_protocol();
        let follow_cwd = state.follow_terminal_cwd;
        let cwd = state.sftp_navigation.cwd.clone();
        let crumbs = sftp_path_crumbs(&cwd);
        let (hidden_crumbs, visible_crumbs) = visible_sftp_path_crumbs(&crumbs);

        let path_control = if browser.path_editing {
            div()
                .flex_1()
                .min_w_0()
                .child(small_input(&browser.path).id("sftp-path-input"))
                .into_any_element()
        } else {
            let mut trail = h_flex()
                .id("sftp-path-breadcrumb")
                .flex_1()
                .min_w_0()
                .h(palette.style.control_h_sm())
                .items_center()
                .gap(px(1.0))
                .overflow_hidden()
                .test_support();

            // macOS-style path bar: the current directory is emphasized, ancestors are
            // clickable, and a long path keeps its tail visible behind an overflow menu.
            let last_index = visible_crumbs.len().saturating_sub(1);
            for (index, crumb) in visible_crumbs.into_iter().enumerate() {
                let current = index == last_index;
                if index > 0 {
                    trail = trail.child(
                        Icon::new(IconName::ChevronRight)
                            .size(px(11.0))
                            .text_color(palette.text_faint),
                    );
                }
                if index == 1 && !hidden_crumbs.is_empty() {
                    let hidden_paths: Vec<String> = hidden_crumbs
                        .iter()
                        .map(|crumb| crumb.path.clone())
                        .collect();
                    let overflow_shell = cx.weak_entity();
                    trail = trail
                        .child(
                            Button::new("sftp-crumb-overflow")
                                .ghost()
                                .xsmall()
                                .flex_shrink_0()
                                .icon(IconName::Ellipsis)
                                .accessibility_label(tr(
                                    lang,
                                    "More parent folders",
                                    "更多上级目录",
                                ))
                                .tooltip(tr(lang, "More parent folders", "更多上级目录"))
                                .dropdown_menu(move |menu, _, _| {
                                    hidden_paths.iter().fold(menu, |menu, path| {
                                        let shell = overflow_shell.clone();
                                        let target = path.clone();
                                        menu.item(PopupMenuItem::new(path.clone()).on_click(
                                            move |_, _, cx| {
                                                let _ = shell.update(cx, |shell, cx| {
                                                    shell.navigate_sftp_dir_manually(
                                                        id,
                                                        target.clone(),
                                                        cx,
                                                    );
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
                let mut crumb_el = h_flex()
                    .id(SharedString::from(format!("sftp-crumb-{}", crumb.path)))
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
                    let target = crumb.path.clone();
                    crumb_el = crumb_el
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover).text_color(palette.text_primary))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.navigate_sftp_dir_manually(id, target.clone(), cx);
                        }));
                }
                trail = trail.child(crumb_el.test_support());
            }
            trail.into_any_element()
        };

        let upload_label = tr(lang, "Upload", "上传");
        let upload_shell = cx.weak_entity();
        let upload = Button::new("sftp-upload")
            .primary()
            .xsmall()
            .tab_stop(true)
            .icon(IconName::ArrowUp)
            .disabled(!ready)
            .accessibility_label(upload_label)
            .tooltip(upload_label)
            .dropdown_menu(move |menu, _, _| {
                [
                    (SftpUploadKind::Files, tr(lang, "Upload Files", "上传文件")),
                    (
                        SftpUploadKind::Folder,
                        tr(lang, "Upload Folder", "上传文件夹"),
                    ),
                ]
                .into_iter()
                .fold(menu, |menu, (kind, label)| {
                    menu.item(sftp_menu_item(&upload_shell, label, move |shell, _, cx| {
                        let Some(directory) = shell.ready_sftp_directory(id) else {
                            return;
                        };
                        if !workspace || !shell.upload_selection(id, Some(kind), cx) {
                            shell.choose_sftp_upload(id, directory, kind, cx);
                        }
                    }))
                })
            });

        let new_label = tr(lang, "New", "新建");
        let new_shell = cx.weak_entity();
        let new = Button::new("sftp-new")
            .ghost()
            .xsmall()
            .tab_stop(true)
            .icon(IconName::Plus)
            .disabled(!ready)
            .accessibility_label(new_label)
            .tooltip(new_label)
            .dropdown_menu(move |menu, _, _| {
                [
                    (FileAction::CreateFile, tr(lang, "New File", "新建文件")),
                    (
                        FileAction::CreateDirectory,
                        tr(lang, "New Folder", "新建文件夹"),
                    ),
                ]
                .into_iter()
                .fold(menu, |menu, (action, label)| {
                    menu.item(sftp_menu_item(
                        &new_shell,
                        label,
                        move |shell, window, cx| {
                            shell.begin_file_action(id, action, window, cx);
                        },
                    ))
                })
            });

        let toggle_active_ink = palette.accent_ink(palette.bg_2.blend(palette.accent_soft));
        let sync_shell = cx.weak_entity();
        let sync = Button::new("sftp-sync")
            .ghost()
            .when(follow_cwd, |b| {
                b.bg(palette.accent_soft).text_color(toggle_active_ink)
            })
            .xsmall()
            .tab_stop(true)
            .icon(
                Icon::new(LucideIcon::Repeat2)
                    .xsmall()
                    .when(follow_cwd, |i| i.text_color(toggle_active_ink)),
            )
            .accessibility_label(tr(lang, "Sync Paths", "同步路径"))
            .tooltip(tr(lang, "Sync Paths", "同步路径"))
            .dropdown_menu(move |menu, _, _| {
                menu.item(sftp_menu_item(
                    &sync_shell,
                    tr(lang, "Sync Files to Terminal Path", "文件同步终端路径"),
                    move |shell, _, cx| shell.sync_sftp_to_terminal_cwd(id, cx),
                ))
                .item(
                    sftp_menu_item(
                        &sync_shell,
                        tr(lang, "Sync Terminal to File Path", "终端同步文件路径"),
                        move |shell, window, cx| {
                            if let Some(directory) = shell.ready_sftp_directory(id) {
                                shell.send_sftp_path(id, &directory, true, cx);
                                shell.restore_workspace_focus(window, cx);
                            }
                        },
                    )
                    .disabled(!ready),
                )
                .item(
                    sftp_menu_item(
                        &sync_shell,
                        tr(
                            lang,
                            "Automatically Follow Terminal Path",
                            "文件路径自动跟随终端",
                        ),
                        move |shell, _, cx| shell.toggle_sftp_follow_cwd(id, cx),
                    )
                    .checked(follow_cwd),
                )
            });

        let path_row = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_1))
            .items_center()
            .when(workspace, |row| {
                row.when_some(protocol, |row, protocol| {
                    row.child(self.render_file_transfer_protocol_switcher(
                        "files-protocol-switch",
                        id,
                        protocol,
                        cx,
                    ))
                })
            })
            .child(path_control)
            .when(!browser.path_editing, |row| {
                row.child(
                    Button::new("sftp-path-edit")
                        .ghost()
                        .xsmall()
                        .flex_shrink_0()
                        .tab_stop(true)
                        .icon(LucideIcon::Pencil)
                        .accessibility_label(tr(lang, "Edit Path", "编辑路径"))
                        .tooltip(tr(
                            lang,
                            "Edit path · Type a directory to jump",
                            "编辑路径 · 手动输入目录跳转",
                        ))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.begin_sftp_path_edit(id, window, cx);
                        })),
                )
            })
            .when(browser.path_editing, |row| {
                row.child(
                    Button::new("sftp-path-cancel")
                        .ghost()
                        .xsmall()
                        .flex_shrink_0()
                        .tab_stop(true)
                        .icon(IconName::Close)
                        .accessibility_label(tr(lang, "Cancel Path Editing", "取消编辑路径"))
                        .tooltip(tr(
                            lang,
                            "Cancel path editing · Esc",
                            "取消编辑路径 · Esc",
                        ))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.cancel_sftp_path_edit(id, window, cx);
                            shell.restore_workspace_focus(window, cx);
                        })),
                )
            })
            .when(workspace, |row| {
                row.child(
                    div()
                        .w(relative(0.30))
                        .min_w_0()
                        .child(small_input(&browser.query).id("sftp-filter-input")),
                )
            })
            .child({
                let refresh_err = browser.auto_refresh.error().is_some();
                Button::new("sftp-refresh")
                    .ghost()
                    .xsmall()
                    .flex_shrink_0()
                    .icon(
                        Icon::new(IconName::RefreshCw)
                            .xsmall()
                            .when(refresh_err, |i| i.text_color(palette.danger_fg)),
                    )
                    .tooltip(match browser.auto_refresh.error() {
                        Some(error) => format!(
                            "{}: {error}",
                            tr(
                                lang,
                                "Auto-refresh failed; click to retry",
                                "自动刷新失败，点击重试"
                            )
                        ),
                        None => tr(
                            lang,
                            "Refresh now · Auto-refresh every 10 seconds (pauses while interacting)",
                            "立即刷新 · 每 10 秒自动刷新（操作时暂停）",
                        )
                        .to_owned(),
                    })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.load_sftp_dir(id, None, cx);
                    }))
            });

        let actions = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_1))
            .items_center()
            .justify_end()
            .when(!workspace, |row| {
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(small_input(&browser.query).id("sftp-filter-input")),
                )
            })
            .child(upload)
            .child(new)
            .when(!workspace, |row| row.child(sync))
            .child(
                Button::new("sftp-hidden")
                    .ghost()
                    .when(browser.hidden, |b| {
                        b.bg(palette.accent_soft).text_color(toggle_active_ink)
                    })
                    .xsmall()
                    .icon(
                        Icon::new(if browser.hidden {
                            IconName::Eye
                        } else {
                            IconName::EyeOff
                        })
                        .xsmall()
                        .when(browser.hidden, |i| i.text_color(toggle_active_ink)),
                    )
                    .tooltip(if browser.hidden {
                        tr(lang, "Hide Hidden Files", "不显示隐藏文件")
                    } else {
                        tr(lang, "Show Hidden Files", "显示隐藏文件")
                    })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        if let Some(state) = shell.session_drawers.get_mut(&id) {
                            state.browser.hidden = !state.browser.hidden;
                        }
                        shell.files.reset_remote_scroll();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("sftp-columns-btn")
                    .ghost()
                    .when(browser.columns_open, |b| {
                        b.bg(palette.accent_soft).text_color(toggle_active_ink)
                    })
                    .xsmall()
                    .icon(
                        Icon::new(IconName::Settings2)
                            .xsmall()
                            .when(browser.columns_open, |i| i.text_color(toggle_active_ink)),
                    )
                    .tooltip(tr(lang, "List Display Options", "列表显示配置"))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        if let Some(state) = shell.session_drawers.get_mut(&id) {
                            state.browser.columns_open = !state.browser.columns_open;
                        }
                        cx.notify();
                    })),
            );
        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(path_row)
            .child(actions);

        if browser.columns_open {
            let cols = self.sftp_columns(workspace);
            let panel = h_flex()
                .w_full()
                .flex_wrap()
                .px(px(8.0))
                .py(px(6.0))
                .gap(px(12.0))
                .items_center()
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_sm()
                .child(
                    Checkbox::new("sftp-col-size")
                        .small()
                        .label(tr(lang, "Show Size", "显示大小"))
                        .checked(cols.show_size)
                        .on_change(cx.listener(move |shell, _: &bool, _, cx| {
                            shell
                                .update_sftp_columns(workspace, cx, |c| c.show_size = !c.show_size);
                        })),
                )
                .child(
                    Checkbox::new("sftp-col-perms")
                        .small()
                        .label(tr(lang, "Show Permissions", "显示权限"))
                        .checked(cols.show_permissions)
                        .on_change(cx.listener(move |shell, _: &bool, _, cx| {
                            shell.update_sftp_columns(workspace, cx, |c| {
                                c.show_permissions = !c.show_permissions
                            });
                        })),
                )
                .child(
                    Checkbox::new("sftp-col-mtime")
                        .small()
                        .label(tr(lang, "Show Modified Time", "修改时间"))
                        .checked(cols.show_modified)
                        .on_change(cx.listener(move |shell, _: &bool, _, cx| {
                            shell.update_sftp_columns(workspace, cx, |c| {
                                c.show_modified = !c.show_modified
                            });
                        })),
                );
            body = body.child(panel);
        }

        if let Some(action) = browser.editing {
            body = body.child(
                h_flex()
                    .w_full()
                    .gap(px(SPACE_1))
                    .items_center()
                    .child(div().flex_1().min_w_0().child(small_input(&browser.name)))
                    .child(
                        Button::new("sftp-submit-action")
                            .primary()
                            .xsmall()
                            .icon(IconName::Check)
                            .tooltip(match action {
                                FileAction::CreateFile => tr(lang, "Create File", "创建文件"),
                                FileAction::CreateDirectory => {
                                    tr(lang, "Create Folder", "创建文件夹")
                                }
                                FileAction::Rename => tr(lang, "Confirm Rename", "确认重命名"),
                            })
                            .on_click(cx.listener(move |shell, _, window, cx| {
                                shell.submit_file_action(id, action, window, cx)
                            })),
                    )
                    .child(
                        Button::new("sftp-cancel-action")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                if let Some(state) = shell.session_drawers.get_mut(&id) {
                                    state.browser.editing = None;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }

        body
    }

    pub(super) fn render_sftp_table_header(
        &self,
        id: SessionId,
        browser: &SftpBrowser,
        cols: &SftpColumnsSettings,
        panel_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.render_sftp_table_header_in(id, browser, cols, panel_width, false, cx)
    }

    pub(super) fn render_sftp_table_header_in(
        &self,
        id: SessionId,
        browser: &SftpBrowser,
        cols: &SftpColumnsSettings,
        panel_width: f32,
        workspace: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let active_ink = palette.accent_ink(palette.bg_2);
        let (show_size, show_permissions, show_modified) =
            effective_sftp_columns(cols, panel_width);
        let sort_icon = |col: FileSort| -> Option<IconName> {
            (browser.sort == col).then_some(if browser.sort_asc {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            })
        };
        let header_cell =
            |cell_id: &'static str, label: &'static str, active: bool, col: FileSort| {
                h_flex()
                    .id(cell_id)
                    .cursor_pointer()
                    .items_center()
                    .gap(px(2.0))
                    .whitespace_nowrap()
                    .text_size(palette.font_micro())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active {
                        active_ink
                    } else {
                        palette.text_muted
                    })
                    .hover(|el| el.text_color(palette.text_primary))
                    .child(label)
                    .when_some(sort_icon(col), |row, icon| {
                        row.child(Icon::new(icon).size(px(11.0)).text_color(active_ink))
                    })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        if let Some(state) = shell.session_drawers.get_mut(&id) {
                            state.browser.toggle_sort(col);
                        }
                        shell.files.reset_remote_scroll();
                        cx.notify();
                    }))
                    .test_support()
            };

        h_flex()
            .w_full()
            .min_w_0()
            .h(px(if workspace { 28.0 } else { 26.0 }))
            .flex_shrink_0()
            .px(px(if workspace { 16.0 } else { SPACE_2 }))
            .gap(px(if workspace { 6.0 } else { SPACE_2 }))
            .items_center()
            .bg(palette.bg_2)
            .when(!workspace, |row| {
                row.rounded(palette.radius_badge())
                    .border_1()
                    .border_color(palette.border_hairline)
            })
            .when(workspace, |row| {
                row.child(div().w(px(16.0)).flex_shrink_0())
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(72.0))
                    .overflow_hidden()
                    .child(header_cell(
                        "sftp-hdr-name",
                        tr(lang, "Name", "名称"),
                        browser.sort == FileSort::Name,
                        FileSort::Name,
                    )),
            )
            .when(show_size, |el| {
                el.child(
                    h_flex()
                        .w(px(SFTP_COL_SIZE_WIDTH))
                        .flex_shrink_0()
                        .justify_end()
                        .child(header_cell(
                            "sftp-hdr-size",
                            tr(lang, "Size", "大小"),
                            browser.sort == FileSort::Size,
                            FileSort::Size,
                        )),
                )
            })
            .when(show_permissions, |el| {
                el.child(
                    h_flex()
                        .w(px(SFTP_COL_MODE_WIDTH))
                        .flex_shrink_0()
                        .justify_center()
                        .child(
                            div()
                                .id("sftp-hdr-permissions")
                                .whitespace_nowrap()
                                .text_size(palette.font_micro())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .child(tr(lang, "Mode", "权限"))
                                .test_support(),
                        ),
                )
            })
            .when(show_modified, |el| {
                el.child(
                    h_flex()
                        .w(px(SFTP_COL_MTIME_WIDTH))
                        .flex_shrink_0()
                        .justify_end()
                        .child(header_cell(
                            "sftp-hdr-mtime",
                            tr(lang, "Modified", "修改时间"),
                            browser.sort == FileSort::Modified,
                            FileSort::Modified,
                        )),
                )
            })
    }

    pub(super) fn sftp_columns(&self, workspace: bool) -> &SftpColumnsSettings {
        if workspace {
            &self.settings.file_workspace_columns
        } else {
            &self.settings.sftp_columns
        }
    }

    fn update_sftp_columns(
        &mut self,
        workspace: bool,
        cx: &mut Context<Self>,
        mutate: impl FnOnce(&mut SftpColumnsSettings),
    ) {
        let cols = if workspace {
            &mut self.settings.file_workspace_columns
        } else {
            &mut self.settings.sftp_columns
        };
        mutate(cols);
        let updated = cols.clone();
        if let Err(err) = self.settings_store.update(|s| {
            if workspace {
                s.file_workspace_columns = updated;
            } else {
                s.sftp_columns = updated;
            }
        }) {
            self.toast_message = Some(err.to_string());
        }
        cx.notify();
    }

    pub(super) fn begin_file_action(
        &mut self,
        id: SessionId,
        action: FileAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(state) = self.session_drawers.get_mut(&id) else {
            return;
        };
        let (value, placeholder) = match action {
            FileAction::Rename => (
                state
                    .browser
                    .selected
                    .as_ref()
                    .map(|entry| entry.name.clone()),
                tr(lang, "New name", "输入新名称"),
            ),
            FileAction::CreateFile => {
                (Some(String::new()), tr(lang, "File name", "输入新文件名称"))
            }
            FileAction::CreateDirectory => (
                Some(String::new()),
                tr(lang, "Folder name", "输入新文件夹名称"),
            ),
        };
        if let Some(value) = value {
            state.browser.editing = Some(action);
            state.browser.columns_open = false;
            state.browser.name.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
                input.set_value(value, window, cx);
            });
            window.focus(&state.browser.name.focus_handle(cx), cx);
            cx.notify();
        }
    }

    fn submit_file_action(
        &mut self,
        id: SessionId,
        action: FileAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.session_drawers.get_mut(&id) else {
            return;
        };
        let directory = state.sftp_navigation.cwd.clone();
        let value = state.browser.name.read(cx).value().to_string();
        let selected = state.browser.selected.clone();
        if !valid_component(&value) {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Enter a single filename.",
                    "请输入单个文件名。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let destination = format!("{}/{}", directory.trim_end_matches('/'), value);
        let operation = match (action, selected) {
            (FileAction::CreateFile, _) => RemoteFileOperation::CreateFile(destination),
            (FileAction::CreateDirectory, _) => RemoteFileOperation::Mkdir(destination),
            (FileAction::Rename, Some(entry)) => {
                if entry.path == destination {
                    state.browser.editing = None;
                    cx.notify();
                    return;
                }
                RemoteFileOperation::Rename {
                    from: entry.path,
                    to: destination,
                }
            }
            _ => return,
        };
        state.browser.clear_selection();
        if let Some((target, connection)) = self.transfer_connection(id) {
            self.transfer_manager.enqueue(
                target,
                &connection,
                [TransferOperation::File(operation)],
            );
            cx.notify();
        }
        self.restore_workspace_focus(window, cx);
    }

    pub(super) fn confirm_sftp_delete(
        &mut self,
        id: SessionId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((target, connection)) = self.transfer_connection(id) else {
            return;
        };
        let Some(entry) = self
            .session_drawers
            .get(&id)
            .and_then(|state| state.browser.selected.clone())
        else {
            return;
        };
        let lang = self.lang();
        let answer = self.request_confirmation(
            ConfirmAction::new(
                tr(lang, "Delete this remote item?", "删除这个远程项目？"),
                tr(lang, "Delete", "删除"),
                ConfirmTone::Danger,
            )
            .message(tr(
                lang,
                "This permanently deletes the selected remote item.",
                "此操作将永久删除所选的远程项目。",
            ))
            .code(entry.path.clone()),
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(true) {
                let _ = this.update(cx, |shell, cx| {
                    if shell
                        .registry
                        .get(id)
                        .and_then(|entry| entry.metadata().destination)
                        .as_ref()
                        == Some(&target.destination)
                        && let Some(state) = shell.session_drawers.get_mut(&id)
                    {
                        state.browser.clear_selection();
                        let delete = RemoteFileOperation::Delete {
                            path: entry.path,
                            directory: entry.is_dir,
                        };
                        shell.transfer_manager.enqueue(
                            target,
                            &connection,
                            [TransferOperation::File(delete)],
                        );
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}

fn cmp_name_case_insensitive(left: &str, right: &str) -> std::cmp::Ordering {
    if left.is_ascii() && right.is_ascii() {
        left.bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(right.bytes().map(|b| b.to_ascii_lowercase()))
    } else {
        left.to_lowercase().cmp(&right.to_lowercase())
    }
}

pub(super) fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

fn parse_mode(text: &str) -> Option<u32> {
    let text = text.trim();
    if (3..=4).contains(&text.len()) && text.bytes().all(|digit| matches!(digit, b'0'..=b'7')) {
        return u32::from_str_radix(text, 8).ok();
    }
    None
}

#[cfg(test)]
mod path_input_tests {
    use std::sync::Arc;

    use gpui_kit::assets::IconName as LucideIcon;
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Context, Entity, EntityInputHandler, Focusable, IntoElement, Render,
        TestAppContext, Window, WindowOptions, div,
    };
    use parking_lot::RwLock;
    use pipit_core::{SessionId, SessionRegistry, SettingsStore};
    use pipit_vault::VaultService;

    use super::{
        AppShell, FileAction, FileEntryIconKind, SftpBrowser, SftpPathInputError,
        file_entry_icon_kind, file_entry_icon_names, resolve_sftp_path_input, sftp_path_crumbs,
        visible_sftp_path_crumbs,
    };
    use crate::shell::drawers::SessionDrawerState;
    use crate::themes::ThemeRegistry;
    #[test]
    fn resolves_absolute_relative_and_home_paths_without_losing_spaces() {
        assert_eq!(
            resolve_sftp_path_input("/etc", "/root", None),
            Ok("/etc".into())
        );
        assert_eq!(
            resolve_sftp_path_input("../logs", "/root/app", None),
            Ok("/root/app/../logs".into())
        );
        assert_eq!(resolve_sftp_path_input(" a ", "/", None), Ok("/ a ".into()));
        assert_eq!(
            resolve_sftp_path_input("/tmp/a ", "/", None),
            Ok("/tmp/a ".into())
        );
        assert_eq!(
            resolve_sftp_path_input("~/ a ", "/", Some("/home/user")),
            Ok("/home/user/ a ".into())
        );
        assert_eq!(
            resolve_sftp_path_input("~/项目", "/", Some("/home/user")),
            Ok("/home/user/项目".into())
        );
        assert_eq!(
            resolve_sftp_path_input("~/项目", "/", None),
            Err(SftpPathInputError::UnknownHome)
        );
        assert_eq!(
            resolve_sftp_path_input("", "/", None),
            Err(SftpPathInputError::EmptyOrInvalid)
        );
    }

    #[test]
    fn splits_paths_into_clickable_breadcrumbs() {
        let root = sftp_path_crumbs("/");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].label, "/");
        assert_eq!(root[0].path, "/");

        let crumbs = sftp_path_crumbs("/root/projects/pipit");
        let pairs: Vec<(&str, &str)> = crumbs
            .iter()
            .map(|crumb| (crumb.label.as_str(), crumb.path.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("/", "/"),
                ("root", "/root"),
                ("projects", "/root/projects"),
                ("pipit", "/root/projects/pipit"),
            ]
        );

        let trailing = sftp_path_crumbs("/root/projects/");
        assert_eq!(trailing.last().unwrap().path, "/root/projects");

        let deep = sftp_path_crumbs("/home/user/projects/pipit/src");
        let (hidden, visible) = visible_sftp_path_crumbs(&deep);
        let hidden_paths: Vec<&str> = hidden.iter().map(|crumb| crumb.path.as_str()).collect();
        let visible_paths: Vec<&str> = visible.iter().map(|crumb| crumb.path.as_str()).collect();
        assert_eq!(hidden_paths, vec!["/home", "/home/user"]);
        assert_eq!(
            visible_paths,
            vec![
                "/",
                "/home/user/projects",
                "/home/user/projects/pipit",
                "/home/user/projects/pipit/src",
            ]
        );
    }

    #[test]
    fn file_icons_share_one_mapping_across_catalogs() {
        let cases = [
            (
                "folder",
                true,
                false,
                FileEntryIconKind::Folder,
                LucideIcon::Folder,
            ),
            (
                "src.rs",
                false,
                false,
                FileEntryIconKind::Code,
                LucideIcon::FileText,
            ),
            (
                "deploy.sh",
                false,
                false,
                FileEntryIconKind::Script,
                LucideIcon::SquareTerminal,
            ),
            (
                "config.toml",
                false,
                false,
                FileEntryIconKind::Config,
                LucideIcon::Settings,
            ),
            (
                "bundle.tar.gz",
                false,
                false,
                FileEntryIconKind::Archive,
                LucideIcon::Inbox,
            ),
            (
                "preview.png",
                false,
                false,
                FileEntryIconKind::Image,
                LucideIcon::Palette,
            ),
            (
                "data.sqlite",
                false,
                false,
                FileEntryIconKind::Binary,
                LucideIcon::HardDrive,
            ),
            (
                "README.md",
                false,
                false,
                FileEntryIconKind::Document,
                LucideIcon::FileText,
            ),
            (
                "LICENSE",
                false,
                false,
                FileEntryIconKind::File,
                LucideIcon::File,
            ),
            (
                "latest",
                false,
                true,
                FileEntryIconKind::Symlink,
                LucideIcon::ExternalLink,
            ),
        ];

        for (name, is_dir, is_symlink, expected_kind, expected_icon) in cases {
            let kind = file_entry_icon_kind(name, is_dir, is_symlink);
            assert_eq!(kind, expected_kind, "{name}");
            let (legacy_icon, rich_icon) = file_entry_icon_names(kind);
            assert_eq!(rich_icon, expected_icon, "{name}");
            assert_eq!(LucideIcon::from(legacy_icon), expected_icon, "{name}");
        }
    }

    struct PathFixture {
        shell: Entity<AppShell>,
        session: SessionId,
        workspace: bool,
        show_directory: bool,
    }

    impl Render for PathFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let toolbar = self.shell.update(cx, |shell, cx| {
                let state = &shell.session_drawers[&self.session];
                if self.show_directory {
                    shell.render_sftp_directory_view(self.session, state, 500.0, self.workspace, cx)
                } else {
                    shell
                        .render_sftp_controls(self.session, state, true, self.workspace, cx)
                        .into_any_element()
                }
            });
            div().size_full().child(toolbar)
        }
    }

    #[gpui_kit::test]
    fn path_edits_survive_loads_and_are_kept_per_session(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.language = pipit_core::AppLanguage::En)
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let first = SessionId::new();
        let second = SessionId::new();
        let (handle, fixture) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let shell = cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    for id in [first, second] {
                        let browser = SftpBrowser::new(id, shell.lang(), window, cx);
                        shell
                            .session_drawers
                            .insert(id, SessionDrawerState::new(None, false, browser));
                    }
                });
                cx.new(|cx| {
                    cx.observe(&shell, |_, _, cx| cx.notify()).detach();
                    PathFixture {
                        shell,
                        session: first,
                        workspace: false,
                        show_directory: false,
                    }
                })
            })
            .unwrap()
        });
        let select_menu_item = |cx: &mut TestAppContext, item: usize| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("popup-menu").visible());
                for _ in 0..=item {
                    window.press("down", cx);
                }
                window.press("enter", cx);
            })
            .unwrap();
        };
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("sftp-bookmarks-btn").is_none());
            assert_eq!(window.find("sftp-sync").label(), Some("Sync Paths"));
            let filter = window.find("sftp-filter-input").bounds();
            let upload = window.find("sftp-upload").bounds();
            assert_eq!(filter.center().y, upload.center().y);
            assert!(filter.right() <= upload.left());
            assert!(window.find("sftp-path-breadcrumb").bounds().center().y < filter.center().y);
            assert!(window.try_find("sftp-path-input").is_none());
            assert!(window.find("sftp-path-edit").visible());
            fixture.update(cx, |fixture, cx| {
                fixture.workspace = true;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("sftp-sync").is_none());
            let filter = window.find("sftp-filter-input").bounds();
            let path = window.find("sftp-path-breadcrumb").bounds();
            let refresh = window.find("sftp-refresh").bounds();
            assert_eq!(filter.center().y, path.center().y);
            assert_eq!(filter.center().y, refresh.center().y);
            assert!(path.right() <= filter.left() && filter.right() <= refresh.left());
            fixture.update(cx, |fixture, cx| {
                fixture.workspace = false;
                cx.notify();
            });
            window.render_frame(cx);
            window.click("sftp-columns-btn", cx);
            assert!(
                fixture.read(cx).shell.read(cx).session_drawers[&first]
                    .browser
                    .columns_open
            );
            assert!(window.try_find("sftp-col-follow-cwd").is_none());
            window.click("sftp-columns-btn", cx);
            window.click("sftp-upload", cx);
            assert!(window.find("popup-menu").visible());
            window.press("escape", cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_none());
            window.click("sftp-new", cx);
            assert!(
                fixture.read(cx).shell.read(cx).session_drawers[&first]
                    .browser
                    .editing
                    .is_none()
            );
        })
        .unwrap();
        select_menu_item(cx, 0);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                fixture.read(cx).shell.read(cx).session_drawers[&first]
                    .browser
                    .editing,
                Some(FileAction::CreateFile)
            );
            window.click("sftp-new", cx);
        })
        .unwrap();
        select_menu_item(cx, 1);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                fixture.read(cx).shell.read(cx).session_drawers[&first]
                    .browser
                    .editing,
                Some(FileAction::CreateDirectory)
            );
            window.click("sftp-cancel-action", cx);
            window.click("sftp-sync", cx);
        })
        .unwrap();
        select_menu_item(cx, 2);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(!fixture.read(cx).shell.read(cx).session_drawers[&first].follow_terminal_cwd);
            window.click("sftp-sync", cx);
        })
        .unwrap();
        select_menu_item(cx, 0);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let shell = fixture.read(cx).shell.read(cx);
            assert!(shell.toast_message.is_some());
            assert!(!shell.session_drawers[&first].follow_terminal_cwd);
            window.click("sftp-sync", cx);
        })
        .unwrap();
        select_menu_item(cx, 2);
        cx.update_window(handle, |_, window, cx| {
            let shell = fixture.read(cx).shell.clone();
            shell.update(cx, |shell, cx| {
                let state = shell.session_drawers.get_mut(&first).unwrap();
                state.sftp_navigation.cwd = "/root".into();
                let browser = &mut state.browser;
                browser.begin_path_sync("/", false, cx);
                browser.complete_path_sync("/root", window, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("sftp-path-input").is_none());
            assert!(window.find("sftp-crumb-/root").visible());
            assert!(window.find("sftp-crumb-/").visible());
            assert!(
                window.find("sftp-path-breadcrumb").bounds().center().y
                    < window.find("sftp-filter-input").bounds().center().y
            );
            assert!(window.find("sftp-refresh").visible());

            window.click("sftp-path-edit", cx);
            window.render_frame(cx);
            assert_eq!(window.find("sftp-path-input").value(), Some("/root"));
            window.click("sftp-path-input", cx);
            window.press("end", cx);
            window.input("/draft", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            let shell = fixture.read(cx).shell.clone();
            shell.update(cx, |shell, cx| {
                let browser = &mut shell.session_drawers.get_mut(&first).unwrap().browser;
                // Following the terminal cannot replace a draft already in progress.
                browser.begin_path_sync("/root", false, cx);
                browser.complete_path_sync("/var", window, cx);
                // A failed request also keeps the attempted path.
                browser.begin_path_sync("/root", true, cx);
                browser.cancel_path_sync();
                browser.complete_path_sync("/var", window, cx);
            });
            assert_eq!(window.find("sftp-path-input").value(), Some("/root/draft"));

            shell.update(cx, |shell, cx| {
                shell
                    .session_drawers
                    .get_mut(&first)
                    .unwrap()
                    .browser
                    .begin_path_sync("/root", true, cx);
            });
            window.input("-new", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            let shell = fixture.read(cx).shell.clone();
            shell.update(cx, |shell, cx| {
                shell
                    .session_drawers
                    .get_mut(&first)
                    .unwrap()
                    .browser
                    .complete_path_sync("/var", window, cx);
            });
            assert_eq!(
                window.find("sftp-path-input").value(),
                Some("/root/draft-new")
            );

            fixture.update(cx, |fixture, cx| {
                fixture.session = second;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("sftp-crumb-/").visible());
            window.click("sftp-path-edit", cx);
            window.render_frame(cx);
            assert_eq!(window.find("sftp-path-input").value(), Some("/"));
            window.click("sftp-path-input", cx);
            window.press("end", cx);
            window.input("tmp", cx);
            assert_eq!(window.find("sftp-path-input").value(), Some("/tmp"));
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            let shell = fixture.read(cx).shell.clone();
            assert!(
                shell.read(cx).session_drawers[&second]
                    .browser
                    .path_edit_revision
                    > 0
            );
            assert!(!shell.read(cx).session_drawers[&second].follow_terminal_cwd);
            assert!(shell.read(cx).session_drawers[&first].follow_terminal_cwd);

            let input = shell.read(cx).session_drawers[&second].browser.path.clone();
            shell.update(cx, |shell, _| {
                shell
                    .session_drawers
                    .get_mut(&second)
                    .unwrap()
                    .follow_terminal_cwd = true
            });
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "中文", None, window, cx);
                assert!(input.is_composing());
            });
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            let shell = fixture.read(cx).shell.clone();
            assert!(shell.read(cx).session_drawers[&second].follow_terminal_cwd);

            fixture.update(cx, |fixture, cx| {
                fixture.session = first;
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("sftp-path-input").value(),
                Some("/root/draft-new")
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn breadcrumb_navigation_and_inline_path_editing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let id = SessionId::new();
        let (handle, fixture) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let shell = cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    let browser = SftpBrowser::new(id, shell.lang(), window, cx);
                    let mut state = SessionDrawerState::new(None, false, browser);
                    state.sftp_navigation.cwd = "/root/projects/pipit".into();
                    shell.session_drawers.insert(id, state);
                });
                cx.new(|cx| {
                    cx.observe(&shell, |_, _, cx| cx.notify()).detach();
                    PathFixture {
                        shell,
                        session: id,
                        workspace: false,
                        show_directory: false,
                    }
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("sftp-path-input").is_none());
            assert!(window.find("sftp-crumb-/").visible());
            assert!(window.find("sftp-crumb-/root").visible());
            assert!(window.find("sftp-crumb-/root/projects").visible());
            assert!(window.find("sftp-crumb-/root/projects/pipit").visible());

            window.click("sftp-crumb-/root", cx);
            assert!(!fixture.read(cx).shell.read(cx).session_drawers[&id].follow_terminal_cwd);

            window.click("sftp-path-edit", cx);
            window.render_frame(cx);
            assert!(window.find("sftp-path-input").visible());
            assert_eq!(
                window.find("sftp-path-input").value(),
                Some("/root/projects/pipit")
            );
            assert!(window.try_find("sftp-path-edit").is_none());
            assert!(
                fixture.read(cx).shell.read(cx).session_drawers[&id]
                    .browser
                    .path
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(window.find("sftp-path-cancel").visible());

            window.click("sftp-path-cancel", cx);
            window.render_frame(cx);
            assert!(window.try_find("sftp-path-input").is_none());
            assert!(window.find("sftp-path-breadcrumb").visible());
            assert!(window.find("sftp-path-edit").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn directory_and_parent_rows_navigate_only_on_double_click(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let id = SessionId::new();
        let (handle, fixture) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let shell = cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    let browser = SftpBrowser::new(id, shell.lang(), window, cx);
                    let mut state = SessionDrawerState::new(None, false, browser);
                    state.sftp_navigation.cwd = "/root".into();
                    state.sftp_entries.push(pipit_transport::SftpEntry {
                        name: "folder".into(),
                        path: "/root/folder".into(),
                        is_dir: true,
                        size: 0,
                        permissions: None,
                        mtime: None,
                    });
                    shell.session_drawers.insert(id, state);
                });
                cx.new(|cx| {
                    cx.observe(&shell, |_, _, cx| cx.notify()).detach();
                    PathFixture {
                        shell,
                        session: id,
                        workspace: false,
                        show_directory: true,
                    }
                })
            })
            .unwrap()
        });
        for workspace in [false, true] {
            cx.update_window(handle, |_, window, cx| {
                let shell = fixture.read(cx).shell.clone();
                fixture.update(cx, |fixture, cx| {
                    fixture.workspace = workspace;
                    cx.notify();
                });
                shell.update(cx, |shell, cx| {
                    let state = shell.session_drawers.get_mut(&id).unwrap();
                    state.browser.clear_selection();
                    state.follow_terminal_cwd = true;
                    cx.notify();
                });
                window.render_frame(cx);
                if workspace {
                    assert!(window.find("sftp-hdr-permissions").visible());
                    assert!(window.find("sftp-hdr-mtime").visible());
                    window.click("remote-check-/root/folder", cx);
                    let state = &shell.read(cx).session_drawers[&id];
                    assert!(state.browser.checked.contains("/root/folder"));
                    assert!(state.follow_terminal_cwd);
                    window.click("remote-check-/root/folder", cx);
                    assert!(
                        shell.read(cx).session_drawers[&id]
                            .browser
                            .checked
                            .is_empty()
                    );
                } else {
                    assert!(window.try_find("remote-check-/root/folder").is_none());
                }
                window.click("sftp-ent-/root/folder", cx);
                let state = &shell.read(cx).session_drawers[&id];
                assert!(state.follow_terminal_cwd);
                assert_eq!(
                    state
                        .browser
                        .selected
                        .as_ref()
                        .map(|entry| entry.path.as_str()),
                    Some("/root/folder")
                );
                window.double_click("sftp-ent-/root/folder", cx);
                assert!(!shell.read(cx).session_drawers[&id].follow_terminal_cwd);

                shell.update(cx, |shell, _| {
                    shell
                        .session_drawers
                        .get_mut(&id)
                        .unwrap()
                        .follow_terminal_cwd = true
                });
                window.click("sftp-ent-parent", cx);
                assert!(shell.read(cx).session_drawers[&id].follow_terminal_cwd);
                window.double_click("sftp-ent-parent", cx);
                assert!(!shell.read(cx).session_drawers[&id].follow_terminal_cwd);
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn file_transfer_protocol_header_hides_auto_persists_to_host_and_switches(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::base::test_support::texts;
        use pipit_core::{
            HostAppearance, HostProfile, ProtocolConfig, SessionDestination, SessionMetadata,
            SessionState, SshFileTransferProtocol, SshHostConfig, VaultRecordMeta,
            connection_address,
        };
        use pipit_transport::SshShell;

        struct HeaderFixture {
            shell: Entity<AppShell>,
            session: SessionId,
            workspace: bool,
        }

        impl Render for HeaderFixture {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let content = self.shell.update(cx, |shell, cx| {
                    if self.workspace {
                        let state = &shell.session_drawers[&self.session];
                        shell
                            .render_sftp_controls(self.session, state, true, true, cx)
                            .into_any_element()
                    } else {
                        shell.render_left_sftp_panel(cx).into_any_element()
                    }
                });
                div().size_full().child(content)
            }
        }

        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let saved_host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(uuid::Uuid::nil()),
                name: "scp-box".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.42", 22, "ops")),
                notes: None,
                appearance: HostAppearance::default(),
            })
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let session = SessionId::new();
        let mut meta = SessionMetadata::new_terminal(session, "scp-box", "SSH");
        meta.state = SessionState::Running;
        meta.destination = Some(SessionDestination {
            host_profile_id: Some(saved_host.meta.id),
            address: connection_address("ops", "192.0.2.42", 22),
            temporary_ssh: false,
        });
        registry
            .register_terminal(
                meta,
                Arc::new(SshShell::new(pipit_core::TerminalSize::default())),
                None,
            )
            .unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, fixture) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let shell = cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault.clone(),
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    let browser = SftpBrowser::new(session, shell.lang(), window, cx);
                    shell
                        .session_drawers
                        .insert(session, SessionDrawerState::new(None, true, browser));
                    shell.active_session = Some(session);
                    shell.active_view = super::super::ActiveWorkspaceView::Session(session);
                });
                cx.new(|cx| {
                    cx.observe(&shell, |_, _, cx| cx.notify()).detach();
                    HeaderFixture {
                        shell,
                        session,
                        workspace: false,
                    }
                })
            })
            .unwrap()
        });

        let select_menu_item = |cx: &mut TestAppContext, item: usize| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.find("popup-menu").visible());
                for _ in 0..=item {
                    window.press("down", cx);
                }
                window.press("enter", cx);
            })
            .unwrap();
        };

        // 1. Before a protocol is resolved, neither panel shows "Auto" / "自动" or a switcher.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("sftp-protocol-switch").is_none());
            assert!(
                !texts(window)
                    .iter()
                    .any(|t| matches!(t.text(), "Auto" | "自动"))
            );
            fixture.update(cx, |f, cx| {
                f.workspace = true;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("files-protocol-switch").is_none());
            assert!(
                !texts(window)
                    .iter()
                    .any(|t| matches!(t.text(), "Auto" | "自动"))
            );
        })
        .unwrap();

        // 2. Persisting a resolved SCP protocol writes it to the saved host once (idempotent).
        cx.update_window(handle, |_, window, cx| {
            let shell = fixture.read(cx).shell.clone();
            shell.update(cx, |shell, cx| {
                shell.persist_host_file_transfer_protocol(session, SshFileTransferProtocol::Scp);
                shell
                    .session_drawers
                    .get_mut(&session)
                    .unwrap()
                    .file_transfer_protocol = Some(SshFileTransferProtocol::Scp);
                cx.notify();
            });
            let after_first = vault.get_host(saved_host.meta.id).unwrap();
            assert_eq!(
                after_first.try_ssh_config().unwrap().file_transfer_protocol,
                Some(SshFileTransferProtocol::Scp)
            );
            let rev = after_first.meta.revision;
            shell.update(cx, |shell, _| {
                shell.persist_host_file_transfer_protocol(session, SshFileTransferProtocol::Scp);
            });
            assert_eq!(
                vault.get_host(saved_host.meta.id).unwrap().meta.revision,
                rev,
                "saving an unchanged protocol must not bump vault revision"
            );

            // 3. Left panel header displays "SCP" and lets the user switch to "SFTP".
            fixture.update(cx, |f, cx| {
                f.workspace = false;
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("sftp-protocol-switch").label(), Some("SCP"));
            window.click("sftp-protocol-switch", cx);
        })
        .unwrap();
        select_menu_item(cx, 0);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                fixture.read(cx).shell.read(cx).session_drawers[&session].file_transfer_protocol,
                Some(SshFileTransferProtocol::Sftp)
            );
            assert_eq!(window.find("sftp-protocol-switch").label(), Some("SFTP"));

            // 4. File workspace toolbar displays "SFTP" and switches back to "SCP".
            fixture.update(cx, |f, cx| {
                f.workspace = true;
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("files-protocol-switch").label(), Some("SFTP"));
            window.click("files-protocol-switch", cx);
        })
        .unwrap();
        select_menu_item(cx, 1);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                fixture.read(cx).shell.read(cx).session_drawers[&session].file_transfer_protocol,
                Some(SshFileTransferProtocol::Scp)
            );
            assert_eq!(window.find("files-protocol-switch").label(), Some("SCP"));
        })
        .unwrap();
    }
}
