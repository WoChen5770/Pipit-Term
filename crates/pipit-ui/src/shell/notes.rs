use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{StyledExt, text::TextView};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    NoteFolder, NoteRecord, ResolvedLanguage, SecretText, VaultRecordKind, VaultRecordMeta,
    VaultStatus,
};
use pipit_ui_controls::Button;
use pipit_vault::service::LibraryEntry;
use uuid::Uuid;
use zeroize::Zeroize;

use super::library_ui::{
    self as library, ButtonKind, LibraryMetrics, LibraryPalette, LibraryTree, RowOrder, SortOrder,
};
use super::{ActiveContextMenu, AppShell};
use crate::design_tokens::{SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::ui_kit::{env_badge, surface_card, truncate_text};

struct Draft {
    record: Option<(Uuid, u64)>,
    folder: Option<Uuid>,
    linked_host_ids: HashSet<Uuid>,
    pinned: bool,
    saved: DraftSnapshot,
    updated_at_ms: Option<i64>,
    title: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<EditorState>,
    _events: Vec<Subscription>,
}

#[derive(Clone, PartialEq, Eq)]
struct DraftSnapshot {
    folder: Option<Uuid>,
    linked_host_ids: HashSet<Uuid>,
    pinned: bool,
    title: String,
    tags: String,
    body: String,
}

impl Drop for DraftSnapshot {
    fn drop(&mut self) {
        self.title.zeroize();
        self.tags.zeroize();
        self.body.zeroize();
    }
}

impl Draft {
    fn changed(&self, cx: &App) -> bool {
        self.saved
            != DraftSnapshot {
                folder: self.folder,
                linked_host_ids: self.linked_host_ids.clone(),
                pinned: self.pinned,
                title: self.title.read(cx).value().to_string(),
                tags: self.tags.read(cx).value().to_string(),
                body: self.body.read(cx).value().to_string(),
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssociationScope {
    All,
    General,
    Linked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveState {
    Saved,
    Saving,
    Dirty,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderDialog {
    Create(Option<Uuid>),
    Rename(Uuid),
}

pub(super) struct Notes {
    pub library: bool,
    pub(super) search: Entity<InputState>,
    pub(super) folder_name: Entity<InputState>,
    folder: Option<Uuid>,
    active_folder: Option<Uuid>,
    pinned_only: bool,
    association: AssociationScope,
    tag: Option<String>,
    pub(super) host_search: Entity<InputState>,
    host_selection: Option<HashSet<Uuid>>,
    collapsed: HashSet<Uuid>,
    creating_folder: Option<FolderDialog>,
    preview: Option<Uuid>,
    show_preview: bool,
    split_preview: bool,
    sort_order: SortOrder,
    tag_menu_open: bool,
    drawer_show_all: bool,
    menu_open: bool,
    metadata_modal: bool,
    folder_open: bool,
    previous: Option<Draft>,
    previous_preview: bool,
    previous_split_preview: bool,
    host_linked_mode: bool,
    confirm_delete: Option<(Uuid, u64)>,
    draft: Option<Draft>,
    error: Option<String>,
    save_state: SaveState,
    autosave_generation: u64,
    autosave: Option<Task<()>>,
    _host_query: Subscription,
    _query: Subscription,
    _folder_events: Subscription,
}

impl Notes {
    pub(super) fn draft_id(&self) -> Option<Uuid> {
        self.draft_record().map(|(id, _)| id)
    }
    pub(super) fn draft_record(&self) -> Option<(Uuid, u64)> {
        self.draft.as_ref().and_then(|d| d.record)
    }
    pub fn new(lang: ResolvedLanguage, window: &mut Window, cx: &mut Context<AppShell>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search title, content, or tags…",
                "搜索标题、正文或标签…",
            ))
        });
        let folder_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Folder name", "文件夹名称"))
        });
        let host_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Search host name…", "搜索主机名称…"))
        });
        let host_query = cx.subscribe(&host_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let query = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let folder_events = cx.subscribe_in(
            &folder_name,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && !input.read(cx).is_composing()
                {
                    this.new_notes_folder(window, cx);
                }
            },
        );
        Self {
            library: false,
            search,
            folder_name,
            folder: None,
            active_folder: None,
            pinned_only: false,
            association: AssociationScope::All,
            tag: None,
            host_search,
            host_selection: None,
            collapsed: HashSet::new(),
            creating_folder: None,
            preview: None,
            show_preview: true,
            split_preview: false,
            sort_order: SortOrder::Manual,
            tag_menu_open: false,
            drawer_show_all: false,
            menu_open: false,
            metadata_modal: false,
            folder_open: false,
            previous: None,
            previous_preview: true,
            previous_split_preview: false,
            host_linked_mode: false,
            confirm_delete: None,
            draft: None,
            error: None,
            save_state: SaveState::Saved,
            autosave_generation: 0,
            autosave: None,
            _host_query: host_query,
            _query: query,
            _folder_events: folder_events,
        }
    }
}

impl AppShell {
    pub(super) fn show_notes_library(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        self.files.close();
        self.command_bar.snippet_popover = None;
        if self.active_view == super::ActiveWorkspaceView::Settings {
            self.active_view = super::ActiveWorkspaceView::HostsHome;
        }
        self.active_right_tool = None;
        self.snippets.library = false;
        self.notes.library = true;
        cx.notify();
    }

    pub(super) fn open_notes_library_at(
        &mut self,
        note_id: Option<Uuid>,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        self.show_notes_library(cx);
        if let Some(id) = note_id {
            let target = self
                .vault
                .list_notes()
                .unwrap_or_default()
                .into_iter()
                .find(|note| note.meta.id == id);
            if let Some(note) = target {
                if !self.can_leave_note(cx) {
                    return;
                }
                self.notes.folder = None;
                self.notes.active_folder = None;
                self.notes.pinned_only = false;
                self.notes.association = AssociationScope::All;
                self.notes.tag = None;
                self.notes.tag_menu_open = false;
                self.notes.menu_open = false;
                self.notes.search.update(cx, |input, cx| {
                    if !input.value().is_empty() {
                        input.set_value("", window, cx);
                    }
                });
                self.edit_note(Some(note), window, cx);
                if edit {
                    self.notes.show_preview = false;
                    self.notes.split_preview = false;
                    self.focus_note_editor(window, cx);
                }
                cx.notify();
            }
        }
    }

    fn open_new_note_for_host(
        &mut self,
        host_id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        self.show_notes_library(cx);
        if !self.can_leave_note(cx) {
            return;
        }
        self.notes.previous_preview = self.notes.show_preview;
        self.notes.previous_split_preview = self.notes.split_preview;
        self.notes.previous = self.notes.draft.take();
        self.edit_note(None, window, cx);
        if let Some(host_id) = host_id
            && let Some(draft) = &mut self.notes.draft
        {
            draft.linked_host_ids.insert(host_id);
        }
        self.begin_note_dialog();
        if let Some(draft) = &self.notes.draft {
            window.focus(&draft.title.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn focus_note_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.notes.draft else {
            return;
        };
        if draft.title.read(cx).value().trim().is_empty() {
            window.focus(&draft.title.focus_handle(cx), cx);
        } else {
            window.focus(&draft.body.focus_handle(cx), cx);
        }
    }

    pub(super) fn note_item_action(
        &mut self,
        id: Uuid,
        action: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        let Some(note) = self
            .vault
            .list_notes()
            .unwrap_or_default()
            .into_iter()
            .find(|n| n.meta.id == id)
        else {
            return;
        };
        match action {
            0 => {
                // Edit document
                self.open_notes_library_at(Some(id), true, window, cx);
            }
            1 => {
                // Toggle pin
                let mut record = note;
                let revision = self
                    .notes
                    .draft
                    .as_ref()
                    .and_then(|draft| draft.record)
                    .filter(|(current, _)| *current == id)
                    .map_or(record.meta.revision, |(_, revision)| revision);
                let now_pinned = !is_pinned(&record);
                if now_pinned {
                    record.tags.push("pin".into());
                } else {
                    record.tags.retain(|t| !is_pin_tag(t));
                }
                match self.vault.save_note(record, Some(revision)) {
                    Ok(saved) => {
                        if let Some(draft) = &mut self.notes.draft
                            && draft.record.is_some_and(|(cur, _)| cur == id)
                        {
                            draft.pinned = now_pinned;
                            draft.saved.pinned = now_pinned;
                            draft.record = Some((saved.meta.id, saved.meta.revision));
                            draft.updated_at_ms = Some(saved.meta.updated_at_ms);
                        }
                        self.notes.error = None;
                    }
                    Err(error) => {
                        self.notes.error = Some(format_note_vault_error(self.lang(), &error));
                        if self.notes.draft_id() == Some(id) {
                            self.notes.save_state = SaveState::Failed;
                        }
                    }
                }
                cx.notify();
            }
            2 => {
                // Link hosts
                if self.notes.draft_id() != Some(id) {
                    if !self.can_leave_note(cx) {
                        return;
                    }
                    self.edit_note(Some(note), window, cx);
                }
                if let Some(draft) = &self.notes.draft {
                    self.notes.host_selection = Some(draft.linked_host_ids.clone());
                    self.notes.host_linked_mode = !draft.linked_host_ids.is_empty();
                    self.notes
                        .host_search
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    cx.notify();
                }
            }
            3 => {
                // Duplicate
                if self.notes.draft_id() != Some(id) {
                    if !self.can_leave_note(cx) {
                        return;
                    }
                    self.edit_note(Some(note), window, cx);
                }
                self.duplicate_current_note(window, cx);
            }
            4 => {
                // Export Markdown
                let filename = sanitize_export_filename(&note.title, Some(note.meta.id));
                self.export_markdown(
                    vec![(filename.clone(), note.body_markdown)],
                    false,
                    Some(filename),
                    cx,
                );
            }
            5 => {
                // Delete note
                if self.notes.draft_id() != Some(id) {
                    if !self.can_leave_note(cx) {
                        return;
                    }
                    self.edit_note(Some(note.clone()), window, cx);
                }
                self.notes.confirm_delete = Some((note.meta.id, note.meta.revision));
                self.notes.menu_open = false;
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn save_current_note_shortcut(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.notes.library || self.notes.draft.is_none() {
            return false;
        }
        if self.notes.metadata_modal || self.notes.host_selection.is_some() {
            self.save_host_selection(cx);
            return true;
        }
        self.save_note_now(cx);
        true
    }

    pub(super) fn toggle_note_edit_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.notes.library || self.notes.draft.is_none() || self.notes.metadata_modal {
            return;
        }
        if self.notes.show_preview && !self.notes.split_preview {
            self.notes.show_preview = false;
            self.notes.split_preview = false;
            self.focus_note_editor(window, cx);
        } else if self.can_leave_note(cx) {
            self.notes.show_preview = true;
            self.notes.split_preview = false;
        }
        cx.notify();
    }

    pub(super) fn submit_note_dialog_shortcut(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.notes.creating_folder.is_some() {
            self.new_notes_folder(window, cx);
            return true;
        }
        if self.notes.metadata_modal || self.notes.host_selection.is_some() {
            self.save_host_selection(cx);
            return true;
        }
        false
    }

    pub(super) fn handle_note_escape(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.notes.menu_open || self.notes.tag_menu_open || self.notes.folder_open {
            self.notes.menu_open = false;
            self.notes.tag_menu_open = false;
            self.notes.folder_open = false;
            cx.notify();
            return true;
        }
        false
    }

    fn edit_note(&mut self, note: Option<NoteRecord>, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        self.notes.autosave_generation = self.notes.autosave_generation.wrapping_add(1);
        self.notes.autosave = None;
        self.notes.host_selection = None;
        let title = note
            .as_ref()
            .map_or_else(String::new, |note| note.title.clone());
        let tags = note.as_ref().map_or_else(String::new, |note| {
            note.tags
                .iter()
                .filter(|tag| !is_pin_tag(tag))
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        });
        let body = note
            .as_ref()
            .map_or_else(String::new, |note| note.body_markdown.expose().to_owned());
        let folder = note
            .as_ref()
            .map_or(self.notes.active_folder.or(self.notes.folder), |note| {
                note.folder_id
            });
        let pinned = note.as_ref().is_some_and(is_pinned);
        let linked_host_ids: HashSet<_> = note.as_ref().map_or_else(HashSet::new, |n| {
            n.linked_host_ids.iter().copied().collect()
        });
        let saved = DraftSnapshot {
            folder,
            linked_host_ids: linked_host_ids.clone(),
            pinned,
            title: title.clone(),
            tags: tags.clone(),
            body: body.clone(),
        };
        let lang = self.lang();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Enter a clear note title", "给笔记起一个清晰的标题"))
                .default_value(title)
        });
        let tags = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Separate tags with commas", "用逗号分隔"))
                .default_value(tags)
        });
        let body = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .placeholder(tr(
                    lang,
                    "## Start writing\n\nRecord steps, commands, or lessons worth keeping.",
                    "## 开始记录\n\n写下步骤、命令或值得记住的经验。",
                ))
                .language("markdown")
                .default_value(body)
        });
        let events = vec![
            cx.subscribe_in(&body, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_note_autosave(window, cx);
                }
            }),
            cx.subscribe_in(&title, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_note_autosave(window, cx);
                }
            }),
            cx.subscribe_in(&tags, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_note_autosave(window, cx);
                }
            }),
        ];
        self.notes.show_preview = note.is_some();
        self.notes.split_preview = false;
        self.notes.draft = Some(Draft {
            record: note.as_ref().map(|note| (note.meta.id, note.meta.revision)),
            folder,
            linked_host_ids,
            pinned,
            saved,
            updated_at_ms: note.as_ref().map(|note| note.meta.updated_at_ms),
            title,
            tags,
            body,
            _events: events,
        });
        self.notes.error = None;
        self.notes.save_state = if note.is_some() {
            SaveState::Saved
        } else {
            SaveState::Dirty
        };
        cx.notify();
    }

    fn save_note_draft(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_note_now(cx);
    }

    fn save_note_now(&mut self, cx: &mut Context<Self>) -> bool {
        self.notes.autosave_generation = self.notes.autosave_generation.wrapping_add(1);
        self.notes.autosave = None;
        let Some(draft) = &self.notes.draft else {
            return true;
        };
        if draft.body.read(cx).is_composing()
            || draft.title.read(cx).is_composing()
            || draft.tags.read(cx).is_composing()
        {
            self.notes.save_state = SaveState::Dirty;
            return false;
        }
        let mut meta = VaultRecordMeta::new(Uuid::nil());
        if let Some((id, _)) = draft.record {
            meta.id = id;
        }
        let mut tags: Vec<String> = draft
            .tags
            .read(cx)
            .value()
            .split([',', '，'])
            .map(str::trim)
            .filter(|tag| !tag.is_empty() && !is_pin_tag(tag))
            .map(str::to_owned)
            .collect();
        if draft.pinned {
            tags.push("pin".to_owned());
        }
        let note = NoteRecord {
            meta,
            title: draft.title.read(cx).value().trim().to_owned(),
            folder_id: draft.folder,
            linked_host_ids: draft.linked_host_ids.iter().copied().collect(),
            tags,
            body_markdown: SecretText::new(draft.body.read(cx).value().to_string()),
        };
        let snapshot = DraftSnapshot {
            folder: draft.folder,
            pinned: draft.pinned,
            linked_host_ids: draft.linked_host_ids.clone(),
            title: draft.title.read(cx).value().to_string(),
            tags: draft.tags.read(cx).value().to_string(),
            body: draft.body.read(cx).value().to_string(),
        };
        self.notes.save_state = SaveState::Saving;
        match self.vault.save_note(note, draft.record.map(|(_, rev)| rev)) {
            Ok(saved) => {
                if let Some(draft) = &mut self.notes.draft {
                    draft.record = Some((saved.meta.id, saved.meta.revision));
                    draft.saved = snapshot;
                    draft.updated_at_ms = Some(saved.meta.updated_at_ms);
                }
                self.notes.error = None;
                self.notes.save_state = SaveState::Saved;
            }
            Err(error) => {
                self.notes.error = Some(format_note_vault_error(self.lang(), &error));
                self.notes.save_state = SaveState::Failed;
                cx.notify();
                return false;
            }
        }
        cx.notify();
        true
    }

    fn schedule_note_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notes.metadata_modal
            || self
                .notes
                .draft
                .as_ref()
                .is_some_and(|d| d.record.is_none())
        {
            self.notes.save_state = SaveState::Dirty;
            cx.notify();
            return;
        }
        let title_empty = self
            .notes
            .draft
            .as_ref()
            .is_some_and(|d| d.title.read(cx).value().trim().is_empty());
        if title_empty {
            self.notes.autosave_generation = self.notes.autosave_generation.wrapping_add(1);
            self.notes.autosave = None;
            self.notes.save_state = SaveState::Dirty;
            self.notes.error = Some(
                tr(
                    self.lang(),
                    "Enter a note title before saving.",
                    "请输入笔记标题。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self
            .notes
            .error
            .as_deref()
            .is_some_and(|msg| msg == "Enter a note title before saving." || msg == "请输入笔记标题。")
        {
            self.notes.error = None;
        }
        self.notes.autosave_generation = self.notes.autosave_generation.wrapping_add(1);
        let generation = self.notes.autosave_generation;
        self.notes.save_state = SaveState::Saving;
        self.notes.autosave = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(450))
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.notes.autosave_generation != generation {
                    return;
                }
                if this
                    .notes
                    .draft
                    .as_ref()
                    .is_some_and(|d| !d.title.read(cx).value().trim().is_empty())
                {
                    this.save_note_now(cx);
                } else {
                    this.notes.save_state = SaveState::Dirty;
                    this.notes.error = Some(
                        tr(
                            this.lang(),
                            "Enter a note title before saving.",
                            "请输入笔记标题。",
                        )
                        .into(),
                    );
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn new_notes_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.notes.creating_folder else {
            return;
        };
        let name = self.notes.folder_name.read(cx).value().trim().to_owned();
        let result = match dialog {
            FolderDialog::Create(parent) => self.vault.save_note_folder(&name, parent),
            FolderDialog::Rename(id) => self.vault.rename_note_folder(id, &name),
        };
        match result {
            Ok(saved_folder) => {
                if matches!(dialog, FolderDialog::Create(_)) {
                    let folders = self.vault.list_note_folders().unwrap_or_default();
                    if let Some(parent_id) = saved_folder.parent_id {
                        expand_folder_ancestors(&folders, parent_id, &mut self.notes.collapsed);
                    }
                    self.notes.active_folder = Some(saved_folder.meta.id);
                    self.notes.pinned_only = false;
                    self.notes.association = AssociationScope::All;
                    self.notes.tag = None;
                }
                self.notes.creating_folder = None;
                self.notes
                    .folder_name
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.notes.error = None;
            }
            Err(error) => {
                self.notes.error = Some(format_note_vault_error(self.lang(), &error));
            }
        }
        cx.notify();
    }

    fn can_leave_note(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .notes
            .draft
            .as_ref()
            .is_some_and(|draft| draft.changed(cx))
        {
            self.save_note_now(cx)
        } else {
            true
        }
    }

    pub(super) fn open_note(
        &mut self,
        note: Option<NoteRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        if let Some(note) = &note
            && self
                .notes
                .draft
                .as_ref()
                .and_then(|draft| draft.record.map(|(id, _)| id))
                == Some(note.meta.id)
        {
            return;
        }
        if self.can_leave_note(cx) {
            if note.is_none() {
                self.notes.previous_preview = self.notes.show_preview;
                self.notes.previous_split_preview = self.notes.split_preview;
                self.notes.previous = self.notes.draft.take();
            }
            self.edit_note(note, window, cx);
            if !self.notes.show_preview {
                self.begin_note_dialog();
                window.focus(
                    &self.notes.draft.as_ref().unwrap().title.focus_handle(cx),
                    cx,
                );
            }
        }
    }

    fn select_note_folder(
        &mut self,
        folder: Option<Uuid>,
        pinned_only: bool,
        cx: &mut Context<Self>,
    ) {
        self.notes.tag_menu_open = false;
        if self.notes.folder == folder
            && self.notes.pinned_only == pinned_only
            && self.notes.association == AssociationScope::All
            && self.notes.tag.is_none()
        {
            if folder.is_none() && !pinned_only {
                self.notes.active_folder = None;
            }
            cx.notify();
            return;
        }
        if !self.can_leave_note(cx) {
            return;
        }
        self.notes.folder = folder;
        self.notes.active_folder = folder;
        self.notes.pinned_only = pinned_only;
        self.notes.association = AssociationScope::All;
        self.notes.tag = None;
        self.notes.draft = None;
        self.notes.error = None;
        cx.notify();
    }

    fn select_note_association(
        &mut self,
        association: AssociationScope,
        tag: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.notes.tag_menu_open = false;
        if !self.can_leave_note(cx) {
            return;
        }
        self.notes.folder = None;
        self.notes.pinned_only = false;
        self.notes.association = association;
        self.notes.tag = tag;
        self.notes.draft = None;
        self.notes.error = None;
        cx.notify();
    }

    fn export_note_folder(&mut self, folder_id: Uuid, cx: &mut Context<Self>) {
        let folders = self.vault.list_note_folders().unwrap_or_default();
        let paths = folder_paths(&folders);
        let matching: Vec<_> = self
            .vault
            .list_notes()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| in_folder(n.folder_id, Some(folder_id), &paths))
            .collect();
        if matching.is_empty() {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "No notes in this notebook to export",
                    "当前笔记本中没有可导出的笔记",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let entries = unique_export_filenames(&matching);
        self.export_markdown(entries, true, None, cx);
    }

    pub(crate) fn note_folder_action(
        &mut self,
        folder: Option<Uuid>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match index {
            0 => {
                self.notes.tag_menu_open = false;
                if let Some(id) = folder {
                    self.notes.collapsed.remove(&id);
                }
                self.notes.creating_folder = Some(FolderDialog::Create(folder));
                self.notes
                    .folder_name
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.notes.error = None;
                window.focus(&self.notes.folder_name.focus_handle(cx), cx);
            }
            1 => {
                if let Some(id) = folder
                    && let Some(existing) = self
                        .vault
                        .list_note_folders()
                        .ok()
                        .and_then(|folders| folders.into_iter().find(|f| f.meta.id == id))
                {
                    let current_name = existing.name;
                    self.notes.creating_folder = Some(FolderDialog::Rename(id));
                    self.notes.folder_name.update(cx, |input, cx| {
                        let len = current_name.len();
                        input.set_value(current_name, window, cx);
                        input.set_selected_range(0..len, cx);
                    });
                    self.notes.error = None;
                    window.focus(&self.notes.folder_name.focus_handle(cx), cx);
                }
            }
            2 => {
                if let Some(id) = folder {
                    self.export_note_folder(id, cx);
                }
            }
            3 => {
                if let Some(id) = folder {
                    if self
                        .notes
                        .draft
                        .as_ref()
                        .is_some_and(|draft| draft.folder == Some(id) && draft.changed(cx))
                        && !self.can_leave_note(cx)
                    {
                        return;
                    }
                    let parent = self
                        .vault
                        .list_note_folders()
                        .ok()
                        .and_then(|folders| folders.into_iter().find(|f| f.meta.id == id))
                        .and_then(|f| f.parent_id);
                    match self.vault.delete_note_folder(id) {
                        Ok(()) => {
                            if self.notes.folder == Some(id) {
                                self.notes.folder = parent;
                            }
                            if self.notes.active_folder == Some(id) {
                                self.notes.active_folder = parent;
                            }
                            if self
                                .notes
                                .draft
                                .as_ref()
                                .is_some_and(|draft| draft.folder == Some(id))
                            {
                                self.notes.draft = None;
                            }
                            self.notes.collapsed.remove(&id);
                            self.notes.error = None;
                        }
                        Err(error) => {
                            self.notes.error = Some(format_note_vault_error(self.lang(), &error));
                        }
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn render_notes_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let p = LibraryPalette::current(cx).semantic(cx);
        let status = self.vault.status();
        if status != VaultStatus::Unlocked {
            let uninitialized = status == VaultStatus::Uninitialized;
            return v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_2))
                .child(
                    surface_card(&p)
                        .w_full()
                        .items_center()
                        .gap(px(SPACE_2))
                        .p(px(SPACE_3))
                        .child(
                            v_flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .size(px(48.0))
                                .rounded(p.radius_card())
                                .bg(p.accent_soft)
                                .child(
                                    Icon::new(if uninitialized {
                                        LucideIcon::KeyRound
                                    } else {
                                        LucideIcon::Lock
                                    })
                                    .size(px(20.0))
                                    .text_color(p.accent_ink(p.card.blend(p.accent_soft))),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .text_center()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(p.font_item())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(if uninitialized {
                                            tr(lang, "Set Master Password", "设置主密码")
                                        } else {
                                            tr(lang, "Workspace locked", "工作台已锁定")
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(p.font_caption())
                                        .text_color(p.text_muted)
                                        .child(if uninitialized {
                                            tr(
                                                lang,
                                                "Set a Master Password before viewing or saving notes.",
                                                "设置主密码后才能查看或保存笔记。",
                                            )
                                        } else {
                                            tr(
                                                lang,
                                                "Unlock the workspace to view notes linked to this host.",
                                                "解锁工作台后即可查看与当前主机关联的笔记。",
                                            )
                                        }),
                                ),
                        ),
                )
                .child(
                    Button::new("notes-vault-access")
                        .small()
                        .primary()
                        .label(if uninitialized {
                            tr(lang, "Set Master Password", "设置密码")
                        } else {
                            tr(lang, "Unlock Workspace", "解锁")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_vault_modal(window, cx)
                        })),
                )
                .into_any_element();
        }
        let current_host = self
            .contextual_session()
            .and_then(|id| self.registry.get(id))
            .and_then(|h| h.metadata().destination.and_then(|d| d.host_profile_id));
        let host_scoped = current_host.is_some() && !self.notes.drawer_show_all;
        let all_notes = self.vault.list_notes().unwrap_or_default();
        let mut notes = all_notes.clone();
        if host_scoped && let Some(host) = current_host {
            notes.retain(|note| note.linked_host_ids.contains(&host));
        }
        notes.sort_by(|a, b| {
            is_pinned(b)
                .cmp(&is_pinned(a))
                .then_with(|| b.meta.updated_at_ms.cmp(&a.meta.updated_at_ms))
        });
        let current_note_id = notes
            .iter()
            .find(|note| self.notes.preview == Some(note.meta.id))
            .or_else(|| notes.first())
            .map(|note| note.meta.id);
        let top_bar = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_2))
            .when(current_host.is_some(), |bar| {
                bar.child(
                    h_flex()
                        .gap(px(2.))
                        .p(px(2.))
                        .rounded(p.radius_control())
                        .bg(p.card)
                        .border_1()
                        .border_color(p.border_subtle)
                        .child(
                            library::button(
                                "drawer-scope-host",
                                tr(lang, "Host", "当前主机"),
                                None,
                                if host_scoped {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                },
                                true,
                                LibraryPalette::current(cx),
                                cx,
                            )
                            .px(px(6.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notes.drawer_show_all = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            library::button(
                                "drawer-scope-all",
                                tr(lang, "All", "全部"),
                                None,
                                if !host_scoped {
                                    ButtonKind::Selected
                                } else {
                                    ButtonKind::Ghost
                                },
                                true,
                                LibraryPalette::current(cx),
                                cx,
                            )
                            .px(px(6.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notes.drawer_show_all = true;
                                cx.notify();
                            })),
                        ),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("drawer-new-note")
                    .small()
                    .ghost()
                    .label(tr(lang, "New", "新建笔记"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_new_note_for_host(current_host, window, cx)
                    })),
            )
            .child(
                Button::new("open-notes-library")
                    .small()
                    .outline()
                    .label(tr(lang, "Library", "笔记库"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_notes_library_at(current_note_id, false, window, cx)
                    })),
            );
        let mut body = v_flex().w_full().min_w_0().gap(px(SPACE_2)).child(top_bar);
        if notes.is_empty() {
            let empty_card = v_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .text_center()
                .gap(px(SPACE_2))
                .p(px(SPACE_3))
                .rounded(p.radius_card())
                .bg(p.card)
                .border_1()
                .border_color(p.border_subtle)
                .child(
                    div()
                        .text_size(p.font_caption())
                        .text_color(p.text_muted)
                        .child(if host_scoped {
                            tr(
                                lang,
                                "No notes linked to this host yet.",
                                "当前主机暂无关联笔记。",
                            )
                        } else {
                            tr(lang, "No notes yet.", "还没有笔记。")
                        }),
                )
                .child(
                    h_flex()
                        .gap(px(SPACE_2))
                        .justify_center()
                        .child(
                            Button::new(if host_scoped {
                                "drawer-new-linked-note"
                            } else {
                                "drawer-new-note-empty"
                            })
                            .small()
                            .primary()
                            .label(if host_scoped {
                                tr(lang, "New linked", "新建关联")
                            } else {
                                tr(lang, "New note", "新建笔记")
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_new_note_for_host(current_host, window, cx)
                            })),
                        )
                        .when(host_scoped && !all_notes.is_empty(), |row| {
                            row.child(
                                Button::new("drawer-view-all-notes")
                                    .small()
                                    .outline()
                                    .label(tr(lang, "View all", "查看全部"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.notes.drawer_show_all = true;
                                        cx.notify();
                                    })),
                            )
                        }),
                );
            return body.child(empty_card).into_any_element();
        }
        let current = notes
            .iter()
            .find(|note| self.notes.preview == Some(note.meta.id))
            .unwrap_or(&notes[0]);
        let current_id = current.meta.id;
        let current_title = current.title.clone();
        let current_body = current.body_markdown.expose().to_owned();
        let mut list = v_flex()
            .id("drawer-notes-list")
            .w_full()
            .min_w_0()
            .max_h(px(196.))
            .overflow_y_scroll()
            .gap(px(4.));
        for note in notes.iter().take(50) {
            let id = note.meta.id;
            let selected = current_id == id;
            let pinned = is_pinned(note);
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("drawer-note-{id}")))
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .items_center()
                    .p(px(SPACE_2))
                    .rounded(p.radius_control())
                    .border_1()
                    .border_color(if selected {
                        p.accent_line
                    } else {
                        transparent_black()
                    })
                    .cursor_pointer()
                    .bg(if selected { p.accent_soft } else { p.card })
                    .text_color(if selected {
                        p.accent
                    } else {
                        p.text_primary
                    })
                    .when(selected, |row| row.font_weight(FontWeight::SEMIBOLD))
                    .hover(move |style| if selected { style } else { style.bg(p.hover) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.notes.preview = Some(id);
                        cx.notify();
                    }))
                    .when(pinned, |row| {
                        row.child(library::icon("pin", 12., p.warning_fg))
                    })
                    .child(truncate_text(note.title.clone()))
                    .test_support(),
            );
        }
        let preview_header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_2))
            .pb(px(SPACE_2))
            .mb(px(SPACE_2))
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(p.font_item())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(current_title),
            )
            .child(
                library::button(
                    "drawer-open-edit",
                    tr(lang, "Edit", "打开编辑"),
                    Some("edit"),
                    ButtonKind::Ghost,
                    true,
                    LibraryPalette::current(cx),
                    cx,
                )
                .px(px(6.))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_notes_library_at(Some(current_id), true, window, cx)
                })),
            );
        body = body.child(list.smooth_y_scroll("drawer-notes-list"));
        body.child(
            v_flex()
                .w_full()
                .min_w_0()
                .p(px(SPACE_3))
                .rounded(p.radius_card())
                .bg(p.card)
                .border_1()
                .border_color(p.border_subtle)
                .child(preview_header)
                .child(if current_body.trim().is_empty() {
                    div()
                        .text_size(p.font_caption())
                        .text_color(p.text_muted)
                        .child(tr(lang, "Empty note", "暂无正文内容"))
                        .into_any_element()
                } else {
                    self.render_note_markdown(
                        "drawer-note-preview",
                        Some(current_id),
                        &current_body,
                        cx,
                    )
                }),
        )
        .into_any_element()
    }

    pub(super) fn finish_note_drop(
        &mut self,
        source: LibraryEntry,
        parent: Option<Uuid>,
        saved: Option<VaultRecordMeta>,
    ) {
        if source.kind == VaultRecordKind::Note {
            self.notes.sort_order = SortOrder::Manual;
            if let Some(folder) = parent {
                self.notes.collapsed.remove(&folder);
            }
        }
        if let Some(meta) = saved {
            for draft in [&mut self.notes.draft, &mut self.notes.previous]
                .into_iter()
                .flatten()
            {
                if draft.record == Some((source.id, source.revision)) {
                    draft.record = Some((meta.id, meta.revision));
                    draft.updated_at_ms = Some(meta.updated_at_ms);
                    draft.folder = parent;
                    draft.saved.folder = parent;
                }
            }
        }
    }

    fn note_folder_row(
        &self,
        folders: &[NoteFolder],
        folder: &NoteFolder,
        count: usize,
        expandable: bool,
        tree: &LibraryTree,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = LibraryPalette::current(cx);
        let target = folder.meta.id;
        let selected = self.notes.active_folder == Some(target);
        let collapsed = self.notes.collapsed.contains(&target);
        let label = folder.name.clone();
        h_flex()
            .id(SharedString::from(format!("note-folder-{target}")))
            .relative()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .h(p.style.sidebar_row_h())
            .pl(px(0.))
            .pr(px(8.))
            .gap(px(8.))
            .items_center()
            .rounded(p.style.radius_control())
            .text_size(p.style.font_item())
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if selected { p.accent } else { p.text2 })
            .bg(if selected {
                p.soft.opacity(0.65)
            } else {
                transparent_black()
            })
            .hover(move |s| {
                if selected {
                    s.bg(p.soft)
                } else {
                    s.bg(p.raised)
                }
            })
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.active_context_menu = Some(ActiveContextMenu::NoteFolder {
                        folder_id: Some(target),
                        position: event.position,
                    });
                    this.context_menu_selected = 0;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.notes.active_folder = Some(target);
                if expandable && !this.notes.collapsed.remove(&target) {
                    this.notes.collapsed.insert(target);
                }
                cx.notify();
            }))
            .child(library::folder_guides(
                target,
                folders.iter().map(|f| (f.meta.id, f.parent_id)),
                p,
            ))
            .child(
                div()
                    .id(SharedString::from(format!("note-folder-slot-{target}")))
                    .size(px(22.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(p.style.radius_control())
                    .when(expandable, |slot| {
                        slot.cursor_pointer()
                            .hover(move |slot| slot.bg(p.hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.notes.active_folder = Some(target);
                                if !this.notes.collapsed.remove(&target) {
                                    this.notes.collapsed.insert(target);
                                }
                                cx.notify();
                            }))
                            .child(
                                Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .xsmall(),
                            )
                    })
                    .test_support(),
            )
            .child(
                library::folder_icon(&label, expandable && !collapsed, selected, p)
                    .id(SharedString::from(format!("note-folder-icon-{target}")))
                    .test_support(),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(library::mono())
                    .text_size(p.style.font_micro())
                    .text_color(if selected {
                        p.accent.opacity(0.85)
                    } else {
                        p.dim
                    })
                    .child(count.to_string()),
            )
            .map(|row| {
                tree.folders
                    .bind(row, &folder.meta, folder.parent_id, folder.name.clone(), cx)
            })
            .test_support()
            .into_any_element()
    }

    fn note_item_row(
        &self,
        note: &NoteRecord,
        folder_names: &HashMap<Uuid, String>,
        tree_depth: usize,
        tree: Option<&LibraryTree>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = LibraryPalette::current(cx);
        let id = note.meta.id;
        let selected = self
            .notes
            .draft
            .as_ref()
            .and_then(|d| d.record)
            .is_some_and(|(current, _)| current == id);
        let pinned = is_pinned(note);
        let record = note.clone();
        let star = library::item_toggle(
            SharedString::from(format!("note-pin-{id}")),
            "pin",
            tr(
                lang,
                if pinned { "Unpin" } else { "Pin" },
                if pinned { "取消置顶" } else { "置顶" },
            ),
            pinned,
            selected,
            palette,
            cx.listener(move |this, _, _, cx| {
                let mut record = record.clone();
                let revision = record.meta.revision;
                if pinned {
                    record.tags.retain(|t| !is_pin_tag(t));
                } else {
                    record.tags.push("pin".into());
                }
                if let Err(error) = this.vault.save_note(record, Some(revision)) {
                    this.notes.error = Some(format_note_vault_error(this.lang(), &error));
                }
                cx.stop_propagation();
                cx.notify();
            }),
        );
        let (summary, is_placeholder) = note_card_summary(note.body_markdown.expose(), lang);
        let folder_badge = if tree.is_none() {
            note.folder_id
                .and_then(|fid| folder_names.get(&fid).cloned())
        } else {
            None
        };
        let host_count = note.linked_host_ids.len();
        let open = note.clone();
        let content = v_flex()
            .flex_1()
            .min_w_0()
            .py(px(7.))
            .pr(px(10.))
            .pl(px(if tree_depth > 0 { 4. } else { 10. }))
            .gap(px(4.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .min_w_0()
                    .child(library::icon(
                        "note",
                        13.,
                        if selected {
                            palette.accent
                        } else {
                            palette.muted
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.style.font_item())
                            .line_height(palette.style.line_height(17.))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(palette.text)
                            .child(note.title.clone()),
                    )
                    .when(host_count > 0, |row| {
                        row.child(
                            library::badge(
                                if lang.is_zh() {
                                    format!("{host_count} 主机")
                                } else {
                                    format!("{host_count}")
                                },
                                "mint",
                                palette,
                            )
                            .flex_shrink_0()
                            .px(px(5.))
                            .py(px(0.)),
                        )
                    })
                    .child(star),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .min_w_0()
                    .pl(px(19.))
                    .text_size(palette.style.font_micro())
                    .line_height(palette.style.line_height(15.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(library::mono())
                            .text_color(palette.dim)
                            .child(library::timestamp(note.meta.updated_at_ms)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if is_placeholder {
                                palette.dim
                            } else {
                                palette.muted
                            })
                            .child(summary),
                    )
                    .when_some(folder_badge, |row, label| {
                        row.child(
                            library::badge(label, "", palette)
                                .flex_shrink_0()
                                .max_w(px(76.))
                                .truncate()
                                .px(px(5.))
                                .py(px(0.)),
                        )
                    }),
            );
        h_flex()
            .id(SharedString::from(format!("edit-saved-note-{id}")))
            .group("library-item")
            .relative()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .my(px(1.))
            .items_stretch()
            .rounded(palette.style.radius_control())
            .border_1()
            .border_color(if selected {
                palette.accent_line
            } else {
                transparent_black()
            })
            .bg(if selected {
                palette.soft
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .hover(move |s| if selected { s } else { s.bg(palette.hover) })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.active_context_menu = Some(ActiveContextMenu::NoteItem {
                        note_id: id,
                        pinned,
                        position: event.position,
                    });
                    this.context_menu_selected = 0;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.notes.menu_open = false;
                this.open_note(Some(open.clone()), window, cx);
            }))
            .when(tree_depth > 0, |row| {
                row.child(library::item_guides(tree_depth, palette))
            })
            .child(content)
            .when_some(tree, |row, tree| {
                tree.items
                    .bind(row, &note.meta, note.folder_id, note.title.clone(), cx)
            })
            .test_support()
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_note_tree_branch(
        &self,
        parent: Option<Uuid>,
        depth: usize,
        folders: &[NoteFolder],
        paths: &[(Uuid, Vec<(Uuid, String)>)],
        folder_names: &HashMap<Uuid, String>,
        all: &[NoteRecord],
        sorted: &[NoteRecord],
        tree: &LibraryTree,
        seen: &mut HashSet<Uuid>,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        for folder in folders.iter().filter(|f| f.parent_id == parent) {
            if !seen.insert(folder.meta.id) {
                continue;
            }
            let fid = folder.meta.id;
            let count = all
                .iter()
                .filter(|n| in_folder(n.folder_id, Some(fid), paths))
                .count();
            let has_children = folders.iter().any(|f| f.parent_id == Some(fid));
            let direct_items: Vec<&NoteRecord> =
                sorted.iter().filter(|n| n.folder_id == Some(fid)).collect();
            let expandable = has_children || !direct_items.is_empty();
            out.push(self.note_folder_row(folders, folder, count, expandable, tree, cx));
            if expandable && !self.notes.collapsed.contains(&fid) {
                self.render_note_tree_branch(
                    Some(fid),
                    depth + 1,
                    folders,
                    paths,
                    folder_names,
                    all,
                    sorted,
                    tree,
                    seen,
                    out,
                    cx,
                );
                for note in direct_items {
                    out.push(self.note_item_row(note, folder_names, depth + 1, Some(tree), cx));
                }
            }
        }
    }

    pub(super) fn render_notes_library(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = LibraryPalette::current(cx);
        let metrics = LibraryMetrics::new(f32::from(window.viewport_size().width));
        let mut folders = self.vault.list_note_folders().unwrap_or_default();
        folders.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        let paths = folder_paths(&folders);
        let all = self.vault.list_notes().unwrap_or_default();
        let query = self.notes.search.read(cx).value().trim().to_lowercase();
        let mut notes: Vec<_> = all
            .iter()
            .filter(|note| {
                (if self.notes.pinned_only {
                    is_pinned(note)
                } else {
                    in_folder(note.folder_id, self.notes.folder, &paths)
                }) && match self.notes.association {
                    AssociationScope::All => true,
                    AssociationScope::General => note.linked_host_ids.is_empty(),
                    AssociationScope::Linked => !note.linked_host_ids.is_empty(),
                } && self
                    .notes
                    .tag
                    .as_ref()
                    .is_none_or(|tag| note.tags.contains(tag))
                    && matches_note_query(note, &query)
            })
            .cloned()
            .collect();

        let item_order = self
            .vault
            .library_order(VaultRecordKind::Note)
            .unwrap_or_default();
        let sort = self.notes.sort_order.effective(&item_order);
        notes.sort_by(|a, b| {
            is_pinned(b).cmp(&is_pinned(a)).then_with(|| {
                if sort == SortOrder::Title {
                    a.title.to_lowercase().cmp(&b.title.to_lowercase())
                } else {
                    b.meta.updated_at_ms.cmp(&a.meta.updated_at_ms)
                }
            })
        });

        let has_manual = !item_order.ids.is_empty();
        let folder_order = self
            .vault
            .library_order(VaultRecordKind::NoteFolder)
            .unwrap_or_default();
        let tree = LibraryTree {
            folders: RowOrder::new(
                &self.vault,
                VaultRecordKind::NoteFolder,
                &mut folders,
                |folder| folder.meta.id,
                &folder_order,
                true,
            ),
            items: RowOrder::new(
                &self.vault,
                VaultRecordKind::Note,
                &mut notes,
                |item| item.meta.id,
                &item_order,
                sort == SortOrder::Manual,
            ),
        };

        if !self.notes.metadata_modal {
            let refresh = self
                .notes
                .draft
                .as_ref()
                .filter(|d| !d.changed(cx))
                .and_then(|d| d.record)
                .and_then(|(id, revision)| {
                    all.iter()
                        .find(|note| note.meta.id == id && note.meta.revision != revision)
                })
                .cloned();
            if let Some(note) = refresh {
                self.edit_note(Some(note), window, cx);
            }

            if self.notes.draft.as_ref().is_some_and(|draft| {
                !draft.changed(cx)
                    && draft
                        .record
                        .is_some_and(|(id, _)| !notes.iter().any(|note| note.meta.id == id))
            }) {
                self.notes.draft = None;
            }
            if self.notes.draft.is_none()
                && let Some(first) = notes.first()
            {
                self.edit_note(Some(first.clone()), window, cx);
            }
        }
        let create = |id, small, cx: &mut Context<Self>| {
            library::button(
                id,
                tr(lang, "New note", "新建笔记"),
                Some("plus"),
                ButtonKind::Primary,
                small,
                palette,
                cx,
            )
            .when(small, |btn| btn.px(px(8.)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.notes.tag_menu_open = false;
                this.open_note(None, window, cx);
            }))
        };
        let sorted_tags = sorted_note_tags(&all);
        let has_query = !query.is_empty();
        let is_all_view = self.notes.folder.is_none()
            && !self.notes.pinned_only
            && self.notes.association == AssociationScope::All
            && self.notes.tag.is_none();
        let is_tree_mode = !has_query && is_all_view;
        let has_filters = has_query || !is_all_view;
        let folder_names: HashMap<Uuid, String> = folders
            .iter()
            .map(|f| (f.meta.id, f.name.clone()))
            .collect();
        let pane_actions = h_flex()
            .flex_shrink_0()
            .gap(px(2.))
            .items_center()
            .child(
                library::icon_button(
                    "note-add-folder",
                    "folder-plus",
                    tr(lang, "New notebook", "新建笔记本"),
                    false,
                    palette,
                    cx,
                )
                .tooltip(tr(lang, "New notebook", "新建笔记本"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.note_folder_action(this.notes.active_folder, 0, window, cx)
                })),
            )
            .child(create("new-note", true, cx).ml(px(2.)));
        let pane_header = library::pane_header(
            "note-pane-header",
            tr(lang, "Notes library", "笔记库"),
            all.len(),
            pane_actions.into_any_element(),
            palette,
        );
        let tag_button_label = self
            .notes
            .tag
            .as_deref()
            .map_or_else(|| tr(lang, "Tags", "标签").to_owned(), |t| format!("#{t}"));
        let mut tag_switcher = h_flex().relative().flex_shrink_0().child(
            library::filter_chip(
                "note-tag-filter",
                tag_button_label,
                Some("down"),
                self.notes.tag.is_some() || self.notes.tag_menu_open,
                palette,
                cx,
            )
            .max_w(px(116.))
            .tooltip(tr(lang, "Filter by tag", "按标签筛选"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.notes.tag_menu_open = !this.notes.tag_menu_open;
                cx.notify();
            })),
        );
        if self.notes.tag_menu_open {
            let mut menu = v_flex()
                .id("note-tag-menu")
                .w(px(196.))
                .max_h(px(260.))
                .overflow_y_scroll()
                .gap(px(2.));
            menu = menu.child(
                library::button(
                    "note-tag-all",
                    tr(lang, "All tags", "全部标签"),
                    None,
                    if self.notes.tag.is_none() {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Ghost
                    },
                    true,
                    palette,
                    cx,
                )
                .w_full()
                .justify_between()
                .child(
                    div()
                        .font_family(library::mono())
                        .text_size(palette.style.font_micro())
                        .text_color(palette.dim)
                        .child(all.len().to_string()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.select_note_folder(None, false, cx);
                })),
            );
            if !sorted_tags.is_empty() {
                menu = menu.child(div().my(px(2.)).w_full().h(px(1.)).bg(palette.line));
                for (index, (tag, count)) in sorted_tags.iter().enumerate() {
                    let tag_value = tag.clone();
                    let active = self.notes.tag.as_ref() == Some(tag);
                    menu = menu.child(
                        library::button(
                            SharedString::from(format!("note-tag-choice-{index}")),
                            format!("#{tag}"),
                            None,
                            if active {
                                ButtonKind::Selected
                            } else {
                                ButtonKind::Ghost
                            },
                            true,
                            palette,
                            cx,
                        )
                        .w_full()
                        .justify_between()
                        .child(
                            div()
                                .font_family(library::mono())
                                .text_size(palette.style.font_micro())
                                .text_color(palette.dim)
                                .child(count.to_string()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let next = if this.notes.tag.as_ref() == Some(&tag_value) {
                                None
                            } else {
                                Some(tag_value.clone())
                            };
                            this.select_note_association(AssociationScope::All, next, cx);
                        })),
                    );
                }
            } else {
                menu = menu.child(
                    div()
                        .px(px(8.))
                        .py(px(10.))
                        .text_size(palette.style.font_micro())
                        .text_color(palette.dim)
                        .child(tr(lang, "No tags yet", "暂无标签")),
                );
            }
            tag_switcher = tag_switcher.child(deferred(
                div()
                    .absolute()
                    .right_0()
                    .top(px(28.))
                    .p(px(4.))
                    .rounded(palette.style.radius_control())
                    .bg(palette.popover)
                    .border_1()
                    .border_color(palette.line2)
                    .shadow_lg()
                    .occlude()
                    .child(menu.smooth_y_scroll("note-tag-menu")),
            ));
        }
        let filter_row = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .mt(px(8.))
            .child(
                library::filter_chip(
                    "note-notebook-root",
                    tr(lang, "All", "全部"),
                    None,
                    is_all_view,
                    palette,
                    cx,
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.active_context_menu = Some(ActiveContextMenu::NoteFolder {
                            folder_id: None,
                            position: event.position,
                        });
                        this.context_menu_selected = 0;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.select_note_folder(None, false, cx);
                })),
            )
            .child(
                library::filter_chip(
                    "note-pinned",
                    tr(lang, "Pinned", "置顶"),
                    None,
                    self.notes.pinned_only,
                    palette,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.select_note_folder(None, true, cx);
                })),
            )
            .child(
                library::filter_chip(
                    "note-linked",
                    tr(lang, "Linked", "已关联"),
                    None,
                    self.notes.association == AssociationScope::Linked,
                    palette,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.select_note_association(AssociationScope::Linked, None, cx);
                })),
            )
            .child(
                library::filter_chip(
                    "note-general",
                    tr(lang, "Unlinked", "未关联"),
                    None,
                    self.notes.association == AssociationScope::General,
                    palette,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.select_note_association(AssociationScope::General, None, cx);
                })),
            )
            .child(div().flex_1())
            .child(tag_switcher);
        let active_folder_for_export = self.notes.active_folder.filter(|_| !self.notes.pinned_only);
        let list_head = v_flex()
            .flex_shrink_0()
            .px(px(12.))
            .pb(px(8.))
            .child(library::search_box(
                "note-search-clear",
                &self.notes.search,
                has_query,
                tr(lang, "Clear search", "清空搜索"),
                if cfg!(target_os = "macos") {
                    "⌘K"
                } else {
                    "Ctrl+K"
                },
                palette,
                cx.listener(|this, _, window, cx| {
                    this.notes
                        .search
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    cx.notify();
                }),
            ))
            .child(filter_row)
            .child(
                h_flex()
                    .mt(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .text_size(palette.style.font_micro())
                    .line_height(palette.style.line_height(16.))
                    .text_color(palette.dim)
                    .child(if is_tree_mode {
                        format!("{} {}", all.len(), tr(lang, "items", "项"))
                    } else if lang.is_zh() {
                        format!("匹配 {} 项", notes.len())
                    } else {
                        format!("{} matches", notes.len())
                    })
                    .child(div().flex_1())
                    .when_some(active_folder_for_export, |row, fid| {
                        row.child(
                            library::icon_button(
                                "export-note-folder",
                                "export",
                                tr(lang, "Export notebook", "导出当前笔记本"),
                                false,
                                palette,
                                cx,
                            )
                            .size(px(22.))
                            .tooltip(tr(lang, "Export notebook", "导出当前笔记本"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.export_note_folder(fid, cx)
                            })),
                        )
                    })
                    .child(
                        library::button(
                            "note-sort",
                            sort.label(lang),
                            Some("sort"),
                            ButtonKind::Ghost,
                            true,
                            palette,
                            cx,
                        )
                        .h(px(22.))
                        .min_h(px(22.))
                        .max_h(px(22.))
                        .px(px(6.))
                        .text_size(palette.style.font_micro())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.notes.sort_order = sort.next(false, has_manual);
                            cx.notify();
                        })),
                    ),
            );
        let mut rows = v_flex()
            .id("note-library-list-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(8.))
            .pb(px(10.));
        if is_tree_mode {
            let mut tree_elements = Vec::new();
            let mut seen_folders = HashSet::new();
            self.render_note_tree_branch(
                None,
                0,
                &folders,
                &paths,
                &folder_names,
                &all,
                &notes,
                &tree,
                &mut seen_folders,
                &mut tree_elements,
                cx,
            );
            for el in tree_elements {
                rows = rows.child(el);
            }
            let reachable_folders = library::reachable_folder_ids(
                folders
                    .iter()
                    .map(|folder| (folder.meta.id, folder.parent_id)),
            );
            let unfiled: Vec<&NoteRecord> = notes
                .iter()
                .filter(|note| {
                    note.folder_id
                        .is_none_or(|id| !reachable_folders.contains(&id))
                })
                .collect();
            if !folders.is_empty() && (!unfiled.is_empty() || cx.has_active_drag()) {
                let label = library::tree_section_label(
                    tr(lang, "Unfiled", "未归类"),
                    unfiled.len(),
                    palette,
                );
                rows = rows.child(tree.items.unfiled(label, cx).test_support());
            }
            for note in unfiled {
                rows = rows.child(self.note_item_row(note, &folder_names, 0, Some(&tree), cx));
            }
            if all.is_empty() && folders.is_empty() {
                rows = rows.child(
                    v_flex()
                        .py(px(56.))
                        .px(px(16.))
                        .gap(px(10.))
                        .items_center()
                        .text_center()
                        .text_size(palette.style.font_body())
                        .text_color(palette.muted)
                        .child(library::icon("note", 28., palette.dim))
                        .child(tr(lang, "No notes yet", "还没有笔记"))
                        .child(
                            div()
                                .text_size(palette.style.font_caption())
                                .text_color(palette.dim)
                                .child(tr(
                                    lang,
                                    "Click New note above to start your first document.",
                                    "点击上方“新建笔记”，开始记录第一份文档。",
                                )),
                        ),
                );
            }
        } else {
            for note in &notes {
                rows = rows.child(self.note_item_row(note, &folder_names, 0, None, cx));
            }
            if notes.is_empty() {
                let library_empty = all.is_empty();
                rows = rows.child(
                    v_flex()
                        .py(px(56.))
                        .px(px(16.))
                        .gap(px(10.))
                        .items_center()
                        .text_center()
                        .text_size(palette.style.font_body())
                        .text_color(palette.muted)
                        .child(library::icon(
                            if library_empty { "note" } else { "search" },
                            28.,
                            palette.dim,
                        ))
                        .child(if library_empty {
                            tr(lang, "No notes yet", "还没有笔记")
                        } else {
                            tr(lang, "No notes found", "没有找到笔记")
                        })
                        .child(
                            div()
                                .text_size(palette.style.font_caption())
                                .text_color(palette.dim)
                                .child(if library_empty {
                                    tr(
                                        lang,
                                        "Click New note above to start your first document.",
                                        "点击上方“新建笔记”，开始记录第一份文档。",
                                    )
                                } else {
                                    tr(
                                        lang,
                                        "Try another keyword or filter",
                                        "试试其他关键词或筛选条件",
                                    )
                                }),
                        )
                        .when(!library_empty && has_filters, |empty| {
                            empty.child(
                                library::button(
                                    "note-clear-filters",
                                    tr(lang, "Clear filters", "清除筛选"),
                                    Some("x"),
                                    ButtonKind::Normal,
                                    true,
                                    palette,
                                    cx,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.notes
                                        .search
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    this.notes.folder = None;
                                    this.notes.active_folder = None;
                                    this.notes.pinned_only = false;
                                    this.notes.association = AssociationScope::All;
                                    this.notes.tag = None;
                                    this.notes.tag_menu_open = false;
                                    cx.notify();
                                })),
                            )
                        }),
                );
            }
        }
        let list = v_flex()
            .id("note-library-list")
            .w(px(metrics.list))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .bg(palette.side)
            .border_r_1()
            .border_color(palette.line)
            .child(pane_header)
            .child(list_head)
            .child(library::tree_scroll(
                rows,
                "note-library-list-scroll",
                window,
                cx,
            ))
            .test_support();
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
        let detail_progress = crate::motion::enter_progress(
            "note-detail-motion",
            (self.notes.draft_id(), self.notes.show_preview),
            reduced,
            window,
            cx,
        );
        let viewport_width = f32::from(window.viewport_size().width);
        let detail = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .flex()
            .top(crate::motion::surface_offset(detail_progress))
            .opacity(detail_progress)
            .child(self.render_note_document(&folders, metrics, viewport_width, all.is_empty(), cx));
        h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .bg(palette.bg)
            .text_color(palette.text)
            .text_size(palette.style.font_body())
            .line_height(palette.style.line_height(20.))
            .child(list)
            .child(detail)
            .when(self.notes.tag_menu_open, |root| {
                root.child(div().absolute().inset_0().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.notes.tag_menu_open = false;
                        cx.notify();
                    }),
                ))
            })
            .into_any_element()
    }

    fn export_current_note(&self, cx: &mut Context<Self>) {
        if let Some(draft) = &self.notes.draft {
            let filename = sanitize_export_filename(
                &draft.title.read(cx).value(),
                draft.record.map(|(id, _)| id),
            );
            self.export_markdown(
                vec![(
                    filename.clone(),
                    SecretText::new(draft.body.read(cx).value().to_string()),
                )],
                false,
                Some(filename),
                cx,
            );
        }
    }

    fn render_note_document(
        &self,
        folders: &[NoteFolder],
        metrics: LibraryMetrics,
        viewport_width: f32,
        library_empty: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let mut detail = v_flex()
            .id("note-library-editor")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .text_color(p.text);
        let Some(draft) = (if self.notes.metadata_modal {
            self.notes
                .previous
                .as_ref()
                .or_else(|| self.notes.draft.as_ref().filter(|d| d.record.is_some()))
        } else {
            self.notes.draft.as_ref()
        }) else {
            return detail
                .child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .px(px(24.))
                        .text_center()
                        .text_size(p.style.font_body())
                        .text_color(p.muted)
                        .child(library::icon("note", 28., p.dim))
                        .child(if library_empty {
                            tr(lang, "Create your first note", "创建你的第一篇笔记")
                        } else {
                            tr(
                                lang,
                                "Choose a note to get started",
                                "选择一篇笔记开始查看",
                            )
                        })
                        .when(library_empty, |empty| {
                            empty
                                .child(
                                    div()
                                        .max_w(px(320.))
                                        .text_size(p.style.font_caption())
                                        .text_color(p.dim)
                                        .child(tr(
                                            lang,
                                            "Capture runbooks, troubleshooting commands, and host-specific docs with Markdown.",
                                            "使用 Markdown 记录运维手册、排障命令和主机专属文档。",
                                        )),
                                )
                                .child(
                                    library::button(
                                        "note-empty-create",
                                        tr(lang, "New note", "新建笔记"),
                                        Some("plus"),
                                        ButtonKind::Primary,
                                        false,
                                        p,
                                        cx,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_note(None, window, cx)
                                    })),
                                )
                        }),
                )
                .test_support()
                .into_any_element();
        };
        let folder = folders
            .iter()
            .find(|f| Some(f.meta.id) == draft.folder)
            .map(|f| f.name.clone())
            .unwrap_or_else(|| tr(lang, "All notes", "全部笔记").into());
        let detail_width = viewport_width - metrics.list;
        let split =
            self.notes.split_preview && !self.notes.metadata_modal && detail_width >= 620.;
        let preview =
            (self.notes.show_preview && !self.notes.split_preview) || self.notes.metadata_modal;
        let mut toolbar = h_flex()
            .h(px(49.))
            .flex_shrink_0()
            .px(px(if metrics.compact { 15. } else { 23. }))
            .gap(px(8.))
            .items_center()
            .child(
                library::crumb(
                    &[
                        folder.clone(),
                        if preview {
                            tr(lang, "Document", "文档")
                        } else if split {
                            tr(lang, "Split view", "分屏编辑")
                        } else {
                            tr(lang, "Edit document", "编辑文档")
                        }
                        .into(),
                    ],
                    p,
                )
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(p.style.font_caption()),
            );
        let read_id = if preview {
            "note-read-active"
        } else {
            "note-toggle-preview"
        };
        let edit_id = if preview {
            "note-toggle-preview"
        } else {
            "note-edit-active"
        };
        let mut modes = h_flex()
            .gap(px(2.))
            .p(px(2.))
            .bg(p.raised)
            .rounded(p.style.radius_control())
            .child(
                library::button(
                    read_id,
                    tr(lang, "Read", "阅读"),
                    Some("eye"),
                    if preview {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Ghost
                    },
                    true,
                    p,
                    cx,
                )
                .px(px(10.))
                .text_size(p.style.font_caption())
                .rounded(p.style.radius_control_inner())
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.can_leave_note(cx) {
                        this.notes.show_preview = true;
                        this.notes.split_preview = false;
                        cx.notify();
                    }
                })),
            );
        if viewport_width >= 1080. {
            modes = modes.child(
                library::button(
                    "note-split-preview",
                    tr(lang, "Split", "分屏"),
                    Some("split"),
                    if split {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Ghost
                    },
                    true,
                    p,
                    cx,
                )
                .px(px(10.))
                .text_size(p.style.font_caption())
                .rounded(p.style.radius_control_inner())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.notes.show_preview = false;
                    this.notes.split_preview = true;
                    this.focus_note_editor(window, cx);
                    cx.notify();
                })),
            );
        }
        let modes = modes.child(
            library::button(
                edit_id,
                tr(lang, "Edit", "编辑"),
                Some("edit"),
                if !preview && !split {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Ghost
                },
                true,
                p,
                cx,
            )
            .px(px(10.))
            .text_size(p.style.font_caption())
            .rounded(p.style.radius_control_inner())
            .on_click(cx.listener(|this, _, window, cx| {
                this.notes.show_preview = false;
                this.notes.split_preview = false;
                this.focus_note_editor(window, cx);
                cx.notify();
            })),
        );
        toolbar = toolbar
            .child(modes)
            .child(
                library::icon_button(
                    "export-note",
                    "export",
                    tr(lang, "Export Markdown", "导出 Markdown"),
                    false,
                    p,
                    cx,
                )
                .tooltip(tr(lang, "Export Markdown", "导出 Markdown"))
                .on_click(cx.listener(|this, _, _, cx| this.export_current_note(cx))),
            )
            .child(
                library::icon_button(
                    "note-more",
                    "more",
                    tr(lang, "More actions", "更多操作"),
                    false,
                    p,
                    cx,
                )
                .tooltip(tr(lang, "More actions", "更多操作"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.notes.menu_open = !this.notes.menu_open;
                    cx.notify();
                })),
            );
        detail = detail.child(toolbar);
        if let Some(error) = &self.notes.error {
            detail = detail.child(
                div()
                    .px(px(24.))
                    .py(px(8.))
                    .text_size(p.style.font_caption())
                    .text_color(p.red)
                    .bg(p.red.opacity(0.1))
                    .child(error.clone()),
            );
        }
        let title = draft.title.read(cx).value().to_string();
        let body = draft.body.read(cx).value().to_string();
        let chars = body.chars().filter(|c| !c.is_whitespace()).count();
        if preview {
            let pinned = draft.pinned;
            let mut scroll = v_flex()
                .id("note-document-scroll")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .pt(px(metrics.note_y))
                .px(px(metrics.note_x))
                .pb(px(32.));
            scroll = scroll.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(16.))
                    .mb(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(p.style.font_page_title())
                            .line_height(p.style.line_height(32.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(title),
                    )
                    .child(
                        library::icon_button(
                            "note-toggle-pin",
                            "pin",
                            tr(
                                lang,
                                if pinned { "Unpin note" } else { "Pin note" },
                                if pinned {
                                    "取消置顶"
                                } else {
                                    "置顶笔记"
                                },
                            ),
                            pinned,
                            p,
                            cx,
                        )
                        .tooltip(tr(
                            lang,
                            if pinned { "Unpin note" } else { "Pin note" },
                            if pinned {
                                "取消置顶"
                            } else {
                                "置顶笔记"
                            },
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(draft) = &mut this.notes.draft {
                                draft.pinned = !draft.pinned;
                            }
                            this.save_note_now(cx);
                        })),
                    ),
            );
            let mut tags = h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(8.))
                .items_center()
                .mb(px(16.));
            let mut has_tags = false;
            for (tag_index, tag) in draft
                .tags
                .read(cx)
                .value()
                .split([',', '，'])
                .map(str::trim)
                .filter(|t| !t.is_empty() && !is_pin_tag(t))
                .enumerate()
            {
                has_tags = true;
                let tag_owned = tag.to_owned();
                tags = tags.child(
                    library::badge(format!("#{tag}"), "", p)
                        .id(("note-read-tag", tag_index))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_note_association(
                                AssociationScope::All,
                                Some(tag_owned.clone()),
                                cx,
                            )
                        })),
                );
            }
            let body_content: AnyElement = if body.trim().is_empty() {
                v_flex()
                    .w_full()
                    .py(px(40.))
                    .px(px(24.))
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .rounded(p.style.radius_card())
                    .border_1()
                    .border_color(p.line)
                    .bg(p.panel.opacity(0.5))
                    .child(library::icon("note", 24., p.dim))
                    .child(
                        div()
                            .text_size(p.style.font_body())
                            .text_color(p.muted)
                            .child(tr(
                                lang,
                                "This note has no content yet",
                                "这篇笔记还没有正文内容",
                            )),
                    )
                    .child(
                        library::button(
                            "note-empty-body-edit",
                            tr(lang, "Start editing", "开始编辑"),
                            Some("edit"),
                            ButtonKind::Normal,
                            true,
                            p,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.notes.show_preview = false;
                            this.notes.split_preview = false;
                            this.focus_note_editor(window, cx);
                            cx.notify();
                        })),
                    )
                    .into_any_element()
            } else {
                self.render_note_markdown(
                    "note-preview",
                    draft.record.map(|(id, _)| id),
                    &body,
                    cx,
                )
            };
            scroll = scroll
                .when(has_tags, |scroll| scroll.child(tags))
                .child(body_content);
            detail = detail
                .child(scroll.smooth_y_scroll("note-document-scroll"))
                .child(
                    library::action_bar(p)
                        .test_support()
                        .min_w_0()
                        .child(self.render_note_metadata(draft, chars, cx))
                        .child(self.render_note_associations(draft, cx))
                        .child(
                            library::button(
                                "note-footer-edit",
                                tr(lang, "Edit document", "编辑文档"),
                                Some("edit"),
                                ButtonKind::Ghost,
                                true,
                                p,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.notes.show_preview = false;
                                this.notes.split_preview = false;
                                this.focus_note_editor(window, cx);
                                cx.notify();
                            })),
                        ),
                );
        } else {
            let mut inline_meta = h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(6.))
                .items_center()
                .mb(px(8.))
                .child(library::badge(folder, "", p).px(px(6.)).py(px(1.)));
            for tag in draft
                .tags
                .read(cx)
                .value()
                .split([',', '，'])
                .map(str::trim)
                .filter(|t| !t.is_empty() && !is_pin_tag(t))
            {
                inline_meta = inline_meta
                    .child(library::badge(format!("#{tag}"), "", p).px(px(6.)).py(px(1.)));
            }
            inline_meta = inline_meta.child(div().flex_1()).child(
                library::button(
                    "note-inline-metadata",
                    tr(lang, "Edit tags", "改标签"),
                    Some("edit"),
                    ButtonKind::Ghost,
                    true,
                    p,
                    cx,
                )
                .px(px(6.))
                .text_size(p.style.font_micro())
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.can_leave_note(cx) {
                        this.notes.menu_open = false;
                        this.begin_note_dialog();
                        cx.notify();
                    }
                })),
            );
            let format = h_flex()
                .gap(px(2.))
                .items_center()
                .py(px(4.))
                .border_y_1()
                .border_color(p.line)
                .child(self.note_format_button(
                    "note-format-heading",
                    tr(lang, "Heading", "标题"),
                    "heading",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-bold",
                    tr(lang, "Bold", "粗体"),
                    "bold",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-italic",
                    tr(lang, "Italic", "斜体"),
                    "italic",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-inline-code",
                    tr(lang, "Inline code", "行内代码"),
                    "inline-code",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-code",
                    tr(lang, "Code block", "代码块"),
                    "code",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-list",
                    tr(lang, "Bullet list", "无序列表"),
                    "list",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-task",
                    tr(lang, "Task list", "待办事项"),
                    "task",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-quote",
                    tr(lang, "Quote", "引用"),
                    "quote",
                    p,
                    cx,
                ))
                .child(self.note_format_button(
                    "note-format-link",
                    tr(lang, "Link", "链接"),
                    "link",
                    p,
                    cx,
                ))
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(p.style.font_micro())
                        .text_color(p.dim)
                        .child("Markdown"),
                );
            let editor_el = Editor::new(&draft.body)
                .appearance(false)
                .bordered(false)
                .h_full()
                .flex_1()
                .min_h_0()
                .font_family(library::mono())
                .text_size(p.style.font_body())
                .line_height(p.style.line_height(22.))
                .text_color(p.text2)
                .bg(transparent_black())
                .pt(px(16.))
                .px(px(2.))
                .pb(px(18.));
            let body_area: AnyElement = if split {
                let preview_content = if body.trim().is_empty() {
                    div()
                        .text_size(p.style.font_caption())
                        .text_color(p.dim)
                        .child(tr(
                            lang,
                            "Live Markdown preview will appear here",
                            "实时 Markdown 预览将显示在这里",
                        ))
                        .into_any_element()
                } else {
                    self.render_note_markdown(
                        "note-split-live-preview",
                        draft.record.map(|(id, _)| id),
                        &body,
                        cx,
                    )
                };
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        v_flex()
                            .w_1_2()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .pr(px(12.))
                            .child(editor_el),
                    )
                    .child(div().w(px(1.)).h_full().flex_shrink_0().bg(p.line))
                    .child(
                        v_flex()
                            .id("note-split-live-preview")
                            .w_1_2()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pl(px(16.))
                            .pt(px(16.))
                            .pb(px(24.))
                            .child(preview_content)
                            .smooth_y_scroll("note-split-live-preview"),
                    )
                    .into_any_element()
            } else {
                editor_el.into_any_element()
            };
            detail = detail.child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .pt(px(metrics.note_y))
                    .px(px(metrics.note_x))
                    .child(
                        gpui_kit::component::input::Input::new(&draft.title)
                            .appearance(false)
                            .bordered(false)
                            .h(px(42.))
                            .px_0()
                            .py(px(2.))
                            .text_size(p.style.font_page_title())
                            .line_height(p.style.line_height(32.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .bg(transparent_black())
                            .mb(px(4.)),
                    )
                    .child(inline_meta)
                    .child(format)
                    .child(body_area),
            );
            let (status, name) = match self.notes.save_state {
                SaveState::Saved => (tr(lang, "Saved", "已保存"), "check"),
                SaveState::Saving => (tr(lang, "Saving…", "保存中…"), "clock"),
                SaveState::Dirty => (tr(lang, "Pending", "等待保存"), "clock"),
                SaveState::Failed => (tr(lang, "Retry save", "重试保存"), "warn"),
            };
            let mut footer = library::action_bar(p)
                .test_support()
                .min_w_0()
                .child(library::icon(
                    name,
                    12.,
                    if self.notes.save_state == SaveState::Failed {
                        p.red
                    } else {
                        p.dim
                    },
                ))
                .child(
                    library::button("save-note", status, None, ButtonKind::Ghost, true, p, cx)
                        .px(px(6.))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_note_draft(window, cx)),
                        ),
                )
                .child(self.render_note_metadata(draft, chars, cx))
                .child(self.render_note_associations(draft, cx))
                .child(
                    library::button(
                        "note-finish-edit",
                        tr(lang, "Done editing", "完成编辑"),
                        Some("check"),
                        ButtonKind::Ghost,
                        true,
                        p,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.can_leave_note(cx) {
                            this.notes.show_preview = true;
                            this.notes.split_preview = false;
                            cx.notify();
                        }
                    })),
                );
            if self.notes.save_state == SaveState::Failed {
                footer = footer.child(
                    library::button(
                        "discard-note",
                        tr(lang, "Reload", "恢复原稿"),
                        None,
                        ButtonKind::Ghost,
                        true,
                        p,
                        cx,
                    )
                    .tooltip(tr(
                        lang,
                        "Discard unsaved changes and reload saved version",
                        "放弃未保存修改并重新加载已保存版本",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let id = this
                            .notes
                            .draft
                            .as_ref()
                            .and_then(|d| d.record)
                            .map(|(id, _)| id);
                        if let Some(note) = this
                            .vault
                            .list_notes()
                            .unwrap_or_default()
                            .into_iter()
                            .find(|n| Some(n.meta.id) == id)
                        {
                            this.edit_note(Some(note), window, cx);
                        }
                    })),
                );
            }
            detail = detail.child(footer);
        }
        if self.notes.menu_open {
            detail = detail
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.notes.menu_open = false;
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    v_flex()
                        .absolute()
                        .right(px(20.))
                        .top(px(44.))
                        .w(px(176.))
                        .p(px(4.))
                        .gap(px(2.))
                        .rounded(p.style.radius_control())
                        .bg(p.popover)
                        .border_1()
                        .border_color(p.line2)
                        .shadow_lg()
                        .occlude()
                        .child(
                            library::button(
                                "note-edit-metadata",
                                tr(lang, "Edit information", "编辑信息"),
                                Some("edit"),
                                ButtonKind::Ghost,
                                true,
                                p,
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.can_leave_note(cx) {
                                    this.notes.menu_open = false;
                                    this.begin_note_dialog();
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            library::button(
                                "note-duplicate",
                                tr(lang, "Create a copy", "创建副本"),
                                Some("copy"),
                                ButtonKind::Ghost,
                                true,
                                p,
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.duplicate_current_note(window, cx)
                            })),
                        )
                        .child(
                            library::button(
                                "note-menu-export",
                                tr(lang, "Export Markdown", "导出 Markdown"),
                                Some("export"),
                                ButtonKind::Ghost,
                                true,
                                p,
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notes.menu_open = false;
                                this.export_current_note(cx);
                                cx.notify();
                            })),
                        )
                        .child(div().my(px(2.)).w_full().h(px(1.)).bg(p.line))
                        .child(
                            library::button(
                                "delete-note",
                                tr(lang, "Delete note", "删除笔记"),
                                Some("trash"),
                                ButtonKind::DangerGhost,
                                true,
                                p,
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notes.confirm_delete =
                                    this.notes.draft.as_ref().and_then(|d| d.record);
                                this.notes.menu_open = false;
                                cx.notify();
                            })),
                        ),
                );
        }
        if self.notes.host_selection.is_some() && !self.notes.metadata_modal {
            detail = detail.child(self.host_drawer(draft, cx));
        }
        detail.test_support().into_any_element()
    }

    fn note_format_button(
        &self,
        id: &'static str,
        label: &'static str,
        kind: &'static str,
        p: LibraryPalette,
        cx: &mut Context<Self>,
    ) -> Button {
        library::icon_button(id, kind, label, false, p, cx)
            .tooltip(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                let lang = this.lang();
                if let Some(draft) = &this.notes.draft {
                    let body = draft.body.clone();
                    let selected = body.read(cx).selected_text().to_string();
                    let (before, placeholder, after) = match kind {
                        "heading" => ("\n## ", tr(lang, "Heading", "标题"), "\n"),
                        "bold" => ("**", tr(lang, "bold text", "粗体文字"), "**"),
                        "italic" => ("*", tr(lang, "italic text", "斜体文字"), "*"),
                        "inline-code" => ("`", "code", "`"),
                        "code" => ("\n```shell\n", "command", "\n```\n"),
                        "list" => ("\n- ", tr(lang, "List item", "列表项"), "\n"),
                        "task" => ("\n- [ ] ", tr(lang, "Task item", "待办事项"), "\n"),
                        "link" => ("[", tr(lang, "link text", "链接文字"), "](https://)"),
                        _ => ("\n> ", tr(lang, "Quote", "引用内容"), "\n"),
                    };
                    let insertion = format!(
                        "{before}{}{after}",
                        if selected.is_empty() {
                            placeholder
                        } else {
                            &selected
                        }
                    );
                    body.update(cx, |input, cx| {
                        gpui_kit::EntityInputHandler::replace_text_in_range(
                            input, None, &insertion, window, cx,
                        )
                    });
                }
            }))
    }

    fn duplicate_current_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_leave_note(cx) {
            return;
        }
        let Some(draft) = &self.notes.draft else {
            return;
        };
        let title = format!(
            "{} · {}",
            draft.title.read(cx).value(),
            tr(self.lang(), "copy", "副本")
        );
        let body = draft.body.read(cx).value().to_string();
        let tags = draft.tags.read(cx).value().to_string();
        let folder = draft.folder;
        let hosts = draft.linked_host_ids.clone();
        self.notes.previous_preview = self.notes.show_preview;
        self.notes.previous_split_preview = self.notes.split_preview;
        self.notes.previous = self.notes.draft.take();
        self.edit_note(None, window, cx);
        if let Some(draft) = &mut self.notes.draft {
            draft.folder = folder;
            draft.linked_host_ids = hosts;
            draft
                .title
                .update(cx, |i, cx| i.set_value(title, window, cx));
            draft.tags.update(cx, |i, cx| i.set_value(tags, window, cx));
            draft.body.update(cx, |i, cx| i.set_value(body, window, cx));
        }
        self.begin_note_dialog();
        self.notes.menu_open = false;
        cx.notify();
    }

    fn begin_note_dialog(&mut self) {
        self.notes.metadata_modal = true;
        self.notes.folder_open = false;
        let hosts = self.notes.draft.as_ref().unwrap().linked_host_ids.clone();
        self.notes.host_linked_mode = !hosts.is_empty();
        self.notes.host_selection = Some(hosts);
    }
    pub(super) fn note_dialog_active(&self) -> bool {
        self.notes.metadata_modal
            || self.notes.host_selection.is_some()
            || self.notes.confirm_delete.is_some()
            || self.notes.creating_folder.is_some()
    }
    pub(super) fn dismiss_note_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notes.host_selection = None;
        self.notes.creating_folder = None;
        self.notes.confirm_delete = None;
        if self.notes.metadata_modal {
            self.notes.metadata_modal = false;
            if let Some(d) = &mut self.notes.draft
                && d.record.is_some()
            {
                d.title
                    .update(cx, |i, cx| i.set_value(d.saved.title.clone(), window, cx));
                d.tags
                    .update(cx, |i, cx| i.set_value(d.saved.tags.clone(), window, cx));
                d.body
                    .update(cx, |i, cx| i.set_value(d.saved.body.clone(), window, cx));
                d.folder = d.saved.folder;
                d.linked_host_ids = d.saved.linked_host_ids.clone();
            } else {
                self.notes.draft = self.notes.previous.take();
                self.notes.show_preview = self.notes.previous_preview;
                self.notes.split_preview = self.notes.previous_split_preview;
            }
            self.notes.save_state = SaveState::Saved;
            self.notes.error = None;
        }
    }
    pub(super) fn note_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use library::{button, field, hint, input};
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let error = self.notes.error.as_ref();
        if let Some(dialog) = self.notes.creating_folder {
            let is_rename = matches!(dialog, FolderDialog::Rename(_));
            return Some(
                self.library_dialog(
                    "folder",
                    if is_rename {
                        tr(lang, "Rename notebook", "重命名笔记本")
                    } else {
                        tr(lang, "New notebook", "新建笔记本")
                    },
                    if is_rename {
                        tr(
                            lang,
                            "Update the name of this notebook.",
                            "为这个笔记本设置一个新的名称。",
                        )
                    } else {
                        tr(
                            lang,
                            "Organize related content.",
                            "为同一类内容留一个位置。",
                        )
                    },
                    v_flex().child(field(
                        tr(lang, "Name", "名称"),
                        input(&self.notes.folder_name, p),
                        p,
                    )),
                    button(
                        "note-folder-save",
                        if is_rename {
                            tr(lang, "Save", "保存")
                        } else {
                            tr(lang, "Create", "创建")
                        },
                        None,
                        ButtonKind::Primary,
                        false,
                        p,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.new_notes_folder(window, cx))),
                    error,
                    window,
                    cx,
                ),
            );
        }
        if let Some((id, rev)) = self.notes.confirm_delete {
            return Some(
                self.library_dialog(
                    "trash",
                    tr(lang, "Delete note", "删除笔记"),
                    &self.notes.draft.as_ref()?.title.read(cx).value(),
                    v_flex().child(hint(
                        tr(
                            lang,
                            "Remove this note from the library?",
                            "确认从资源库中删除这篇笔记？",
                        ),
                        p,
                    )),
                    button(
                        "note-confirm-delete",
                        tr(lang, "Delete", "确认删除"),
                        None,
                        ButtonKind::Danger,
                        false,
                        p,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match this.vault.delete_note(id, rev) {
                            Ok(()) => {
                                this.notes.confirm_delete = None;
                                this.notes.draft = None;
                                this.notes.autosave = None;
                            }
                            Err(e) => {
                                this.notes.error = Some(format_note_vault_error(this.lang(), &e))
                            }
                        }
                        cx.notify();
                    })),
                    error,
                    window,
                    cx,
                ),
            );
        }
        if !self.notes.metadata_modal {
            return None;
        }
        let d = self.notes.draft.as_ref()?;
        let edit = d.record.is_some();
        let paths = folder_paths(&self.vault.list_note_folders().unwrap_or_default());
        let mut options = vec![(None, tr(lang, "All notes", "全部笔记").to_owned())];
        options.extend(paths.into_iter().map(|(id, path)| {
            (
                Some(id),
                path.into_iter()
                    .map(|(_, s)| s)
                    .collect::<Vec<_>>()
                    .join(" / "),
            )
        }));
        let name = options
            .iter()
            .find(|(id, _)| *id == d.folder)
            .map(|x| x.1.clone())
            .unwrap_or_default();
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
        let folder_sample = crate::motion::presence(
            ("note-folder-dropdown", d.title.entity_id()),
            self.notes.folder_open,
            crate::motion::PresenceKind::Menu,
            reduced,
            window,
            cx,
        );
        let folder_progress = folder_sample.progress.clamp(0.0, 1.0);
        let mut folders = v_flex().relative().w_full().min_w_0().child(
            button(
                "note-folder-select",
                name,
                Some("down"),
                ButtonKind::Normal,
                false,
                p,
                cx,
            )
            .w_full()
            .justify_start()
            .on_click(cx.listener(|this, _, _, cx| {
                this.notes.folder_open = !this.notes.folder_open;
                cx.notify();
            })),
        );
        if folder_sample.should_render() {
            let mut choices = v_flex()
                .id("note-folder-choices")
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .gap(px(2.));
            for (i, (id, name)) in options.into_iter().enumerate() {
                let selected = d.folder == id;
                choices = choices.child(
                    button(
                        ("note-draft-folder", i),
                        name,
                        None,
                        if selected {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Ghost
                        },
                        true,
                        p,
                        cx,
                    )
                    .w_full()
                    .justify_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = &mut this.notes.draft {
                            d.folder = id;
                        }
                        this.notes.folder_open = false;
                        cx.notify();
                    })),
                );
            }
            folders = folders.child(deferred(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(
                        p.style.control_h_primary() + px(6.)
                            - crate::motion::surface_offset(folder_progress),
                    )
                    .opacity(folder_progress)
                    .p(px(5.))
                    .rounded(p.style.radius_control())
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.line2)
                    .shadow_md()
                    .occlude()
                    .child(choices.smooth_y_scroll("note-folder-choices"))
                    .when(!self.notes.folder_open, |menu| {
                        menu.child(crate::motion::exiting_shield())
                    }),
            ));
        }
        let form = v_flex()
            .child(field(tr(lang, "Title", "笔记标题"), input(&d.title, p), p))
            .child(
                h_flex()
                    .items_start()
                    .gap(px(13.))
                    .child(field(tr(lang, "Notebook", "笔记本"), folders, p))
                    .child(field(
                        tr(lang, "Tags · optional", "标签 · 可选"),
                        input(&d.tags, p).id("note-draft-tags"),
                        p,
                    )),
            )
            .child(field(
                tr(lang, "Hosts · optional", "关联主机 · 可选"),
                self.host_options(true, cx),
                p,
            ))
            .child(
                field(
                    tr(lang, "Markdown body", "Markdown 正文"),
                    Editor::new(&d.body)
                        .appearance(false)
                        .bordered(false)
                        .h(px(122.))
                        .p(px(10.))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.line2)
                        .rounded(p.style.radius_control())
                        .text_size(p.style.font_item())
                        .font_family(library::mono()),
                    p,
                )
                .child(hint(
                    tr(
                        lang,
                        "Supports headings, lists, tasks, quotes and code blocks.",
                        "支持标题、列表、待办、引用和代码块。",
                    ),
                    p,
                )),
            );
        Some(
            self.library_dialog(
                "note",
                if edit {
                    tr(lang, "Edit note", "编辑笔记")
                } else {
                    tr(lang, "New note", "新建笔记")
                },
                tr(
                    lang,
                    "Link hosts now or later.",
                    "先写下来，主机可以稍后再关联。",
                ),
                form,
                button(
                    "note-draft-save",
                    if edit {
                        tr(lang, "Save changes", "保存修改")
                    } else {
                        tr(lang, "Create note", "创建笔记")
                    },
                    None,
                    ButtonKind::Primary,
                    false,
                    p,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.save_host_selection(cx))),
                error,
                window,
                cx,
            ),
        )
    }
    fn save_host_selection(&mut self, cx: &mut Context<Self>) {
        let Some(mut selected) = self.notes.host_selection.clone() else {
            return;
        };
        if !self.notes.host_linked_mode {
            selected.clear();
        }
        let Some(d) = &mut self.notes.draft else {
            return;
        };
        let hosts = self.vault.list_hosts().unwrap_or_default();
        if selected
            .iter()
            .any(|id| !d.linked_host_ids.contains(id) && !hosts.iter().any(|h| h.meta.id == *id))
        {
            self.notes.error = Some(
                tr(
                    self.lang(),
                    "A selected host was deleted. Choose again.",
                    "所选主机已被删除，请重新选择。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        d.linked_host_ids = selected;
        if self.save_note_now(cx) {
            self.notes.metadata_modal = false;
            self.notes.previous = None;
            self.notes.host_selection = None;
        } else if !self.notes.metadata_modal {
            self.notes.host_selection = None;
        }
    }
    fn render_note_metadata(&self, draft: &Draft, chars: usize, cx: &App) -> AnyElement {
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let text = format!(
            "{} {} · {chars} {} · {} {}",
            tr(lang, "Updated", "更新于"),
            note_time(draft.updated_at_ms.unwrap_or(0)),
            tr(lang, "characters", "字"),
            chars.div_ceil(300).max(1),
            tr(lang, "minutes", "分钟")
        );
        let tooltip = text.clone();
        div()
            .id("note-document-metadata")
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(p.style.font_micro())
            .text_color(p.dim)
            .aria_label(text.clone())
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .child(text)
            .test_support()
            .into_any_element()
    }

    fn render_note_associations(&self, d: &Draft, cx: &mut Context<Self>) -> AnyElement {
        let p = LibraryPalette::current(cx);
        let lang = self.lang();
        let hosts = self.vault.list_hosts().unwrap_or_default();
        let mut ids: Vec<_> = d.linked_host_ids.iter().collect();
        ids.sort();
        let names: Vec<_> = ids
            .iter()
            .map(|id| {
                hosts
                    .iter()
                    .find(|host| host.meta.id == **id)
                    .map(|host| host.name.clone())
                    .unwrap_or_else(|| tr(lang, "Deleted host", "已删除主机").into())
            })
            .collect();
        let (label, tooltip) = if names.is_empty() {
            let text = tr(lang, "Link hosts", "关联主机").to_owned();
            (text.clone(), text)
        } else if names.len() == 1 {
            let full = format!("{} · {}", tr(lang, "Hosts", "关联主机"), names[0]);
            (names[0].clone(), full)
        } else {
            let compact = if lang.is_zh() {
                format!("已关联 {} 台", names.len())
            } else {
                format!("{} hosts", names.len())
            };
            let full = format!("{} · {}", tr(lang, "Hosts", "关联主机"), names.join(", "));
            (compact, full)
        };
        library::button(
            "note-associate-hosts",
            "",
            Some("link"),
            ButtonKind::Ghost,
            true,
            p,
            cx,
        )
        .flex_shrink_0()
        .px(px(6.))
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
        .child(
            div()
                .max_w(px(144.))
                .truncate()
                .text_size(p.style.font_micro())
                .child(label),
        )
        .on_click(cx.listener(|this, _, window, cx| {
            if let Some(draft) = &this.notes.draft {
                this.notes.host_selection = Some(draft.linked_host_ids.clone());
                this.notes.host_linked_mode = !draft.linked_host_ids.is_empty();
                this.notes
                    .host_search
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            }
        }))
        .into_any_element()
    }
    fn host_options(&self, modal: bool, cx: &mut Context<Self>) -> Div {
        let p = LibraryPalette::current(cx);
        let lang = self.lang();
        let linked = self.notes.host_linked_mode;
        let mut modes = if modal {
            h_flex().items_start()
        } else {
            v_flex()
        }
        .gap(px(9.));
        for (on, id, title, desc) in [
            (
                false,
                "note-hosts-clear",
                tr(lang, "No hosts", "不关联主机"),
                tr(lang, "Save independently", "作为通用笔记独立保存"),
            ),
            (
                true,
                "note-hosts-linked",
                tr(lang, "Link hosts", "关联主机"),
                tr(lang, "Choose one or more", "可选择一台或多台"),
            ),
        ] {
            let active = linked == on;
            modes = modes.child(
                h_flex()
                    .id(id)
                    .when(modal, |r| r.flex_1())
                    .gap(px(9.))
                    .p(px(12.))
                    .items_center()
                    .rounded(p.style.radius_control())
                    .border_1()
                    .border_color(if active { p.accent_line } else { p.line2 })
                    .bg(if active { p.soft } else { p.panel })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.notes.host_linked_mode = on;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(13.))
                            .rounded_full()
                            .border_1()
                            .border_color(if active { p.accent } else { p.dim })
                            .p(px(2.))
                            .when(active, |r| {
                                r.child(div().size_full().rounded_full().bg(p.accent))
                            }),
                    )
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .text_size(p.style.font_item())
                            .text_color(p.text)
                            .child(title)
                            .child(library::hint(desc, p)),
                    )
                    .test_support(),
            );
        }
        let mut content = v_flex().gap(px(12.)).child(modes);
        if !linked {
            return content;
        }
        let query = {
            content = content.child(library::input(&self.notes.host_search, p).h(px(32.)));
            self.notes
                .host_search
                .read(cx)
                .value()
                .trim()
                .to_lowercase()
        };
        let selected = self.notes.host_selection.as_ref().unwrap();
        let hosts = self.vault.list_hosts().unwrap_or_default();
        let groups = self.vault.list_groups().unwrap_or_default();
        let mut count = 0;
        let mut rows = v_flex()
            .id("note-host-picker-scroll")
            .when(modal, |r| r.max_h(px(170.)).overflow_y_scroll())
            .gap(px(4.));
        for (id, name) in hosts
            .iter()
            .map(|h| (h.meta.id, h.name.clone()))
            .chain(
                selected
                    .iter()
                    .filter(|id| !hosts.iter().any(|h| h.meta.id == **id))
                    .map(|id| (*id, tr(lang, "Deleted host", "已删除主机").to_owned())),
            )
            .filter(|(id, name)| {
                if query.is_empty() {
                    return true;
                }
                if name.to_lowercase().contains(&query) {
                    return true;
                }
                hosts
                    .iter()
                    .find(|h| h.meta.id == *id)
                    .and_then(|h| super::home_page::network_hostname(&h.protocol))
                    .is_some_and(|addr| addr.to_lowercase().contains(&query))
            })
        {
            count += 1;
            let active = selected.contains(&id);
            let host = hosts.iter().find(|h| h.meta.id == id);
            let address = host
                .and_then(|h| super::home_page::network_hostname(&h.protocol))
                .map(str::to_owned);
            let group = host
                .and_then(|h| h.group_id)
                .and_then(|id| groups.iter().find(|g| g.meta.id == id));
            rows = rows.child(
                h_flex()
                    .id(SharedString::from(if host.is_some() {
                        format!("note-host-choice-{id}")
                    } else {
                        format!("note-missing-host-{id}")
                    }))
                    .cursor_pointer()
                    .items_center()
                    .gap(px(9.))
                    .p(px(10.))
                    .rounded(p.style.radius_control())
                    .hover(move |s| s.bg(p.raised))
                    .text_size(p.style.font_item())
                    .text_color(p.text)
                    .child(
                        div()
                            .size(px(14.))
                            .rounded(p.style.radius_badge())
                            .border_1()
                            .border_color(if active { p.primary } else { p.dim })
                            .when(active, |r| {
                                r.bg(p.primary)
                                    .child(library::icon("check", 12., p.primary_fg))
                            }),
                    )
                    .child(library::icon("host", 15., p.muted))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(name))
                            .when_some(address, |r, a| {
                                r.child(
                                    div()
                                        .truncate()
                                        .font_family(library::mono())
                                        .text_color(p.dim)
                                        .text_size(p.style.font_micro())
                                        .child(a),
                                )
                            }),
                    )
                    .when_some(group, |r, g| {
                        r.child(env_badge(&g.name, &p.semantic(cx)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ids) = &mut this.notes.host_selection
                            && !ids.remove(&id)
                        {
                            ids.insert(id);
                        }
                        cx.notify();
                    }))
                    .test_support(),
            );
        }
        if count == 0 {
            rows = rows.child(library::hint(
                tr(lang, "No matching saved hosts", "没有匹配的已保存主机"),
                p,
            ));
        }
        let rows_el = if modal {
            rows.smooth_y_scroll("note-host-picker-scroll")
                .into_any_element()
        } else {
            rows.into_any_element()
        };
        content.child(rows_el).child(library::hint(
            if modal {
                tr(
                    lang,
                    "Hosts are optional.",
                    "不选择主机也可以保存，笔记内容不会受影响。",
                )
            } else {
                tr(
                    lang,
                    "Linked notes also appear under each host.",
                    "关联后，可在对应主机的笔记入口找到这篇文档。",
                )
            },
            p,
        ))
    }
    fn host_drawer(&self, d: &Draft, cx: &mut Context<Self>) -> Div {
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let n = if self.notes.host_linked_mode {
            self.notes.host_selection.as_ref().unwrap().len()
        } else {
            0
        };
        let title = d.title.read(cx).value();
        let header = h_flex()
            .items_start()
            .pt(px(24.))
            .pb(px(16.))
            .px(px(20.))
            .border_b_1()
            .border_color(p.line)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .text_size(p.style.font_subtitle())
                    .font_semibold()
                    .child(tr(lang, "Link hosts", "关联主机"))
                    .child(library::hint(
                        &if lang.is_zh() {
                            format!("为「{title}」选择适用的主机，也可以保留为通用笔记。")
                        } else {
                            format!("Select hosts for \"{title}\", or keep it independent.")
                        },
                        p,
                    )),
            )
            .child(
                library::icon_button(
                    "host-drawer-close",
                    "x",
                    tr(lang, "Close", "关闭"),
                    false,
                    p,
                    cx,
                )
                .tooltip(tr(lang, "Close", "关闭"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.notes.host_selection = None;
                    cx.notify();
                })),
            );
        let footer = h_flex()
            .items_center()
            .gap(px(8.))
            .px(px(20.))
            .py(px(16.))
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_1()
                    .text_size(p.style.font_caption())
                    .text_color(p.muted)
                    .child(if n == 0 {
                        tr(lang, "No hosts", "当前不关联主机").to_owned()
                    } else if lang.is_zh() {
                        format!("已选择 {n} 台")
                    } else if n == 1 {
                        "1 host selected".to_owned()
                    } else {
                        format!("{n} hosts selected")
                    }),
            )
            .child(
                library::button(
                    "note-hosts-cancel",
                    tr(lang, "Cancel", "取消"),
                    None,
                    ButtonKind::Normal,
                    false,
                    p,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.notes.host_selection = None;
                    cx.notify();
                })),
            )
            .child(
                library::button(
                    "note-hosts-save",
                    tr(lang, "Save", "保存"),
                    None,
                    ButtonKind::Primary,
                    false,
                    p,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.save_host_selection(cx))),
            );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(p.scrim)
            .child(
                v_flex()
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(340.))
                    .max_w_full()
                    .bg(p.popover)
                    .border_l_1()
                    .border_color(p.line2)
                    .shadow_lg()
                    .child(header)
                    .child(
                        div()
                            .id("host-drawer-scroll")
                            .min_h_0()
                            .flex_1()
                            .overflow_y_scroll()
                            .child(self.host_options(false, cx).p(px(20.)))
                            .when_some(self.notes.error.clone(), |r, e| {
                                r.child(
                                    div()
                                        .px(px(20.))
                                        .text_size(p.style.font_caption())
                                        .text_color(p.red)
                                        .child(e),
                                )
                            })
                            .smooth_y_scroll("host-drawer-scroll"),
                    )
                    .child(footer),
            )
    }
    fn render_note_markdown(
        &self,
        id: &'static str,
        note_id: Option<Uuid>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let note_title = note_id
            .and_then(|target| {
                self.notes
                    .draft
                    .as_ref()
                    .filter(|d| d.record.is_some_and(|(cur, _)| cur == target))
                    .map(|d| d.title.read(cx).value().to_string())
                    .or_else(|| {
                        self.vault
                            .list_notes()
                            .ok()
                            .and_then(|list| list.into_iter().find(|n| n.meta.id == target))
                            .map(|n| n.title)
                    })
            })
            .unwrap_or_default();
        let mut view = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(16.))
            .text_size(p.style.font_body())
            .line_height(p.style.line_height(22.))
            .text_color(p.text2);
        for (index, section) in markdown_sections(text).into_iter().enumerate() {
            match section {
                MarkdownSection::Text(text) => {
                    view = view.child(
                        TextView::markdown(
                            SharedString::from(format!("{id}-text-{index}")),
                            text.replace("![", "["),
                        )
                        .style(
                            gpui_kit::base::text::TextViewStyle::default()
                                .with_foreground(p.text2)
                                .with_muted_foreground(p.muted)
                                .with_link(p.accent)
                                .with_border(p.line)
                                .with_code_background(p.raised)
                                .with_dark(p.dark)
                                .with_paragraph_gap(rems(0.8))
                                .with_heading(move |level| {
                                    StyleRefinement::default()
                                        .text_color(p.text)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(match level {
                                            1 => p.style.font_page_title(),
                                            2 => p.style.font_title(),
                                            _ => p.style.font_subtitle(),
                                        })
                                }),
                        )
                        .markdown_raw_html(false)
                        .link(|_, _| None),
                    );
                }
                MarkdownSection::Code { language, body } => {
                    let copy = body.clone();
                    let fill = body.clone();
                    let save = body.clone();
                    let save_language = language.clone();
                    let snippet_title = snippet_title_from_code(&note_title, &language, index, lang);
                    let actions = h_flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            library::code_icon_button(
                                (id, index * 3 + 0),
                                tr(lang, "Copy", "复制"),
                                "copy",
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.vault.status() == VaultStatus::Unlocked {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy.clone(),
                                        ));
                                        this.toast_message = Some(
                                            tr(
                                                this.lang(),
                                                "Code copied to clipboard",
                                                "代码已复制到剪贴板",
                                            )
                                            .into(),
                                        );
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                        .child(
                            library::code_icon_button(
                                (id, index * 3 + 1),
                                tr(lang, "Fill terminal", "填入终端"),
                                "term",
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if this.vault.status() != VaultStatus::Unlocked {
                                        return;
                                    }
                                    this.notes.library = false;
                                    this.focus_workspace(window, cx);
                                    this.fill_terminal_input(None, &fill, window, cx);
                                },
                            )),
                        )
                        .child(
                            library::code_icon_button(
                                (id, index * 3 + 2),
                                tr(lang, "Save as snippet", "存为片段"),
                                "code",
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if this.vault.status() == VaultStatus::Unlocked
                                        && this.can_leave_note(cx)
                                    {
                                        this.new_snippet_from_code_with_language(
                                            snippet_title.clone(),
                                            save.clone(),
                                            (!save_language.trim().is_empty())
                                                .then_some(save_language.clone()),
                                            window,
                                            cx,
                                        );
                                    }
                                },
                            )),
                        );
                    let header = library::code_header(
                        if language.is_empty() {
                            "code"
                        } else {
                            &language
                        },
                        None,
                        actions.into_any_element(),
                        lang,
                        p,
                    );
                    view = view.child(
                        library::code_card(
                            header.into_any_element(),
                            library::code_lines(
                                SharedString::from(format!("{id}-code-scroll-{index}")),
                                &body,
                                true,
                                p,
                            )
                            .into_any_element(),
                            p,
                        )
                        .flex_shrink_0(),
                    );
                }
            }
        }
        view.into_any_element()
    }

    fn export_markdown(
        &self,
        entries: Vec<(String, SecretText)>,
        directory: bool,
        default_filename: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let selection = if directory {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: None,
            });
            cx.spawn(async move |_, _| {
                paths
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                    .and_then(|mut paths| paths.pop())
            })
        } else {
            let start = dirs::download_dir().unwrap_or_default();
            let path = cx.prompt_for_new_path(
                &start,
                Some(default_filename.as_deref().unwrap_or("note.md")),
            );
            cx.spawn(async move |_, _| path.await.ok().and_then(Result::ok).flatten())
        };
        let runtime = self.tokio_handle.clone();
        let vault = self.vault.clone();
        let lang = self.lang();
        cx.spawn(async move |this, cx| {
            let Some(path) = selection.await else {
                return;
            };
            let result = runtime
                .spawn_blocking(move || -> std::io::Result<()> {
                    if vault.status() != VaultStatus::Unlocked {
                        return Err(std::io::Error::other("Workspace locked before export"));
                    }
                    for (name, body) in entries {
                        let file = if directory {
                            path.join(name)
                        } else {
                            path.clone()
                        };
                        write_markdown(&file, body.expose(), directory)?;
                    }
                    Ok(())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.toast_message = Some(match result {
                    Ok(Ok(())) => tr(lang, "Markdown exported", "已导出 Markdown").into(),
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

fn is_pin_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("pin") || tag.eq_ignore_ascii_case("pinned")
}

fn is_pinned(note: &NoteRecord) -> bool {
    note.tags.iter().any(|tag| is_pin_tag(tag))
}

fn format_note_vault_error(lang: ResolvedLanguage, error: &pipit_vault::VaultError) -> String {
    match error {
        pipit_vault::VaultError::RecordChanged => tr(
            lang,
            "This note was updated elsewhere. Review changes or reload.",
            "笔记已被其他操作更新，请先确认内容或恢复原稿。",
        )
        .into(),
        pipit_vault::VaultError::InvalidNote(
            "title is required and Markdown is limited to 512 KiB",
        ) => tr(
            lang,
            "Enter a note title and keep Markdown under 512 KiB.",
            "请填写笔记标题，且正文不超过 512 KiB。",
        )
        .into(),
        pipit_vault::VaultError::InvalidNote("the selected directory no longer exists") => tr(
            lang,
            "The selected notebook no longer exists. Choose another one.",
            "所选笔记本已不存在，请重新选择。",
        )
        .into(),
        pipit_vault::VaultError::InvalidNote("a folder with this name already exists") => tr(
            lang,
            "A notebook with this name already exists.",
            "同级目录中已存在同名笔记本。",
        )
        .into(),
        pipit_vault::VaultError::InvalidNote("enter a directory name") => tr(
            lang,
            "Enter a notebook name (up to 160 bytes).",
            "请输入笔记本名称（最多 160 字节）。",
        )
        .into(),
        pipit_vault::VaultError::InvalidNote("folder must be empty before it can be deleted") => {
            tr(
                lang,
                "Notebook is not empty. Remove notes and subfolders first.",
                "笔记本内仍有笔记或子目录，清空后才能删除。",
            )
            .into()
        }
        pipit_vault::VaultError::Locked => tr(
            lang,
            "Workspace is locked. Unlock it to save changes.",
            "工作台已锁定，解锁后再保存更改。",
        )
        .into(),
        _ => error.to_string(),
    }
}

fn sanitize_export_filename(title: &str, fallback_id: Option<Uuid>) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let without_ext = if trimmed
        .get(trimmed.len().saturating_sub(3)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".md"))
    {
        trimmed[..trimmed.len() - 3].trim_matches(|c: char| c.is_whitespace() || c == '.')
    } else {
        trimmed
    };
    let stem: String = without_ext
        .chars()
        .take(80)
        .collect::<String>()
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned();
    let stem = if stem.is_empty() {
        fallback_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "note".to_owned())
    } else {
        stem
    };
    format!("{stem}.md")
}

fn unique_export_filenames(notes: &[NoteRecord]) -> Vec<(String, SecretText)> {
    let mut used = HashSet::new();
    let mut entries = Vec::with_capacity(notes.len());
    for note in notes {
        let base = sanitize_export_filename(&note.title, Some(note.meta.id));
        let stem = base.strip_suffix(".md").unwrap_or(&base);
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while !used.insert(candidate.to_lowercase()) {
            candidate = format!("{stem}-{suffix}.md");
            suffix += 1;
        }
        entries.push((candidate, note.body_markdown.clone()));
    }
    entries
}

fn note_card_summary(body: &str, lang: ResolvedLanguage) -> (String, bool) {
    let mut has_code = false;
    let mut text_parts = Vec::new();
    for section in markdown_sections(body) {
        match section {
            MarkdownSection::Text(text) => text_parts.push(text),
            MarkdownSection::Code { .. } => has_code = true,
        }
    }
    let summary = text_parts
        .join(" ")
        .replace(['#', '>', '*', '`', '[', ']'], "");
    let summary = summary
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect::<String>();
    if !summary.is_empty() {
        (summary, false)
    } else if has_code {
        (
            tr(lang, "Contains code block", "包含代码块").to_owned(),
            true,
        )
    } else {
        (tr(lang, "Empty note", "暂无正文内容").to_owned(), true)
    }
}

fn sorted_note_tags(notes: &[NoteRecord]) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for tag in notes
        .iter()
        .flat_map(|n| n.tags.iter())
        .filter(|tag| !is_pin_tag(tag))
    {
        *counts.entry(tag.clone()).or_default() += 1;
    }
    let mut tags: Vec<_> = counts.into_iter().collect();
    tags.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    tags
}

fn snippet_title_from_code(
    note_title: &str,
    language: &str,
    index: usize,
    lang: ResolvedLanguage,
) -> String {
    let title = note_title.trim();
    let language = language.trim();
    match (!title.is_empty(), !language.is_empty()) {
        (true, true) => format!("{title} · {language}"),
        (true, false) => title.to_owned(),
        (false, true) => format!("{} · {language}", tr(lang, "Code block", "代码块")),
        (false, false) => format!("{} {}", tr(lang, "Code block", "代码块"), index + 1),
    }
}

fn matches_note_query(note: &NoteRecord, query: &str) -> bool {
    if let Some(tag) = query.strip_prefix('#') {
        note.tags
            .iter()
            .any(|label| label.to_lowercase().contains(tag))
    } else {
        query.is_empty()
            || note.title.to_lowercase().contains(query)
            || note
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(query))
            || note.body_markdown.expose().to_lowercase().contains(query)
    }
}

fn note_time(time: i64) -> String {
    chrono::DateTime::from_timestamp_millis(time)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn expand_folder_ancestors(
    folders: &[NoteFolder],
    folder_id: Uuid,
    collapsed: &mut HashSet<Uuid>,
) {
    let mut next = Some(folder_id);
    let mut seen = HashSet::new();
    while let Some(id) = next {
        if !seen.insert(id) {
            break;
        }
        collapsed.remove(&id);
        next = folders
            .iter()
            .find(|f| f.meta.id == id)
            .and_then(|f| f.parent_id);
    }
}

fn folder_paths(folders: &[NoteFolder]) -> Vec<(Uuid, Vec<(Uuid, String)>)> {
    let index: HashMap<_, _> = folders.iter().map(|f| (f.meta.id, f)).collect();
    let mut paths: Vec<_> = folders
        .iter()
        .map(|folder| {
            let mut seen = HashSet::new();
            let mut current = Some(folder.meta.id);
            let mut path = Vec::new();
            while let Some(id) = current.filter(|id| seen.insert(*id)) {
                let Some(folder) = index.get(&id) else {
                    break;
                };
                path.push((id, folder.name.clone()));
                current = folder.parent_id;
            }
            path.reverse();
            (folder.meta.id, path)
        })
        .collect();
    paths.sort_by(|a, b| {
        a.1.iter()
            .map(|(id, name)| (name, id))
            .cmp(b.1.iter().map(|(id, name)| (name, id)))
    });
    paths
}

fn in_folder(
    folder: Option<Uuid>,
    filter: Option<Uuid>,
    paths: &[(Uuid, Vec<(Uuid, String)>)],
) -> bool {
    filter.is_none_or(|filter| {
        folder.is_some_and(|id| {
            id == filter
                || paths.iter().any(|(candidate, path)| {
                    *candidate == id && path.iter().any(|(ancestor, _)| *ancestor == filter)
                })
        })
    })
}

enum MarkdownSection {
    Text(String),
    Code { language: String, body: String },
}

fn markdown_sections(markdown: &str) -> Vec<MarkdownSection> {
    let mut sections = Vec::new();
    let mut regular_start = 0;
    let mut offset = 0;
    let mut code: Option<(char, usize, String, usize, usize)> = None;
    for line in markdown.split_inclusive('\n') {
        let without_ending = line.trim_end_matches(['\r', '\n']);
        let indent = without_ending.chars().take_while(|c| *c == ' ').count();
        let trimmed = without_ending.trim_start_matches(' ');
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |marker| {
            trimmed.chars().take_while(|c| *c == marker).count()
        });
        if let Some((opening, width, language, start, _)) = &code {
            if indent <= 3
                && marker == Some(*opening)
                && run >= *width
                && trimmed[run..].trim().is_empty()
            {
                sections.push(MarkdownSection::Code {
                    language: language.clone(),
                    body: markdown[*start..offset].to_owned(),
                });
                regular_start = offset + line.len();
                code = None;
            }
        } else if indent <= 3 && run >= 3 && (marker != Some('`') || !trimmed[run..].contains('`'))
        {
            if regular_start < offset {
                sections.push(MarkdownSection::Text(
                    markdown[regular_start..offset].to_owned(),
                ));
            }
            code = Some((
                marker.unwrap(),
                run,
                trimmed[run..].trim().to_owned(),
                offset + line.len(),
                offset,
            ));
        }
        offset += line.len();
    }
    let start = code
        .as_ref()
        .map_or(regular_start, |(_, _, _, _, start)| *start);
    if start < markdown.len() {
        sections.push(MarkdownSection::Text(markdown[start..].to_owned()));
    }
    sections
}

#[cfg(test)]
fn code_fences(markdown: &str) -> Vec<(String, String)> {
    markdown_sections(markdown)
        .into_iter()
        .filter_map(|section| match section {
            MarkdownSection::Code { language, body } => Some((language, body)),
            _ => None,
        })
        .collect()
}

fn write_markdown(path: &Path, body: &str, new_file: bool) -> std::io::Result<()> {
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    temp.write_all(body.as_bytes())?;
    temp.as_file().sync_all()?;
    if new_file {
        temp.persist_noclobber(path)
    } else {
        temp.persist(path)
    }
    .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Modifiers, MouseButton, SharedString, TestAppContext,
        VisualTestContext, WindowBounds, WindowOptions, point, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        NoteFolder, NoteRecord, SecretText, SessionRegistry, SettingsStore, VaultRecordMeta,
    };
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{AppShell, SaveState, code_fences, folder_paths, in_folder, is_pinned};
    use crate::themes::ThemeRegistry;

    fn edit_body(
        body: &gpui_kit::Entity<gpui_kit::component::input::EditorState>,
        text: &str,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) {
        body.update(cx, |body, cx| {
            body.set_selected_range(0..body.value().len(), cx);
            gpui_kit::EntityInputHandler::replace_text_in_range(body, None, text, window, cx);
        });
    }

    #[test]
    fn markdown_code_actions_preserve_blank_lines_indent_and_original_endings() {
        let markdown = "Before\r\n\r\n```sh\r\n  echo one\r\n\r\n  echo two\r\n```\r\nAfter\r\n";
        assert_eq!(
            code_fences(markdown),
            [("sh".into(), "  echo one\r\n\r\n  echo two\r\n".into())]
        );
        assert_eq!(
            code_fences("~~~python\n  print(1)\n~~~~\n"),
            [("python".into(), "  print(1)\n".into())]
        );
        assert!(code_fences("```sh\nunfinished").is_empty());
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("export.md");
        super::write_markdown(&path, markdown, true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), markdown);
        assert!(super::write_markdown(&path, "must not overwrite", true).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), markdown);
    }

    #[gpui_kit::test]
    fn context_pin_preserves_dirty_notes_and_rejects_concurrent_updates(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Fixture note".into(),
                    folder_id: None,
                    linked_host_ids: Vec::new(),
                    tags: Vec::new(),
                    body_markdown: SecretText::new("Original body"),
                },
                None,
            )
            .unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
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
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.edit_note(Some(note.clone()), window, cx);
                let body = shell.notes.draft.as_ref().unwrap().body.clone();
                edit_body(&body, "Local edit", window, cx);
                shell.note_item_action(note.meta.id, 1, window, cx);
                assert!(shell.notes.error.is_none());
                assert_eq!(body.read(cx).value(), "Local edit");
                assert!(shell.save_note_now(cx));
                let saved = vault.list_notes().unwrap().remove(0);
                assert_eq!(saved.body_markdown.expose(), "Local edit");
                assert!(is_pinned(&saved));

                edit_body(&body, "Unsaved next edit", window, cx);
                let mut external = saved.clone();
                external.body_markdown = SecretText::new("Concurrent body");
                let external = vault
                    .save_note(external, Some(saved.meta.revision))
                    .unwrap();
                shell.note_item_action(note.meta.id, 1, window, cx);
                assert_eq!(shell.notes.save_state, SaveState::Failed);
                assert!(shell.notes.error.is_some());
                assert_eq!(
                    shell.notes.draft.as_ref().unwrap().record,
                    Some((saved.meta.id, saved.meta.revision))
                );
                assert!(!shell.save_note_now(cx));
                assert_eq!(body.read(cx).value(), "Unsaved next edit");
                assert_eq!(vault.list_notes().unwrap().remove(0), external);
            });
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn note_host_choices_share_autosave_revision_and_keep_failed_drafts(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.db");
        let vault = Arc::new(VaultService::open(&path).unwrap());
        vault.initialize("fixture password").unwrap();
        let host = |name: &str| {
            vault
                .save_host(pipit_core::HostProfile {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: name.into(),
                    group_id: None,
                    tags: Vec::new(),
                    protocol: pipit_core::ProtocolConfig::Telnet(pipit_core::TelnetConfig::new(
                        "example.test",
                        23,
                    )),
                    notes: None,
                    appearance: Default::default(),
                })
                .unwrap()
        };
        let first = host("Host A");
        let second = host("Host B");
        let original = "# Runbook\n\n```sh\n  echo one\n\n  echo two\n```\n";
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Runbook".into(),
                    folder_id: None,
                    tags: vec!["ops".into()],
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new(original),
                },
                None,
            )
            .unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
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
        let saved = || {
            vault
                .list_notes()
                .unwrap()
                .into_iter()
                .find(|n| n.meta.id == note.meta.id)
                .unwrap()
        };
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("rail-notes", cx);
            window.render_frame(cx);
            window.click("note-associate-hosts", cx);
            window.render_frame(cx);
            window.click("note-hosts-linked", cx);
            window.render_frame(cx);
            window.click(
                SharedString::from(format!("note-host-choice-{}", first.meta.id)),
                cx,
            );
            window.click(
                SharedString::from(format!("note-host-choice-{}", second.meta.id)),
                cx,
            );
            window.click("note-hosts-save", cx);
            assert_eq!(saved().linked_host_ids.len(), 2);
            assert_eq!(saved().body_markdown.expose(), original);
            window.click("note-toggle-preview", cx);
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            edit_body(&body, "# Latest body", window, cx);
            window.render_frame(cx);
            window.click("note-associate-hosts", cx);
            window.render_frame(cx);
            window.click(
                SharedString::from(format!("note-host-choice-{}", second.meta.id)),
                cx,
            );
            window.click("note-hosts-save", cx);
            assert_eq!(saved().linked_host_ids, [first.meta.id]);
            assert_eq!(saved().body_markdown.expose(), "# Latest body");
            window.render_frame(cx);
            window.click("note-associate-hosts", cx);
            window.render_frame(cx);
            window.click(
                SharedString::from(format!("note-host-choice-{}", second.meta.id)),
                cx,
            );
            window.click("note-hosts-cancel", cx);
            assert_eq!(saved().linked_host_ids, [first.meta.id]);
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        assert_eq!(saved().body_markdown.expose(), "# Latest body");
        assert_eq!(saved().linked_host_ids, [first.meta.id]);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx); window.click("note-associate-hosts", cx); window.render_frame(cx);
            window.click("note-hosts-clear", cx); window.click("note-hosts-save", cx);
            assert!(saved().linked_host_ids.is_empty());
            window.click("note-general", cx); window.render_frame(cx);
            assert!(window.try_find(SharedString::from(format!("edit-saved-note-{}", note.meta.id))).is_some());
            window.click("note-linked", cx); window.render_frame(cx);
            assert!(window.try_find(SharedString::from(format!("edit-saved-note-{}", note.meta.id))).is_none());
            window.click("note-notebook-root", cx); window.render_frame(cx);
            if shell.read(cx).notes.show_preview { window.click("note-toggle-preview", cx); }
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            edit_body(&body, "# My unsaved draft", window, cx);
            let mut external = saved(); let revision = external.meta.revision;
            external.body_markdown = SecretText::new("# External update"); vault.save_note(external, Some(revision)).unwrap();
            window.click("save-note", cx);
            assert_eq!(shell.read(cx).notes.save_state, SaveState::Failed);
            assert_eq!(body.read(cx).value(), "# My unsaved draft");
            assert_eq!(saved().body_markdown.expose(), "# External update");
            window.render_frame(cx); window.click("discard-note", cx); window.render_frame(cx);
            if shell.read(cx).notes.show_preview { window.click("note-toggle-preview", cx); }
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            edit_body(&body, "# Retry this draft", window, cx);
            let database = rusqlite::Connection::open(&path).unwrap();
            database.execute_batch("CREATE TRIGGER fail_note_write BEFORE INSERT ON vault_records BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;").unwrap();
            window.click("save-note", cx);
            assert_eq!(shell.read(cx).notes.save_state, SaveState::Failed);
            assert_eq!(body.read(cx).value(), "# Retry this draft");
            assert_eq!(saved().body_markdown.expose(), "# External update");
            database.execute_batch("DROP TRIGGER fail_note_write;").unwrap();
            window.click("save-note", cx);
            assert_eq!(saved().body_markdown.expose(), "# Retry this draft");
            assert_eq!(shell.read(cx).notes.save_state, SaveState::Saved);
            assert_eq!(shell.read(cx).notes.draft.as_ref().unwrap().body.entity_id(), body.entity_id());
            edit_body(&body, original, window, cx);
        }).unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        assert_eq!(saved().body_markdown.expose(), original);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("note-toggle-preview", cx);
            window.render_frame(cx);
            window.click(("note-preview", 3_usize), cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "  echo one\n\n  echo two\n"
            );
            window.click(("note-preview", 5_usize), cx);
            window.render_frame(cx);
            assert!(shell.read(cx).snippets.library);
            assert!(vault.list_snippets().unwrap().is_empty());
            assert_eq!(saved().body_markdown.expose(), original);
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn host_rename_and_delete_keep_notes_and_scope_the_current_host_drawer(
        cx: &mut TestAppContext,
    ) {
        struct NotesTransport;
        impl pipit_core::TerminalTransport for NotesTransport {
            fn write(&self, _: &[u8]) -> pipit_core::CoreResult<()> {
                Ok(())
            }
            fn resize(&self, _: pipit_core::TerminalSize) -> pipit_core::CoreResult<()> {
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
            fn protocol_label(&self) -> &'static str {
                "SSH"
            }
        }
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let host = |name: &str| {
            vault
                .save_host(pipit_core::HostProfile {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: name.into(),
                    group_id: None,
                    tags: Vec::new(),
                    protocol: pipit_core::ProtocolConfig::Telnet(pipit_core::TelnetConfig::new(
                        "example.test",
                        23,
                    )),
                    notes: None,
                    appearance: Default::default(),
                })
                .unwrap()
        };
        let first = host("Host A");
        let second = host("Host B");
        let folder = vault.save_note_folder("Runbooks", None).unwrap();
        let note = |title: &str, hosts: Vec<Uuid>| {
            vault
                .save_note(
                    NoteRecord {
                        meta: VaultRecordMeta::new(Uuid::nil()),
                        title: title.into(),
                        folder_id: Some(folder.meta.id),
                        tags: vec!["ops".into()],
                        linked_host_ids: hosts,
                        body_markdown: SecretText::new("# Original\n\n  keep indentation\n"),
                    },
                    None,
                )
                .unwrap()
        };
        let general = note("General", Vec::new());
        let linked = note("Both hosts", vec![first.meta.id, second.meta.id]);
        let other = note("Only B", vec![second.meta.id]);
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(1280.), px(900.)), cx);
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
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.mount_terminal_transport(
                    "A".into(),
                    None,
                    Some(pipit_core::SessionDestination {
                        host_profile_id: Some(first.meta.id),
                        address: "example.test".into(),
                        temporary_ssh: false,
                    }),
                    Arc::new(NotesTransport),
                    pipit_core::TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                shell.toggle_right_tool(Some(super::super::RightRailTool::Notes), cx);
            });
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "drawer-note-{}",
                        linked.meta.id
                    )))
                    .is_some()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "drawer-note-{}",
                        general.meta.id
                    )))
                    .is_none()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("drawer-note-{}", other.meta.id)))
                    .is_none()
            );
            let mut renamed = first.clone();
            renamed.name = "Renamed A".into();
            vault.save_host(renamed).unwrap();
            vault.delete_host(second.meta.id).unwrap();
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "drawer-note-{}",
                        linked.meta.id
                    )))
                    .is_some()
            );
            window.click("open-notes-library", cx);
            window.render_frame(cx);
            for record in [&general, &linked, &other] {
                assert!(
                    window
                        .try_find(SharedString::from(format!(
                            "edit-saved-note-{}",
                            record.meta.id
                        )))
                        .is_some()
                );
                let saved = vault
                    .list_notes()
                    .unwrap()
                    .into_iter()
                    .find(|n| n.meta.id == record.meta.id)
                    .unwrap();
                assert_eq!(saved.linked_host_ids, record.linked_host_ids);
                assert_eq!(saved.body_markdown.expose(), record.body_markdown.expose());
                assert_eq!(saved.folder_id, record.folder_id);
                assert_eq!(saved.tags, record.tags);
            }
            window.click(
                SharedString::from(format!("edit-saved-note-{}", linked.meta.id)),
                cx,
            );
            window.render_frame(cx);
            window.click("note-associate-hosts", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "note-host-choice-{}",
                        first.meta.id
                    )))
                    .is_some()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "note-missing-host-{}",
                        second.meta.id
                    )))
                    .is_some()
            );
            window.click(
                SharedString::from(format!("note-missing-host-{}", second.meta.id)),
                cx,
            );
            window.click("note-hosts-save", cx);
            let saved = vault
                .list_notes()
                .unwrap()
                .into_iter()
                .find(|n| n.meta.id == linked.meta.id)
                .unwrap();
            assert_eq!(saved.linked_host_ids, [first.meta.id]);
            assert_eq!(saved.body_markdown.expose(), linked.body_markdown.expose());
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[test]
    fn folder_filter_includes_deeply_nested_notes() {
        let mut folders = Vec::new();
        let mut parent = None;
        for depth in 0..40 {
            let folder = NoteFolder {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: format!("Level {depth}"),
                parent_id: parent,
            };
            parent = Some(folder.meta.id);
            folders.push(folder);
        }
        let paths = folder_paths(&folders);
        assert!(in_folder(parent, Some(folders[0].meta.id), &paths));
        assert!(in_folder(parent, Some(folders[20].meta.id), &paths));
        assert!(!in_folder(Some(folders[20].meta.id), parent, &paths));
    }

    #[gpui_kit::test]
    fn notes_library_filters_nested_folders_and_switches_editor_views(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let folder = vault.save_note_folder("Operations", None).unwrap();
        let child = vault
            .save_note_folder("Deployments", Some(folder.meta.id))
            .unwrap();
        let make_note = |title: &str, folder_id, linked_host_ids| {
            vault
                .save_note(
                    NoteRecord {
                        meta: VaultRecordMeta::new(Uuid::nil()),
                        title: title.into(),
                        folder_id,
                        tags: vec![],
                        linked_host_ids,
                        body_markdown: SecretText::new("# Original"),
                    },
                    None,
                )
                .unwrap()
        };
        let legacy_host_id = Uuid::new_v4();
        let nested = make_note("Nested", Some(child.meta.id), vec![legacy_host_id]);
        let outside = make_note("Outside", None, vec![]);
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1434.), px(793.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_notes_library(cx));
            window.render_frame(cx);
        });
        let [list, editor] = visual.update(|w, _| {
            assert!(w.try_find("note-library-navigation").is_none());
            assert!(w.try_find("library-section-header").is_none());
            ["note-library-list", "note-library-editor"].map(|id| w.find(id).bounds())
        });
        assert!(list.right() <= editor.left());
        assert_eq!(list.top(), editor.top());

        let folder_id = SharedString::from(format!("note-folder-{}", folder.meta.id));
        visual.update(|window, cx| {
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        nested.meta.id
                    )))
                    .is_some()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        outside.meta.id
                    )))
                    .is_some()
            );
            // Clicking folder toggles collapse in the 2B hybrid tree without hiding unfiled items.
            window.click(folder_id.clone(), cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        nested.meta.id
                    )))
                    .is_none()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        outside.meta.id
                    )))
                    .is_some()
            );
            window.click(folder_id.clone(), cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        nested.meta.id
                    )))
                    .is_some()
            );
        });
        let position = visual.update(|window, _| window.find(folder_id.clone()).bounds().center());
        visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("ctx-note-folder-delete", cx);
        });
        visual.update(|_, cx| assert!(shell.read(cx).notes.error.is_some()));
        assert_eq!(vault.list_note_folders().unwrap().len(), 2);

        let position = visual.update(|window, cx| {
            window.render_frame(cx);
            window.find(folder_id.clone()).bounds().center()
        });
        visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("ctx-note-folder-new", cx);
            let folder_name = shell.read(cx).notes.folder_name.clone();
            folder_name.update(cx, |input, cx| input.set_value("Runbooks", window, cx));
            window.render_frame(cx);
            window.click("note-folder-save", cx);
            window.render_frame(cx);
        });
        let created = vault
            .list_note_folders()
            .unwrap()
            .into_iter()
            .find(|item| item.name == "Runbooks" && item.parent_id == Some(folder.meta.id))
            .unwrap();
        visual.update(|window, cx| {
            window.right_click(
                SharedString::from(format!("note-folder-{}", created.meta.id)),
                cx,
            );
            window.click("ctx-note-folder-delete", cx);
            window.render_frame(cx);
        });
        assert!(
            vault
                .list_note_folders()
                .unwrap()
                .iter()
                .all(|item| item.meta.id != created.meta.id)
        );

        visual.update(|window, cx| {
            window.click(
                SharedString::from(format!("edit-saved-note-{}", nested.meta.id)),
                cx,
            );
            window.render_frame(cx);
            window.click("note-toggle-preview", cx);
            assert!(!shell.read(cx).notes.show_preview);
            let footer = window.find("library-action-bar").bounds();
            let expected = crate::ui_theme::UiSemanticPalette::current(cx)
                .style
                .control_h_primary()
                + px(16.);
            assert_eq!(footer.size.height, expected);
            let metadata = window.find("note-document-metadata").bounds();
            let hosts = window.find("note-associate-hosts").bounds();
            assert!(metadata.left() >= footer.left());
            assert!(metadata.right() <= hosts.left());
            assert!((metadata.center().y - hosts.center().y).abs() <= px(1.));
            assert!(hosts.bottom() <= footer.bottom());
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            body.update(cx, |body, cx| {
                body.set_value("# Updated\n\n**Markdown**", window, cx)
            });
            window.render_frame(cx);
            window.click("note-toggle-preview", cx);
            assert!(shell.read(cx).notes.show_preview);
            assert_eq!(
                window.find("library-action-bar").bounds().size.height,
                expected
            );
            let metadata = window.find("note-document-metadata");
            assert!(metadata.label().unwrap().contains("20"));
            let hosts = window.find("note-associate-hosts").bounds();
            assert!(metadata.bounds().right() <= hosts.left());
            assert!((metadata.bounds().center().y - hosts.center().y).abs() <= px(1.));
            assert!(window.find("note-document-scroll").bounds().bottom() <= hosts.top());
            let icon_button_size = crate::ui_theme::UiSemanticPalette::current(cx)
                .style
                .control_h_sm();
            for id in ["export-note", "note-more", "note-toggle-pin"] {
                let bounds = window.find(id).bounds();
                assert_eq!(bounds.size.width, icon_button_size);
                assert_eq!(bounds.size.height, icon_button_size);
            }
            window.click("note-toggle-pin", cx);
            window.render_frame(cx);
            window.click("note-toggle-preview", cx);
            window.render_frame(cx);
            window.click("save-note", cx);
            window.render_frame(cx);
        });
        let saved = vault
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|note| note.meta.id == nested.meta.id)
            .unwrap();
        assert_eq!(saved.body_markdown.expose(), "# Updated\n\n**Markdown**");
        assert_eq!(saved.linked_host_ids, [legacy_host_id]);
        assert!(is_pinned(&saved));
        visual.update(|window, cx| {
            window.click("note-pinned", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        nested.meta.id
                    )))
                    .is_some()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!(
                        "edit-saved-note-{}",
                        outside.meta.id
                    )))
                    .is_none()
            );

            window.click("note-toggle-preview", cx);
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            body.update(cx, |body, cx| body.set_value("Unsaved", window, cx));
            window.click("note-notebook-root", cx);
            assert!(!shell.read(cx).notes.pinned_only);
            assert!(shell.read(cx).notes.error.is_none());
            assert_eq!(
                vault
                    .list_notes()
                    .unwrap()
                    .into_iter()
                    .find(|n| n.meta.id == nested.meta.id)
                    .unwrap()
                    .body_markdown
                    .expose(),
                "Unsaved"
            );

            let before = vault.list_notes().unwrap().len();
            window.click("new-note", cx);
            window.render_frame(cx);
            let title = shell.read(cx).notes.draft.as_ref().unwrap().title.clone();
            title.update(cx, |i, cx| {
                gpui_kit::EntityInputHandler::replace_text_in_range(
                    i,
                    None,
                    "Cancel this note",
                    window,
                    cx,
                )
            });
            window.click("note-draft-cancel", cx);
            window.render_frame(cx);
            assert_eq!(vault.list_notes().unwrap().len(), before);
            assert_eq!(shell.read(cx).notes.draft_id(), Some(nested.meta.id));
            window.click("new-note", cx);
            window.render_frame(cx);
            let title = shell.read(cx).notes.draft.as_ref().unwrap().title.clone();
            title.update(cx, |title, cx| title.set_value("New note", window, cx));
            window.click("note-draft-save", cx);
        });
        let created_note = vault
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|note| note.title == "New note")
            .unwrap();
        assert!(created_note.linked_host_ids.is_empty());
    }

    #[gpui_kit::test]
    fn note_tree_respects_collapse_and_keeps_synced_orphans_visible(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let parent = vault.save_note_folder("Operations", None).unwrap();
        let child = vault
            .save_note_folder("Deployments", Some(parent.meta.id))
            .unwrap();
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Deploy notes".into(),
                    folder_id: Some(child.meta.id),
                    tags: Vec::new(),
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("# Deploy"),
                },
                None,
            )
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1434.), px(793.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_notes_library(cx));
            window.render_frame(cx);
            let all = window.find("note-notebook-root").bounds();
            let parent_row = window
                .find(SharedString::from(format!(
                    "note-folder-{}",
                    parent.meta.id
                )))
                .bounds();
            let child_row = window
                .find(SharedString::from(format!("note-folder-{}", child.meta.id)))
                .bounds();
            let note_row_id = SharedString::from(format!("edit-saved-note-{}", note.meta.id));
            let note_row = window.find(note_row_id.clone()).bounds();
            let parent_slot = window
                .find(SharedString::from(format!(
                    "note-folder-slot-{}",
                    parent.meta.id
                )))
                .bounds();
            let child_slot = window
                .find(SharedString::from(format!(
                    "note-folder-slot-{}",
                    child.meta.id
                )))
                .bounds();
            assert!(all.top() < parent_row.top());
            assert!(parent_row.top() < child_row.top());
            assert!(child_row.top() < note_row.top());
            assert_eq!(child_slot.left() - parent_slot.left(), px(16.));
            let parent_icon = window
                .find(SharedString::from(format!("note-folder-icon-{}", parent.meta.id)))
                .bounds();
            let child_icon = window
                .find(SharedString::from(format!("note-folder-icon-{}", child.meta.id)))
                .bounds();
            assert_eq!(parent_icon.size.width, px(16.));
            assert_eq!(child_icon.left() - parent_icon.left(), px(16.));
            assert!(window.try_find("note-folder-create").is_none());

            let parent_toggle = SharedString::from(format!("note-folder-slot-{}", parent.meta.id));
            let child_row_id = SharedString::from(format!("note-folder-{}", child.meta.id));
            window.click(parent_toggle.clone(), cx);
            window.render_frame(cx);
            assert!(window.try_find(child_row_id.clone()).is_none());
            assert!(window.try_find(note_row_id.clone()).is_none());
            window.click(parent_toggle, cx);
            window.render_frame(cx);
            assert!(window.try_find(child_row_id.clone()).is_some());
            assert!(window.try_find(note_row_id.clone()).is_some());
            window.click(child_row_id.clone(), cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).notes.active_folder, Some(child.meta.id));
            assert!(window.try_find(note_row_id.clone()).is_none());
            window.click(child_row_id, cx);
            window.render_frame(cx);
            assert!(window.try_find(note_row_id.clone()).is_some());

            let direct_note = vault
                .save_note(
                    NoteRecord {
                        meta: VaultRecordMeta::new(Uuid::nil()),
                        title: "Synced note".into(),
                        folder_id: Some(parent.meta.id),
                        tags: Vec::new(),
                        linked_host_ids: Vec::new(),
                        body_markdown: SecretText::new("Synced content"),
                    },
                    None,
                )
                .unwrap();
            let direct_row_id =
                SharedString::from(format!("edit-saved-note-{}", direct_note.meta.id));
            let mut snapshot = vault.export_sync_snapshot().unwrap();
            snapshot
                .note_folders
                .get_mut(&parent.meta.id)
                .unwrap()
                .meta
                .mark_deleted(Uuid::new_v4());
            vault.apply_sync_snapshot(snapshot).unwrap();
            cx.notify(shell.entity_id());
            window.render_frame(cx);
            assert!(window.try_find(note_row_id.clone()).is_some());
            assert!(window.try_find(direct_row_id.clone()).is_some());

            let mut snapshot = vault.export_sync_snapshot().unwrap();
            snapshot
                .notes
                .get_mut(&direct_note.meta.id)
                .unwrap()
                .folder_id = Some(Uuid::new_v4());
            snapshot
                .note_folders
                .get_mut(&child.meta.id)
                .unwrap()
                .parent_id = Some(child.meta.id);
            vault.apply_sync_snapshot(snapshot).unwrap();
            cx.notify(shell.entity_id());
            window.render_frame(cx);
            assert!(window.try_find(note_row_id).is_some());
            assert!(window.try_find(direct_row_id).is_some());
        });
    }

    #[gpui_kit::test]
    fn note_filters_flatten_tree_and_tag_popover_escape(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let folder = vault.save_note_folder("Runbooks", None).unwrap();
        let host_id = Uuid::new_v4();
        let pinned_linked = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Nginx Check".into(),
                    folder_id: Some(folder.meta.id),
                    tags: vec!["pin".into(), "ops".into()],
                    linked_host_ids: vec![host_id],
                    body_markdown: SecretText::new("Check nginx config"),
                },
                None,
            )
            .unwrap();
        let unlinked = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Release Checklist".into(),
                    folder_id: None,
                    tags: vec!["release".into()],
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("Verify migrations"),
                },
                None,
            )
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let folder_row = SharedString::from(format!("note-folder-{}", folder.meta.id));
        let pinned_row = SharedString::from(format!("edit-saved-note-{}", pinned_linked.meta.id));
        let unlinked_row = SharedString::from(format!("edit-saved-note-{}", unlinked.meta.id));
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_notes_library(cx));
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_some());
            assert!(window.try_find(pinned_row.clone()).is_some());
            assert!(window.try_find(unlinked_row.clone()).is_some());

            // Pinned filter flattens tree.
            window.click("note-pinned", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(pinned_row.clone()).is_some());
            assert!(window.try_find(unlinked_row.clone()).is_none());

            // Linked / Unlinked filters flatten tree.
            window.click("note-linked", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(pinned_row.clone()).is_some());
            assert!(window.try_find(unlinked_row.clone()).is_none());

            window.click("note-general", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(pinned_row.clone()).is_none());
            assert!(window.try_find(unlinked_row.clone()).is_some());

            // Returning to All restores tree.
            window.click("note-notebook-root", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_some());

            // Search flattens tree; clearing restores tree.
            let search = shell.read(cx).notes.search.clone();
            search.update(cx, |input, cx| input.set_value("migrations", window, cx));
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(pinned_row.clone()).is_none());
            assert!(window.try_find(unlinked_row.clone()).is_some());
            window.click("note-search-clear", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_some());

            // Tag popover opens, Escape closes it, selecting tag filters flat list.
            window.click("note-tag-filter", cx);
            window.render_frame(cx);
            assert!(window.try_find("note-tag-menu").is_some());
            shell.update(cx, |shell, cx| {
                assert!(shell.handle_note_escape(window, cx));
            });
            window.render_frame(cx);
            assert!(window.try_find("note-tag-menu").is_none());

            window.click("note-tag-filter", cx);
            window.render_frame(cx);
            window.click("note-tag-choice-0", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            window.click("note-notebook-root", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row).is_some());
            window.remove_window();
        });
    }

    #[gpui_kit::test]
    fn ui_lock_preserves_unsaved_note_draft(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.mcp.enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Draft note".into(),
                    folder_id: None,
                    tags: Vec::new(),
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("Original body"),
                },
                None,
            )
            .unwrap();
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
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("rail-notes", cx);
            window.render_frame(cx);
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            let draft_entity = body.entity_id();
            edit_body(&body, "# Unsaved draft", window, cx);
            assert_eq!(body.read(cx).value(), "# Unsaved draft");

            shell.update(cx, |shell, cx| shell.lock_ui(window, cx));
            window.render_frame(cx);
            assert_eq!(vault.status(), pipit_core::VaultStatus::Unlocked);
            assert!(window.find("home-vault-form").visible());
            assert!(!shell.read(cx).notes.library);
            let body = shell.read(cx).notes.draft.as_ref().unwrap().body.clone();
            assert_eq!(body.read(cx).value(), "# Unsaved draft");
            assert_eq!(body.entity_id(), draft_entity);
            assert_eq!(
                vault
                    .list_notes()
                    .unwrap()
                    .into_iter()
                    .find(|saved| saved.meta.id == note.meta.id)
                    .unwrap()
                    .body_markdown
                    .expose(),
                "Original body"
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn note_folder_dropdown_floats_without_pushing_form(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = false)
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let folder = vault.save_note_folder("Ops", None).unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(720.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_notes_library(cx));
            window.render_frame(cx);
            window.click("new-note", cx);
            window.render_frame(cx);
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            let tags = window.find("note-draft-tags").bounds();
            let select = window.find("note-folder-select").bounds();
            window.click("note-folder-select", cx);
            let choices = window.find("note-folder-choices").bounds();
            assert!(choices.top() >= select.bottom());
            assert_eq!(window.find("note-draft-tags").bounds().top(), tags.top());
            window.click(("note-draft-folder", 1_usize), cx);
            let draft = shell.read(cx).notes.draft.as_ref().unwrap();
            assert_eq!(draft.folder, Some(folder.meta.id));
            assert!(!shell.read(cx).notes.folder_open);
        });
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[test]
    fn sanitize_export_filename_cleans_invalid_chars_and_deduplicates() {
        for (title, expected) in [
            ("笔记1", "笔记1.md"),
            ("部署v2", "部署v2.md"),
            ("📒", "📒.md"),
            ("笔记1.MD", "笔记1.md"),
            ("📒.md", "📒.md"),
            ("a", "a.md"),
        ] {
            assert_eq!(super::sanitize_export_filename(title, None), expected);
        }
        assert_eq!(
            super::sanitize_export_filename("Prod / Deploy: v2*?", None),
            "Prod Deploy v2.md"
        );
        assert_eq!(
            super::sanitize_export_filename("  ...  ", None),
            "note.md"
        );
        let fallback = Uuid::new_v4();
        assert_eq!(
            super::sanitize_export_filename("///", Some(fallback)),
            format!("{fallback}.md")
        );
        assert_eq!(
            super::sanitize_export_filename("Runbook.MD", None),
            "Runbook.md"
        );
        let long_title = "a".repeat(120);
        assert_eq!(super::sanitize_export_filename(&long_title, None).len(), 83);

        let make_note = |title: &str| NoteRecord {
            meta: VaultRecordMeta::new(Uuid::nil()),
            title: title.into(),
            folder_id: None,
            tags: Vec::new(),
            linked_host_ids: Vec::new(),
            body_markdown: SecretText::new("body"),
        };
        let entries = super::unique_export_filenames(&[
            make_note("Deploy Guide"),
            make_note("Deploy/Guide"),
            make_note("deploy guide"),
        ]);
        let names: Vec<_> = entries.into_iter().map(|(name, _)| name).collect();
        assert_eq!(
            names,
            vec!["Deploy Guide.md", "Deploy Guide-2.md", "deploy guide-3.md"]
        );
    }

    #[test]
    fn format_note_vault_error_localizes_known_errors() {
        use pipit_core::ResolvedLanguage;
        use pipit_vault::VaultError;

        assert_eq!(
            super::format_note_vault_error(ResolvedLanguage::ZhCn, &VaultError::RecordChanged),
            "笔记已被其他操作更新，请先确认内容或恢复原稿。"
        );
        assert_eq!(
            super::format_note_vault_error(
                ResolvedLanguage::ZhCn,
                &VaultError::InvalidNote("a folder with this name already exists")
            ),
            "同级目录中已存在同名笔记本。"
        );
        assert_eq!(
            super::format_note_vault_error(
                ResolvedLanguage::En,
                &VaultError::InvalidNote("folder must be empty before it can be deleted")
            ),
            "Notebook is not empty. Remove notes and subfolders first."
        );
        assert_eq!(
            super::note_card_summary("```sh\necho hi\n```", ResolvedLanguage::ZhCn),
            ("包含代码块".into(), true)
        );
        assert_eq!(
            super::note_card_summary("   \n  ", ResolvedLanguage::ZhCn),
            ("暂无正文内容".into(), true)
        );
        assert_eq!(
            super::snippet_title_from_code("Nginx 排障", "sh", 0, ResolvedLanguage::ZhCn),
            "Nginx 排障 · sh"
        );
    }

    #[gpui_kit::test]
    fn split_preview_toggles_between_read_split_and_edit_modes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Split test".into(),
                    folder_id: None,
                    tags: vec!["ops".into()],
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("# Heading\n\nSome content"),
                },
                None,
            )
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1280.), px(800.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_notes_library(cx));
            window.render_frame(cx);
            assert!(window.try_find("note-read-active").is_some());
            assert!(window.try_find("note-split-preview").is_some());
            window.click("note-split-preview", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).notes.split_preview);
            assert!(!shell.read(cx).notes.show_preview);
            assert!(window.try_find("note-split-live-preview").is_some());
            assert!(window.try_find("note-edit-active").is_some());
            window.click("note-toggle-preview", cx);
            window.render_frame(cx);
            assert!(!shell.read(cx).notes.split_preview);
            assert!(shell.read(cx).notes.show_preview);
            assert!(window.try_find("note-read-active").is_some());
            assert!(window.try_find("note-split-live-preview").is_none());
            window.remove_window();
        });
    }

    #[gpui_kit::test]
    fn note_folder_rename_updates_name_and_validates_duplicates(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let first = vault.save_note_folder("Alpha", None).unwrap();
        let _second = vault.save_note_folder("Beta", None).unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1280.), px(800.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.show_notes_library(cx);
                shell.note_folder_action(Some(first.meta.id), 1, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(shell.read(cx).notes.folder_name.read(cx).value(), "Alpha");
            let input = shell.read(cx).notes.folder_name.clone();
            input.update(cx, |input, cx| input.set_value("Beta", window, cx));
            window.click("note-folder-save", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).notes.error.is_some());
            input.update(cx, |input, cx| input.set_value("Gamma", window, cx));
            window.click("note-folder-save", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).notes.error.is_none());
            assert_eq!(
                vault
                    .list_note_folders()
                    .unwrap()
                    .into_iter()
                    .find(|f| f.meta.id == first.meta.id)
                    .unwrap()
                    .name,
                "Gamma"
            );
            window.remove_window();
        });
    }
}
