use std::collections::{HashMap, HashSet};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    ResolvedLanguage, SessionKind, SessionState, SnippetFolder, SnippetRecord, SnippetTriggerIndex,
    VaultRecordKind, VaultRecordMeta, VaultStatus, is_multiline, normalize_snippet_trigger,
};
use pipit_vault::service::LibraryEntry;
use uuid::Uuid;

use super::library_ui::{
    self as library, ButtonKind, LibraryMetrics, LibraryPalette, LibraryTree, RowOrder, SortOrder,
};
use super::{ActiveContextMenu, AppShell};

use crate::actions::shortcut_label;
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;

const SNIPPET_LANGUAGES: &[&str] = &[
    "bash",
    "powershell",
    "python",
    "sql",
    "yaml",
    "json",
    "java",
    "go",
    "rust",
    "javascript",
    "typescript",
    "markdown",
    "text",
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Scope {
    All,
    Favorites,
    Shortcuts,
    Folder(Uuid),
    Tag(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderDialog {
    Create(Option<Uuid>),
    Rename(Uuid),
}

enum TriggerStatus {
    Empty,
    Valid(String),
    Invalid,
    Duplicate(String),
}

struct Draft {
    folder_open: bool,
    language_open: bool,
    original: Option<SnippetRecord>,
    title: Entity<InputState>,
    description: Entity<InputState>,
    usage_notes: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<TextareaState>,
    trigger: Entity<InputState>,
    language: String,
    line_by_line: bool,
    folder: Option<Uuid>,
    _events: Vec<Subscription>,
}

impl Draft {
    fn tags(&self, cx: &App) -> Vec<String> {
        self.tags
            .read(cx)
            .value()
            .split([',', '，'])
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn changed(&self, cx: &App) -> bool {
        let title = self.title.read(cx).value().trim().to_owned();
        let description = self.description.read(cx).value().trim().to_owned();
        let usage_notes = self.usage_notes.read(cx).value().trim().to_owned();
        let body = self.body.read(cx).value().to_string();
        let tags = self.tags(cx);
        let trigger = self.trigger.read(cx).value().trim().to_owned();
        let language = normalize_language(Some(&self.language));
        match &self.original {
            Some(record) => {
                record.name != title
                    || record.description.as_deref().unwrap_or("") != description
                    || record.usage_notes.as_deref().unwrap_or("") != usage_notes
                    || normalize_language(record.language.as_deref()) != language
                    || record.body != body
                    || record.folder_id != self.folder
                    || record.tags != tags
                    || record.trigger.as_deref().unwrap_or("") != trigger
                    || record.send_line_by_line != (is_multiline(&body) && self.line_by_line)
            }
            None => {
                !title.is_empty()
                    || !description.is_empty()
                    || !usage_notes.is_empty()
                    || language != "bash"
                    || !body.trim().is_empty()
                    || !tags.is_empty()
                    || !trigger.is_empty()
            }
        }
    }

    fn record(&self, cx: &App) -> SnippetRecord {
        let mut record = self
            .original
            .clone()
            .unwrap_or_else(|| SnippetRecord::new("", ""));
        record.name = self.title.read(cx).value().trim().to_owned();
        record.description = optional_text(self.description.read(cx).value().trim());
        record.usage_notes = optional_text(self.usage_notes.read(cx).value().trim());
        record.language = optional_text(self.language.trim());
        record.body = self.body.read(cx).value().to_string();
        record.folder_id = self.folder;
        record.tags = self.tags(cx);
        record.trigger = optional_text(self.trigger.read(cx).value().trim());
        record.send_line_by_line = is_multiline(&record.body) && self.line_by_line;
        record
    }
}

pub(super) struct Snippets {
    pub library: bool,
    pub(super) search: Entity<InputState>,
    pub(super) folder_name: Entity<InputState>,
    scope: Scope,
    active_folder: Option<Uuid>,
    collapsed: HashSet<Uuid>,
    tag_menu_open: bool,
    folder_dialog: Option<FolderDialog>,
    selected: Option<Uuid>,
    selected_revision: Option<u64>,
    variables: Vec<(String, Entity<InputState>)>,
    _variable_events: Vec<Subscription>,
    detail_line_by_line: bool,
    sort_order: SortOrder,
    help_open: bool,
    menu_open: bool,
    draft: Option<Draft>,
    confirm_delete: Option<Uuid>,
    error: Option<String>,
    _search_events: Subscription,
    _folder_events: Subscription,
}

impl Snippets {
    pub(super) fn has_draft(&self) -> bool {
        self.draft.is_some()
    }
    pub(super) fn draft_id(&self) -> Option<Uuid> {
        self.draft_record().map(|(id, _)| id)
    }
    pub(super) fn draft_record(&self) -> Option<(Uuid, u64)> {
        self.draft
            .as_ref()
            .and_then(|d| d.original.as_ref())
            .map(|s| (s.meta.id, s.meta.revision))
    }
    pub fn new(lang: ResolvedLanguage, window: &mut Window, cx: &mut Context<AppShell>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search name, command, or tags…",
                "搜索名称、命令或标签…",
            ))
        });
        let folder_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Folder name", "文件夹名称"))
        });
        let search_events = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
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
                    this.submit_snippet_folder_dialog(window, cx);
                }
            },
        );
        Self {
            library: false,
            search,
            folder_name,
            scope: Scope::All,
            active_folder: None,
            collapsed: HashSet::new(),
            tag_menu_open: false,
            folder_dialog: None,
            selected: None,
            selected_revision: None,
            variables: Vec::new(),
            _variable_events: Vec::new(),
            detail_line_by_line: false,
            sort_order: SortOrder::Manual,
            help_open: false,
            menu_open: false,
            draft: None,
            confirm_delete: None,
            error: None,
            _search_events: search_events,
            _folder_events: folder_events,
        }
    }
}

impl AppShell {
    pub(super) fn refresh_snippet_index(&mut self) {
        let version = self.snippet_index.read().version().wrapping_add(1);
        let epoch = self.vault.read_epoch();
        let observed = epoch.load(std::sync::atomic::Ordering::Acquire);
        let records = self.vault.list_snippets().unwrap_or_default();
        let updated =
            SnippetTriggerIndex::build(version, &records).with_read_epoch_at(epoch, observed);
        let mut index = self.snippet_index.write();
        if !index.same_contents(&updated) {
            *index = updated;
        }
    }

    pub(super) fn show_snippets_library(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        self.enter_snippets_library(cx);
        if self.vault.status() == VaultStatus::Unlocked
            && let Err(error) = self.vault.migrate_snippet_groups()
        {
            self.snippets.error = Some(error.to_string());
        }
        self.refresh_snippet_index();
        cx.notify();
    }

    pub(super) fn enter_snippets_library(&mut self, cx: &mut Context<Self>) {
        if self.workspace_ui_locked() {
            return;
        }
        self.files.close();
        self.command_bar.snippet_popover = None;
        if self.active_view == super::ActiveWorkspaceView::Settings {
            self.active_view = super::ActiveWorkspaceView::HostsHome;
        }
        self.notes.library = false;
        self.active_right_tool = None;
        self.snippets.library = true;
        cx.notify();
    }

    pub(super) fn select_snippet(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .snippets
            .draft
            .as_ref()
            .and_then(|draft| draft.original.as_ref())
            .is_some_and(|snippet| snippet.meta.id == id)
        {
            return;
        }
        let record = self
            .vault
            .list_snippets()
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.meta.id == id);
        let Some(record) = record else { return };
        if !self.can_leave_snippet_draft(window, cx) {
            return;
        }
        self.select_snippet_record(record, window, cx);
    }

    pub(super) fn select_snippet_record(
        &mut self,
        record: SnippetRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = record.meta.id;
        self.snippets.variables = record
            .parameters()
            .into_iter()
            .map(|(name, default)| {
                let value = default.unwrap_or_default();
                (
                    name,
                    cx.new(|cx| InputState::new(window, cx).default_value(value)),
                )
            })
            .collect();
        self.snippets._variable_events = self
            .snippets
            .variables
            .iter()
            .map(|(_, input)| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        self.snippets.detail_line_by_line = is_multiline(&record.body) && record.send_line_by_line;
        self.snippets.menu_open = false;
        self.snippets.selected = Some(id);
        self.snippets.selected_revision = Some(record.meta.revision);
        self.snippets.draft = None;
        self.snippets.confirm_delete = None;
        self.snippets.error = None;
        cx.notify();
    }

    pub(super) fn focus_snippet_parameter(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self
            .snippets
            .variables
            .iter()
            .find(|(_, i)| i.read(cx).value().is_empty())
            .or_else(|| self.snippets.variables.first())
            .map(|(_, input)| input.focus_handle(cx));
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
    }

    fn active_running_terminal(
        &self,
        override_session: Option<pipit_core::SessionId>,
    ) -> Option<(pipit_core::SessionId, String)> {
        let sid = override_session
            .or_else(|| {
                self.command_bar
                    .terminal_expansion
                    .as_ref()
                    .map(|r| r.session_id)
            })
            .or(self.active_session)?;
        let handle = self.registry.get(sid)?;
        let meta = handle.metadata();
        (handle.kind() == SessionKind::Terminal && meta.state == SessionState::Running)
            .then_some((sid, meta.title.clone()))
    }

    fn trigger_status(&self, raw: &str, original_id: Option<Uuid>) -> TriggerStatus {
        match normalize_snippet_trigger(raw) {
            Ok(None) => TriggerStatus::Empty,
            Err(_) => TriggerStatus::Invalid,
            Ok(Some(normalized)) => {
                let duplicate = self
                    .vault
                    .list_snippets()
                    .unwrap_or_default()
                    .iter()
                    .any(|s| {
                        Some(s.meta.id) != original_id
                            && s.trigger.as_deref() == Some(normalized.as_str())
                    });
                if duplicate {
                    TriggerStatus::Duplicate(normalized)
                } else {
                    TriggerStatus::Valid(normalized)
                }
            }
        }
    }

    pub(super) fn edit_selected_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.snippets.selected
            && let Some(record) = self
                .vault
                .list_snippets()
                .unwrap_or_default()
                .into_iter()
                .find(|s| s.meta.id == id)
        {
            self.edit_snippet(Some(record), window, cx);
        }
    }

    pub(super) fn snippet_item_action(
        &mut self,
        id: Uuid,
        action: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_ui_locked() {
            return;
        }
        let Some(mut record) = self
            .vault
            .list_snippets()
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.meta.id == id)
        else {
            return;
        };
        match action {
            0 => {
                if self.snippets.selected != Some(id) {
                    self.select_snippet(id, window, cx);
                }
                if self.snippets.selected == Some(id) {
                    self.fill_selected_snippet(window, cx);
                }
            }
            1 => {
                if self.snippets.selected != Some(id) {
                    self.select_snippet(id, window, cx);
                }
                if self.snippets.selected == Some(id) {
                    self.copy_selected_snippet(cx);
                }
            }
            2 => {
                self.edit_snippet(Some(record), window, cx);
            }
            3 => {
                record.favorite = !record.favorite;
                let revision = self
                    .snippets
                    .draft
                    .as_ref()
                    .and_then(|draft| draft.original.as_ref())
                    .filter(|original| original.meta.id == id)
                    .map_or(record.meta.revision, |original| original.meta.revision);
                match self.vault.save_snippet_if_current(record, Some(revision)) {
                    Ok(saved) => {
                        if let Some(draft) = &mut self.snippets.draft
                            && draft
                                .original
                                .as_ref()
                                .is_some_and(|original| original.meta.id == id)
                        {
                            draft.original = Some(saved);
                        }
                        self.snippets.error = None;
                        self.refresh_snippet_index();
                    }
                    Err(e) => self.snippets.error = Some(e.to_string()),
                }
                cx.notify();
            }
            4 => {
                self.duplicate_snippet(record, window, cx);
            }
            5 => {
                self.snippets.confirm_delete = Some(id);
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn handle_snippet_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.snippets.menu_open || self.snippets.tag_menu_open {
            self.snippets.menu_open = false;
            self.snippets.tag_menu_open = false;
            cx.notify();
            return true;
        }
        if let Some(draft) = &mut self.snippets.draft
            && (draft.folder_open || draft.language_open)
        {
            draft.folder_open = false;
            draft.language_open = false;
            cx.notify();
            return true;
        }
        if self
            .snippets
            .draft
            .as_ref()
            .is_some_and(|draft| !draft.changed(cx))
        {
            self.cancel_snippet_draft(window, cx);
            return true;
        }
        false
    }

    pub(super) fn edit_snippet(
        &mut self,
        record: Option<SnippetRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.edit_snippet_focusing(record, false, window, cx)
    }

    fn edit_snippet_focusing(
        &mut self,
        record: Option<SnippetRecord>,
        focus_trigger: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace_ui_locked() {
            return false;
        }
        if let Some(existing) = &self.snippets.draft {
            let same = match (&existing.original, &record) {
                (Some(current), Some(next)) => current.meta.id == next.meta.id,
                (None, None) => true,
                _ => false,
            };
            if same {
                let focus = if focus_trigger {
                    existing.trigger.focus_handle(cx)
                } else {
                    existing.title.focus_handle(cx)
                };
                window.focus(&focus, cx);
                return true;
            }
            if !self.can_leave_snippet_draft(window, cx) {
                return false;
            }
        }
        let title = record.as_ref().map_or_else(String::new, |s| s.name.clone());
        let description = record
            .as_ref()
            .and_then(|s| s.description.clone())
            .unwrap_or_default();
        let usage_notes = record
            .as_ref()
            .and_then(|s| s.usage_notes.clone())
            .unwrap_or_default();
        let language = normalize_language(record.as_ref().and_then(|s| s.language.as_deref()));
        let body = record.as_ref().map_or_else(String::new, |s| s.body.clone());
        let tags = record
            .as_ref()
            .map_or_else(String::new, |s| s.tags.join(", "));
        let folder = record.as_ref().map_or_else(
            || match self.snippets.scope {
                Scope::Folder(id) => Some(id),
                _ => self.snippets.active_folder,
            },
            |s| s.folder_id,
        );
        let trigger = record
            .as_ref()
            .and_then(|s| s.trigger.clone())
            .unwrap_or_default();
        let line_by_line =
            is_multiline(&body) && record.as_ref().is_some_and(|s| s.send_line_by_line);
        let lang = self.lang();
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "e.g. Tail container logs", "例如：查看容器日志"))
                .default_value(title)
        });
        let description = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "Short summary (optional)",
                    "一句话说明用途（可选）",
                ))
                .default_value(description)
        });
        let usage_notes = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "Usage tips or caveats (optional)",
                    "使用提醒或注意事项（可选）",
                ))
                .default_value(usage_notes)
        });
        let tags = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Separate tags with commas", "用逗号分隔"))
                .default_value(tags)
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(6)
                .placeholder("docker logs -f {{service}}")
                .default_value(body)
        });
        let trigger = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Unique, e.g. dlog", "唯一缩写，如 dlog"))
                .default_value(trigger)
        });
        let notify = |_this: &mut AppShell,
                      _input: Entity<InputState>,
                      event: &InputEvent,
                      cx: &mut Context<AppShell>| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        };
        let events = vec![
            cx.subscribe(&title, notify),
            cx.subscribe(&description, notify),
            cx.subscribe(&usage_notes, notify),
            cx.subscribe(&tags, notify),
            cx.subscribe(&body, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if !is_multiline(&input.read(cx).value())
                        && let Some(draft) = &mut this.snippets.draft
                    {
                        draft.line_by_line = false;
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(&trigger, notify),
        ];
        self.snippets.draft = Some(Draft {
            folder_open: false,
            language_open: false,
            original: record,
            folder,
            trigger,
            language,
            line_by_line,
            title,
            description,
            usage_notes,
            tags,
            body,
            _events: events,
        });
        self.snippets.menu_open = false;
        self.snippets.tag_menu_open = false;
        let focus = {
            let draft = self.snippets.draft.as_ref().unwrap();
            if focus_trigger {
                draft.trigger.focus_handle(cx)
            } else {
                draft.title.focus_handle(cx)
            }
        };
        window.focus(&focus, cx);
        self.snippets.confirm_delete = None;
        self.snippets.error = None;
        cx.notify();
        true
    }

    pub(super) fn save_snippet_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(draft) = &self.snippets.draft else {
            return false;
        };
        let name = draft.title.read(cx).value().trim().to_owned();
        let body = draft.body.read(cx).value().to_string();
        if name.is_empty() || body.trim().is_empty() {
            self.snippets.error = Some(
                tr(
                    self.lang(),
                    "Enter a name and command.",
                    "请填写片段名称和命令。",
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        let mut record = draft
            .original
            .clone()
            .unwrap_or_else(|| SnippetRecord::new("", ""));
        record.name = name;
        record.description = optional_text(draft.description.read(cx).value().trim());
        record.usage_notes = optional_text(draft.usage_notes.read(cx).value().trim());
        record.language = optional_text(draft.language.trim());
        record.body = body;
        record.folder_id = draft.folder;
        record.tags = draft
            .tags
            .read(cx)
            .value()
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        record.trigger = Some(draft.trigger.read(cx).value().to_string());
        record.send_line_by_line = is_multiline(&record.body) && draft.line_by_line;
        let expected_revision = draft.original.as_ref().map(|s| s.meta.revision);
        match self
            .vault
            .save_snippet_if_current(record, expected_revision)
        {
            Ok(saved) => {
                self.refresh_snippet_index();
                self.snippets.draft = None;
                self.snippets.error = None;
                let folders = self.vault.list_snippet_folders().unwrap_or_default();
                let visible = match &self.snippets.scope {
                    Scope::All => true,
                    Scope::Favorites => saved.favorite,
                    Scope::Shortcuts => saved.trigger.is_some(),
                    Scope::Folder(id) => in_folder(saved.folder_id, *id, &folders),
                    Scope::Tag(tag) => saved.tags.contains(tag),
                };
                if !visible {
                    self.snippets.scope = Scope::All;
                }
                if let Some(folder_id) = saved.folder_id {
                    expand_folder_ancestors(&folders, folder_id, &mut self.snippets.collapsed);
                    self.snippets.active_folder = Some(folder_id);
                }
                self.select_snippet(saved.meta.id, window, cx);
                window.focus(&self.focus_handle, cx);
                cx.notify();
                true
            }
            Err(error) => {
                self.snippets.error = Some(match error {
                    pipit_vault::VaultError::InvalidSnippetTrigger => tr(
                        self.lang(),
                        "Use 1–32 ASCII characters; start with a letter or _.",
                        "缩写须为 1–32 位英文字母、数字、_、. 或 -，并以字母或 _ 开头。",
                    )
                    .to_owned(),
                    pipit_vault::VaultError::DuplicateSnippetTrigger => tr(
                        self.lang(),
                        "This trigger is already in use. Your draft has been kept.",
                        "缩写已被其他片段使用，草稿已保留，请修改缩写。",
                    )
                    .to_owned(),
                    _ => error.to_string(),
                });
                cx.notify();
                false
            }
        }
    }

    pub(super) fn can_leave_snippet_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(draft) = self.snippets.draft.as_ref() else {
            return true;
        };
        if draft.changed(cx) {
            return self.save_snippet_draft(window, cx);
        }
        self.snippets.draft = None;
        self.snippets.error = None;
        true
    }

    fn cancel_snippet_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snippets.draft = None;
        self.snippets.error = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn new_snippet_from_code_with_language(
        &mut self,
        title: String,
        body: String,
        language: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.show_snippets_library(cx);
        if !self.edit_snippet(None, window, cx) {
            return false;
        }
        if let Some(draft) = &mut self.snippets.draft {
            draft
                .title
                .update(cx, |input, cx| input.set_value(title, window, cx));
            draft
                .body
                .update(cx, |input, cx| input.set_value(body, window, cx));
            if let Some(lang) = language {
                draft.language = normalize_language(Some(&lang));
            }
        }
        true
    }

    fn duplicate_snippet(
        &mut self,
        record: SnippetRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.new_snippet_from_code_with_language(
            format!("{} {}", record.name, tr(self.lang(), "copy", "副本")),
            record.body.clone(),
            record.language.clone(),
            window,
            cx,
        ) {
            return;
        }
        if let Some(draft) = &mut self.snippets.draft {
            draft.folder = record.folder_id;
            draft.line_by_line = is_multiline(&record.body) && record.send_line_by_line;
            draft
                .tags
                .update(cx, |s, cx| s.set_value(record.tags.join(", "), window, cx));
            if let Some(desc) = record.description {
                draft
                    .description
                    .update(cx, |s, cx| s.set_value(desc, window, cx));
            }
            if let Some(notes) = record.usage_notes {
                draft
                    .usage_notes
                    .update(cx, |s, cx| s.set_value(notes, window, cx));
            }
        }
        cx.notify();
    }

    pub(super) fn copy_selected_snippet(&mut self, cx: &mut Context<Self>) {
        if self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        let Some(record) = self
            .vault
            .list_snippets()
            .unwrap_or_default()
            .into_iter()
            .find(|s| {
                Some(s.meta.id) == self.snippets.selected
                    && Some(s.meta.revision) == self.snippets.selected_revision
            })
        else {
            return;
        };
        let values: Vec<_> = self
            .snippets
            .variables
            .iter()
            .map(|(key, input)| (key.clone(), input.read(cx).value().to_string()))
            .collect();
        if missing_required_params(&record, &values) {
            self.snippets.error = Some(
                tr(
                    self.lang(),
                    "Fill in the required parameters first.",
                    "请先填写必需的参数。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        self.snippets.error = None;
        cx.write_to_clipboard(ClipboardItem::new_string(record.render(&values)));
        self.toast_message = Some(
            tr(
                self.lang(),
                "Snippet copied to clipboard",
                "快捷片段已复制到剪贴板",
            )
            .into(),
        );
        cx.notify();
    }

    fn run_selected_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_selected_snippet(true, window, cx);
    }

    pub(super) fn fill_selected_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_selected_snippet(false, window, cx);
    }

    fn send_selected_snippet(
        &mut self,
        execute: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.command_bar.invalid_expansion {
            self.snippets.error = Some(
                tr(
                    self.lang(),
                    "The source input changed. Cancel and take the snippet again.",
                    "源会话输入已变化，请取消后重新取用片段。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let Some(record) = self
            .vault
            .list_snippets()
            .unwrap_or_default()
            .into_iter()
            .find(|s| Some(s.meta.id) == self.snippets.selected)
        else {
            return;
        };
        let values: Vec<_> = self
            .snippets
            .variables
            .iter()
            .map(|(name, input)| (name.clone(), input.read(cx).value().to_string()))
            .collect();
        if missing_required_params(&record, &values) {
            self.snippets.error = Some(
                tr(
                    self.lang(),
                    "Fill in the required parameters first.",
                    "请先填写必需的参数。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let target_override = self
            .command_bar
            .terminal_expansion
            .as_ref()
            .map(|r| r.session_id);
        let Some((target_session, _)) = self.active_running_terminal(target_override) else {
            self.snippets.error = Some(
                tr(
                    self.lang(),
                    "Open or select a connected terminal first.",
                    "请先打开或选择一个已连接的终端。",
                )
                .into(),
            );
            cx.notify();
            return;
        };
        let mut body = record.render(&values);
        let terminal_expansion = self.command_bar.terminal_expansion.take();
        if let Some(request) = &terminal_expansion {
            if request.snippet_id != record.meta.id || !self.terminal_expansion_valid(request) {
                self.command_bar.terminal_expansion = terminal_expansion;
                self.snippets.error = Some(
                    tr(
                        self.lang(),
                        "The source input changed. Cancel and take the snippet again.",
                        "源会话输入已变化，请取消后重新取用片段。",
                    )
                    .into(),
                );
                cx.notify();
                return;
            }
            let mut full = request.context.text.clone();
            full.replace_range(request.range.clone(), &body);
            body = full;
        }
        self.snippets.error = None;
        self.snippets.library = false;
        self.focus_workspace(window, cx);

        if !execute && is_multiline(&body) && self.snippets.detail_line_by_line {
            if let Some(request) = terminal_expansion {
                self.active_modal = Some(super::ActiveModal::SnippetLinesConfirm {
                    request: Some(request),
                    text: pipit_core::SecretText::new(body),
                    draft_targets: Vec::new(),
                    draft_source: None,
                });
                window.focus(&self.focus_handle, cx);
                cx.notify();
                return;
            }
            if let Some(runtime) = self
                .registry
                .get(target_session)
                .filter(|h| h.metadata().state == SessionState::Running)
                .and_then(|h| h.runtime_as::<pipit_terminal::TerminalSession>())
            {
                self.active_modal = Some(super::ActiveModal::SnippetLinesConfirm {
                    request: None,
                    text: pipit_core::SecretText::new(body),
                    draft_targets: vec![(target_session, std::sync::Arc::downgrade(&runtime))],
                    draft_source: Some((record.meta.id, record.meta.revision)),
                });
                window.focus(&self.focus_handle, cx);
                cx.notify();
                return;
            }
        }

        if let Some(request) = &terminal_expansion {
            if let Some(session) = self
                .registry
                .get(request.session_id)
                .and_then(|h| h.runtime_as::<pipit_terminal::TerminalSession>())
            {
                let _ = session.clear_shell_input(&request.context);
            }
        }
        let sent = if execute {
            self.run_in_terminal(Some(target_session), &body, window, cx)
        } else {
            self.fill_terminal_input(Some(target_session), &body, window, cx)
        };
        if sent {
            self.local_history.use_snippet(
                self.vault.local_history_vault_id().unwrap_or_default(),
                record.meta.id,
                pipit_core::now_ms().max(0) as u64,
            );
        }
    }

    pub(super) fn snippet_folder_action(
        &mut self,
        folder: Option<Uuid>,
        action: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.snippets.error = None;
        match action {
            0 => {
                self.snippets.folder_dialog = Some(FolderDialog::Create(folder));
                if let Some(id) = folder {
                    self.snippets.collapsed.remove(&id);
                }
                self.snippets.tag_menu_open = false;
                self.snippets
                    .folder_name
                    .update(cx, |input, cx| input.set_value("", window, cx));
                let focus = self.snippets.folder_name.focus_handle(cx);
                window.focus(&focus, cx);
            }
            1 => {
                if let Some(id) = folder
                    && let Some(existing) = self
                        .vault
                        .list_snippet_folders()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|f| f.meta.id == id)
                {
                    self.snippets.folder_dialog = Some(FolderDialog::Rename(id));
                    self.snippets
                        .folder_name
                        .update(cx, |input, cx| input.set_value(existing.name, window, cx));
                    let focus = self.snippets.folder_name.focus_handle(cx);
                    window.focus(&focus, cx);
                }
            }
            2 => {
                if let Some(id) = folder {
                    let parent = self
                        .vault
                        .list_snippet_folders()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|f| f.meta.id == id)
                        .and_then(|f| f.parent_id);
                    match self.vault.delete_snippet_folder(id) {
                        Ok(()) => {
                            if self.snippets.scope == Scope::Folder(id) {
                                self.snippets.scope = Scope::All;
                            }
                            if self.snippets.active_folder == Some(id) {
                                self.snippets.active_folder = parent;
                            }
                            self.snippets.collapsed.remove(&id);
                            if let Some(draft) = &mut self.snippets.draft
                                && draft.folder == Some(id)
                            {
                                draft.folder = None;
                            }
                            if matches!(
                                self.snippets.folder_dialog,
                                Some(FolderDialog::Rename(target))
                                    | Some(FolderDialog::Create(Some(target)))
                                    if target == id
                            ) {
                                self.snippets.folder_dialog = None;
                            }
                        }
                        Err(error) => {
                            self.snippets.error = Some(
                                if matches!(error, pipit_vault::VaultError::InvalidSnippet(_)) {
                                    tr(
                                        self.lang(),
                                        "A folder must be empty before deletion.",
                                        "文件夹内有片段或子文件夹，清空后才能删除。",
                                    )
                                    .to_owned()
                                } else {
                                    error.to_string()
                                },
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn submit_snippet_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.snippets.folder_dialog else {
            return;
        };
        let name = self.snippets.folder_name.read(cx).value().trim().to_owned();
        let result = match dialog {
            FolderDialog::Create(parent) => self.vault.save_snippet_folder(&name, parent),
            FolderDialog::Rename(id) => self.vault.rename_snippet_folder(id, &name),
        };
        match result {
            Ok(folder) => {
                if matches!(dialog, FolderDialog::Create(_)) {
                    let folders = self.vault.list_snippet_folders().unwrap_or_default();
                    if let Some(parent_id) = folder.parent_id {
                        expand_folder_ancestors(&folders, parent_id, &mut self.snippets.collapsed);
                    }
                    self.snippets.active_folder = Some(folder.meta.id);
                    if !matches!(self.snippets.scope, Scope::All) {
                        self.snippets.scope = Scope::All;
                    }
                }
                self.snippets.folder_dialog = None;
                self.snippets
                    .folder_name
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.snippets.error = None;
            }
            Err(error) => {
                self.snippets.error =
                    Some(snippet_folder_error_message(self.lang(), &name, &error));
            }
        }
        cx.notify();
    }

    pub(super) fn finish_snippet_drop(
        &mut self,
        source: LibraryEntry,
        parent: Option<Uuid>,
        saved: Option<VaultRecordMeta>,
    ) {
        if source.kind == VaultRecordKind::Snippet {
            self.snippets.sort_order = SortOrder::Manual;
            if let Some(folder) = parent {
                self.snippets.collapsed.remove(&folder);
            }
        }
        if let Some(meta) = saved {
            if let Some(draft) = &mut self.snippets.draft
                && let Some(original) = &mut draft.original
                && original.meta.id == source.id
                && original.meta.revision == source.revision
            {
                original.meta = meta;
                original.folder_id = parent;
                original.group = None;
                draft.folder = parent;
            }
            self.refresh_snippet_index();
        }
    }

    fn snippet_folder_row(
        &self,
        folders: &[SnippetFolder],
        folder: &SnippetFolder,
        count: usize,
        expandable: bool,
        tree: &LibraryTree,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = LibraryPalette::current(cx);
        let target = folder.meta.id;
        let selected = self.snippets.active_folder == Some(target);
        let collapsed = self.snippets.collapsed.contains(&target);
        let label = folder.name.clone();
        h_flex()
            .id(SharedString::from(format!("snippet-folder-{target}")))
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
                    this.active_context_menu = Some(ActiveContextMenu::SnippetFolder {
                        folder_id: Some(target),
                        position: event.position,
                    });
                    this.context_menu_selected = 0;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.snippets.active_folder = Some(target);
                if expandable && !this.snippets.collapsed.remove(&target) {
                    this.snippets.collapsed.insert(target);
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
                    .id(SharedString::from(format!("snippet-folder-slot-{target}")))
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
                                this.snippets.active_folder = Some(target);
                                if !this.snippets.collapsed.remove(&target) {
                                    this.snippets.collapsed.insert(target);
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
                    .id(SharedString::from(format!("snippet-folder-icon-{target}")))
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

    fn snippet_item_row(
        &self,
        snippet: &SnippetRecord,
        folders: &[SnippetFolder],
        ambiguous_triggers: &HashSet<String>,
        tree_depth: usize,
        tree: Option<&LibraryTree>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = LibraryPalette::current(cx);
        let id = snippet.meta.id;
        let favorite = snippet.favorite;
        let line_by_line = is_multiline(&snippet.body) && snippet.send_line_by_line;
        let selected = if self.snippets.draft.is_some() {
            self.snippets
                .draft
                .as_ref()
                .and_then(|draft| draft.original.as_ref())
                .is_some_and(|current| current.meta.id == id)
        } else {
            self.snippets.selected == Some(id)
        };
        let star = library::item_toggle(
            SharedString::from(format!("snippet-star-{id}")),
            "star",
            tr(
                lang,
                if favorite { "Unfavorite" } else { "Favorite" },
                if favorite { "取消收藏" } else { "收藏" },
            ),
            favorite,
            selected,
            palette,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if this
                    .snippets
                    .draft
                    .as_ref()
                    .and_then(|draft| draft.original.as_ref())
                    .is_some_and(|snippet| snippet.meta.id == id)
                {
                    return;
                }
                if let Some(mut record) = this
                    .vault
                    .list_snippets()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|s| s.meta.id == id)
                {
                    record.favorite = !record.favorite;
                    let revision = record.meta.revision;
                    match this.vault.save_snippet_if_current(record, Some(revision)) {
                        Ok(_) => this.refresh_snippet_index(),
                        Err(e) => this.snippets.error = Some(e.to_string()),
                    };
                }
                cx.notify();
            }),
        );
        let param_count = snippet.parameters().len();
        let folder_badge = if tree.is_none() {
            snippet
                .folder_id
                .and_then(|fid| folders.iter().find(|f| f.meta.id == fid))
                .map(|f| f.name.clone())
        } else {
            None
        };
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
                        "code",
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
                            .child(snippet.name.clone()),
                    )
                    .when_some(snippet.trigger.as_ref(), |row, trigger| {
                        let conflicting = ambiguous_triggers.contains(trigger);
                        row.child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(72.))
                                .truncate()
                                .font_family(library::mono())
                                .text_size(palette.style.font_micro())
                                .px(px(4.))
                                .py(px(0.))
                                .rounded(palette.style.radius_badge())
                                .bg(if conflicting {
                                    palette.red.opacity(0.12)
                                } else {
                                    palette.soft
                                })
                                .text_color(if conflicting {
                                    palette.red
                                } else {
                                    palette.accent
                                })
                                .child(trigger.clone()),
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(library::mono())
                            .text_size(palette.style.font_micro())
                            .line_height(palette.style.line_height(15.))
                            .text_color(palette.muted)
                            .opacity(0.85)
                            .child(first_non_empty_line(&snippet.body).to_owned()),
                    )
                    .when_some(folder_badge, |row, label| {
                        row.child(
                            library::badge(label, "", palette)
                                .flex_shrink_0()
                                .max_w(px(80.))
                                .truncate()
                                .px(px(5.))
                                .py(px(0.)),
                        )
                    })
                    .when(param_count > 0, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(2.))
                                .items_center()
                                .font_family(library::mono())
                                .text_size(palette.style.font_micro())
                                .text_color(palette.dim)
                                .child(library::icon("braces", 11., palette.dim))
                                .child(param_count.to_string()),
                        )
                    }),
            );
        h_flex()
            .id(SharedString::from(format!("snippet-row-{id}")))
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
                    this.active_context_menu = Some(ActiveContextMenu::SnippetItem {
                        snippet_id: id,
                        favorite,
                        line_by_line,
                        position: event.position,
                    });
                    this.context_menu_selected = 0;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.select_snippet(id, window, cx)))
            .when(tree_depth > 0, |row| {
                row.child(library::item_guides(tree_depth, palette))
            })
            .child(content)
            .when_some(tree, |row, tree| {
                tree.items.bind(
                    row,
                    &snippet.meta,
                    snippet.folder_id,
                    snippet.name.clone(),
                    cx,
                )
            })
            .test_support()
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_snippet_tree_branch(
        &self,
        parent: Option<Uuid>,
        depth: usize,
        folders: &[SnippetFolder],
        all: &[SnippetRecord],
        sorted: &[SnippetRecord],
        ambiguous_triggers: &HashSet<String>,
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
                .filter(|s| in_folder(s.folder_id, fid, folders))
                .count();
            let has_children = folders.iter().any(|f| f.parent_id == Some(fid));
            let direct_items: Vec<&SnippetRecord> = sorted
                .iter()
                .filter(|s| s.folder_id == Some(fid))
                .collect();
            let expandable = has_children || !direct_items.is_empty();
            out.push(self.snippet_folder_row(folders, folder, count, expandable, tree, cx));
            if expandable && !self.snippets.collapsed.contains(&fid) {
                self.render_snippet_tree_branch(
                    Some(fid),
                    depth + 1,
                    folders,
                    all,
                    sorted,
                    ambiguous_triggers,
                    tree,
                    seen,
                    out,
                    cx,
                );
                for snippet in direct_items {
                    out.push(self.snippet_item_row(
                        snippet,
                        folders,
                        ambiguous_triggers,
                        depth + 1,
                        Some(tree),
                        cx,
                    ));
                }
            }
        }
    }

    fn switch_snippet_scope(&mut self, target: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.snippets.tag_menu_open = false;
        if !self.can_leave_snippet_draft(window, cx) {
            return;
        }
        if matches!(target, Scope::All) {
            self.snippets.active_folder = None;
        }
        if self.snippets.scope != target {
            self.snippets.scope = target;
            self.snippets.selected = None;
            self.snippets.variables.clear();
            self.snippets.error = None;
        }
        cx.notify();
    }

    pub(super) fn render_snippets_library(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = LibraryPalette::current(cx);
        let metrics = LibraryMetrics::new(f32::from(window.viewport_size().width));
        let mut folders = self.vault.list_snippet_folders().unwrap_or_default();
        folders.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        let mut all = self.vault.list_snippets().unwrap_or_default();
        all.sort_by(|a, b| b.meta.updated_at_ms.cmp(&a.meta.updated_at_ms));
        if self.snippets.draft.is_none()
            && let Some(record) = all.iter().find(|s| {
                Some(s.meta.id) == self.snippets.selected
                    && Some(s.meta.revision) != self.snippets.selected_revision
            })
        {
            let names: Vec<_> = record.placeholders();
            let previous: Vec<_> = self
                .snippets
                .variables
                .iter()
                .map(|(name, _)| name.clone())
                .collect();
            if names != previous {
                self.select_snippet_record(record.clone(), window, cx);
            } else {
                self.snippets.selected_revision = Some(record.meta.revision);
            }
        }
        let query = self.snippets.search.read(cx).value().trim().to_lowercase();
        let mut filtered: Vec<_> = all
            .iter()
            .filter(|snippet| {
                let in_scope = match &self.snippets.scope {
                    Scope::All => true,
                    Scope::Favorites => snippet.favorite,
                    Scope::Shortcuts => snippet.trigger.is_some(),
                    Scope::Folder(id) => in_folder(snippet.folder_id, *id, &folders),
                    Scope::Tag(tag) => snippet.tags.contains(tag),
                };
                in_scope
                    && (query.is_empty()
                        || snippet.name.to_lowercase().contains(&query)
                        || snippet.body.to_lowercase().contains(&query)
                        || snippet
                            .trigger
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&query))
                        || snippet
                            .description
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&query))
                        || snippet
                            .usage_notes
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&query))
                        || snippet
                            .tags
                            .iter()
                            .any(|tag| tag.to_lowercase().contains(&query)))
            })
            .cloned()
            .collect();
        let item_order = self
            .vault
            .library_order(VaultRecordKind::Snippet)
            .unwrap_or_default();
        let sort = self.snippets.sort_order.effective(&item_order);
        match sort {
            SortOrder::Updated | SortOrder::Manual => {}
            SortOrder::Title => filtered.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            }),
            SortOrder::MostUsed => {
                let vault_id = self.vault.local_history_vault_id().unwrap_or_default();
                let usage_map: HashMap<Uuid, (u64, u64)> = self
                    .local_history
                    .snapshot()
                    .map(|snapshot| {
                        snapshot
                            .snippet_usage()
                            .iter()
                            .filter(|u| u.vault_id == vault_id)
                            .map(|u| (u.snippet_id, (u.last_used_ms, u.count)))
                            .collect()
                    })
                    .unwrap_or_default();
                filtered.sort_by(|a, b| {
                    let ua = usage_map.get(&a.meta.id).copied().unwrap_or((0, 0));
                    let ub = usage_map.get(&b.meta.id).copied().unwrap_or((0, 0));
                    ub.cmp(&ua)
                        .then_with(|| b.meta.updated_at_ms.cmp(&a.meta.updated_at_ms))
                });
            }
        }
        let has_manual = !item_order.ids.is_empty();
        let folder_order = self
            .vault
            .library_order(VaultRecordKind::SnippetFolder)
            .unwrap_or_default();
        let tree = LibraryTree {
            folders: RowOrder::new(
                &self.vault,
                VaultRecordKind::SnippetFolder,
                &mut folders,
                |folder| folder.meta.id,
                &folder_order,
                true,
            ),
            items: RowOrder::new(
                &self.vault,
                VaultRecordKind::Snippet,
                &mut filtered,
                |item| item.meta.id,
                &item_order,
                sort == SortOrder::Manual,
            ),
        };

        let ambiguous_triggers: HashSet<String> = self
            .snippet_index
            .read()
            .ambiguous_triggers()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if self.snippets.draft.is_none()
            && self
                .snippets
                .selected
                .is_some_and(|id| !filtered.iter().any(|snippet| snippet.meta.id == id))
        {
            self.snippets.selected = None;
            self.snippets.variables.clear();
        }
        if self.snippets.draft.is_none()
            && self.snippets.selected.is_none()
            && let Some(first) = filtered.first()
        {
            self.select_snippet(first.meta.id, window, cx);
        }
        let create = |id, small, cx: &mut Context<Self>| {
            library::button(
                id,
                tr(lang, "New snippet", "新建片段"),
                Some("plus"),
                ButtonKind::Primary,
                small,
                palette,
                cx,
            )
            .when(small, |btn| btn.px(px(8.)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.snippets.tag_menu_open = false;
                this.edit_snippet(None, window, cx);
            }))
        };
        let mut tag_counts: HashMap<String, usize> = HashMap::new();
        for tag in all.iter().flat_map(|s| s.tags.iter()) {
            *tag_counts.entry(tag.clone()).or_insert(0) += 1;
        }
        let mut sorted_tags: Vec<(String, usize)> = tag_counts.into_iter().collect();
        sorted_tags.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
                .then_with(|| a.0.cmp(&b.0))
        });
        let active_tag = match &self.snippets.scope {
            Scope::Tag(tag) => Some(tag.clone()),
            _ => None,
        };
        let is_tree_mode = query.is_empty() && matches!(self.snippets.scope, Scope::All);
        let pane_actions = h_flex()
            .flex_shrink_0()
            .gap(px(2.))
            .items_center()
            .child(
                library::icon_button(
                    "snippet-add-folder",
                    "folder-plus",
                    tr(lang, "New folder", "新建文件夹"),
                    false,
                    palette,
                    cx,
                )
                .tooltip(tr(lang, "New folder", "新建文件夹"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.snippet_folder_action(this.snippets.active_folder, 0, window, cx);
                })),
            )
            .child(
                library::icon_button(
                    "snippet-help",
                    "info",
                    tr(lang, "Usage guide", "使用说明"),
                    false,
                    palette,
                    cx,
                )
                .tooltip(tr(lang, "Usage guide", "使用说明"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.snippets.tag_menu_open = false;
                    this.snippets.help_open = true;
                    cx.notify();
                })),
            )
            .child(create("snippet-header-new", true, cx).ml(px(2.)));
        let pane_header = library::pane_header(
            "snippet-pane-header",
            tr(lang, "Snippets", "快捷片段"),
            all.len(),
            pane_actions.into_any_element(),
            palette,
        );
        let tag_button_label = active_tag
            .as_deref()
            .map_or_else(|| tr(lang, "Tags", "标签").to_owned(), |t| format!("#{t}"));
        let mut tag_switcher = h_flex().relative().flex_shrink_0().child(
            library::filter_chip(
                "snippet-tag-filter",
                tag_button_label,
                Some("down"),
                active_tag.is_some() || self.snippets.tag_menu_open,
                palette,
                cx,
            )
            .max_w(px(116.))
            .tooltip(tr(lang, "Filter by tag", "按标签筛选"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.snippets.tag_menu_open = !this.snippets.tag_menu_open;
                cx.notify();
            })),
        );
        if self.snippets.tag_menu_open {
            let mut menu = v_flex()
                .id("snippet-tag-menu")
                .w(px(196.))
                .max_h(px(260.))
                .overflow_y_scroll()
                .gap(px(2.));
            menu = menu.child(
                library::button(
                    "snippet-tag-all",
                    tr(lang, "All tags", "全部标签"),
                    None,
                    if active_tag.is_none() {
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
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_snippet_scope(Scope::All, window, cx);
                })),
            );
            if !sorted_tags.is_empty() {
                menu = menu.child(div().my(px(2.)).w_full().h(px(1.)).bg(palette.line));
                for (index, (tag, count)) in sorted_tags.iter().enumerate() {
                    let tag_value = tag.clone();
                    let active = active_tag.as_ref() == Some(tag);
                    menu = menu.child(
                        library::button(
                            SharedString::from(format!("snippet-tag-choice-{index}")),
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let target = if matches!(&this.snippets.scope, Scope::Tag(cur) if cur == &tag_value)
                            {
                                Scope::All
                            } else {
                                Scope::Tag(tag_value.clone())
                            };
                            this.switch_snippet_scope(target, window, cx);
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
                    .child(menu.smooth_y_scroll("snippet-tag-menu")),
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
                    "snippet-root",
                    tr(lang, "All", "全部"),
                    None,
                    self.snippets.scope == Scope::All,
                    palette,
                    cx,
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.active_context_menu = Some(ActiveContextMenu::SnippetFolder {
                            folder_id: None,
                            position: event.position,
                        });
                        this.context_menu_selected = 0;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_snippet_scope(Scope::All, window, cx);
                })),
            )
            .child(
                library::filter_chip(
                    "snippet-favorites",
                    tr(lang, "Favorites", "收藏"),
                    None,
                    self.snippets.scope == Scope::Favorites,
                    palette,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_snippet_scope(Scope::Favorites, window, cx);
                })),
            )
            .child(
                library::filter_chip(
                    "snippet-shortcuts",
                    tr(lang, "Triggers", "缩写"),
                    None,
                    self.snippets.scope == Scope::Shortcuts,
                    palette,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_snippet_scope(Scope::Shortcuts, window, cx);
                })),
            )
            .child(div().flex_1())
            .child(tag_switcher);
        let list_head = v_flex()
            .flex_shrink_0()
            .px(px(12.))
            .pb(px(8.))
            .child(library::search_box(
                "snippet-search-clear",
                &self.snippets.search,
                !query.is_empty(),
                tr(lang, "Clear search", "清空搜索"),
                shortcut_label("⌘K", "Ctrl+K"),
                palette,
                cx.listener(|this, _, window, cx| {
                    this.snippets
                        .search
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    cx.notify();
                }),
            ))
            .child(filter_row)
            .child(
                h_flex()
                    .mt(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .text_size(palette.style.font_micro())
                    .line_height(palette.style.line_height(16.))
                    .text_color(palette.dim)
                    .child(if is_tree_mode {
                        format!(
                            "{} {}",
                            all.len(),
                            tr(lang, "items", "项")
                        )
                    } else if lang.is_zh() {
                        format!("匹配 {} 项", filtered.len())
                    } else {
                        format!("{} matches", filtered.len())
                    })
                    .child(div().flex_1())
                    .child(
                        library::button(
                            "snippet-sort",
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
                            this.snippets.sort_order = sort.next(true, has_manual);
                            cx.notify();
                        })),
                    ),
            );
        let mut rows = v_flex()
            .id("snippet-list-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(8.))
            .pb(px(10.));
        if is_tree_mode {
            let mut tree_elements = Vec::new();
            let mut seen_folders = HashSet::new();
            self.render_snippet_tree_branch(
                None,
                0,
                &folders,
                &all,
                &filtered,
                &ambiguous_triggers,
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
            let unfiled: Vec<&SnippetRecord> = filtered
                .iter()
                .filter(|snippet| {
                    snippet
                        .folder_id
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
            for snippet in unfiled {
                rows = rows.child(self.snippet_item_row(
                    snippet,
                    &folders,
                    &ambiguous_triggers,
                    0,
                    Some(&tree),
                    cx,
                ));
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
                        .child(library::icon("code", 28., palette.dim))
                        .child(tr(lang, "No snippets yet", "还没有快捷片段"))
                        .child(
                            div()
                                .text_size(palette.style.font_caption())
                                .text_color(palette.dim)
                                .child(tr(
                                    lang,
                                    "Click New snippet above to add your first command.",
                                    "点击上方“新建片段”，添加第一条常用命令。",
                                )),
                        ),
                );
            }
        } else {
            for snippet in &filtered {
                rows = rows.child(self.snippet_item_row(
                    snippet,
                    &folders,
                    &ambiguous_triggers,
                    0,
                    None,
                    cx,
                ));
            }
            if filtered.is_empty() {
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
                            if library_empty { "code" } else { "search" },
                            28.,
                            palette.dim,
                        ))
                        .child(if library_empty {
                            tr(lang, "No snippets yet", "还没有快捷片段")
                        } else {
                            tr(lang, "No snippets found", "没有找到片段")
                        })
                        .child(
                            div()
                                .text_size(palette.style.font_caption())
                                .text_color(palette.dim)
                                .child(if library_empty {
                                    tr(
                                        lang,
                                        "Click New snippet above to add your first command.",
                                        "点击上方“新建片段”，添加第一条常用命令。",
                                    )
                                } else {
                                    tr(
                                        lang,
                                        "Try another keyword or filter",
                                        "试试其他关键词或筛选条件",
                                    )
                                }),
                        )
                        .when(!library_empty, |empty| {
                            empty.child(
                                library::button(
                                    "snippet-filter-reset",
                                    tr(lang, "Clear filters", "清除筛选"),
                                    Some("refresh"),
                                    ButtonKind::Normal,
                                    true,
                                    palette,
                                    cx,
                                )
                                .mt(px(4.))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.snippets
                                        .search
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    this.snippets.scope = Scope::All;
                                    this.snippets.active_folder = None;
                                    this.snippets.tag_menu_open = false;
                                    this.snippets.selected = None;
                                    this.snippets.variables.clear();
                                    cx.notify();
                                })),
                            )
                        }),
                );
            }
        }
        let list = v_flex()
            .id("snippet-list")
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
                "snippet-list-scroll",
                window,
                cx,
            ))
            .test_support();
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
        let detail_progress = crate::motion::enter_progress(
            "snippet-detail-motion",
            (self.snippets.selected, self.snippets.draft.is_some()),
            reduced,
            window,
            cx,
        );
        let mut detail = v_flex()
            .id("snippet-detail")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .bg(palette.bg)
            .top(crate::motion::surface_offset(detail_progress))
            .opacity(detail_progress);
        if let Some(draft) = self.snippets.draft.as_ref() {
            let viewport = window.viewport_size();
            detail = detail.child(self.render_snippet_editor(
                draft,
                metrics,
                f32::from(viewport.width),
                f32::from(viewport.height),
                window,
                cx,
            ));
        } else if let Some(snippet) = self
            .snippets
            .selected
            .and_then(|id| filtered.iter().find(|s| s.meta.id == id))
        {
            detail = detail.child(self.render_snippet_detail(snippet, metrics, cx));
        } else if all.is_empty() {
            detail = detail.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .px(px(28.))
                    .gap(px(12.))
                    .text_center()
                    .text_size(palette.style.font_body())
                    .text_color(palette.muted)
                    .child(library::icon("code", 32., palette.dim))
                    .child(
                        div()
                            .text_size(palette.style.font_subtitle())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text)
                            .child(tr(lang, "Build your snippet library", "构建你的快捷片段库")),
                    )
                    .child(
                        div()
                            .max_w(px(360.))
                            .text_size(palette.style.font_caption())
                            .line_height(palette.style.line_height(18.))
                            .text_color(palette.dim)
                            .child(tr(
                                lang,
                                "Save reusable commands with {{parameters}} and triggers to expand instantly with Tab in any terminal.",
                                "保存带 {{参数}} 的常用命令，绑定缩写后即可在任意终端输入缩写并按 Tab 快速展开。",
                            )),
                    )
                    .child(create("snippet-empty-new", false, cx).mt(px(4.))),
            );
        } else {
            detail = detail.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .text_size(palette.style.font_body())
                    .text_color(palette.muted)
                    .child(library::icon("code", 28., palette.dim))
                    .child(tr(
                        lang,
                        "Choose a snippet to get started",
                        "选择一个片段开始查看",
                    )),
            );
        }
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
            .child(detail.test_support())
            .when(self.snippets.tag_menu_open, |root| {
                root.child(div().absolute().inset_0().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.snippets.tag_menu_open = false;
                        cx.notify();
                    }),
                ))
            })
            .into_any_element()
    }

    pub(super) fn snippet_dialog_active(&self) -> bool {
        self.snippets.help_open
            || self.snippets.folder_dialog.is_some()
            || self.snippets.confirm_delete.is_some()
    }
    pub(super) fn dismiss_snippet_dialog(&mut self) {
        self.snippets.help_open = false;
        self.snippets.confirm_delete = None;
        self.snippets.folder_dialog = None;
        self.snippets.error = None;
    }
    pub(super) fn snippet_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use library::{button, field, hint, input};
        let p = LibraryPalette::current(cx);
        let lang = self.lang();
        let error = self.snippets.error.as_ref();
        if let Some(dialog) = self.snippets.folder_dialog {
            let renaming = matches!(dialog, FolderDialog::Rename(_));
            return Some(
                self.library_dialog(
                    "folder",
                    if renaming {
                        tr(lang, "Rename folder", "重命名文件夹")
                    } else {
                        tr(lang, "New folder", "新建文件夹")
                    },
                    if renaming {
                        tr(lang, "Update this folder's name.", "修改文件夹名称。")
                    } else {
                        tr(
                            lang,
                            "Organize related content.",
                            "为同一类内容留一个位置。",
                        )
                    },
                    v_flex().child(field(
                        tr(lang, "Name", "名称"),
                        input(&self.snippets.folder_name, p),
                        p,
                    )),
                    button(
                        "snippet-folder-save",
                        if renaming {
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
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.submit_snippet_folder_dialog(window, cx)
                    })),
                    error,
                    window,
                    cx,
                ),
            );
        }
        if self.snippets.help_open {
            let guide_card = |icon_name: &'static str, title: &'static str, desc: &'static str| {
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(12.))
                    .p(px(12.))
                    .rounded(p.style.radius_control())
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.line)
                    .child(
                        h_flex()
                            .size(px(28.))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded(p.style.radius_badge())
                            .bg(p.soft)
                            .child(library::icon(icon_name, 14., p.accent)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(p.style.font_item())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(title),
                            )
                            .child(hint(desc, p)),
                    )
            };
            let shortcuts_row = h_flex()
                .flex_wrap()
                .gap(px(10.))
                .mt(px(4.))
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .child(library::key(shortcut_label("⌘K", "Ctrl+K"), p))
                        .child(library::key(shortcut_label("⌘F", "Ctrl+F"), p))
                        .child(hint(tr(lang, "Search", "搜索"), p)),
                )
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .child(library::key(shortcut_label("⌘N", "Ctrl+N"), p))
                        .child(hint(tr(lang, "New", "新建"), p)),
                )
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .child(library::key(shortcut_label("⌘E", "Ctrl+E"), p))
                        .child(hint(tr(lang, "Edit", "编辑"), p)),
                )
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .child(library::key(shortcut_label("⌘↵", "Ctrl+Enter"), p))
                        .child(hint(tr(lang, "Save / Copy", "保存或复制"), p)),
                );
            return Some(self.library_dialog(
                "info",
                tr(lang, "Using snippets", "使用说明"),
                tr(
                    lang,
                    "Reuse commands quickly with triggers, parameters, and shortcuts.",
                    "用触发缩写、参数占位符与快捷键高效复用命令。",
                ),
                v_flex()
                    .gap(px(10.))
                    .child(guide_card(
                        "zap",
                        tr(lang, "1. Trigger + Tab expansion", "1. 终端缩写 + Tab 展开"),
                        tr(
                            lang,
                            "Assign a unique ASCII trigger (1–32 chars, starting with a letter or _). In a terminal, type the trigger and press Tab: a single placeholder on the last line expands inline and places the cursor there (or after its default value); multiple or earlier-line placeholders open a compact in-terminal popover.",
                            "为片段设置唯一缩写（1–32 位字母/数字/_ . -，以字母或 _ 开头）。在终端输入缩写后按 Tab：最后一行只有 1 处占位符时直接原地展开并落光标（有默认值则落在默认值末尾）；多处或非末行占位符会在终端内弹出就地填参浮层。",
                        ),
                    ))
                    .child(guide_card(
                        "braces",
                        tr(lang, "2. Parameter syntax", "2. 参数语法 {{name}}"),
                        tr(
                            lang,
                            "Use {{name}} for required variables or {{name:default}} for optional values with a default. In the in-terminal popover, repeated names stay in sync as you type; press Tab to switch, Enter to insert, or Esc to cancel.",
                            "使用 {{name}} 定义必填参数，或用 {{name:default}} 提供默认值。在终端浮层中同名参数会实时同步替换；按 Tab 切换、Enter 填入、Esc 取消。",
                        ),
                    ))
                    .child(guide_card(
                        "term",
                        tr(
                            lang,
                            "3. Multi-line send & shortcuts",
                            "3. 多行逐行发送与快捷键",
                        ),
                        tr(
                            lang,
                            "Enable Send line by line for multi-line scripts to confirm and dispatch each line separately.",
                            "多行脚本可开启“逐行发送”，发送前将逐行确认并依次写入终端。",
                        ),
                    ))
                    .child(shortcuts_row),
                button(
                    "snippet-help-ok",
                    tr(lang, "Got it", "知道了"),
                    None,
                    ButtonKind::Primary,
                    false,
                    p,
                    cx,
                )
                .on_click(cx.listener(|this, _, w, cx| this.close_library_dialog(w, cx))),
                None,
                window,
                cx,
            ));
        }
        if let Some(id) = self.snippets.confirm_delete {
            let title = self
                .vault
                .list_snippets()
                .ok()?
                .into_iter()
                .find(|s| s.meta.id == id)?
                .name;
            return Some(
                self.library_dialog(
                    "trash",
                    tr(lang, "Delete snippet", "删除片段"),
                    &title,
                    v_flex().child(hint(
                        tr(
                            lang,
                            "Remove this snippet from the library?",
                            "确认从资源库中删除这个片段？",
                        ),
                        p,
                    )),
                    button(
                        "snippet-confirm-delete",
                        tr(lang, "Delete", "确认删除"),
                        None,
                        ButtonKind::Danger,
                        false,
                        p,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match this.vault.delete_snippet(id) {
                            Ok(()) => {
                                this.dismiss_snippet_dialog();
                                if this
                                    .snippets
                                    .draft
                                    .as_ref()
                                    .and_then(|draft| draft.original.as_ref())
                                    .is_some_and(|snippet| snippet.meta.id == id)
                                {
                                    this.snippets.draft = None;
                                }
                                this.snippets.selected = None;
                                this.refresh_snippet_index();
                            }
                            Err(e) => this.snippets.error = Some(e.to_string()),
                        }
                        cx.notify();
                    })),
                    error,
                    window,
                    cx,
                ),
            );
        }
        None
    }

    fn render_snippet_editor(
        &self,
        draft: &Draft,
        metrics: LibraryMetrics,
        viewport_width: f32,
        viewport_height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let editing = draft.original.is_some();
        let dirty = draft.changed(cx);
        let folders = self.vault.list_snippet_folders().unwrap_or_default();
        let paths = folder_paths(&folders);
        let folder_label = draft
            .folder
            .and_then(|id| {
                paths
                    .iter()
                    .find(|(folder_id, _)| *folder_id == id)
                    .map(|(_, name)| name.clone())
            })
            .unwrap_or_else(|| tr(lang, "All snippets", "全部片段").into());
        let detail_width = viewport_width - metrics.list;
        let split = detail_width >= 620.;
        let status_badge = if dirty {
            library::badge(tr(lang, "Unsaved", "未保存"), "", p)
                .bg(p.amber.opacity(0.14))
                .text_color(p.amber)
        } else {
            library::badge(
                if editing {
                    tr(lang, "Editing", "编辑中")
                } else {
                    tr(lang, "New snippet", "新片段")
                },
                "accent",
                p,
            )
        };
        let toolbar = h_flex()
            .id("snippet-editor-toolbar")
            .h(px(49.))
            .flex_shrink_0()
            .px(px(if metrics.compact { 15. } else { 23. }))
            .gap(px(8.))
            .items_center()
            .child(
                library::crumb(
                    &[
                        tr(lang, "Snippets", "快捷片段").into(),
                        folder_label.clone(),
                        if editing {
                            tr(lang, "Edit snippet", "编辑片段")
                        } else {
                            tr(lang, "New snippet", "新建片段")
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
            )
            .child(status_badge)
            .test_support();
        let body_text = draft.body.read(cx).value().to_string();
        let textarea_height = if viewport_height >= 700. {
            px(132.)
        } else {
            px(100.)
        };
        let body_entity = draft.body.clone();
        let mut content_control = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(4.))
            .child(
                Textarea::new(&draft.body)
                    .appearance(false)
                    .bordered(false)
                    .h(textarea_height)
                    .bg(p.code)
                    .text_color(p.code_text)
                    .font_family(library::mono())
                    .text_size(p.style.font_item())
                    .p(px(10.))
                    .rounded(p.style.radius_control())
                    .border_1()
                    .border_color(p.line2),
            )
            .child(
                h_flex()
                    .w_full()
                    .h(px(22.))
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(p.style.font_micro())
                            .text_color(p.dim)
                            .child(tr(
                                lang,
                                "Use {{name}} or {{name:default}} for parameters",
                                "参数语法：{{name}} 或 {{name:default}}",
                            )),
                    )
                    .child(
                        library::button(
                            "snippet-insert-param",
                            tr(lang, "Insert var", "插入参数"),
                            Some("braces"),
                            ButtonKind::Ghost,
                            true,
                            p,
                            cx,
                        )
                        .h(px(22.))
                        .min_h(px(22.))
                        .max_h(px(22.))
                        .px(px(6.))
                        .text_size(p.style.font_micro())
                        .on_click(cx.listener(move |_, _, window, cx| {
                            let selected = body_entity.read(cx).selected_text().to_string();
                            let insertion = if selected.trim().is_empty() {
                                "{{param}}".to_owned()
                            } else {
                                format!("{{{{{}}}}}", selected.trim())
                            };
                            body_entity.update(cx, |input, cx| {
                                gpui_kit::EntityInputHandler::replace_text_in_range(
                                    input, None, &insertion, window, cx,
                                );
                            });
                            let focus = body_entity.focus_handle(cx);
                            window.focus(&focus, cx);
                            cx.notify();
                        })),
                    ),
            );
        if is_multiline(&body_text) {
            content_control = content_control.child(
                library::line_send_row(
                    body_text
                        .replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .split('\n')
                        .count(),
                    library::ExactSwitch::new(
                        "snippet-draft-line-by-line",
                        draft.line_by_line,
                        lang,
                        p,
                    )
                    .on_click(cx.listener(|this, value: &bool, _, cx| {
                        if let Some(draft) = &mut this.snippets.draft {
                            draft.line_by_line = *value;
                        }
                        cx.notify();
                    })),
                    lang,
                    p,
                )
                .mt(px(4.)),
            );
        }
        let trigger_raw = draft.trigger.read(cx).value().to_string();
        let trigger_status =
            self.trigger_status(&trigger_raw, draft.original.as_ref().map(|s| s.meta.id));
        let trigger_invalid = matches!(
            trigger_status,
            TriggerStatus::Invalid | TriggerStatus::Duplicate(_)
        );
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
        let language_sample = crate::motion::presence(
            ("snippet-language-dropdown", draft.title.entity_id()),
            draft.language_open,
            crate::motion::PresenceKind::Menu,
            reduced,
            window,
            cx,
        );
        let language_progress = language_sample.progress.clamp(0.0, 1.0);
        let mut language_control = v_flex().relative().w_full().min_w_0().child(
            library::button(
                "snippet-language-select",
                format_language_label(&draft.language),
                Some("down"),
                ButtonKind::Normal,
                false,
                p,
                cx,
            )
            .w_full()
            .justify_between()
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(draft) = &mut this.snippets.draft {
                    draft.language_open = !draft.language_open;
                    if draft.language_open {
                        draft.folder_open = false;
                    }
                }
                cx.notify();
            })),
        );
        if language_sample.should_render() {
            let mut choices = v_flex()
                .id("snippet-language-choices")
                .w_full()
                .max_h(px(220.))
                .overflow_y_scroll()
                .gap(px(2.));
            let active_lang = normalize_language(Some(&draft.language));
            for (index, code) in SNIPPET_LANGUAGES.iter().enumerate() {
                let selected = active_lang == *code;
                let code_owned = (*code).to_owned();
                choices = choices.child(
                    library::button(
                        ("snippet-draft-language", index),
                        format_language_label(code),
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
                        if let Some(draft) = &mut this.snippets.draft {
                            draft.language = code_owned.clone();
                            draft.language_open = false;
                        }
                        cx.notify();
                    })),
                );
            }
            language_control = language_control.child(deferred(
                div()
                    .absolute()
                    .right_0()
                    .w(px(156.))
                    .top(
                        p.style.control_h_primary() + px(6.)
                            - crate::motion::surface_offset(language_progress),
                    )
                    .opacity(language_progress)
                    .p(px(5.))
                    .rounded(p.style.radius_control())
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.line2)
                    .shadow_md()
                    .occlude()
                    .child(choices.smooth_y_scroll("snippet-language-choices"))
                    .when(!draft.language_open, |menu| {
                        menu.child(crate::motion::exiting_shield())
                    }),
            ));
        }
        let folder_sample = crate::motion::presence(
            ("snippet-folder-dropdown", draft.title.entity_id()),
            draft.folder_open,
            crate::motion::PresenceKind::Menu,
            reduced,
            window,
            cx,
        );
        let folder_progress = folder_sample.progress.clamp(0.0, 1.0);
        let mut folder_control = v_flex().relative().w_full().min_w_0().child(
            library::button(
                "snippet-folder-select",
                folder_label.clone(),
                Some("down"),
                ButtonKind::Normal,
                false,
                p,
                cx,
            )
            .w_full()
            .justify_between()
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(draft) = &mut this.snippets.draft {
                    draft.folder_open = !draft.folder_open;
                    if draft.folder_open {
                        draft.language_open = false;
                    }
                }
                cx.notify();
            })),
        );
        if folder_sample.should_render() {
            let mut choices = v_flex()
                .id("snippet-folder-choices")
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .gap(px(2.));
            for (index, (id, name)) in
                std::iter::once((None, tr(lang, "All snippets", "全部片段").to_owned()))
                    .chain(paths.iter().cloned().map(|(id, name)| (Some(id), name)))
                    .enumerate()
            {
                let selected = draft.folder == id;
                choices = choices.child(
                    library::button(
                        ("snippet-draft-folder", index),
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
                        if let Some(draft) = &mut this.snippets.draft {
                            draft.folder = id;
                            draft.folder_open = false;
                        }
                        cx.notify();
                    })),
                );
            }
            folder_control = folder_control.child(deferred(
                div()
                    .absolute()
                    .left_0()
                    .min_w_full()
                    .w(px(210.))
                    .max_w(px(260.))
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
                    .child(choices.smooth_y_scroll("snippet-folder-choices"))
                    .when(!draft.folder_open, |menu| {
                        menu.child(crate::motion::exiting_shield())
                    }),
            ));
        }
        let trigger_input = library::input(&draft.trigger, p)
            .when(trigger_invalid, |input| input.border_color(p.red));
        let trigger_and_language = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .items_center()
            .child(div().flex_1().min_w_0().child(trigger_input))
            .child(
                h_flex()
                    .w(px(164.))
                    .flex_shrink_0()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(p.style.font_caption())
                            .text_color(p.text2)
                            .child(tr(lang, "Language", "语言")),
                    )
                    .child(div().flex_1().min_w_0().child(language_control)),
            );
        let folder_and_tags = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .items_center()
            .child(div().flex_1().min_w_0().child(folder_control))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(p.style.font_caption())
                            .text_color(p.text2)
                            .child(tr(lang, "Tags", "标签")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(library::input(&draft.tags, p).id("snippet-draft-tags")),
                    ),
            );
        let form = v_flex()
            .id("snippet-editor-form")
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .child(editor_row(
                tr(lang, "Name", "片段名称"),
                library::input(&draft.title, p),
                false,
                p,
            ))
            .child(editor_row(
                tr(lang, "Summary", "简介"),
                library::input(&draft.description, p),
                false,
                p,
            ))
            .child(editor_row(
                tr(lang, "Trigger", "触发缩写"),
                trigger_and_language,
                false,
                p,
            ))
            .child(editor_row(
                tr(lang, "Content", "片段内容"),
                content_control,
                true,
                p,
            ))
            .child(editor_row(
                tr(lang, "Notes", "使用说明"),
                library::input(&draft.usage_notes, p),
                false,
                p,
            ))
            .child(editor_row(
                tr(lang, "Folder", "文件夹"),
                folder_and_tags,
                false,
                p,
            ))
            .test_support();
        let preview =
            self.render_snippet_editor_preview(draft, &folder_label, &trigger_status, p, cx);
        let content_area: AnyElement = if split {
            h_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .items_start()
                .gap(px(18.))
                .px(px(metrics.detail_x))
                .pt(px(14.))
                .pb(px(14.))
                .child(
                    v_flex()
                        .id("snippet-editor-scroll")
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(form)
                        .smooth_y_scroll("snippet-editor-scroll"),
                )
                .child(
                    v_flex()
                        .id("snippet-editor-preview-scroll")
                        .w(px(236.))
                        .h_full()
                        .min_h_0()
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        .child(preview)
                        .smooth_y_scroll("snippet-editor-preview-scroll"),
                )
                .into_any_element()
        } else {
            v_flex()
                .id("snippet-editor-scroll")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .px(px(metrics.detail_x))
                .pt(px(14.))
                .pb(px(14.))
                .gap(px(16.))
                .child(form)
                .child(preview)
                .smooth_y_scroll("snippet-editor-scroll")
                .into_any_element()
        };
        let footer = library::action_bar(p)
            .test_support()
            .child(div().flex_1())
            .child(
                library::button(
                    "snippet-draft-cancel",
                    tr(lang, "Cancel", "取消"),
                    None,
                    ButtonKind::Normal,
                    false,
                    p,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.cancel_snippet_draft(window, cx))),
            )
            .child(
                library::button(
                    "snippet-draft-save",
                    if editing {
                        tr(lang, "Save changes", "保存修改")
                    } else {
                        tr(lang, "Create snippet", "创建片段")
                    },
                    Some("check"),
                    ButtonKind::Primary,
                    false,
                    p,
                    cx,
                )
                .child(
                    library::key(shortcut_label("⌘↵", "Ctrl+Enter"), p)
                        .ml(px(4.))
                        .border_color(p.primary_fg.opacity(0.24))
                        .text_color(p.primary_fg),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.save_snippet_draft(window, cx);
                })),
            );
        let dropdown_open = draft.folder_open || draft.language_open;
        let mut editor = v_flex()
            .id("snippet-editor")
            .relative()
            .h_full()
            .min_h_0()
            .min_w_0()
            .child(toolbar);
        if let Some(error) = &self.snippets.error {
            editor = editor.child(
                div()
                    .px(px(24.))
                    .py(px(8.))
                    .text_size(p.style.font_caption())
                    .text_color(p.red)
                    .bg(p.red.opacity(0.1))
                    .child(error.clone()),
            );
        }
        editor = editor.child(content_area).child(footer);
        if dropdown_open {
            editor = editor.child(div().absolute().inset_0().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(draft) = &mut this.snippets.draft {
                        draft.folder_open = false;
                        draft.language_open = false;
                    }
                    cx.notify();
                }),
            ));
        }
        editor.test_support().into_any_element()
    }

    fn render_snippet_editor_preview(
        &self,
        draft: &Draft,
        folder_label: &str,
        trigger_status: &TriggerStatus,
        p: LibraryPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let record = draft.record(cx);
        let body = record.body.clone();
        let parameters = record.parameters();
        let rendered = record.render(&[]);
        let multiline = is_multiline(&body);
        let line_by_line = draft.line_by_line && multiline;
        let empty = body.trim().is_empty();
        let title = if record.name.trim().is_empty() {
            tr(lang, "Untitled snippet", "未命名片段").to_owned()
        } else {
            record.name.clone()
        };
        let card = v_flex()
            .id("snippet-editor-preview")
            .w_full()
            .min_w_0()
            .rounded(p.style.radius_card())
            .border_1()
            .border_color(p.line2)
            .bg(p.panel)
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px(px(12.))
                    .py(px(10.))
                    .gap(px(7.))
                    .items_center()
                    .border_b_1()
                    .border_color(p.line)
                    .child(library::icon("eye", 14., p.accent))
                    .child(
                        div()
                            .text_size(p.style.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text2)
                            .child(tr(lang, "Live preview", "实时预览")),
                    )
                    .child(div().flex_1())
                    .child(library::badge(
                        if empty {
                            tr(lang, "Waiting", "等待输入")
                        } else {
                            tr(lang, "Live", "实时")
                        },
                        if empty { "" } else { "accent" },
                        p,
                    )),
            );
        let mut content = v_flex().w_full().min_w_0().p(px(12.)).gap(px(12.));
        if empty {
            content = content.child(
                v_flex()
                    .w_full()
                    .py(px(20.))
                    .gap(px(8.))
                    .items_center()
                    .text_center()
                    .text_size(p.style.font_caption())
                    .text_color(p.muted)
                    .child(library::icon("code", 24., p.dim))
                    .child(tr(
                        lang,
                        "Preview appears as you type",
                        "输入内容后实时预览",
                    )),
            );
        } else {
            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(p.style.font_item())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(title),
                    )
                    .when_some(
                        record
                            .description
                            .as_deref()
                            .filter(|s| !s.trim().is_empty()),
                        |block, desc| {
                            block.child(
                                div()
                                    .min_w_0()
                                    .text_size(p.style.font_micro())
                                    .line_height(p.style.line_height(15.))
                                    .text_color(p.muted)
                                    .child(desc.to_owned()),
                            )
                        },
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                div()
                                    .font_family(library::mono())
                                    .text_size(p.style.font_micro())
                                    .text_color(p.dim)
                                    .child(folder_label.to_owned()),
                            )
                            .child(
                                div()
                                    .font_family(library::mono())
                                    .text_size(p.style.font_micro())
                                    .text_color(p.accent)
                                    .child(format_language_label(&draft.language)),
                            ),
                    ),
            );
            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(p.style.font_micro())
                            .text_color(p.dim)
                            .child(tr(lang, "Expanded content", "展开后的内容")),
                    )
                    .child(
                        div()
                            .test_text(rendered.clone())
                            .id("snippet-editor-preview-content")
                            .w_full()
                            .min_w_0()
                            .p(px(10.))
                            .rounded(p.style.radius_control())
                            .bg(p.code)
                            .border_1()
                            .border_color(p.line)
                            .font_family(library::mono())
                            .text_size(p.style.font_caption())
                            .line_height(p.style.line_height(18.))
                            .text_color(p.code_text)
                            .whitespace_normal()
                            .child(rendered)
                            .test_support(),
                    ),
            );
            if !parameters.is_empty() {
                let mut params = v_flex().w_full().min_w_0().gap(px(6.)).child(
                    div()
                        .text_size(p.style.font_micro())
                        .text_color(p.dim)
                        .child(format!(
                            "{} · {}",
                            tr(lang, "Parameters", "参数"),
                            parameters.len()
                        )),
                );
                for (name, default) in &parameters {
                    params = params.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                div()
                                    .font_family(library::mono())
                                    .text_size(p.style.font_micro())
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(p.style.radius_badge())
                                    .bg(p.soft)
                                    .text_color(p.accent)
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(p.style.font_micro())
                                    .text_color(p.muted)
                                    .child(default.clone().unwrap_or_else(|| {
                                        tr(lang, "Required", "必填").to_owned()
                                    })),
                            ),
                    );
                }
                content = content.child(params);
            }
        }
        let trigger_row: AnyElement = match trigger_status {
            TriggerStatus::Empty => h_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .items_center()
                .child(library::icon("term", 13., p.muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(p.style.font_micro())
                        .text_color(p.muted)
                        .child(tr(lang, "No trigger", "未设置缩写")),
                )
                .into_any_element(),
            TriggerStatus::Invalid => h_flex()
                .id("snippet-trigger-validation")
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .items_start()
                .child(library::icon("warn", 13., p.red))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(p.style.font_micro())
                        .line_height(p.style.line_height(15.))
                        .text_color(p.red)
                        .child(tr(
                            lang,
                            "Invalid trigger: use 1–32 ASCII chars, start with a letter or _.",
                            "格式无效：须为 1–32 位字母/数字/_ . -，以字母或 _ 开头。",
                        )),
                )
                .test_support()
                .into_any_element(),
            TriggerStatus::Duplicate(trigger) => h_flex()
                .id("snippet-trigger-validation")
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .items_start()
                .child(library::icon("warn", 13., p.red))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(
                            div()
                                .font_family(library::mono())
                                .text_size(p.style.font_micro())
                                .text_color(p.red)
                                .bg(p.red.opacity(0.1))
                                .border_1()
                                .border_color(p.red.opacity(0.35))
                                .rounded(p.style.radius_badge())
                                .px(px(6.))
                                .py(px(1.))
                                .w(Length::Auto)
                                .child(trigger.clone()),
                        )
                        .child(
                            div()
                                .text_size(p.style.font_micro())
                                .line_height(p.style.line_height(15.))
                                .text_color(p.red)
                                .child(tr(
                                    lang,
                                    "Already used by another snippet.",
                                    "此缩写已被其他片段占用。",
                                )),
                        ),
                )
                .test_support()
                .into_any_element(),
            TriggerStatus::Valid(trigger) => h_flex()
                .id("snippet-trigger-validation")
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .items_center()
                .flex_wrap()
                .child(library::icon("zap", 13., p.accent))
                .child(
                    div()
                        .font_family(library::mono())
                        .text_size(p.style.font_micro())
                        .text_color(p.accent)
                        .bg(p.soft)
                        .border_1()
                        .border_color(p.accent_line)
                        .rounded(p.style.radius_badge())
                        .px(px(6.))
                        .py(px(2.))
                        .child(trigger.clone()),
                )
                .child(
                    div()
                        .text_size(p.style.font_micro())
                        .text_color(p.dim)
                        .child("+"),
                )
                .child(library::key("Tab", p))
                .child(
                    div()
                        .text_size(p.style.font_micro())
                        .text_color(p.muted)
                        .child(tr(lang, "Expand in terminal", "在终端展开")),
                )
                .test_support()
                .into_any_element(),
        };
        content = content.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .child(div().w_full().h(px(1.)).bg(p.line))
                .child(trigger_row)
                .when(multiline, |section| {
                    section.child(
                        div()
                            .text_size(p.style.font_micro())
                            .text_color(p.dim)
                            .child(if line_by_line {
                                format!(
                                    "{} · {}",
                                    tr(lang, "Multi-line", "多行内容"),
                                    tr(lang, "send line by line", "逐行发送")
                                )
                            } else {
                                format!(
                                    "{} · {}",
                                    tr(lang, "Multi-line", "多行内容"),
                                    tr(lang, "single send", "整体发送")
                                )
                            }),
                    )
                }),
        );
        card.child(content).test_support().into_any_element()
    }

    fn render_snippet_detail(
        &self,
        snippet: &SnippetRecord,
        metrics: LibraryMetrics,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let p = LibraryPalette::current(cx);
        let id = snippet.meta.id;
        let folders = self.vault.list_snippet_folders().unwrap_or_default();
        let folder = folders
            .iter()
            .find(|f| Some(f.meta.id) == snippet.folder_id)
            .map(|f| f.name.clone())
            .unwrap_or_else(|| tr(lang, "All snippets", "全部片段").into());
        let mut scroll = v_flex()
            .id("snippet-detail-scroll")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .px(px(metrics.detail_x))
            .pt(px(metrics.detail_y))
            .pb(px(30.));
        if let Some(error) = &self.snippets.error {
            scroll = scroll.child(
                div()
                    .mb(px(12.))
                    .p(px(10.))
                    .rounded(p.style.radius_control())
                    .bg(p.red.opacity(0.1))
                    .text_size(p.style.font_caption())
                    .text_color(p.red)
                    .child(error.clone()),
            );
        }
        let conflicts = self.snippet_index.read().ambiguous_triggers().join(", ");
        if !conflicts.is_empty() {
            scroll = scroll.child(
                div()
                    .mb(px(12.))
                    .text_size(p.style.font_caption())
                    .text_color(p.red)
                    .child(format!(
                        "{} {conflicts}",
                        tr(
                            lang,
                            "Conflicting triggers are disabled:",
                            "缩写冲突，已暂停自动展开："
                        )
                    )),
            );
        }
        scroll = scroll.child(
            library::crumb(&[tr(lang, "Snippets", "快捷片段").into(), folder], p).mb(px(24.)),
        );
        let edit = snippet.clone();
        let favorite = snippet.favorite;
        let duplicate = snippet.clone();
        let actions = h_flex()
            .relative()
            .gap(px(4.))
            .pt(px(2.))
            .flex_shrink_0()
            .child(
                library::icon_button(
                    "snippet-favorite",
                    "star",
                    tr(
                        lang,
                        if favorite { "Unfavorite" } else { "Favorite" },
                        if favorite { "取消收藏" } else { "收藏" },
                    ),
                    favorite,
                    p,
                    cx,
                )
                .tooltip(tr(
                    lang,
                    if favorite { "Unfavorite" } else { "Favorite" },
                    if favorite { "取消收藏" } else { "收藏" },
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(mut record) = this
                        .vault
                        .list_snippets()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|s| s.meta.id == id)
                    {
                        record.favorite = !record.favorite;
                        let revision = record.meta.revision;
                        match this.vault.save_snippet_if_current(record, Some(revision)) {
                            Ok(_) => this.refresh_snippet_index(),
                            Err(e) => this.snippets.error = Some(e.to_string()),
                        };
                    }
                    cx.notify();
                })),
            )
            .child(
                library::icon_button(
                    "snippet-edit",
                    "edit",
                    tr(lang, "Edit snippet", "编辑片段"),
                    false,
                    p,
                    cx,
                )
                .tooltip(tr(lang, "Edit snippet", "编辑片段"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.edit_snippet(Some(edit.clone()), window, cx);
                })),
            )
            .child(
                library::icon_button(
                    "snippet-more",
                    "more",
                    tr(lang, "More actions", "更多操作"),
                    false,
                    p,
                    cx,
                )
                .tooltip(tr(lang, "More actions", "更多操作"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.snippets.menu_open = !this.snippets.menu_open;
                    cx.notify();
                })),
            )
            .when(self.snippets.menu_open, |actions| {
                actions.child(deferred(
                    v_flex()
                        .absolute()
                        .right_0()
                        .top(p.style.control_h_sm() + px(4.))
                        .w(px(168.))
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
                                "snippet-duplicate",
                                tr(lang, "Create a copy", "创建副本"),
                                Some("copy"),
                                ButtonKind::Ghost,
                                true,
                                p,
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.snippets.menu_open = false;
                                    this.duplicate_snippet(duplicate.clone(), window, cx);
                                },
                            )),
                        )
                        .child(div().my(px(2.)).w_full().h(px(1.)).bg(p.line))
                        .child(
                            library::button(
                                "snippet-delete",
                                tr(lang, "Delete snippet", "删除片段"),
                                Some("trash"),
                                ButtonKind::DangerGhost,
                                true,
                                p,
                                cx,
                            )
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.snippets.menu_open = false;
                                    this.snippets.confirm_delete = Some(id);
                                    cx.notify();
                                },
                            )),
                        ),
                ))
            });
        scroll = scroll.child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px(if metrics.list <= 296. { 12. } else { 16. }))
                .mb(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(p.style.font_page_title())
                        .line_height(p.style.line_height(32.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(snippet.name.clone()),
                )
                .child(actions),
        );
        if let Some(description) = snippet
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            scroll = scroll.child(
                div()
                    .mb(px(10.))
                    .text_size(p.style.font_body())
                    .line_height(p.style.line_height(20.))
                    .text_color(p.text2)
                    .child(description.to_owned()),
            );
        }
        let language = snippet.language.as_deref().unwrap_or("bash");
        let is_shell_lang = matches!(
            language.to_ascii_lowercase().as_str(),
            "sh" | "bash" | "zsh" | "shell" | "fish" | "powershell" | "ps1" | "cmd"
        );
        let mut tags = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .mt(px(8.))
            .mb(px(24.))
            .child(library::badge(format_language_label(language), "accent", p));
        for tag in snippet
            .tags
            .iter()
            .filter(|tag| !tag.eq_ignore_ascii_case(language))
        {
            tags = tags.child(library::badge(tag.clone(), "", p));
        }
        tags = tags.child(div().flex_1()).child(
            div()
                .text_size(p.style.font_micro())
                .text_color(p.dim)
                .child(format!(
                    "{} {}",
                    tr(lang, "Updated", "更新于"),
                    library::timestamp(snippet.meta.updated_at_ms)
                )),
        );
        scroll = scroll.child(tags);
        let parameters = snippet.parameters();
        let hint = if parameters.is_empty() {
            tr(lang, "Ready to copy", "直接复制即可使用").to_owned()
        } else {
            format!(
                "{} {}",
                parameters.len(),
                tr(lang, "parameters", "个可替换参数")
            )
        };
        scroll = scroll.child(library::block_label(
            "code",
            tr(lang, "Snippet template", "片段模板"),
            &hint,
            p,
        ));
        let template = snippet.body.clone();
        let code_action = library::code_button(
            "snippet-copy-template",
            tr(lang, "Copy template", "复制模板"),
            "copy",
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(template.clone()));
            this.toast_message = Some(
                tr(
                    this.lang(),
                    "Template copied to clipboard",
                    "模板已复制到剪贴板",
                )
                .into(),
            );
            cx.notify();
        }));
        scroll = scroll.child(library::code_card(
            library::code_header(
                language,
                Some(
                    snippet
                        .body
                        .replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .split('\n')
                        .count(),
                ),
                code_action.into_any_element(),
                lang,
                p,
            )
            .into_any_element(),
            library::code_lines("snippet-template-lines", &snippet.body, false, p)
                .into_any_element(),
            p,
        ));
        if let Some(usage_notes) = snippet
            .usage_notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            scroll = scroll.child(
                h_flex()
                    .mt(px(14.))
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(10.))
                    .items_start()
                    .rounded(p.style.radius_control())
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.line)
                    .child(library::icon("info", 14., p.accent).mt(px(2.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(p.style.font_caption())
                            .line_height(p.style.line_height(18.))
                            .text_color(p.text2)
                            .child(usage_notes.to_owned()),
                    ),
            );
        }
        let shortcut_edit = snippet.clone();
        let mut shortcut = v_flex()
            .mt(px(20.))
            .px(px(16.))
            .py(px(12.))
            .when(p.panel == p.bg, |card| card.border_1().border_color(p.line))
            .rounded(p.style.radius_card())
            .bg(p.panel)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .mb(px(8.))
                    .text_size(p.style.font_item())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text2)
                    .child(library::icon("term", 14., p.muted))
                    .child(tr(lang, "Terminal shortcut input", "终端快捷输入"))
                    .child(div().flex_1())
                    .child(
                        library::button(
                            "snippet-edit-trigger",
                            tr(
                                lang,
                                if snippet.trigger.is_some() {
                                    "Edit trigger"
                                } else {
                                    "Set trigger"
                                },
                                if snippet.trigger.is_some() {
                                    "修改缩写"
                                } else {
                                    "设置缩写"
                                },
                            ),
                            None,
                            ButtonKind::Ghost,
                            true,
                            p,
                            cx,
                        )
                        .px(px(6.))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.edit_snippet_focusing(
                                    Some(shortcut_edit.clone()),
                                    true,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    ),
            );
        if let Some(trigger) = &snippet.trigger {
            shortcut = shortcut
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .min_w_0()
                        .child(
                            div()
                                .font_family(library::mono())
                                .text_size(p.style.font_item())
                                .text_color(p.accent)
                                .bg(p.soft)
                                .rounded(p.style.radius_badge())
                                .px(px(8.))
                                .py(px(3.))
                                .child(trigger.clone()),
                        )
                        .child(
                            div()
                                .text_size(p.style.font_micro())
                                .text_color(p.dim)
                                .child("+"),
                        )
                        .child(library::key("Tab", p))
                        .child(library::icon("arrow", 13., p.dim))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(library::mono())
                                .text_size(p.style.font_caption())
                                .text_color(p.text2)
                                .child(first_non_empty_line(&snippet.body).to_owned()),
                        )
                        .child(
                            library::button(
                                "snippet-try-trigger",
                                tr(lang, "Try it", "试一试"),
                                Some("arrow"),
                                ButtonKind::Normal,
                                true,
                                p,
                                cx,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.fill_selected_snippet(window, cx),
                            )),
                        ),
                )
                .child(
                    div()
                        .mt(px(8.))
                        .text_size(p.style.font_micro())
                        .line_height(p.style.line_height(16.))
                        .text_color(p.dim)
                        .child(tr(
                            lang,
                            "Type the trigger and press Tab.",
                            "终端输入缩写后按 Tab 展开。",
                        )),
                );
        } else {
            shortcut = shortcut.child(
                div()
                    .text_size(p.style.font_micro())
                    .line_height(p.style.line_height(16.))
                    .text_color(p.dim)
                    .child(tr(
                        lang,
                        "Set a trigger to expand with Tab.",
                        "设置缩写后可按 Tab 展开。",
                    )),
            );
        }
        scroll = scroll.child(shortcut);
        if !parameters.is_empty() {
            let params_modified = parameters.iter().any(|(name, default)| {
                self.snippets
                    .variables
                    .iter()
                    .find(|(key, _)| key == name)
                    .is_some_and(|(_, input)| {
                        input.read(cx).value().as_ref() != default.as_deref().unwrap_or("")
                    })
            });
            let reset_defaults: Vec<(String, String)> = parameters
                .iter()
                .map(|(name, default)| (name.clone(), default.clone().unwrap_or_default()))
                .collect();
            let header = h_flex()
                .w_full()
                .items_center()
                .gap(px(7.))
                .mb(px(11.))
                .text_size(p.style.font_item())
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text2)
                .child(library::icon("braces", 14., p.muted))
                .child(tr(lang, "Fill parameters", "填写参数"))
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(p.style.font_micro())
                        .font_weight(FontWeight::NORMAL)
                        .text_color(p.dim)
                        .child(tr(lang, "For this command only", "仅用于本次命令")),
                )
                .when(params_modified, |row| {
                    row.child(
                        library::button(
                            "snippet-params-reset",
                            tr(lang, "Reset", "恢复默认"),
                            Some("rotate"),
                            ButtonKind::Ghost,
                            true,
                            p,
                            cx,
                        )
                        .px(px(6.))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                for (name, default) in &reset_defaults {
                                    if let Some((_, input)) =
                                        this.snippets.variables.iter().find(|(key, _)| key == name)
                                    {
                                        input.update(cx, |state, cx| {
                                            state.set_value(default.clone(), window, cx)
                                        });
                                    }
                                }
                                this.snippets.error = None;
                                cx.notify();
                            },
                        )),
                    )
                });
            let mut section = v_flex().mt(px(24.)).child(header);
            for pair in parameters.chunks(2) {
                let mut row = h_flex().w_full().gap(px(12.));
                for (name, default) in pair {
                    let mut field = v_flex().flex_1().min_w_0();
                    let description = match name.as_str() {
                        "service" | "unit" => tr(lang, "Service name", "服务名称"),
                        "lines" => tr(lang, "Log lines", "日志行数"),
                        "port" => tr(lang, "Port", "端口"),
                        "since" => tr(lang, "Start time", "起始时间"),
                        "hours" => tr(lang, "Retention", "保留时长"),
                        "url" => tr(lang, "URL", "请求地址"),
                        "host" | "hostname" => tr(lang, "Host", "主机"),
                        "user" | "username" => tr(lang, "Username", "用户名"),
                        "path" | "dir" | "file" => tr(lang, "Path", "路径"),
                        "container" => tr(lang, "Container", "容器名"),
                        "namespace" | "ns" => tr(lang, "Namespace", "命名空间"),
                        "branch" => tr(lang, "Branch", "分支"),
                        "tag" => tr(lang, "Tag", "标签"),
                        "pid" => tr(lang, "PID", "进程号"),
                        "db" | "database" => tr(lang, "Database", "数据库"),
                        _ => tr(lang, "Parameter", "参数值"),
                    };
                    field = field.child(
                        h_flex()
                            .justify_between()
                            .gap(px(8.))
                            .mb(px(6.))
                            .text_size(p.style.font_caption())
                            .text_color(p.muted)
                            .child(
                                h_flex()
                                    .gap(px(4.))
                                    .items_center()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_family(library::mono())
                                            .text_color(p.text2)
                                            .child(name.clone()),
                                    )
                                    .when(default.is_none(), |label| {
                                        label.child(div().text_color(p.red).child("*")).child(
                                            library::badge(tr(lang, "Required", "必填"), "red", p)
                                                .px(px(5.))
                                                .py(px(0.)),
                                        )
                                    }),
                            )
                            .child(description),
                    );
                    if let Some((_, input)) =
                        self.snippets.variables.iter().find(|(key, _)| key == name)
                    {
                        field = field.child(library::input(input, p).font_family(library::mono()));
                    }
                    field = field.child(
                        div()
                            .mt(px(4.))
                            .text_size(p.style.font_micro())
                            .text_color(p.dim)
                            .child(format!(
                                "{} {}",
                                tr(lang, "Default:", "默认值："),
                                default.as_deref().unwrap_or(tr(lang, "Not set", "未设置"))
                            )),
                    );
                    row = row.child(field);
                }
                if pair.len() == 1 {
                    row = row.child(div().flex_1());
                }
                section = section.child(row.mb(px(12.)));
            }
            scroll = scroll.child(section);
        }
        let values: Vec<_> = self
            .snippets
            .variables
            .iter()
            .map(|(name, input)| (name.clone(), input.read(cx).value().to_string()))
            .collect();
        let params_ready = !missing_required_params(snippet, &values);
        let preview = snippet.render(&values);
        let line_send_mode = is_multiline(&preview) && self.snippets.detail_line_by_line;
        if !parameters.is_empty() {
            scroll = scroll.child(
                v_flex()
                    .mt(px(20.))
                    .px(px(16.))
                    .py(px(12.))
                    .rounded(p.style.radius_card())
                    .bg(if params_ready { p.mint_soft } else { p.panel })
                    .when(!params_ready, |card| {
                        card.border_1().border_color(p.amber.opacity(0.32))
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .mb(px(8.))
                            .text_size(p.style.font_caption())
                            .text_color(if params_ready { p.mint } else { p.amber })
                            .child(library::icon(
                                if params_ready { "check" } else { "info" },
                                12.,
                                if params_ready { p.mint } else { p.amber },
                            ))
                            .child(tr(lang, "Expanded content", "展开后的内容"))
                            .child(div().flex_1())
                            .child(div().opacity(0.8).child(if !params_ready {
                                tr(lang, "Missing required parameters", "缺少必填参数")
                            } else {
                                tr(lang, "Live preview", "实时预览")
                            })),
                    )
                    .child(
                        div()
                            .id("snippet-expanded-preview")
                            .font_family(library::mono())
                            .text_size(p.style.font_caption())
                            .line_height(p.style.line_height(20.))
                            .text_color(p.text2)
                            .whitespace_normal()
                            .child(preview.clone())
                            .test_support(),
                    ),
            );
        }
        if is_multiline(&preview) {
            scroll = scroll.child(library::line_send_row(
                preview
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .split('\n')
                    .count(),
                library::ExactSwitch::new(
                    "snippet-detail-line-by-line",
                    self.snippets.detail_line_by_line,
                    lang,
                    p,
                )
                .on_click(cx.listener(|this, value: &bool, _, cx| {
                    this.snippets.detail_line_by_line = *value;
                    cx.notify();
                })),
                lang,
                p,
            ));
        }
        let has_expansion =
            self.command_bar.terminal_expansion.is_some() || self.command_bar.invalid_expansion;
        let running_terminal = self.active_running_terminal(None);
        let footer = library::action_bar(p)
            .test_support()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .items_center()
                    .child(if has_expansion {
                        library::button(
                            "snippet-expansion-cancel",
                            tr(lang, "Cancel expansion", "取消展开"),
                            Some("x"),
                            ButtonKind::Ghost,
                            true,
                            p,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_snippet_expansion(window, cx)
                        }))
                        .into_any_element()
                    } else if let Some((_, title)) = &running_terminal {
                        h_flex()
                            .min_w_0()
                            .gap(px(6.))
                            .items_center()
                            .text_size(p.style.font_micro())
                            .text_color(p.muted)
                            .child(library::icon("term", 12., p.mint))
                            .child(div().min_w_0().truncate().child(title.clone()))
                            .into_any_element()
                    } else {
                        h_flex()
                            .min_w_0()
                            .gap(px(5.))
                            .items_center()
                            .text_size(p.style.font_micro())
                            .text_color(p.dim)
                            .child(library::icon("term", 12., p.dim))
                            .child(div().min_w_0().truncate().child(tr(
                                lang,
                                "No terminal",
                                "未连接终端",
                            )))
                            .into_any_element()
                    }),
            )
            .when(!line_send_mode && running_terminal.is_some(), |bar| {
                bar.child(
                    library::button(
                        "snippet-run",
                        tr(lang, "Run", "立即运行"),
                        Some("play"),
                        ButtonKind::Normal,
                        false,
                        p,
                        cx,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.run_selected_snippet(window, cx)),
                    ),
                )
            })
            .child(
                library::button(
                    "snippet-fill",
                    if line_send_mode {
                        tr(lang, "Send lines", "逐行发送")
                    } else {
                        tr(lang, "Insert into terminal", "填入终端")
                    },
                    Some("term"),
                    ButtonKind::Normal,
                    false,
                    p,
                    cx,
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.fill_selected_snippet(window, cx)),
                ),
            )
            .child(
                library::button(
                    "snippet-copy",
                    tr(
                        lang,
                        if is_shell_lang {
                            "Copy command"
                        } else {
                            "Copy content"
                        },
                        if is_shell_lang {
                            "复制命令"
                        } else {
                            "复制内容"
                        },
                    ),
                    Some("copy"),
                    ButtonKind::Primary,
                    false,
                    p,
                    cx,
                )
                .child(
                    library::key(shortcut_label("⌘↵", "Ctrl+Enter"), p)
                        .ml(px(4.))
                        .border_color(p.primary_fg.opacity(0.24))
                        .text_color(p.primary_fg),
                )
                .on_click(cx.listener(|this, _, _, cx| this.copy_selected_snippet(cx))),
            );
        let mut detail = v_flex()
            .h_full()
            .min_h_0()
            .min_w_0()
            .child(scroll.smooth_y_scroll("snippet-detail-scroll"))
            .child(footer);
        if self.snippets.menu_open {
            detail = detail.child(div().absolute().inset_0().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.snippets.menu_open = false;
                    cx.notify();
                }),
            ));
        }
        detail.into_any_element()
    }
}

fn editor_row(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    align_top: bool,
    p: LibraryPalette,
) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .gap(px(12.))
        .when(align_top, |row| row.items_start())
        .when(!align_top, |row| row.items_center())
        .child(
            div()
                .w(px(76.))
                .flex_shrink_0()
                .text_size(p.style.font_item())
                .line_height(p.style.line_height(20.))
                .text_color(p.text2)
                .when(align_top, |label| label.pt(px(8.)))
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().child(control))
}

fn normalize_language(language: Option<&str>) -> String {
    let trimmed = language.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        "bash".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn missing_required_params(record: &SnippetRecord, values: &[(String, String)]) -> bool {
    record.parameters().iter().any(|(name, default)| {
        default.is_none()
            && !values
                .iter()
                .any(|(key, value)| key == name && !value.trim().is_empty())
    })
}

fn first_non_empty_line(body: &str) -> &str {
    body.lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .unwrap_or("")
}

fn snippet_folder_error_message(
    lang: ResolvedLanguage,
    name: &str,
    error: &pipit_vault::VaultError,
) -> String {
    if name.is_empty() || name.len() > 160 {
        return tr(
            lang,
            "Enter a folder name (up to 160 bytes).",
            "请输入文件夹名称（最多 160 字节）。",
        )
        .to_owned();
    }
    if let pipit_vault::VaultError::InvalidSnippet(msg) = error {
        if msg.contains("already exists") {
            return tr(
                lang,
                "A folder with this name already exists at this level.",
                "同级目录中已存在同名文件夹。",
            )
            .to_owned();
        }
        if msg.contains("no longer exists") {
            return tr(
                lang,
                "The parent folder no longer exists.",
                "父文件夹已不存在。",
            )
            .to_owned();
        }
    }
    error.to_string()
}

fn format_language_label(language: &str) -> String {
    match language.trim().to_ascii_lowercase().as_str() {
        "" | "sh" | "bash" | "zsh" | "shell" => "Shell".to_owned(),
        "ps1" | "powershell" => "PowerShell".to_owned(),
        "js" | "javascript" => "JavaScript".to_owned(),
        "ts" | "typescript" => "TypeScript".to_owned(),
        "py" | "python" => "Python".to_owned(),
        "rs" | "rust" => "Rust".to_owned(),
        "yml" | "yaml" => "YAML".to_owned(),
        "json" => "JSON".to_owned(),
        "sql" => "SQL".to_owned(),
        "md" | "markdown" => "Markdown".to_owned(),
        "java" => "Java".to_owned(),
        "go" => "Go".to_owned(),
        "text" | "txt" | "plain" => "Text".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Shell".to_owned(),
            }
        }
    }
}

fn optional_text(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

fn in_folder(mut folder: Option<Uuid>, ancestor: Uuid, folders: &[SnippetFolder]) -> bool {
    let mut seen = HashSet::new();
    while let Some(id) = folder {
        if id == ancestor {
            return true;
        }
        if !seen.insert(id) {
            break;
        }
        folder = folders
            .iter()
            .find(|f| f.meta.id == id)
            .and_then(|f| f.parent_id);
    }
    false
}

fn expand_folder_ancestors(
    folders: &[SnippetFolder],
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

fn folder_tree(folders: &[SnippetFolder], collapsed: &HashSet<Uuid>) -> Vec<(Uuid, usize)> {
    fn visit(
        parent: Option<Uuid>,
        depth: usize,
        folders: &[SnippetFolder],
        collapsed: &HashSet<Uuid>,
        seen: &mut HashSet<Uuid>,
        out: &mut Vec<(Uuid, usize)>,
    ) {
        for folder in folders.iter().filter(|f| f.parent_id == parent) {
            if seen.insert(folder.meta.id) {
                out.push((folder.meta.id, depth));
                if !collapsed.contains(&folder.meta.id) {
                    visit(
                        Some(folder.meta.id),
                        depth + 1,
                        folders,
                        collapsed,
                        seen,
                        out,
                    );
                }
            }
        }
    }
    let mut out = Vec::new();
    visit(None, 0, folders, collapsed, &mut HashSet::new(), &mut out);
    out
}

fn folder_paths(folders: &[SnippetFolder]) -> Vec<(Uuid, String)> {
    let by_id: HashMap<_, _> = folders.iter().map(|f| (f.meta.id, f)).collect();
    folder_tree(folders, &HashSet::new())
        .into_iter()
        .filter_map(|(id, _)| {
            let mut parts = Vec::new();
            let mut next = Some(id);
            let mut seen = HashSet::new();
            while let Some(current) = next {
                if !seen.insert(current) {
                    break;
                }
                let folder = by_id.get(&current)?;
                parts.push(folder.name.clone());
                next = folder.parent_id;
            }
            parts.reverse();
            Some((id, parts.join(" / ")))
        })
        .collect()
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, ElementId, Modifiers, MouseButton, ScrollDelta, SharedString,
        TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        HostProfile, ProtocolConfig, SessionRegistry, SettingsStore, SnippetExecutionMode,
        SnippetRecord, TelnetConfig, VaultRecordMeta,
    };
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::AppShell;
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn context_favorite_preserves_dirty_snippets_and_rejects_concurrent_updates(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let snippet = vault
            .save_snippet(SnippetRecord::new("Fixture snippet", "echo before"))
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
                shell.edit_snippet(Some(snippet.clone()), window, cx);
                let body = shell.snippets.draft.as_ref().unwrap().body.clone();
                body.update(cx, |input, cx| input.set_value("echo edited", window, cx));
                shell.snippet_item_action(snippet.meta.id, 3, window, cx);
                assert!(shell.snippets.error.is_none());
                assert_eq!(body.read(cx).value(), "echo edited");
                assert!(shell.save_snippet_draft(window, cx));
                let saved = vault.list_snippets().unwrap().remove(0);
                assert_eq!(saved.body, "echo edited");
                assert!(saved.favorite);

                shell.edit_snippet(Some(saved.clone()), window, cx);
                let body = shell.snippets.draft.as_ref().unwrap().body.clone();
                body.update(cx, |input, cx| input.set_value("echo unsaved", window, cx));
                let mut external = saved.clone();
                external.body = "echo concurrent".into();
                let external = vault
                    .save_snippet_if_current(external, Some(saved.meta.revision))
                    .unwrap();
                shell.snippet_item_action(snippet.meta.id, 3, window, cx);
                assert!(shell.snippets.error.is_some());
                assert!(!shell.save_snippet_draft(window, cx));
                assert_eq!(body.read(cx).value(), "echo unsaved");
                assert_eq!(vault.list_snippets().unwrap().remove(0), external);
            });
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn snippet_library_routes_folders_and_saves_global_shortcuts(cx: &mut TestAppContext) {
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
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Fixture host".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Telnet(TelnetConfig::new("example.test", 23)),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let snippet = vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Inspect".into(),
                group: None,
                tags: vec!["ops".into()],
                body: "echo {{name:world}}".into(),
                mode: SnippetExecutionMode::Insert,
                folder_id: None,
                favorite: false,
                applicable_host_ids: vec![host.meta.id],
                trigger: Some("inspect".into()),
                send_line_by_line: false,
                description: None,
                usage_notes: None,
                language: None,
            })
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
        let root = visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("rail-snippets", cx);
            window.render_frame(cx);
            assert!(window.try_find("snippet-navigation").is_none());
            assert!(window.try_find("library-section-header").is_none());
            let list = window.find("snippet-list").bounds();
            let detail = window.find("snippet-detail").bounds();
            assert!(list.left() < detail.left());
            assert_eq!(list.top(), detail.top());
            let footer = window.find("library-action-bar").bounds();
            let expected = crate::ui_theme::UiSemanticPalette::current(cx)
                .style
                .control_h_primary()
                + px(16.);
            assert_eq!(footer.size.height, expected);
            assert_eq!(footer.bottom(), detail.bottom());
            assert_eq!(shell.read(cx).snippets.selected, Some(snippet.meta.id));
            window.find("snippet-copy").bounds();
            window.find("snippet-root").bounds().center()
        });
        visual.simulate_mouse_down(root, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(root, MouseButton::Right, Modifiers::default());
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("ctx-snippet-folder-new", cx);
            shell.update(cx, |shell, cx| {
                shell
                    .snippets
                    .folder_name
                    .update(cx, |input, cx| input.set_value("Ops", window, cx));
            });
            window.render_frame(cx);
            window.click("snippet-folder-save", cx);
        });
        let folder = vault.list_snippet_folders().unwrap().pop().unwrap();
        assert_eq!(folder.name, "Ops");
        assert_eq!(folder.parent_id, None);
        visual.update(|window, cx| {
            window.render_frame(cx);
            let list = window.find("snippet-list").bounds();
            let all = window.find("snippet-root").bounds();
            let folder_row = window
                .find(SharedString::from(format!(
                    "snippet-folder-{}",
                    folder.meta.id
                )))
                .bounds();
            let folder_slot = window
                .find(SharedString::from(format!(
                    "snippet-folder-slot-{}",
                    folder.meta.id
                )))
                .bounds();
            assert!(folder_row.top() >= all.bottom());
            assert!(folder_row.left() >= list.left());
            assert!(folder_slot.left() >= list.left());
            assert!(window.try_find("snippet-folder-create").is_none());
            window.click("snippet-header-new", cx);
            window.render_frame(cx);
            assert!(window.try_find("library-dialog-scroll").is_none());
            let detail = window.find("snippet-detail").bounds();
            let editor = window.find("snippet-editor").bounds();
            assert!(editor.left() >= detail.left());
            assert!(editor.right() <= detail.right() + px(1.));
            let footer = window.find("library-action-bar").bounds();
            let expected = crate::ui_theme::UiSemanticPalette::current(cx)
                .style
                .control_h_primary()
                + px(16.);
            assert_eq!(footer.size.height, expected);
            assert_eq!(footer.bottom(), editor.bottom());
            window.find("snippet-editor-preview").bounds();
            let toolbar = window.find("snippet-editor-toolbar").bounds();
            let scroll = window.find("snippet-editor-scroll").bounds();
            let preview_scroll = window.find("snippet-editor-preview-scroll").bounds();
            assert!(toolbar.top() >= editor.top() - px(1.));
            assert!(
                toolbar.bottom() <= scroll.top() + px(1.),
                "editor={editor:?} toolbar={toolbar:?} scroll={scroll:?}"
            );
            assert!(preview_scroll.left() >= scroll.right());
            let form = window.find("snippet-editor-form").bounds();
            assert!(
                form.bottom() <= scroll.bottom() + px(1.),
                "form={form:?} scroll={scroll:?}"
            );
            shell.update(cx, |shell, cx| {
                let draft = shell.snippets.draft.as_ref().unwrap();
                draft
                    .title
                    .update(cx, |input, cx| input.set_value("New command", window, cx));
                draft.body.update(cx, |input, cx| {
                    input.set_value("echo {{service:web}}", window, cx)
                });
                draft
                    .trigger
                    .update(cx, |input, cx| input.set_value("hello", window, cx));
            });
            window.render_frame(cx);
            let preview_scope = ElementId::from("snippet-editor-preview-content");
            let preview = gpui_kit::base::test_support::texts(window)
                .into_iter()
                .filter(|text| text.path().contains(&preview_scope))
                .map(|text| text.text().to_owned())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(preview.contains("echo web"), "preview was {preview:?}");
            assert!(window.try_find(("snippet-draft-host", 0_usize)).is_none());
            assert!(window.try_find("snippet-draft-line-by-line").is_none());
            let body = shell.read(cx).snippets.draft.as_ref().unwrap().body.clone();
            body.update(cx, |input, cx| {
                input.set_value("echo {{service:db}}", window, cx)
            });
            window.render_frame(cx);
            let preview = gpui_kit::base::test_support::texts(window)
                .into_iter()
                .filter(|text| text.path().contains(&preview_scope))
                .map(|text| text.text().to_owned())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(preview.contains("echo db"), "preview was {preview:?}");
            window.click("snippet-draft-save", cx);
        });
        let created = vault
            .list_snippets()
            .unwrap()
            .into_iter()
            .find(|s| s.name == "New command")
            .unwrap();
        assert_eq!(created.folder_id, Some(folder.meta.id));
        assert!(created.applicable_host_ids.is_empty());
        assert_eq!(created.trigger.as_deref(), Some("hello"));
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("snippet-header-new", cx);
            shell.update(cx, |shell, cx| {
                let draft = shell.snippets.draft.as_ref().unwrap();
                draft.title.update(cx, |input, cx| {
                    input.set_value("Duplicate trigger", window, cx)
                });
                draft.body.update(cx, |input, cx| {
                    input.set_value("echo keep draft", window, cx)
                });
                draft
                    .trigger
                    .update(cx, |input, cx| input.set_value("hello", window, cx));
            });
            window.render_frame(cx);
            window.click("snippet-draft-save", cx);
            assert!(shell.read(cx).snippets.error.is_some());
            assert_eq!(
                shell
                    .read(cx)
                    .snippets
                    .draft
                    .as_ref()
                    .unwrap()
                    .body
                    .read(cx)
                    .value(),
                "echo keep draft"
            );
            assert_eq!(vault.list_snippets().unwrap().len(), 2);
            let trigger = shell
                .read(cx)
                .snippets
                .draft
                .as_ref()
                .unwrap()
                .trigger
                .clone();
            trigger.update(cx, |input, cx| input.set_value("bad trigger", window, cx));
            window.render_frame(cx);
            window.click("snippet-draft-save", cx);
            assert!(shell.read(cx).snippets.error.is_some());
            window.render_frame(cx);
            window.click("snippet-draft-cancel", cx);
            assert!(shell.read(cx).snippets.draft.is_none());
            window.render_frame(cx);
            window.click("snippet-more", cx);
            window.render_frame(cx);
            window.click("snippet-duplicate", cx);
            assert!(
                shell
                    .read(cx)
                    .snippets
                    .draft
                    .as_ref()
                    .unwrap()
                    .trigger
                    .read(cx)
                    .value()
                    .is_empty()
            );
            assert!(
                shell
                    .read(cx)
                    .snippets
                    .draft
                    .as_ref()
                    .unwrap()
                    .original
                    .is_none()
            );
            shell.update(cx, |shell, _| shell.snippets.draft = None);
            window.render_frame(cx);
            window.click("snippet-edit", cx);
            window.render_frame(cx);
            assert!(window.try_find("library-dialog-scroll").is_none());
            window.find("snippet-editor").bounds();
            let body = shell.read(cx).snippets.draft.as_ref().unwrap().body.clone();
            body.update(cx, |input, cx| {
                input.set_value("echo one\necho two", window, cx)
            });
            window.render_frame(cx);
            assert!(window.try_find("snippet-draft-line-by-line").is_some());
            window.scroll(
                "snippet-editor-scroll",
                ScrollDelta::Pixels(point(px(0.), px(-240.))),
                cx,
            );
            window.render_frame(cx);
            window.click("snippet-draft-line-by-line", cx);
            assert!(shell.read(cx).snippets.draft.as_ref().unwrap().line_by_line);
            body.update(cx, |input, cx| {
                input.set_selected_range(0..input.value().len(), cx);
                gpui_kit::EntityInputHandler::replace_text_in_range(
                    input, None, "single", window, cx,
                );
            });
        });
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(!shell.read(cx).snippets.draft.as_ref().unwrap().line_by_line);
            assert!(window.try_find("snippet-draft-line-by-line").is_none());
            let body = shell.read(cx).snippets.draft.as_ref().unwrap().body.clone();
            body.update(cx, |input, cx| {
                input.set_value("echo one\necho two", window, cx)
            });
            window.render_frame(cx);
            window.scroll(
                "snippet-editor-scroll",
                ScrollDelta::Pixels(point(px(0.), px(-240.))),
                cx,
            );
            window.render_frame(cx);
            window.click("snippet-draft-line-by-line", cx);
            window.click("snippet-draft-save", cx);
        });
        assert!(
            vault
                .list_snippets()
                .unwrap()
                .iter()
                .find(|s| s.meta.id == created.meta.id)
                .unwrap()
                .send_line_by_line
        );

        let folder_row = SharedString::from(format!("snippet-folder-{}", folder.meta.id));
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.right_click(folder_row.clone(), cx);
            window.click("ctx-snippet-folder-delete", cx);
            assert!(shell.read(cx).snippets.error.is_some());
        });
        assert_eq!(vault.list_snippet_folders().unwrap().len(), 1);

        vault.delete_snippet(created.meta.id).unwrap();
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.right_click(folder_row, cx);
            window.click("ctx-snippet-folder-delete", cx);
        });
        assert!(vault.list_snippet_folders().unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn snippet_tree_respects_collapse_and_keeps_synced_orphans_visible(cx: &mut TestAppContext) {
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
        let parent = vault.save_snippet_folder("Operations", None).unwrap();
        let child = vault
            .save_snippet_folder("Deployments", Some(parent.meta.id))
            .unwrap();
        let mut snippet = SnippetRecord::new("Deploy", "echo deploy");
        snippet.folder_id = Some(child.meta.id);
        let saved_snippet = vault.save_snippet(snippet).unwrap();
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
            shell.update(cx, |shell, cx| shell.show_snippets_library(cx));
            window.render_frame(cx);
            let all = window.find("snippet-root").bounds();
            let parent_row = window
                .find(SharedString::from(format!(
                    "snippet-folder-{}",
                    parent.meta.id
                )))
                .bounds();
            let child_row = window
                .find(SharedString::from(format!(
                    "snippet-folder-{}",
                    child.meta.id
                )))
                .bounds();
            let snippet_row_id =
                SharedString::from(format!("snippet-row-{}", saved_snippet.meta.id));
            let snippet_row = window.find(snippet_row_id.clone()).bounds();
            let parent_slot = window
                .find(SharedString::from(format!(
                    "snippet-folder-slot-{}",
                    parent.meta.id
                )))
                .bounds();
            let child_slot = window
                .find(SharedString::from(format!(
                    "snippet-folder-slot-{}",
                    child.meta.id
                )))
                .bounds();
            assert!(all.top() < parent_row.top());
            assert!(parent_row.top() < child_row.top());
            assert!(child_row.top() < snippet_row.top());
            assert_eq!(child_slot.left() - parent_slot.left(), px(16.));
            let parent_icon = window
                .find(SharedString::from(format!(
                    "snippet-folder-icon-{}",
                    parent.meta.id
                )))
                .bounds();
            let child_icon = window
                .find(SharedString::from(format!(
                    "snippet-folder-icon-{}",
                    child.meta.id
                )))
                .bounds();
            assert_eq!(parent_icon.size.width, px(16.));
            assert_eq!(child_icon.left() - parent_icon.left(), px(16.));
            assert!(window.try_find("snippet-folder-create").is_none());

            let parent_toggle =
                SharedString::from(format!("snippet-folder-slot-{}", parent.meta.id));
            let child_row_id = SharedString::from(format!("snippet-folder-{}", child.meta.id));
            window.click(parent_toggle.clone(), cx);
            window.render_frame(cx);
            assert!(window.try_find(child_row_id.clone()).is_none());
            assert!(window.try_find(snippet_row_id.clone()).is_none());
            window.click(parent_toggle, cx);
            window.render_frame(cx);
            assert!(window.try_find(child_row_id.clone()).is_some());
            assert!(window.try_find(snippet_row_id.clone()).is_some());
            window.click(child_row_id.clone(), cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).snippets.active_folder,
                Some(child.meta.id)
            );
            assert!(window.try_find(snippet_row_id.clone()).is_none());
            window.click(child_row_id, cx);
            window.render_frame(cx);
            assert!(window.try_find(snippet_row_id.clone()).is_some());

            let mut direct_snippet = SnippetRecord::new("Synced snippet", "echo synced");
            direct_snippet.folder_id = Some(parent.meta.id);
            let direct_snippet = vault.save_snippet(direct_snippet).unwrap();
            let direct_row_id =
                SharedString::from(format!("snippet-row-{}", direct_snippet.meta.id));
            let mut snapshot = vault.export_sync_snapshot().unwrap();
            snapshot
                .snippet_folders
                .get_mut(&parent.meta.id)
                .unwrap()
                .meta
                .mark_deleted(Uuid::new_v4());
            vault.apply_sync_snapshot(snapshot).unwrap();
            cx.notify(shell.entity_id());
            window.render_frame(cx);
            assert!(window.try_find(snippet_row_id.clone()).is_some());
            assert!(window.try_find(direct_row_id.clone()).is_some());

            let mut snapshot = vault.export_sync_snapshot().unwrap();
            snapshot
                .snippets
                .get_mut(&direct_snippet.meta.id)
                .unwrap()
                .folder_id = Some(Uuid::new_v4());
            snapshot
                .snippet_folders
                .get_mut(&child.meta.id)
                .unwrap()
                .parent_id = Some(child.meta.id);
            vault.apply_sync_snapshot(snapshot).unwrap();
            cx.notify(shell.entity_id());
            window.render_frame(cx);
            assert!(window.try_find(snippet_row_id).is_some());
            assert!(window.try_find(direct_row_id).is_some());
        });
    }

    #[gpui_kit::test]
    fn snippet_filters_flatten_tree_tag_popover_escape_and_no_param_preview(
        cx: &mut TestAppContext,
    ) {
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
        let folder = vault.save_snippet_folder("Ops", None).unwrap();
        let with_params = vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Logs".into(),
                group: None,
                tags: vec!["ops".into()],
                body: "docker logs {{service:web}}".into(),
                mode: SnippetExecutionMode::Insert,
                folder_id: Some(folder.meta.id),
                favorite: true,
                applicable_host_ids: Vec::new(),
                trigger: Some("dlog".into()),
                send_line_by_line: false,
                description: None,
                usage_notes: None,
                language: None,
            })
            .unwrap();
        let plain = vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Status".into(),
                group: None,
                tags: vec!["db".into()],
                body: "systemctl status postgresql".into(),
                mode: SnippetExecutionMode::Insert,
                folder_id: None,
                favorite: false,
                applicable_host_ids: Vec::new(),
                trigger: None,
                send_line_by_line: false,
                description: None,
                usage_notes: None,
                language: None,
            })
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
        let folder_row = SharedString::from(format!("snippet-folder-{}", folder.meta.id));
        let params_row = SharedString::from(format!("snippet-row-{}", with_params.meta.id));
        let plain_row = SharedString::from(format!("snippet-row-{}", plain.meta.id));
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_snippets_library(cx));
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_some());
            assert!(window.try_find(params_row.clone()).is_some());
            assert!(window.try_find(plain_row.clone()).is_some());

            // No-parameter snippet omits duplicate expanded preview card.
            window.click(plain_row.clone(), cx);
            window.render_frame(cx);
            assert!(window.try_find("snippet-expanded-preview").is_none());

            // Parameterized snippet keeps live expanded preview card.
            window.click(params_row.clone(), cx);
            window.render_frame(cx);
            assert!(window.try_find("snippet-expanded-preview").is_some());

            // Favorites filter flattens tree and hides folders.
            window.click("snippet-favorites", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(params_row.clone()).is_some());
            assert!(window.try_find(plain_row.clone()).is_none());

            // Triggers filter flattens tree.
            window.click("snippet-shortcuts", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(params_row.clone()).is_some());
            assert!(window.try_find(plain_row.clone()).is_none());

            // Back to All restores tree.
            window.click("snippet-root", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_some());

            // Search flattens tree; clearing restores tree.
            let search = shell.read(cx).snippets.search.clone();
            search.update(cx, |input, cx| input.set_value("postgresql", window, cx));
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            assert!(window.try_find(params_row.clone()).is_none());
            assert!(window.try_find(plain_row.clone()).is_some());
            window.click("snippet-search-clear", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_some());

            // Tag popover opens, Escape closes it, selecting tag filters flat list.
            window.click("snippet-tag-filter", cx);
            window.render_frame(cx);
            assert!(window.try_find("snippet-tag-menu").is_some());
            shell.update(cx, |shell, cx| {
                assert!(shell.handle_snippet_escape(window, cx));
            });
            window.render_frame(cx);
            assert!(window.try_find("snippet-tag-menu").is_none());

            window.click("snippet-tag-filter", cx);
            window.render_frame(cx);
            window.click("snippet-tag-choice-0", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row.clone()).is_none());
            window.click("snippet-root", cx);
            window.render_frame(cx);
            assert!(window.try_find(folder_row).is_some());
            window.remove_window();
        });
    }

    #[gpui_kit::test]
    fn snippet_editor_stacks_preview_on_narrow_windows(cx: &mut TestAppContext) {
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
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(800.), px(600.)),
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
            shell.update(cx, |shell, cx| shell.show_snippets_library(cx));
            window.render_frame(cx);
            window.click("snippet-header-new", cx);
            window.render_frame(cx);
            let toolbar = window.find("snippet-editor-toolbar").bounds();
            let scroll = window.find("snippet-editor-scroll").bounds();
            let preview = window.find("snippet-editor-preview").bounds();
            assert!(toolbar.bottom() <= scroll.top() + px(1.));
            assert!(preview.left() >= scroll.left());
            assert!(preview.right() <= scroll.right() + px(1.));
            assert!(preview.top() > scroll.top() + px(200.));
            assert!(window.try_find("snippet-editor-preview-scroll").is_none());
        });
    }

    #[gpui_kit::test]
    fn snippet_folder_dropdown_floats_and_animates(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = false)
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let folder = vault.save_snippet_folder("Ops", None).unwrap();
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
            shell.update(cx, |shell, cx| shell.show_snippets_library(cx));
            window.render_frame(cx);
            window.click("snippet-header-new", cx);
            window.render_frame(cx);
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        let (tags_top, select_bottom, initial_top) = visual.update(|window, cx| {
            window.render_frame(cx);
            let tags_top = window.find("snippet-draft-tags").bounds().top();
            let select = window.find("snippet-folder-select").bounds();
            window.click("snippet-folder-select", cx);
            let choices = window.find("snippet-folder-choices").bounds();
            assert!(choices.top() >= select.bottom());
            assert_eq!(window.find("snippet-draft-tags").bounds().top(), tags_top);
            (tags_top, select.bottom(), choices.top())
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            let settled = window.find("snippet-folder-choices").bounds();
            assert_eq!(settled.top() - initial_top, px(6.));
            assert!(settled.top() >= select_bottom);
            assert_eq!(window.find("snippet-draft-tags").bounds().top(), tags_top);
            window.click(("snippet-draft-folder", 1_usize), cx);
            let draft = shell.read(cx).snippets.draft.as_ref().unwrap();
            assert_eq!(draft.folder, Some(folder.meta.id));
            assert!(!draft.folder_open);
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("snippet-folder-choices").is_none());
            assert_eq!(window.find("snippet-draft-tags").bounds().top(), tags_top);
            window.remove_window();
        });
    }

    #[gpui_kit::test]
    fn ui_lock_preserves_unsaved_snippet_draft(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.mcp.enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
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
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("rail-snippets", cx);
            window.render_frame(cx);
            window.click("snippet-header-new", cx);
            shell.update(cx, |shell, cx| {
                let draft = shell.snippets.draft.as_mut().unwrap();
                draft
                    .title
                    .update(cx, |input, cx| input.set_value("Keep me", window, cx));
                draft.body.update(cx, |input, cx| {
                    input.set_value("echo keep draft", window, cx)
                });
            });
            let (title_id, body_id) = shell.update(cx, |shell, _| {
                let draft = shell.snippets.draft.as_ref().unwrap();
                (draft.title.entity_id(), draft.body.entity_id())
            });

            shell.update(cx, |shell, cx| shell.lock_ui(window, cx));
            window.render_frame(cx);
            assert_eq!(vault.status(), pipit_core::VaultStatus::Unlocked);
            assert!(window.find("home-vault-form").visible());
            assert!(!shell.read(cx).snippets.library);
            let draft = shell.read(cx).snippets.draft.as_ref().unwrap();
            assert_eq!(draft.title.entity_id(), title_id);
            assert_eq!(draft.body.entity_id(), body_id);
            assert_eq!(draft.body.read(cx).value(), "echo keep draft");
            assert!(vault.list_snippets().unwrap().is_empty());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn snippet_metadata_trigger_validation_no_terminal_and_folder_rename(cx: &mut TestAppContext) {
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
        let folder = vault.save_snippet_folder("Alpha", None).unwrap();
        let existing = vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Base".into(),
                group: None,
                tags: vec!["ops".into()],
                body: "ssh {{host}}".into(),
                mode: SnippetExecutionMode::Insert,
                folder_id: Some(folder.meta.id),
                favorite: false,
                applicable_host_ids: Vec::new(),
                trigger: Some("sshgo".into()),
                send_line_by_line: false,
                description: None,
                usage_notes: None,
                language: None,
            })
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
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.show_snippets_library(cx));
            window.render_frame(cx);

            // 1. Opening a snippet with language=None starts clean (not dirty).
            window.click("snippet-edit", cx);
            window.render_frame(cx);
            assert!(!shell.read(cx).snippets.draft.as_ref().unwrap().changed(cx));

            // 2. Edit description, usage_notes, and language, then save.
            shell.update(cx, |shell, cx| {
                let draft = shell.snippets.draft.as_mut().unwrap();
                draft.description.update(cx, |input, cx| {
                    input.set_value("Connect quickly", window, cx)
                });
                draft.usage_notes.update(cx, |input, cx| {
                    input.set_value("Requires SSH key", window, cx)
                });
                draft.language = "python".to_owned();
                assert!(draft.changed(cx));
            });
            window.render_frame(cx);
            window.click("snippet-draft-save", cx);
            window.render_frame(cx);
        });
        let saved = vault
            .list_snippets()
            .unwrap()
            .into_iter()
            .find(|s| s.meta.id == existing.meta.id)
            .unwrap();
        assert_eq!(saved.description.as_deref(), Some("Connect quickly"));
        assert_eq!(saved.usage_notes.as_deref(), Some("Requires SSH key"));
        assert_eq!(saved.language.as_deref(), Some("python"));

        // 3. Required parameter blocks copy, and missing running terminal keeps library open.
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.copy_selected_snippet(cx));
            assert!(shell.read(cx).snippets.error.is_some());

            shell.update(cx, |shell, cx| {
                if let Some((_, input)) = shell.snippets.variables.first() {
                    input.update(cx, |state, cx| state.set_value("prod-01", window, cx));
                }
                shell.fill_selected_snippet(window, cx);
            });
            assert!(shell.read(cx).snippets.library);
            assert!(shell.read(cx).snippets.error.is_some());

            // 4. Live trigger validation (invalid & duplicate) in new snippet editor.
            window.click("snippet-header-new", cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                let draft = shell.snippets.draft.as_ref().unwrap();
                draft
                    .trigger
                    .update(cx, |input, cx| input.set_value("9bad", window, cx));
                assert!(matches!(
                    shell.trigger_status("9bad", None),
                    super::TriggerStatus::Invalid
                ));
                assert!(matches!(
                    shell.trigger_status("sshgo", None),
                    super::TriggerStatus::Duplicate(_)
                ));
                assert!(matches!(
                    shell.trigger_status("sshgo", Some(existing.meta.id)),
                    super::TriggerStatus::Valid(_)
                ));
            });
            window.render_frame(cx);
            assert!(window.try_find("snippet-trigger-validation").is_some());
            window.click("snippet-draft-cancel", cx);
            window.render_frame(cx);

            // 5. Rename folder dialog pre-fills name and persists updated name.
            shell.update(cx, |shell, cx| {
                shell.snippet_folder_action(Some(folder.meta.id), 1, window, cx);
                assert_eq!(shell.snippets.folder_name.read(cx).value(), "Alpha");
                shell
                    .snippets
                    .folder_name
                    .update(cx, |input, cx| input.set_value("Beta", window, cx));
            });
            window.render_frame(cx);
            window.click("snippet-folder-save", cx);
            window.render_frame(cx);
        });
        let renamed = vault
            .list_snippet_folders()
            .unwrap()
            .into_iter()
            .find(|f| f.meta.id == folder.meta.id)
            .unwrap();
        assert_eq!(renamed.name, "Beta");
        visual.update(|window, _| window.remove_window());
    }
}
