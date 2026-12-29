use std::collections::{HashMap, HashSet};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    ResolvedLanguage, SnippetFolder, SnippetRecord, SnippetTriggerIndex, VaultStatus, is_multiline,
};
use uuid::Uuid;

use super::library_ui::{self as library, ButtonKind, LibraryMetrics, LibraryPalette};
use super::{ActiveContextMenu, AppShell};

use crate::actions::shortcut_label;
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Scope {
    All,
    Favorites,
    Shortcuts,
    Folder(Uuid),
    Tag(String),
}

struct Draft {
    folder_open: bool,
    original: Option<SnippetRecord>,
    title: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<TextareaState>,
    trigger: Entity<InputState>,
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
        let body = self.body.read(cx).value().to_string();
        let tags = self.tags(cx);
        let trigger = self.trigger.read(cx).value().trim().to_owned();
        match &self.original {
            Some(record) => {
                record.name != title
                    || record.body != body
                    || record.folder_id != self.folder
                    || record.tags != tags
                    || record.trigger.as_deref().unwrap_or("") != trigger
                    || record.send_line_by_line != (is_multiline(&body) && self.line_by_line)
            }
            None => {
                !title.is_empty()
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
    collapsed: HashSet<Uuid>,
    root_collapsed: bool,
    creating_folder: Option<Option<Uuid>>,
    selected: Option<Uuid>,
    selected_revision: Option<u64>,
    variables: Vec<(String, Entity<InputState>)>,
    _variable_events: Vec<Subscription>,
    detail_line_by_line: bool,
    sort_by_title: bool,
    help_open: bool,
    menu_open: bool,
    draft: Option<Draft>,
    confirm_delete: Option<Uuid>,
    error: Option<String>,
    _search_events: Subscription,
}

impl Snippets {
    pub(super) fn has_draft(&self) -> bool {
        self.draft.is_some()
    }
    pub(super) fn draft_id(&self) -> Option<Uuid> {
        self.draft
            .as_ref()
            .and_then(|d| d.original.as_ref())
            .map(|s| s.meta.id)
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
        Self {
            library: false,
            search,
            folder_name,
            scope: Scope::All,
            collapsed: HashSet::new(),
            root_collapsed: false,
            creating_folder: None,
            selected: None,
            selected_revision: None,
            variables: Vec::new(),
            _variable_events: Vec::new(),
            detail_line_by_line: false,
            sort_by_title: false,
            help_open: false,
            menu_open: false,
            draft: None,
            confirm_delete: None,
            error: None,
            _search_events: search_events,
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

    pub(super) fn edit_snippet(
        &mut self,
        record: Option<SnippetRecord>,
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
                let focus = existing.title.focus_handle(cx);
                window.focus(&focus, cx);
                return true;
            }
            if !self.can_leave_snippet_draft(window, cx) {
                return false;
            }
        }
        let title = record.as_ref().map_or_else(String::new, |s| s.name.clone());
        let body = record.as_ref().map_or_else(String::new, |s| s.body.clone());
        let tags = record
            .as_ref()
            .map_or_else(String::new, |s| s.tags.join(", "));
        let folder = record.as_ref().map_or_else(
            || match self.snippets.scope {
                Scope::Folder(id) => Some(id),
                _ => None,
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
                .placeholder(tr(
                    lang,
                    "e.g. Tail container logs",
                    "例如：查看容器日志",
                ))
                .default_value(title)
        });
        let tags = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(lang, "Separate tags with commas", "用逗号分隔"))
                .default_value(tags)
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(8)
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
            original: record,
            folder,
            trigger,
            line_by_line,
            title,
            tags,
            body,
            _events: events,
        });
        self.snippets.menu_open = false;
        window.focus(
            &self.snippets.draft.as_ref().unwrap().title.focus_handle(cx),
            cx,
        );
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
                let visible = match &self.snippets.scope {
                    Scope::All => true,
                    Scope::Favorites => saved.favorite,
                    Scope::Shortcuts => saved.trigger.is_some(),
                    Scope::Folder(id) => in_folder(
                        saved.folder_id,
                        *id,
                        &self.vault.list_snippet_folders().unwrap_or_default(),
                    ),
                    Scope::Tag(tag) => saved.tags.contains(tag),
                };
                if !visible {
                    self.snippets.scope = Scope::All;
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

    pub(super) fn new_snippet_from_code(
        &mut self,
        title: String,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.show_snippets_library(cx);
        if !self.edit_snippet(None, window, cx) {
            return false;
        }
        if let Some(draft) = &self.snippets.draft {
            draft
                .title
                .update(cx, |input, cx| input.set_value(title, window, cx));
            draft
                .body
                .update(cx, |input, cx| input.set_value(body, window, cx));
        }
        true
    }

    fn duplicate_snippet(
        &mut self,
        record: SnippetRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.new_snippet_from_code(
            format!("{} {}", record.name, tr(self.lang(), "copy", "副本")),
            record.body.clone(),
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

    pub(super) fn fill_selected_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if record.parameters().iter().any(|(name, default)| {
            default.is_none()
                && !values
                    .iter()
                    .any(|(key, value)| key == name && !value.trim().is_empty())
        }) {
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
        let target_session = terminal_expansion
            .as_ref()
            .map(|r| r.session_id)
            .or(self.active_session);
        self.snippets.library = false;
        self.focus_workspace(window, cx);

        if is_multiline(&body) && self.snippets.detail_line_by_line {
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
            if let Some(sid) = target_session
                && let Some(runtime) = self
                    .registry
                    .get(sid)
                    .filter(|h| h.metadata().state == pipit_core::SessionState::Running)
                    .and_then(|h| h.runtime_as::<pipit_terminal::TerminalSession>())
            {
                self.active_modal = Some(super::ActiveModal::SnippetLinesConfirm {
                    request: None,
                    text: pipit_core::SecretText::new(body),
                    draft_targets: vec![(sid, std::sync::Arc::downgrade(&runtime))],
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
        if self.fill_terminal_input(target_session, &body, window, cx) {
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
        if action == 0 {
            self.snippets.creating_folder = Some(folder);
            if let Some(id) = folder {
                self.snippets.collapsed.remove(&id);
            }
            self.snippets.root_collapsed = false;
            self.snippets
                .folder_name
                .update(cx, |input, cx| input.set_value("", window, cx));
        } else if let Some(id) = folder {
            match self.vault.delete_snippet_folder(id) {
                Ok(()) => {
                    if self.snippets.scope == Scope::Folder(id) {
                        self.snippets.scope = Scope::All;
                    }
                    if let Some(draft) = &mut self.snippets.draft
                        && draft.folder == Some(id)
                    {
                        draft.folder = None;
                    }
                    self.snippets.creating_folder = None;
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
        cx.notify();
    }

    fn create_snippet_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.snippets.creating_folder else {
            return;
        };
        let name = self.snippets.folder_name.read(cx).value().trim().to_owned();
        match self.vault.save_snippet_folder(&name, parent) {
            Ok(folder) => {
                self.snippets.scope = Scope::Folder(folder.meta.id);
                self.snippets.creating_folder = None;
                self.snippets
                    .folder_name
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.snippets.error = None;
            }
            Err(error) => {
                self.snippets.error = Some(if name.is_empty() {
                    tr(self.lang(), "Enter a folder name.", "请输入文件夹名称。").to_owned()
                } else {
                    error.to_string()
                })
            }
        }
        cx.notify();
    }

    fn snippet_nav_row(
        &self,
        folders: &[SnippetFolder],
        id: SharedString,
        label: String,
        count: usize,
        _depth: usize,
        selected: bool,
        icon: &'static str,
        scope: Scope,
        folder: Option<Option<Uuid>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = LibraryPalette::current(cx);
        let folder_id = folder.flatten();
        let parent = folder_id.is_some_and(|id| folders.iter().any(|f| f.parent_id == Some(id)));
        let mut row = h_flex()
            .id(id)
            .relative()
            .w_full()
            .min_w_0()
            .h(p.style.sidebar_row_h())
            .pl(px(if folder_id.is_some() { 0. } else { 8. }))
            .pr(px(8.))
            .gap(px(8.))
            .items_center()
            .rounded(p.style.radius_control())
            .text_size(p.style.font_item())
            .when(selected, |r| r.font_weight(FontWeight::SEMIBOLD))
            .text_color(if selected { p.accent } else { p.text2 })
            .bg(if selected {
                p.soft
            } else {
                transparent_black()
            })
            .hover(move |s| if selected { s } else { s.bg(p.raised) })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.can_leave_snippet_draft(window, cx) {
                    return;
                }
                let changed = this.snippets.scope != scope;
                this.snippets.scope = scope.clone();
                if changed {
                    this.snippets.selected = None;
                    this.snippets.variables.clear();
                    this.snippets.error = None;
                }
                cx.notify();
            }));
        if let Some(target) = folder {
            row = row.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.active_context_menu = Some(ActiveContextMenu::SnippetFolder {
                        folder_id: target,
                        position: event.position,
                    });
                    this.context_menu_selected = 0;
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        }
        if let Some(target) = folder_id {
            let collapsed = self.snippets.collapsed.contains(&target);
            row = row.child(library::folder_guides(
                target,
                folders.iter().map(|folder| (folder.meta.id, folder.parent_id)),
                p,
            ));
            row = row.child(
                div()
                    .id(SharedString::from(format!("snippet-folder-slot-{target}")))
                    .size(px(24.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(p.style.radius_control())
                    .when(parent, |slot| {
                        slot.cursor_pointer()
                            .hover(move |slot| slot.bg(p.hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !this.snippets.collapsed.remove(&target) {
                                    this.snippets.collapsed.insert(target);
                                }
                                cx.notify();
                            }))
                    })
                    .when(parent, |slot| {
                        slot.child(
                            Icon::new(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .xsmall(),
                        )
                    })
                    .test_support(),
            );
            row = row.child(
                library::folder_icon(&label, parent && !collapsed, selected, p)
                    .id(SharedString::from(format!("snippet-folder-icon-{target}")))
                    .test_support(),
            );
        } else if icon == "tag" {
            row = row.child(
                div()
                    .w(px(14.))
                    .text_center()
                    .font_family(library::mono())
                    .text_size(p.style.font_body())
                    .text_color(p.dim)
                    .child("#"),
            );
        } else {
            let name = icon;
            row = row.child(library::icon(
                name,
                14.,
                if selected { p.accent } else { p.muted },
            ));
        }
        row.child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                div()
                    .font_family(library::mono())
                    .text_size(p.style.font_caption())
                    .text_color(if selected {
                        p.accent.opacity(0.85)
                    } else {
                        p.dim
                    })
                    .child(count.to_string()),
            )
            .test_support()
            .into_any_element()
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
        folders.sort_by_key(|f| f.meta.updated_at_ms);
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
                            .tags
                            .iter()
                            .any(|tag| tag.to_lowercase().contains(&query)))
            })
            .cloned()
            .collect();
        if self.snippets.sort_by_title {
            filtered.sort_by(|a, b| a.name.cmp(&b.name));
        }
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
        let create = |id, cx: &mut Context<Self>| {
            library::button(
                id,
                tr(lang, "New snippet", "新建片段"),
                Some("plus"),
                ButtonKind::Primary,
                false,
                palette,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.edit_snippet(None, window, cx);
            }))
        };
        let mut nav = v_flex()
            .id("snippet-navigation")
            .w(px(metrics.sidebar.max(1.)))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_y_scroll()
            .pt(px(16.))
            .px(px(12.))
            .pb(px(12.))
            .bg(palette.side)
            .child(
                crate::ui_kit::workspace_page_title(
                    tr(lang, "Snippets", "快捷片段"),
                    &palette.semantic(cx),
                )
                    .px(px(8.))
                    .mb(px(16.)),
            );
        let mut general = v_flex().mb(px(22.));
        general = general.child(self.snippet_nav_row(
            &folders,
            "snippet-root".into(),
            tr(lang, "All snippets", "全部片段").into(),
            all.len(),
            0,
            self.snippets.scope == Scope::All,
            "all",
            Scope::All,
            Some(None),
            cx,
        ));
        for (id, depth) in folder_tree(&folders, &self.snippets.collapsed) {
            if let Some(folder) = folders.iter().find(|f| f.meta.id == id) {
                general = general.child(
                    self.snippet_nav_row(
                        &folders,
                        SharedString::from(format!("snippet-folder-{id}")),
                        folder.name.clone().into(),
                        all.iter()
                            .filter(|s| in_folder(s.folder_id, id, &folders))
                            .count(),
                        depth + 1,
                        self.snippets.scope == Scope::Folder(id),
                        "folder",
                        Scope::Folder(id),
                        Some(Some(id)),
                        cx,
                    ),
                );
            }
        }
        general = general.child(self.snippet_nav_row(
            &folders,
            "snippet-favorites".into(),
            tr(lang, "My favorites", "我的收藏").into(),
            all.iter().filter(|s| s.favorite).count(),
            0,
            self.snippets.scope == Scope::Favorites,
            "star",
            Scope::Favorites,
            None,
            cx,
        ));
        general = general.child(self.snippet_nav_row(
            &folders,
            "snippet-shortcuts".into(),
            tr(lang, "With Trigger", "快捷缩写").into(),
            all.iter().filter(|s| s.trigger.is_some()).count(),
            0,
            self.snippets.scope == Scope::Shortcuts,
            "clock",
            Scope::Shortcuts,
            None,
            cx,
        ));
        nav = nav.child(general);
        let mut tags = v_flex().mb(px(22.)).child(library::nav_label(
            tr(lang, "Tags", "标签"),
            div().into_any_element(),
            palette,
        ));
        let mut seen = HashSet::new();
        for (index, tag) in all
            .iter()
            .flat_map(|s| s.tags.iter())
            .filter(|t| seen.insert((*t).clone()))
            .take(5)
            .enumerate()
        {
            tags = tags.child(self.snippet_nav_row(
                &folders,
                SharedString::from(format!("snippet-tag-{index}")),
                tag.clone().into(),
                all.iter().filter(|s| s.tags.contains(tag)).count(),
                0,
                self.snippets.scope == Scope::Tag(tag.clone()),
                "tag",
                Scope::Tag(tag.clone()),
                None,
                cx,
            ));
        }
        nav = nav.child(tags);
        let scope = match &self.snippets.scope {
            Scope::All => tr(lang, "All content", "全部内容").to_owned(),
            Scope::Favorites => tr(lang, "My favorites", "我的收藏").to_owned(),
            Scope::Shortcuts => tr(lang, "With Trigger", "快捷缩写").to_owned(),
            Scope::Folder(id) => folders
                .iter()
                .find(|f| f.meta.id == *id)
                .map(|f| f.name.clone())
                .unwrap_or_default(),
            Scope::Tag(tag) => tag.clone(),
        };
        let list_head = v_flex()
            .px(px(15.))
            .pt(px(17.))
            .pb(px(12.))
            .child(
                h_flex()
                    .h(palette.style.omnibox_h())
                    .items_center()
                    .px(px(10.))
                    .gap(px(8.))
                    .bg(palette.panel)
                    .border_1()
                    .border_color(palette.line2)
                    .rounded(palette.style.radius_control())
                    .child(library::icon("search", 14., palette.muted))
                    .child(
                        gpui_kit::component::input::Input::new(&self.snippets.search)
                            .appearance(false)
                            .bordered(false)
                            .h(palette.style.omnibox_h() - px(2.))
                            .px_0()
                            .flex_1()
                            .text_size(palette.style.font_item())
                            .text_color(palette.text),
                    ),
            )
            .child(
                h_flex()
                    .mt(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .text_size(palette.style.font_micro())
                    .line_height(palette.style.line_height(16.))
                    .text_color(palette.muted)
                    .child(scope)
                    .child(format!("· {}", filtered.len()))
                    .child(div().flex_1())
                    .child(
                        library::button(
                            "snippet-sort",
                            if self.snippets.sort_by_title {
                                tr(lang, "Name", "名称")
                            } else {
                                tr(lang, "Recently updated", "最近更新")
                            },
                            Some("sort"),
                            ButtonKind::Ghost,
                            true,
                            palette,
                            cx,
                        )
                        .px(px(6.))
                        .text_size(palette.style.font_micro())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.snippets.sort_by_title = !this.snippets.sort_by_title;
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
        if !filtered.is_empty() {
            rows = rows.child(
                div()
                    .pt(px(4.))
                    .pb(px(8.))
                    .px(px(8.))
                    .text_size(palette.style.font_micro())
                    .line_height(palette.style.line_height(15.))
                    .text_color(palette.dim)
                    .child(if query.is_empty() {
                        tr(lang, "Commands and scripts", "命令与脚本")
                    } else {
                        tr(lang, "Search results", "搜索结果")
                    }),
            );
        }
        for snippet in &filtered {
            let id = snippet.meta.id;
            let favorite = snippet.favorite;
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
            let mut foot = h_flex()
                .mt(px(10.))
                .gap(px(6.))
                .items_center()
                .flex_wrap()
                .text_size(palette.style.font_micro())
                .text_color(palette.dim);
            if let Some(folder) = folders
                .iter()
                .find(|f| Some(f.meta.id) == snippet.folder_id)
            {
                foot = foot.child(
                    library::badge(folder.name.clone(), "", palette)
                        .px(px(6.))
                        .py(px(1.)),
                );
            }
            if let Some(tag) = snippet.tags.first() {
                foot = foot.child(
                    library::badge(tag.clone(), "", palette)
                        .px(px(6.))
                        .py(px(1.)),
                );
            }
            if let Some(trigger) = &snippet.trigger {
                foot = foot.child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .child(
                            div()
                                .font_family(library::mono())
                                .text_size(palette.style.font_micro())
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(palette.style.radius_badge())
                                .bg(palette.soft)
                                .text_color(palette.accent)
                                .child(trigger.clone()),
                        )
                        .child(library::key("Tab", palette)),
                );
            }
            let param_count = snippet.parameters().len();
            foot = foot.child(div().flex_1());
            if param_count > 0 {
                foot = foot.child(
                    h_flex()
                        .gap(px(3.))
                        .items_center()
                        .font_family(library::mono())
                        .child(library::icon("braces", 12., palette.dim))
                        .child(param_count.to_string()),
                );
            }
            rows = rows.child(
                v_flex()
                    .id(SharedString::from(format!("snippet-row-{id}")))
                    .group("library-item")
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .mt(px(2.))
                    .mb(px(4.))
                    .py(palette.style.list_item_py())
                    .px(px(12.))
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
                    .hover(move |s| if selected { s } else { s.bg(palette.panel) })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select_snippet(id, window, cx)),
                    )
                    .child(
                        h_flex()
                            .gap(px(7.))
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.style.font_item())
                                    .line_height(palette.style.line_height(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child(snippet.name.clone()),
                            )
                            .child(star),
                    )
                    .child(
                        div()
                            .mt(px(6.))
                            .min_w_0()
                            .truncate()
                            .font_family(library::mono())
                            .text_size(palette.style.font_caption())
                            .line_height(palette.style.line_height(17.))
                            .text_color(palette.muted)
                            .opacity(0.85)
                            .child(snippet.body.lines().next().unwrap_or("").to_owned()),
                    )
                    .child(foot)
                    .test_support(),
            );
        }
        if filtered.is_empty() {
            let library_empty = all.is_empty();
            rows = rows.child(
                v_flex()
                    .py(px(64.))
                    .px(px(20.))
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
                                    "Use New snippet in the top-right corner to add your first command.",
                                    "点击右上角“新建片段”，添加第一条常用命令。",
                                )
                            } else {
                                tr(
                                    lang,
                                    "Try another keyword or category",
                                    "试试其他关键词或分类",
                                )
                            }),
                    ),
            );
        }
        let list = v_flex()
            .id("snippet-list")
            .w(px(metrics.list))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .border_r_1()
            .border_color(palette.line)
            .child(list_head)
            .child(rows.smooth_y_scroll("snippet-list-scroll"))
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
        let actions = h_flex()
            .gap(px(8.))
            .items_center()
            .child(
                library::button(
                    "snippet-help",
                    tr(lang, "Usage guide", "使用说明"),
                    Some("info"),
                    ButtonKind::Ghost,
                    false,
                    palette,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.snippets.help_open = true;
                    cx.notify();
                })),
            )
            .child(create("snippet-header-new", cx));
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .bg(palette.bg)
            .text_color(palette.text)
            .text_size(palette.style.font_body())
            .line_height(palette.style.line_height(20.))
            .when(metrics.sidebar > 0., |row| {
                row.child(nav.smooth_y_scroll("snippet-navigation"))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(library::section_header(
                        tr(lang, "Snippets", "快捷片段"),
                        tr(
                            lang,
                            "Expand with a trigger + Tab, and keep useful snippets close.",
                            "用缩写 + Tab 快速展开，让常用片段随手可得。",
                        ),
                        all.len(),
                        actions.into_any_element(),
                        palette,
                        metrics,
                    ))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .child(list)
                            .child(detail.test_support()),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn snippet_dialog_active(&self) -> bool {
        self.snippets.help_open
            || self.snippets.creating_folder.is_some()
            || self.snippets.confirm_delete.is_some()
    }
    pub(super) fn dismiss_snippet_dialog(&mut self) {
        self.snippets.help_open = false;
        self.snippets.confirm_delete = None;
        self.snippets.creating_folder = None;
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
        if self.snippets.creating_folder.is_some() {
            return Some(
                self.library_dialog(
                    "folder",
                    tr(lang, "New folder", "新建文件夹"),
                    tr(
                        lang,
                        "Organize related content.",
                        "为同一类内容留一个位置。",
                    ),
                    v_flex().child(field(
                        tr(lang, "Name", "名称"),
                        input(&self.snippets.folder_name, p),
                        p,
                    )),
                    button(
                        "snippet-folder-save",
                        tr(lang, "Create", "创建"),
                        None,
                        ButtonKind::Primary,
                        false,
                        p,
                        cx,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.create_snippet_folder(window, cx)),
                    ),
                    error,
                    window,
                    cx,
                ),
            );
        }
        if self.snippets.help_open {
            return Some(self.library_dialog("info",tr(lang,"Using snippets","使用说明"),tr(lang,"Expand shortcuts in a terminal.","在终端按 Tab 快速展开。"),v_flex().child(hint(tr(lang,"Type a trigger, press Tab. Use {{name}} or {{name:default}} for parameters.","输入缩写后按 Tab 展开；用 {{名称}} 或 {{名称:默认值}} 定义参数。"),p)),button("snippet-help-ok",tr(lang,"Got it","知道了"),None,ButtonKind::Primary,false,p,cx).on_click(cx.listener(|this,_,w,cx|this.close_library_dialog(w,cx))),None,window,cx));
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
        let detail_width = viewport_width - metrics.sidebar - metrics.list;
        let split = detail_width >= 620.;
        let toolbar = h_flex()
            .id("snippet-editor-toolbar")
            .h(px(49.))
            .flex_shrink_0()
            .px(px(if metrics.sidebar == 0. { 15. } else { 23. }))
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
            .child(library::badge(
                if editing {
                    tr(lang, "Editing", "编辑中")
                } else {
                    tr(lang, "New snippet", "新片段")
                },
                "accent",
                p,
            ))
            .test_support();
        let body_text = draft.body.read(cx).value().to_string();
        let textarea_height = if viewport_height >= 700. {
            px(156.)
        } else {
            px(112.)
        };
        let mut content_control = v_flex().w_full().min_w_0().gap(px(8.)).child(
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
        );
        if is_multiline(&body_text) {
            content_control = content_control.child(
                library::line_send_row(
                    body_text.lines().count(),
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
                .mt_0(),
            );
        }
        let reduced = crate::motion::reduced_motion(self.settings.reduce_motion, cx);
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
            .justify_start()
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(draft) = &mut this.snippets.draft {
                    draft.folder_open = !draft.folder_open;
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
                    .child(choices.smooth_y_scroll("snippet-folder-choices"))
                    .when(!draft.folder_open, |menu| {
                        menu.child(crate::motion::exiting_shield())
                    }),
            ));
        }
        let form = v_flex()
            .id("snippet-editor-form")
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .child(editor_row(
                tr(lang, "Name", "片段名称"),
                library::input(&draft.title, p),
                false,
                p,
            ))
            .child(editor_row(
                tr(lang, "Trigger", "触发缩写"),
                library::input(&draft.trigger, p),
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
                tr(lang, "Folder", "文件夹"),
                folder_control,
                false,
                p,
            ))
            .child(editor_row(
                tr(lang, "Tags", "标签"),
                library::input(&draft.tags, p).id("snippet-draft-tags"),
                false,
                p,
            ))
            .test_support();
        let preview = self.render_snippet_editor_preview(draft, &folder_label, p, cx);
        let content_area: AnyElement = if split {
            h_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .items_start()
                .gap(px(18.))
                .px(px(metrics.detail_x))
                .pt(px(18.))
                .pb(px(18.))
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
                .pt(px(18.))
                .pb(px(18.))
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
        let mut editor = v_flex()
            .id("snippet-editor")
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
        editor
            .child(content_area)
            .child(footer)
            .test_support()
            .into_any_element()
    }

    fn render_snippet_editor_preview(
        &self,
        draft: &Draft,
        folder_label: &str,
        p: LibraryPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let record = draft.record(cx);
        let body = record.body.clone();
        let parameters = record.parameters();
        let rendered = record.render(&[]);
        let trigger = record.trigger.clone().unwrap_or_default();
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
                    .child(
                        div()
                            .font_family(library::mono())
                            .text_size(p.style.font_micro())
                            .text_color(p.dim)
                            .child(folder_label.to_owned()),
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
                                        tr(lang, "No default", "未设置默认值").to_owned()
                                    })),
                            ),
                    );
                }
                content = content.child(params);
            }
        }
        let mut trigger_row = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .items_center()
            .child(library::icon("term", 13., p.muted));
        if trigger.is_empty() {
            trigger_row = trigger_row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(p.style.font_micro())
                    .text_color(p.muted)
                    .child(tr(lang, "No trigger", "未设置缩写")),
            );
        } else {
            trigger_row = trigger_row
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
                        .child(trigger),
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
                        .flex_1()
                        .min_w_0()
                        .text_size(p.style.font_micro())
                        .text_color(p.muted)
                        .child(tr(lang, "Expand in terminal", "在终端展开")),
                );
        }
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.snippets.menu_open = false;
                                this.snippets.confirm_delete = Some(id);
                                cx.notify();
                            })),
                        ),
                ))
            });
        scroll = scroll.child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px(if metrics.title == 20. { 12. } else { 16. }))
                .mb(px(12.))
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
            .mt(px(12.))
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
        let shortcut_edit = snippet.clone();
        let mut shortcut = v_flex()
            .mt(px(20.))
            .px(px(16.))
            .py(px(12.))
            .when(p.panel == p.bg, |card| {
                card.border_1().border_color(p.line)
            })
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
                                this.edit_snippet(Some(shortcut_edit.clone()), window, cx);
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
                                .child(snippet.body.lines().next().unwrap_or("").to_owned()),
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
            let mut section = v_flex().mt(px(24.)).child(library::block_label(
                "braces",
                tr(lang, "Fill parameters", "填写参数"),
                tr(lang, "For this command only", "仅用于本次命令"),
                p,
            ));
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
                        _ => tr(lang, "Parameter", "参数值"),
                    };
                    field = field.child(
                        h_flex()
                            .justify_between()
                            .gap(px(10.))
                            .mb(px(6.))
                            .text_size(p.style.font_caption())
                            .text_color(p.muted)
                            .child(
                                div()
                                    .font_family(library::mono())
                                    .text_color(p.text2)
                                    .child(name.clone()),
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
        let params_ready = !parameters.iter().any(|(name, default)| {
            default.is_none()
                && !values
                    .iter()
                    .any(|(key, value)| key == name && !value.trim().is_empty())
        });
        let preview = snippet.render(&values);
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
                        } else if parameters.is_empty() {
                            tr(lang, "Ready", "准备就绪")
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
        let footer = library::action_bar(p)
            .test_support()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.))
                    .items_center()
                    .when(has_expansion, |left| {
                        left.child(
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
                            })),
                        )
                    }),
            )
            .child(
                library::button(
                    "snippet-fill",
                    tr(lang, "Insert into terminal", "填入终端"),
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
            detail = detail.child(
                div()
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.snippets.menu_open = false;
                            cx.notify();
                        }),
                    ),
            );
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
            let nav = window.find("snippet-navigation").bounds();
            let list = window.find("snippet-list").bounds();
            let detail = window.find("snippet-detail").bounds();
            assert!(nav.left() < list.left() && list.left() < detail.left());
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
            let favorites = window.find("snippet-favorites").bounds();
            assert!(folder_row.top() >= all.bottom());
            assert!(folder_row.bottom() <= favorites.top());
            assert_eq!(folder_slot.left(), all.left());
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
    fn snippet_folders_nest_under_all_and_follow_collapse(cx: &mut TestAppContext) {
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
        vault.save_snippet(snippet).unwrap();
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
            let favorites = window.find("snippet-favorites").bounds();
            assert!(all.top() < parent_row.top());
            assert!(parent_row.top() < child_row.top());
            assert!(child_row.bottom() <= favorites.top());
            assert_eq!(parent_slot.left(), all.left());
            assert_eq!(child_slot.left() - parent_slot.left(), px(16.));
            let parent_icon = window
                .find(SharedString::from(format!("snippet-folder-icon-{}", parent.meta.id)))
                .bounds();
            let child_icon = window
                .find(SharedString::from(format!("snippet-folder-icon-{}", child.meta.id)))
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
            window.click(parent_toggle, cx);
            window.render_frame(cx);
            assert!(window.try_find(child_row_id.clone()).is_some());
            window.click(child_row_id, cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).snippets.scope,
                super::Scope::Folder(child.meta.id)
            );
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
}
