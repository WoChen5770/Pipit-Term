use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Editor, EditorState, GutterStyle, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SessionId, SettingsStore};
use pipit_transport::{RemoteEditPolicy, SftpRevision, SftpService, TransferError};
use tokio::runtime::Handle as TokioHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::WorkspaceServices;
use super::remote_editor::{editor_language_for_path, editor_language_label, split_remote_path};
use super::sftp_browser::valid_component;
use crate::actions::{CloseTab, Quit, SaveFile, ToggleSearch, shortcut_label, ui_mono_font};
use crate::design_tokens::{SPACE_2, SPACE_3, SPACE_4};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, modal_header_title, modal_shell, small_input, status_chip, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

const EDITOR_WINDOW_WIDTH: f32 = 1000.0;
const EDITOR_WINDOW_HEIGHT: f32 = 680.0;
const EDITOR_WINDOW_MIN_WIDTH: f32 = 640.0;
const EDITOR_WINDOW_MIN_HEIGHT: f32 = 420.0;

pub struct EditorWindowManager {
    handle: Option<AnyWindowHandle>,
    view: Option<WeakEntity<EditorWindow>>,
    settings_store: Arc<SettingsStore>,
    tokio_handle: TokioHandle,
    locked: bool,
}

impl Global for EditorWindowManager {}

impl EditorWindowManager {
    pub fn init(settings_store: Arc<SettingsStore>, tokio_handle: TokioHandle, cx: &mut App) {
        cx.set_global(Self {
            handle: None,
            view: None,
            settings_store,
            tokio_handle,
            locked: false,
        });
    }

    pub(crate) fn set_locked(locked: bool, cx: &mut App) {
        let Some((handle, view)) = cx.try_global::<Self>().map(|manager| {
            (
                manager.handle,
                manager.view.as_ref().and_then(|weak| weak.upgrade()),
            )
        }) else {
            return;
        };
        cx.global_mut::<Self>().locked = locked;
        if let (Some(handle), Some(view)) = (handle, view) {
            let updated = cx.update_window(handle, |_, window, cx| {
                view.update(cx, |editor, cx| {
                    editor.set_locked(locked, window, cx);
                });
            });
            if updated.is_err() {
                Self::forget(cx);
            }
        }
    }

    pub(crate) fn open(request: EditorOpenRequest, cx: &mut App) -> bool {
        let Some((settings_store, tokio_handle, existing_handle, existing_view, locked)) =
            cx.try_global::<Self>().map(|manager| {
                (
                    Arc::clone(&manager.settings_store),
                    manager.tokio_handle.clone(),
                    manager.handle,
                    manager.view.clone(),
                    manager.locked,
                )
            })
        else {
            return false;
        };
        if locked {
            return false;
        }

        if let Some(handle) = existing_handle
            && let Some(view) = existing_view.as_ref().and_then(|weak| weak.upgrade())
        {
            let request_for_existing = request.clone();
            let activated = cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                view.update(cx, |editor, cx| {
                    editor.open_file(request_for_existing, window, cx);
                });
            });
            if activated.is_ok() {
                return true;
            }
        }

        if existing_handle.is_some() {
            Self::forget(cx);
        }

        let lang = settings_store.snapshot().language.resolve();
        let bounds = Bounds::centered(
            None,
            size(px(EDITOR_WINDOW_WIDTH), px(EDITOR_WINDOW_HEIGHT)),
            cx,
        );
        let mut options = TitleBar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
        options.window_min_size = Some(size(
            px(EDITOR_WINDOW_MIN_WIDTH),
            px(EDITOR_WINDOW_MIN_HEIGHT),
        ));
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some(tr(lang, "Pipit Editor", "Pipit 编辑器").into());
        }

        let opened = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| EditorWindow::new(request, settings_store, tokio_handle, locked, window, cx))
        });
        let Ok((handle, view)) = opened else {
            return false;
        };
        let manager = cx.global_mut::<Self>();
        manager.handle = Some(handle);
        manager.view = Some(view.downgrade());
        true
    }

    pub(crate) fn close_session(session: SessionId, cx: &mut App) {
        let Some((handle, view)) = cx.try_global::<Self>().and_then(|manager| {
            manager
                .handle
                .zip(manager.view.as_ref().and_then(|weak| weak.upgrade()))
        }) else {
            return;
        };
        let closed = cx.update_window(handle, |_, window, cx| {
            view.update(cx, |editor, cx| {
                editor.close_tabs_for_session(session, window, cx);
            });
        });
        if closed.is_err() {
            Self::forget(cx);
        }
    }

    pub fn close_all(cx: &mut App) {
        let Some((handle, view)) = cx.try_global::<Self>().and_then(|manager| {
            manager
                .handle
                .zip(manager.view.as_ref().and_then(|weak| weak.upgrade()))
        }) else {
            Self::forget(cx);
            return;
        };
        let closed = cx.update_window(handle, |_, window, cx| {
            view.update(cx, |editor, cx| {
                editor.close_window_now(window, cx);
            });
        });
        if closed.is_err() {
            Self::forget(cx);
        }
    }

    fn forget(cx: &mut App) {
        if cx.has_global::<Self>() {
            let manager = cx.global_mut::<Self>();
            manager.handle = None;
            manager.view = None;
        }
    }
}

#[derive(Clone)]
pub(crate) struct EditorOpenRequest {
    session: SessionId,
    address: Option<String>,
    remote: String,
    readonly: bool,
    service: Arc<SftpService>,
}

impl EditorOpenRequest {
    pub(crate) fn new(
        session: SessionId,
        address: Option<String>,
        remote: String,
        readonly: bool,
        service: Arc<SftpService>,
    ) -> Self {
        Self {
            session,
            address,
            remote,
            readonly,
            service,
        }
    }
}

pub(crate) fn readonly_from_permissions(permissions: Option<u32>) -> bool {
    permissions.is_some_and(|mode| mode & 0o222 == 0)
}

struct EditorTab {
    id: Uuid,
    session: SessionId,
    address: Option<String>,
    remote: String,
    readonly: bool,
    service: Option<Arc<SftpService>>,
    revision: Option<SftpRevision>,
    saved_text: String,
    buffer: Entity<EditorState>,
    copy_name: Entity<InputState>,
    dirty: bool,
    loading: bool,
    saving: bool,
    conflict: bool,
    status: Option<String>,
    status_is_error: bool,
    close_after_save: bool,
    cancel: CancellationToken,
    _subscriptions: Vec<Subscription>,
}

impl Drop for EditorTab {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone, Copy)]
enum SaveDecision {
    Check,
    Overwrite,
    Copy,
}

#[derive(Clone, Copy)]
enum CloseConfirm {
    Tab(Uuid),
    Window,
}

enum EditorMessage {
    Opened {
        tab_id: Uuid,
        result: Result<pipit_transport::RemoteText, TransferError>,
    },
    Saved {
        tab_id: Uuid,
        destination: String,
        text: String,
        result: Result<(SftpRevision, Option<String>), TransferError>,
    },
}

pub struct EditorWindow {
    focus_handle: FocusHandle,
    tab_scroll: ScrollHandle,
    settings_store: Arc<SettingsStore>,
    tokio_handle: TokioHandle,
    async_tx: async_channel::Sender<EditorMessage>,
    tabs: Vec<EditorTab>,
    active: Option<Uuid>,
    locked: bool,
    close_confirm: Option<CloseConfirm>,
    close_window_after_saves: bool,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EditorWindow {
    fn new(
        initial: EditorOpenRequest,
        settings_store: Arc<SettingsStore>,
        tokio_handle: TokioHandle,
        locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (async_tx, async_rx) = async_channel::unbounded::<EditorMessage>();
        let focus_handle = cx.focus_handle();
        let mut editor = Self {
            focus_handle,
            tab_scroll: ScrollHandle::new(),
            settings_store,
            tokio_handle,
            async_tx,
            tabs: Vec::new(),
            active: None,
            locked,
            close_confirm: None,
            close_window_after_saves: false,
            _tasks: Vec::new(),
            _subscriptions: Vec::new(),
        };
        #[cfg(target_os = "macos")]
        {
            crate::mac_window_controls::install(window);
            editor
                ._subscriptions
                .push(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
            editor
                ._subscriptions
                .push(cx.observe_window_bounds(window, |_, _, cx| cx.notify()));
        }
        editor.open_file(initial, window, cx);

        let message_task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(message) = async_rx.recv().await {
                if this
                    .update_in(cx, |editor, window, cx| {
                        editor.handle_message(message, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        editor._tasks.push(message_task);

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.upgrade()
                .map(|view| view.update(cx, |editor, cx| editor.should_close_window(window, cx)))
                .unwrap_or(true)
        });

        let release_subscription = cx.on_release(|_, cx| {
            let stale = cx
                .try_global::<EditorWindowManager>()
                .is_some_and(|manager| {
                    manager
                        .view
                        .as_ref()
                        .and_then(|weak| weak.upgrade())
                        .is_none()
                });
            if stale {
                EditorWindowManager::forget(cx);
            }
        });
        editor._subscriptions.push(release_subscription);
        editor
    }

    #[cfg(test)]
    fn new_for_test(
        settings_store: Arc<SettingsStore>,
        tokio_handle: TokioHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let (async_tx, _async_rx) = async_channel::unbounded::<EditorMessage>();
        Self {
            focus_handle: cx.focus_handle(),
            tab_scroll: ScrollHandle::new(),
            settings_store,
            tokio_handle,
            async_tx,
            tabs: Vec::new(),
            active: None,
            locked: false,
            close_confirm: None,
            close_window_after_saves: false,
            _tasks: Vec::new(),
            _subscriptions: Vec::new(),
        }
    }

    #[cfg(test)]
    fn push_test_tab(
        &mut self,
        session: SessionId,
        address: Option<String>,
        remote: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Uuid {
        let tab_id = Uuid::new_v4();
        let language = editor_language_for_path(remote);
        let buffer = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .searchable(false)
                .replaceable(true)
        });
        let copy_name =
            cx.new(|cx| InputState::new(window, cx).default_value(default_copy_name(remote)));
        buffer.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
        let observer = cx.observe(&buffer, |_, _, cx| cx.notify());
        let change_subscription =
            cx.subscribe(&buffer, move |editor, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(tab) = editor.tabs.iter_mut().find(|tab| tab.id == tab_id)
                    && !tab.loading
                {
                    tab.dirty = tab.buffer.read(cx).value().as_ref() != tab.saved_text.as_str();
                }
                cx.notify();
            });
        self.tabs.push(EditorTab {
            id: tab_id,
            session,
            address,
            remote: remote.to_owned(),
            readonly: false,
            service: None,
            revision: None,
            saved_text: text.to_owned(),
            buffer,
            copy_name,
            dirty: false,
            loading: false,
            saving: false,
            conflict: false,
            status: None,
            status_is_error: false,
            close_after_save: false,
            cancel: CancellationToken::new(),
            _subscriptions: vec![observer, change_subscription],
        });
        self.active = Some(tab_id);
        cx.notify();
        tab_id
    }

    fn lang(&self) -> pipit_core::ResolvedLanguage {
        self.settings_store.snapshot().language.resolve()
    }

    fn set_locked(&mut self, locked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked == locked {
            return;
        }
        self.locked = locked;
        if locked {
            self.close_confirm = None;
            self.close_window_after_saves = false;
            window.focus(&self.focus_handle, cx);
        } else if let Some(active) = self.active
            && let Some(tab) = self.tabs.iter().find(|tab| tab.id == active)
        {
            window.focus(&tab.buffer.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn open_file(
        &mut self,
        request: EditorOpenRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked {
            return;
        }
        if self.activate_existing_tab(request.session, &request.remote, window, cx) {
            return;
        }

        let tab_id = Uuid::new_v4();
        let language = editor_language_for_path(&request.remote);
        let lang = self.lang();
        let placeholder = tr(lang, "New filename", "新文件名").to_owned();
        let copy_name_value = default_copy_name(&request.remote);
        let buffer = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .searchable(false)
                .replaceable(true)
        });
        let copy_name = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(copy_name_value)
                .placeholder(placeholder)
        });
        let observer = cx.observe(&buffer, |_, _, cx| cx.notify());
        let change_subscription =
            cx.subscribe(&buffer, move |editor, _, event: &InputEvent, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                if let Some(tab) = editor.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                    if tab.loading {
                        return;
                    }
                    tab.dirty = tab.buffer.read(cx).value().as_ref() != tab.saved_text.as_str();
                    if tab.dirty && !tab.conflict && !tab.status_is_error {
                        tab.status = None;
                    }
                }
                cx.notify();
            });
        let buffer_focus = buffer.clone();
        let service = request.service;
        let read_service = Arc::clone(&service);
        let remote = request.remote;
        let cancel = CancellationToken::new();
        self.tabs.push(EditorTab {
            id: tab_id,
            session: request.session,
            address: request.address,
            remote: remote.clone(),
            readonly: request.readonly,
            service: Some(service),
            revision: None,
            saved_text: String::new(),
            buffer,
            copy_name,
            dirty: false,
            loading: true,
            saving: false,
            conflict: false,
            status: None,
            status_is_error: false,
            close_after_save: false,
            cancel: cancel.clone(),
            _subscriptions: vec![observer, change_subscription],
        });
        self.active = Some(tab_id);
        self.scroll_active_tab_into_view();
        self.close_confirm = None;
        self.close_window_after_saves = false;
        window.focus(&buffer_focus.focus_handle(cx), cx);

        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = tokio::select! {
                _ = cancel.cancelled() => Err(TransferError::Cancelled),
                result = read_service.read_text(&remote) => result,
            };
            let _ = tx.send(EditorMessage::Opened { tab_id, result }).await;
        });
        cx.notify();
    }

    fn activate_existing_tab(
        &mut self,
        session: SessionId,
        remote: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = self
            .tabs
            .iter()
            .find(|tab| tab.session == session && tab.remote == remote)
            .map(|tab| tab.id)
        else {
            return false;
        };
        self.activate_tab(active, window, cx);
        true
    }

    fn activate_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.buffer.focus_handle(cx))
        else {
            return;
        };
        self.active = Some(id);
        self.scroll_active_tab_into_view();
        self.close_confirm = None;
        window.focus(&focus, cx);
        cx.notify();
    }

    fn focus_active(&self, window: &mut Window, cx: &mut App) {
        let Some(focus) = self
            .active
            .and_then(|active| self.tabs.iter().find(|tab| tab.id == active))
            .map(|tab| tab.buffer.focus_handle(cx))
        else {
            return;
        };
        window.focus(&focus, cx);
    }

    fn scroll_active_tab_into_view(&self) {
        let Some(index) = self
            .active
            .and_then(|active| self.tabs.iter().position(|tab| tab.id == active))
        else {
            return;
        };
        self.tab_scroll.scroll_to_item(index);
    }

    fn any_dirty(&self) -> bool {
        self.tabs.iter().any(|tab| tab.dirty)
    }

    fn unsaved_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|tab| tab.saving || tab.conflict || tab.dirty)
            .count()
    }

    fn request_close_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let needs_confirmation = tab.conflict || tab.dirty;
        if needs_confirmation {
            self.close_confirm = Some(CloseConfirm::Tab(id));
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else {
            self.remove_tab(id, window, cx);
        }
    }

    fn request_close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked || self.close_confirm.is_some() {
            return;
        }
        if let Some(id) = self.active {
            self.request_close_tab(id, window, cx);
        }
    }

    fn should_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.unsaved_count() > 0 {
            self.close_confirm = Some(CloseConfirm::Window);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            false
        } else {
            EditorWindowManager::forget(cx);
            true
        }
    }

    #[cfg(target_os = "macos")]
    fn close_from_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.should_close_window(window, cx) {
            self.close_window_now(window, cx);
        }
    }

    fn cancel_close_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_confirm = None;
        self.close_window_after_saves = false;
        for tab in &mut self.tabs {
            tab.close_after_save = false;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn confirm_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.close_confirm.take() {
            Some(CloseConfirm::Tab(id)) => self.remove_tab(id, window, cx),
            Some(CloseConfirm::Window) => self.close_window_now(window, cx),
            None => {}
        }
    }

    fn confirm_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.close_confirm.take() {
            Some(CloseConfirm::Tab(id)) => {
                let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
                    return;
                };
                tab.close_after_save = true;
                let decision = if tab.conflict {
                    SaveDecision::Overwrite
                } else {
                    SaveDecision::Check
                };
                let already_saving = tab.saving;
                if !already_saving {
                    self.save_tab(id, decision, cx);
                }
                window.focus(&self.focus_handle, cx);
            }
            Some(CloseConfirm::Window) => {
                self.close_window_after_saves = true;
                let mut saves = Vec::new();
                for tab in &mut self.tabs {
                    let needs_save = tab.conflict || tab.saving || tab.dirty;
                    if needs_save {
                        tab.close_after_save = true;
                        if !tab.saving {
                            saves.push((
                                tab.id,
                                if tab.conflict {
                                    SaveDecision::Overwrite
                                } else {
                                    SaveDecision::Check
                                },
                            ));
                        }
                    }
                }
                for (id, decision) in saves {
                    self.save_tab(id, decision, cx);
                }
                if !self.tabs.iter().any(|tab| tab.saving) && !self.any_dirty() {
                    self.close_window_now(window, cx);
                } else {
                    window.focus(&self.focus_handle, cx);
                }
            }
            None => {}
        }
        cx.notify();
    }

    fn save_active(&mut self, cx: &mut Context<Self>) {
        if self.locked || self.close_confirm.is_some() {
            return;
        }
        let Some(id) = self.active else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let decision = if tab.conflict {
            SaveDecision::Overwrite
        } else {
            SaveDecision::Check
        };
        self.save_tab(id, decision, cx);
    }

    fn save_tab(&mut self, id: Uuid, decision: SaveDecision, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        let lang = self.lang();
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let Some(revision) = self.tabs[index].revision else {
            return;
        };
        if self.tabs[index].saving
            || self.tabs[index].readonly
            || (self.tabs[index].conflict && matches!(decision, SaveDecision::Check))
        {
            return;
        }
        let session = self.tabs[index].session;
        let (destination, policy) = match decision {
            SaveDecision::Check => (
                self.tabs[index].remote.clone(),
                RemoteEditPolicy::IfUnchanged(revision),
            ),
            SaveDecision::Overwrite => (
                self.tabs[index].remote.clone(),
                RemoteEditPolicy::Replace(revision),
            ),
            SaveDecision::Copy => {
                let name = self.tabs[index].copy_name.read(cx).value().to_string();
                if !valid_component(&name)
                    || self.tabs[index].remote.rsplit('/').next() == Some(name.as_str())
                {
                    self.tabs[index].status = Some(
                        tr(lang, "Enter a different filename.", "请输入不同的文件名。").into(),
                    );
                    self.tabs[index].status_is_error = true;
                    cx.notify();
                    return;
                }
                let prefix = self.tabs[index]
                    .remote
                    .rsplit_once('/')
                    .map_or(String::new(), |(directory, _)| format!("{directory}/"));
                let candidate = format!("{prefix}{name}");
                if self
                    .tabs
                    .iter()
                    .any(|other| other.id != id && other.session == session && other.remote == candidate)
                {
                    self.tabs[index].status = Some(
                        tr(
                            lang,
                            "That file is already open in another tab.",
                            "该文件已在其他标签页中打开。",
                        )
                        .into(),
                    );
                    self.tabs[index].status_is_error = true;
                    cx.notify();
                    return;
                }
                (candidate, RemoteEditPolicy::Create)
            }
        };
        let tab = &mut self.tabs[index];
        let text = tab.buffer.read(cx).value().to_string();
        let Some(service) = tab.service.as_ref().map(Arc::clone) else {
            return;
        };
        tab.saving = true;
        tab.status = None;
        tab.status_is_error = false;
        let cancel = tab.cancel.clone();
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = service.save_text(&destination, &text, policy, cancel).await;
            let _ = tx
                .send(EditorMessage::Saved {
                    tab_id: id,
                    destination,
                    text,
                    result,
                })
                .await;
        });
        cx.notify();
    }

    fn handle_message(
        &mut self,
        message: EditorMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match message {
            EditorMessage::Opened { tab_id, result } => {
                let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
                    return;
                };
                tab.loading = false;
                match result {
                    Ok(document) => {
                        tab.revision = Some(document.revision);
                        tab.saved_text = document.text.clone();
                        tab.buffer.update(cx, |state, cx| {
                            state.set_value(document.text, window, cx);
                        });
                        tab.dirty = false;
                        tab.status = None;
                        tab.status_is_error = false;
                        tab.conflict = false;
                        if !self.locked && self.active == Some(tab_id) {
                            window.focus(&tab.buffer.focus_handle(cx), cx);
                        }
                    }
                    Err(error) => {
                        tab.status = Some(error.to_string());
                        tab.status_is_error = true;
                    }
                }
                cx.notify();
            }
            EditorMessage::Saved {
                tab_id,
                destination,
                text,
                result,
            } => {
                let lang = self.lang();
                let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
                    return;
                };
                let session = self.tabs[index].session;
                let mut saved_ok = false;
                let close_after_save = self.tabs[index].close_after_save;
                {
                    let tab = &mut self.tabs[index];
                    tab.saving = false;
                    match result {
                        Ok((revision, warning)) => {
                            tab.saved_text = text.clone();
                            let dirty_after_save =
                                tab.buffer.read(cx).value().as_ref() != tab.saved_text.as_str();
                            if tab.remote != destination {
                                let next_copy_name = default_copy_name(&destination);
                                tab.copy_name.update(cx, |input, cx| {
                                    input.set_value(next_copy_name, window, cx);
                                });
                                tab.remote = destination.clone();
                            }
                            tab.revision = Some(revision);
                            tab.dirty = dirty_after_save;
                            tab.conflict = false;
                            tab.status = (!dirty_after_save).then(|| {
                                warning.unwrap_or_else(|| {
                                    tr(lang, "Saved to remote host", "已保存到远端主机").into()
                                })
                            });
                            tab.status_is_error = false;
                            saved_ok = true;
                        }
                        Err(error) => {
                            let is_conflict = matches!(&error, TransferError::RemoteChanged);
                            tab.conflict |= is_conflict;
                            tab.status = Some(error.to_string());
                            tab.status_is_error = true;
                            tab.close_after_save = false;
                        }
                    }
                }

                if saved_ok {
                    if let Some(directory) = parent_directory(&destination) {
                        WorkspaceServices::refresh_remote_directory(session, &directory, cx);
                    }
                    let still_dirty = self.tabs[index].dirty;
                    if still_dirty {
                        self.cancel_pending_save_close();
                    } else if self.close_window_after_saves {
                        let pending_saves = self
                            .tabs
                            .iter()
                            .filter(|tab| tab.close_after_save && !tab.saving)
                            .filter(|tab| tab.conflict || tab.dirty)
                            .map(|tab| {
                                (
                                    tab.id,
                                    if tab.conflict {
                                        SaveDecision::Overwrite
                                    } else {
                                        SaveDecision::Check
                                    },
                                )
                            })
                            .collect::<Vec<_>>();
                        for (id, decision) in pending_saves {
                            self.save_tab(id, decision, cx);
                        }
                        let still_saving = self.tabs.iter().any(|tab| tab.saving);
                        if !still_saving && !self.any_dirty() {
                            self.close_window_now(window, cx);
                            return;
                        }
                    } else if close_after_save {
                        self.remove_tab(tab_id, window, cx);
                        return;
                    }
                } else {
                    self.cancel_pending_save_close();
                    self.focus_active(window, cx);
                }
                cx.notify();
            }
        }
    }

    fn cancel_pending_save_close(&mut self) {
        self.close_window_after_saves = false;
        for tab in &mut self.tabs {
            tab.close_after_save = false;
        }
    }

    fn remove_tab(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let was_active = self.active == Some(id);
        self.tabs.remove(index);
        if matches!(self.close_confirm, Some(CloseConfirm::Tab(confirm)) if confirm == id) {
            self.close_confirm = None;
        }
        if self.tabs.is_empty() {
            self.close_window_now(window, cx);
            return;
        }
        if was_active {
            let next = self.tabs[index.min(self.tabs.len() - 1)].id;
            self.active = Some(next);
            self.scroll_active_tab_into_view();
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn close_tabs_for_session(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_was_removed = self
            .tabs
            .iter()
            .any(|tab| tab.id == self.active.unwrap_or_default() && tab.session == session);
        let active_index = self
            .active
            .and_then(|active| self.tabs.iter().position(|tab| tab.id == active));
        self.tabs.retain(|tab| tab.session != session);
        if self.tabs.is_empty() {
            self.close_window_now(window, cx);
            return;
        }
        if self.close_window_after_saves
            && !self.tabs.iter().any(|tab| tab.saving)
            && !self.any_dirty()
            && !self.tabs.iter().any(|tab| tab.conflict)
        {
            self.close_window_now(window, cx);
            return;
        }
        if matches!(self.close_confirm, Some(CloseConfirm::Window)) && self.unsaved_count() == 0 {
            self.close_confirm = None;
        }
        if active_was_removed {
            let next_index = active_index
                .unwrap_or(0)
                .min(self.tabs.len().saturating_sub(1));
            self.active = Some(self.tabs[next_index].id);
            self.scroll_active_tab_into_view();
        }
        if matches!(self.close_confirm, Some(CloseConfirm::Tab(id)) if !self.tabs.iter().any(|tab| tab.id == id))
        {
            self.close_confirm = None;
        }
        if let Some(active) = self.active
            && let Some(focus) = self
                .tabs
                .iter()
                .find(|tab| tab.id == active)
                .map(|tab| tab.buffer.focus_handle(cx))
        {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn close_window_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.clear();
        self.active = None;
        self.close_confirm = None;
        self.close_window_after_saves = false;
        EditorWindowManager::forget(cx);
        window.remove_window();
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked || self.close_confirm.is_some() {
            return;
        }
        let Some(id) = self.active else {
            return;
        };
        let Some(buffer) = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.buffer.clone())
        else {
            return;
        };
        if self.tabs.iter().any(|tab| tab.id == id && tab.loading) {
            return;
        }
        window.focus(&buffer.focus_handle(cx), cx);
        buffer.update(cx, |state, cx| {
            state.set_searchable(true, cx);
            state.open_search(true, cx);
            state.set_searchable(false, cx);
        });
        cx.notify();
    }

    fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.request_close_active(window, cx);
    }

    fn on_toggle_search(&mut self, _: &ToggleSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(window, cx);
    }

    fn on_editor_search(
        &mut self,
        _: &gpui_kit::base::input::Search,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locked && self.close_confirm.is_none() {
            self.open_search(window, cx);
        }
        cx.stop_propagation();
    }

    fn on_editor_replace(
        &mut self,
        _: &gpui_kit::base::input::Replace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locked && self.close_confirm.is_none() {
            self.open_search(window, cx);
        }
        cx.stop_propagation();
    }

    fn on_save_file(&mut self, _: &SaveFile, _window: &mut Window, cx: &mut Context<Self>) {
        self.save_active(cx);
    }

    fn on_quit(&mut self, _: &Quit, _window: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        if event.keystroke.key == "escape" && self.close_confirm.is_some() {
            self.cancel_close_confirm(window, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn render_title_bar(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        #[cfg(target_os = "macos")]
        let bar = TitleBar::new()
            .bg(palette.canvas)
            .border_b_0()
            .pl(px(0.0))
            .pr(px(crate::mac_window_controls::CONTROLS_WIDTH_PX));
        #[cfg(not(target_os = "macos"))]
        let bar = TitleBar::new().bg(palette.canvas).border_b_0();
        #[cfg(target_os = "macos")]
        let chrome_state = crate::mac_window_controls::WindowChromeState::current(
            _window,
            palette.is_dark,
        );
        #[cfg(target_os = "macos")]
        let on_close = cx.listener(|this, _, window, cx| this.close_from_titlebar(window, cx));
        #[cfg(target_os = "macos")]
        let leading_controls = Some(
            crate::mac_window_controls::render(
                lang,
                chrome_state,
                _window,
                cx,
                on_close,
            )
            .into_any_element(),
        );
        #[cfg(not(target_os = "macos"))]
        let leading_controls: Option<AnyElement> = None;
        bar.child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .when_some(leading_controls, |row, controls| row.child(controls))
                .child(
                    h_flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(palette.font_item())
                                .text_color(palette.text_primary)
                                .child(tr(lang, "Pipit Editor", "Pipit 编辑器")),
                        ),
                ),
        )
        .into_any_element()
    }

    fn render_tab_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let mut name_counts = HashMap::new();
        for tab in &self.tabs {
            *name_counts
                .entry(split_remote_path(&tab.remote).0)
                .or_insert(0usize) += 1;
        }
        let tab_h = px((36.0 * palette.style.font_scale.max(1.0)).round());
        let mut strip = h_flex()
            .id("editor-tab-strip")
            .w_full()
            .h(tab_h + px(6.0))
            .flex_shrink_0()
            .items_end()
            .gap(px(2.0))
            .px(px(8.0))
            .pt(px(5.0))
            .bg(palette.canvas)
            .border_b_1()
            .border_color(palette.border_hairline)
            .track_scroll(&self.tab_scroll)
            .overflow_x_scroll()
            .overflow_y_hidden();

        for tab in &self.tabs {
            let active = self.active == Some(tab.id);
            let (file_name, _) = split_remote_path(&tab.remote);
            let duplicate_name = name_counts.get(file_name).copied().unwrap_or(0) > 1;
            let id = tab.id;
            let mut tab_element = h_flex()
                .id(("editor-tab", element_key(id)))
                .flex_shrink_0()
                .min_w(px(140.0))
                .max_w(px(238.0))
                .h(tab_h)
                .items_center()
                .gap(px(6.0))
                .pl(px(10.0))
                .pr(px(4.0))
                .rounded_t(palette.radius_control())
                .border_1()
                .border_color(palette.canvas)
                .cursor_pointer()
                .on_click(cx.listener(move |editor, _, window, cx| {
                    editor.activate_tab(id, window, cx);
                }));
            if active {
                tab_element = tab_element
                    .bg(palette.card)
                    .border_color(palette.border_hairline)
                    .border_b_0()
                    .mb(px(-1.0))
                    .pb(px(1.0));
            } else {
                tab_element = tab_element
                    .bg(palette.canvas)
                    .hover(|style| style.bg(palette.hover));
            }

            let leading = if tab.loading {
                Spinner::new()
                    .xsmall()
                    .color(palette.accent)
                    .into_any_element()
            } else {
                Icon::new(IconName::FileText)
                    .size(px(13.0))
                    .text_color(if active {
                        palette.accent_ink(palette.card)
                    } else {
                        palette.text_faint
                    })
                    .into_any_element()
            };
            let host = tab
                .address
                .clone()
                .unwrap_or_else(|| tr(lang, "Remote host", "远端主机").to_owned());
            let mut texts = v_flex()
                .flex_1()
                .min_w_0()
                .max_w(px(164.0))
                .justify_center()
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .text_size(palette.font_item())
                        .text_color(if active {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(file_name.to_owned()),
                );
            if duplicate_name {
                texts = texts.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .truncate()
                        .font_family(ui_mono_font())
                        .text_size(palette.font_micro())
                        .text_color(palette.text_faint)
                        .child(host.clone()),
                );
            }
            tab_element = tab_element
                .role(Role::Tab)
                .aria_label(format!("{file_name} — {host}"));
            tab_element = tab_element.child(leading).child(texts);
            if tab.conflict {
                tab_element = tab_element.child(
                    div()
                        .size(px(6.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(palette.danger_dot),
                );
            } else if tab.dirty {
                tab_element = tab_element.child(
                    div()
                        .size(px(6.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(palette.accent),
                );
            }
            let close_label = if lang.is_zh() {
                format!("关闭 {file_name}")
            } else {
                format!("Close {file_name}")
            };
            tab_element = tab_element.child(
                Button::new(("editor-tab-close", element_key(id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .accessibility_label(close_label)
                    .size(px(18.0))
                    .p(px(0.0))
                    .text_color(if active {
                        palette.text_secondary
                    } else {
                        palette.text_muted
                    })
                    .on_click(cx.listener(move |editor, _, window, cx| {
                        cx.stop_propagation();
                        editor.request_close_tab(id, window, cx);
                    })),
            );
            strip = strip.child(tab_element);
        }
        strip.into_any_element()
    }

    fn render_file_bar(&self, tab: &EditorTab, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let (file_name, directory) = split_remote_path(&tab.remote);
        let host = tab
            .address
            .clone()
            .unwrap_or_else(|| tr(lang, "Remote host", "远端主机").to_owned());
        let id = tab.id;
        let save_label = if tab.conflict {
            tr(lang, "Overwrite Remote File", "覆盖远端文件")
        } else {
            tr(lang, "Save", "保存")
        };
        let save_shortcut = shortcut_label("⌘S", "Ctrl+S");
        let find_shortcut = shortcut_label("⌘F", "Ctrl+F");
        let save_disabled = tab.readonly || tab.loading || tab.saving || tab.revision.is_none();
        let save_button = Button::new(("editor-save", element_key(id)))
            .xsmall()
            .label(save_label)
            .tooltip(format!("{save_label} ({save_shortcut})"));
        let save_button = if tab.conflict {
            save_button.danger()
        } else {
            save_button.primary()
        };
        let host_dot = if tab.conflict || tab.status_is_error {
            palette.danger_dot
        } else if tab.dirty {
            palette.warning_dot
        } else {
            palette.success_dot
        };

        let mut crumbs = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(7.0))
            .child(
                h_flex()
                    .h(px(21.0))
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(7.0))
                    .rounded(palette.radius_badge())
                    .bg(palette.hover)
                    .font_family(ui_mono_font())
                    .text_size(palette.font_micro())
                    .text_color(palette.text_secondary)
                    .child(div().size(px(5.0)).rounded_full().bg(host_dot))
                    .child(host),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(12.0))
                    .text_color(palette.text_faint),
            );
        let prefix = if directory.is_empty() || directory == "/" {
            String::new()
        } else {
            directory.to_owned()
        };
        crumbs = crumbs.child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .font_family(ui_mono_font())
                .text_size(palette.font_micro())
                .when(!prefix.is_empty(), |row| {
                    row.child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .text_color(palette.text_muted)
                            .child(prefix),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(format!("/{file_name}")),
                ),
        );
        if tab.readonly {
            crumbs = crumbs.child(status_chip(
                tr(lang, "Read-only", "只读"),
                StatusChip::Warn,
                &palette,
            ));
        }
        if tab.conflict {
            crumbs = crumbs.child(status_chip(
                tr(lang, "Conflict", "冲突"),
                StatusChip::Error,
                &palette,
            ));
        }

        h_flex()
            .id("editor-file-bar")
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .items_center()
            .gap(px(8.0))
            .pl(px(12.0))
            .pr(px(8.0))
            .bg(palette.card)
            .border_b_1()
            .border_color(palette.border_hairline)
            .child(crumbs)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new(("editor-find", element_key(id)))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Search)
                            .label(tr(lang, "Find and Replace", "查找替换"))
                            .tooltip(format!(
                                "{} ({find_shortcut})",
                                tr(lang, "Find and Replace", "查找和替换")
                            ))
                            .disabled(tab.loading)
                            .on_click(cx.listener(move |editor, _, window, cx| {
                                editor.active = Some(id);
                                editor.open_search(window, cx);
                            })),
                    )
                    .child(save_button.disabled(save_disabled).on_click(cx.listener(
                        move |editor, _, _, cx| {
                            let decision = editor.tabs.iter().find(|tab| tab.id == id).map(|tab| {
                                if tab.conflict {
                                    SaveDecision::Overwrite
                                } else {
                                    SaveDecision::Check
                                }
                            });
                            if let Some(decision) = decision {
                                editor.save_tab(id, decision, cx);
                            }
                        },
                    ))),
            )
            .into_any_element()
    }

    fn render_conflict_banner(&self, tab: &EditorTab, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let id = tab.id;
        h_flex()
            .id("editor-conflict-banner")
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap(px(8.0))
            .px(px(SPACE_3))
            .py(px(7.0))
            .bg(palette.danger_bg)
            .border_b_1()
            .border_color(palette.danger_dot.opacity(0.35))
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size(px(15.0))
                    .flex_shrink_0()
                    .text_color(palette.danger_fg),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(palette.font_item())
                            .text_color(palette.danger_fg)
                            .child(tr(
                                lang,
                                "The remote file changed and cannot be saved automatically.",
                                "远端文件已更改，无法自动保存。",
                            )),
                    )
                    .child(
                        div()
                            .text_size(palette.font_micro())
                            .text_color(palette.danger_fg.opacity(0.78))
                            .child(tr(
                                lang,
                                "Overwrite the remote file or save a copy with a new name.",
                                "你可以覆盖远端文件，或另存为一个新的远端文件。",
                            )),
                    ),
            )
            .child(div().w(px(200.0)).flex_shrink_0().child(
                small_input(&tab.copy_name).aria_label(tr(
                    lang,
                    "Save as filename",
                    "另存为文件名",
                )),
            ))
            .child(
                Button::new(("editor-save-copy", element_key(id)))
                    .outline()
                    .xsmall()
                    .label(tr(lang, "Save Copy", "另存为"))
                    .disabled(tab.saving)
                    .on_click(cx.listener(move |editor, _, _, cx| {
                        editor.save_tab(id, SaveDecision::Copy, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_editor_area(&self, tab: &EditorTab, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let mut area = v_flex().flex_1().min_h_0().min_w_0().bg(palette.card);
        if tab.conflict {
            area = area.child(self.render_conflict_banner(tab, cx));
        }
        let editable = !tab.readonly && !tab.loading && tab.revision.is_some();
        let editor = Editor::new(&tab.buffer)
            .appearance(false)
            .bordered(false)
            .flex_1()
            .w_full()
            .min_h_0()
            .readonly(!editable)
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
        let mut editor_area = v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(editor);
        if tab.loading {
            editor_area = editor_area.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(9.0))
                    .bg(palette.card)
                    .text_size(palette.font_item())
                    .text_color(palette.text_muted)
                    .child(Spinner::new().small().color(palette.accent))
                    .child(tr(lang, "Reading file…", "正在读取文件…")),
            );
        }
        area.child(editor_area).into_any_element()
    }

    fn render_status_bar(&self, tab: &EditorTab, cx: &App) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let mut left = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .text_size(palette.font_micro());
        if tab.loading {
            left = left
                .text_color(palette.text_muted)
                .child(Spinner::new().xsmall().color(palette.accent))
                .child(tr(lang, "Reading file…", "正在读取文件…"));
        } else if tab.saving {
            left = left
                .text_color(palette.text_muted)
                .child(Spinner::new().xsmall().color(palette.accent))
                .child(tr(lang, "Saving file…", "正在保存文件…"));
        } else if let Some(status) = &tab.status {
            let color = if tab.status_is_error || tab.conflict {
                palette.danger_fg
            } else {
                palette.success_fg
            };
            left = left.text_color(color).child(truncate_text(status.clone()));
        } else if tab.conflict {
            left = left.text_color(palette.danger_fg).child(tr(
                lang,
                "Conflict with the remote file",
                "远端文件存在冲突",
            ));
        } else if tab.dirty {
            left = left
                .text_color(palette.warning_fg)
                .child(div().size(px(6.0)).rounded_full().bg(palette.warning_dot))
                .child(tr(lang, "Unsaved changes", "未保存的更改"));
        } else if tab.readonly {
            left = left.text_color(palette.text_muted).child(tr(
                lang,
                "Read-only file, editing is disabled",
                "只读文件，无法在编辑器中修改",
            ));
        } else {
            left = left.text_color(palette.text_muted).child(tr(
                lang,
                "Loaded from remote host",
                "已从远端读取",
            ));
        }

        let language = editor_language_label(editor_language_for_path(&tab.remote));
        let position = tab.buffer.read(cx).cursor_position();
        let mut right = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.0))
            .font_family(ui_mono_font())
            .font_features(super::sftp_browser::tabular_features())
            .text_size(palette.font_micro())
            .text_color(palette.text_muted)
            .child(format!("{language} · UTF-8 · LF"));
        if tab.revision.is_some() && !tab.loading {
            right = right.child(div().w(px(1.0)).h(px(11.0)).bg(palette.border_hairline));
            right = right.child(if lang.is_zh() {
                format!(
                    "第 {} 行，第 {} 列",
                    position.line + 1,
                    position.character + 1
                )
            } else {
                format!(
                    "Ln {}, Col {}",
                    position.line + 1,
                    position.character + 1
                )
            });
        }

        h_flex()
            .id("editor-status-bar")
            .w_full()
            .h(px(28.0))
            .flex_shrink_0()
            .items_center()
            .gap(px(10.0))
            .px(px(SPACE_3))
            .bg(palette.canvas)
            .border_t_1()
            .border_color(palette.border_hairline)
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn render_confirm(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let (title, body, discard_label, save_label) = match self.close_confirm {
            Some(CloseConfirm::Tab(id)) => {
                let file_name = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == id)
                    .map(|tab| split_remote_path(&tab.remote).0.to_owned())
                    .unwrap_or_default();
                (
                    match lang {
                        pipit_core::ResolvedLanguage::En => {
                            format!("Save changes to “{file_name}”?")
                        }
                        pipit_core::ResolvedLanguage::ZhCn => {
                            format!("保存对「{file_name}」的修改吗？")
                        }
                    },
                    tr(
                        lang,
                        "If you don't save, your changes will be lost.",
                        "如果不保存，所做的更改将会丢失。",
                    )
                    .to_owned(),
                    tr(lang, "Don't Save", "不保存").to_owned(),
                    tr(lang, "Save", "保存").to_owned(),
                )
            }
            Some(CloseConfirm::Window) => {
                let count = self.unsaved_count();
                (
                    tr(lang, "Close the editor window?", "关闭编辑器窗口？").to_owned(),
                    match lang {
                        pipit_core::ResolvedLanguage::En => {
                            if count == 1 {
                                "1 file has unsaved changes. Discarding will lose them.".to_owned()
                            } else {
                                format!(
                                    "{count} files have unsaved changes. Discarding will lose them."
                                )
                            }
                        }
                        pipit_core::ResolvedLanguage::ZhCn => {
                            format!("有 {count} 个文件尚未保存。不保存将丢失这些修改。")
                        }
                    },
                    tr(lang, "Don't Save and Close", "不保存并关闭").to_owned(),
                    tr(lang, "Save and Close", "保存并关闭").to_owned(),
                )
            }
            None => return div().into_any_element(),
        };

        let header = modal_header_title(title, &palette);
        let content = div()
            .text_size(palette.font_item())
            .text_color(palette.text_secondary)
            .child(body);
        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(6.0))
            .child(
                Button::new("editor-confirm-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.cancel_close_confirm(window, cx);
                    })),
            )
            .child(
                Button::new("editor-confirm-discard")
                    .danger()
                    .small()
                    .label(discard_label)
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.confirm_discard(window, cx);
                    })),
            )
            .child(
                Button::new("editor-confirm-save")
                    .primary()
                    .small()
                    .label(save_label)
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.confirm_save(window, cx);
                    })),
            );

        div()
            .id("editor-confirm-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.scrim())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(modal_shell(
                "editor-confirm-scroll",
                px(440.0),
                window.viewport_size(),
                &palette,
                header,
                content,
                Some(footer.into_any_element()),
            ))
            .into_any_element()
    }

    fn render_locked_overlay(&self, cx: &App) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        v_flex()
            .id("editor-locked-overlay")
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(SPACE_3))
            .px(px(SPACE_4))
            .bg(palette.canvas)
            .child(
                Icon::new(LucideIcon::Lock)
                    .size(px(28.0))
                    .text_color(palette.text_muted),
            )
            .child(
                div()
                    .text_size(palette.font_title())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(lang, "Workspace Locked", "工作台已锁定")),
            )
            .child(
                div()
                    .text_size(palette.font_body())
                    .text_color(palette.text_secondary)
                    .child(tr(
                        lang,
                        "Unlock the workspace in the main window to resume editing. Unsaved buffers are preserved.",
                        "请在主窗口解锁工作台以继续编辑，未保存的内容已保留。",
                    )),
            )
            .into_any_element()
    }
}

impl Render for EditorWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let mut root = v_flex()
            .id("pipit-editor-window")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(palette.canvas)
            .text_color(palette.text_primary)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::on_editor_search))
            .on_action(cx.listener(Self::on_editor_replace))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_toggle_search))
            .on_action(cx.listener(Self::on_save_file))
            .on_action(cx.listener(Self::on_quit))
            .child(self.render_title_bar(window, cx));

        if self.locked {
            return root
                .child(self.render_locked_overlay(cx))
                .test_support()
                .into_any_element();
        }

        root = root.child(self.render_tab_strip(cx));

        if let Some(active) = self.active
            && let Some(tab) = self.tabs.iter().find(|tab| tab.id == active)
        {
            root = root
                .child(self.render_file_bar(tab, cx))
                .child(self.render_editor_area(tab, cx))
                .child(self.render_status_bar(tab, cx));
        }
        if self.close_confirm.is_some() {
            root = root.child(self.render_confirm(window, cx));
        }
        root.test_support().into_any_element()
    }
}

fn default_copy_name(remote: &str) -> String {
    let (file_name, _) = split_remote_path(remote);
    match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => {
            format!("{stem} copy.{extension}")
        }
        _ => format!("{file_name} copy"),
    }
}

fn parent_directory(remote: &str) -> Option<String> {
    remote.rsplit_once('/').map(|(directory, _)| {
        if directory.is_empty() {
            "/".to_owned()
        } else {
            directory.to_owned()
        }
    })
}

fn element_key(id: Uuid) -> u64 {
    id.as_u128() as u64
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Focusable, TestAppContext, WindowBounds, WindowOptions, px, size,
    };
    use pipit_core::{SessionId, SettingsStore};

    use super::{
        CloseConfirm, EditorWindow, default_copy_name, element_key, parent_directory,
        readonly_from_permissions,
    };

    #[test]
    fn copy_name_is_derived_from_the_remote_filename() {
        assert_eq!(
            default_copy_name("/etc/nginx/nginx.conf"),
            "nginx copy.conf"
        );
        assert_eq!(default_copy_name("/root/.env"), ".env copy");
        assert_eq!(default_copy_name("/srv/README"), "README copy");
    }

    #[test]
    fn parent_directory_handles_absolute_and_relative_paths() {
        assert_eq!(
            parent_directory("/etc/nginx/nginx.conf").as_deref(),
            Some("/etc/nginx")
        );
        assert_eq!(parent_directory("/single").as_deref(), Some("/"));
        assert_eq!(parent_directory("notes.txt"), None);
    }

    #[test]
    fn readonly_permissions_require_no_write_bits() {
        assert!(readonly_from_permissions(Some(0o444)));
        assert!(!readonly_from_permissions(Some(0o644)));
        assert!(!readonly_from_permissions(None));
    }

    #[gpui_kit::test]
    fn opening_an_existing_remote_activates_its_tab(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, view) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                            None,
                            size(px(1000.0), px(700.0)),
                            cx,
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |_window, cx| {
                        cx.new(|cx| {
                            EditorWindow::new_for_test(
                                settings.clone(),
                                runtime.handle().clone(),
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let session = SessionId::new();
        let (first, second) = cx
            .update_window(handle, |_, window, cx| {
                view.update(cx, |editor, cx| {
                    let first = editor.push_test_tab(
                        session,
                        Some("alice@192.168.123.5:22".to_owned()),
                        "/etc/config.yaml",
                        "first = true",
                        window,
                        cx,
                    );
                    let second = editor.push_test_tab(
                        session,
                        Some("bob@10.0.8.21:22".to_owned()),
                        "/srv/config.yaml",
                        "second = true",
                        window,
                        cx,
                    );
                    (first, second)
                })
            })
            .unwrap();

        let reused = cx
            .update_window(handle, |_, window, cx| {
                view.update(cx, |editor, cx| {
                    editor.activate_existing_tab(session, "/etc/config.yaml", window, cx)
                })
            })
            .unwrap();
        assert!(reused);
        cx.update_window(handle, |_, window, cx| {
            let focus = view
                .read(cx)
                .tabs
                .iter()
                .find(|tab| tab.id == first)
                .map(|tab| tab.buffer.focus_handle(cx))
                .unwrap();
            window.focus(&focus, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.simulate_keystrokes(
            handle.into(),
            if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            },
        );
        cx.update_window(handle, |_, window, cx| {
            let editor = view.read(cx);
            assert_eq!(editor.tabs.len(), 2);
            assert_eq!(editor.active, Some(first));
            let search = editor
                .tabs
                .iter()
                .find(|tab| tab.id == first)
                .unwrap()
                .buffer
                .read(cx)
                .search_session();
            assert!(search.open);
            window.render_frame(cx);
            window.find(("editor-tab-close", element_key(first)));
            window.find(("editor-tab-close", element_key(second)));
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn editor_fills_available_height_for_long_documents(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, view) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                            None,
                            size(px(1000.0), px(680.0)),
                            cx,
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |_window, cx| {
                        cx.new(|cx| {
                            EditorWindow::new_for_test(
                                settings.clone(),
                                runtime.handle().clone(),
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let session = SessionId::new();
        let mut text = String::from(
            "[management-center:192.168.115.173:7001] 2026-12-17 00:00:00.000 INFO 47019 [-] [scheduling-1] c.e.k.s.s.word.job.SensitiveRefreshJob sensitive refresh job starting\n",
        );
        for line in 0..200 {
            text.push_str(&format!(
                "line {line}: normal log output without anything special\n"
            ));
        }
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |editor, cx| {
                editor.push_test_tab(
                    session,
                    Some("root@192.168.115.173:22".to_owned()),
                    "/root/stdsv/jar/logs/application/management-center/management-center.2026-12-17.0.log",
                    "",
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
            let buffer = view.read(cx).tabs[0].buffer.clone();
            buffer.update(cx, |state, cx| state.set_value(text, window, cx));
            window.render_frame(cx);
            let input = view.read(cx).tabs[0].buffer.read(cx).input_bounds();
            let viewport = window.viewport_size();
            assert!(
                input.size.height >= viewport.height - px(180.0),
                "editor must fill the space between the file bar and status bar, got {input:?} in {viewport:?}"
            );
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn dirty_tab_and_window_close_require_confirmation(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, view) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                            None,
                            size(px(1000.0), px(700.0)),
                            cx,
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |_window, cx| {
                        cx.new(|cx| {
                            EditorWindow::new_for_test(
                                settings.clone(),
                                runtime.handle().clone(),
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let session = SessionId::new();
        let (first, _second) = cx
            .update_window(handle, |_, window, cx| {
                view.update(cx, |editor, cx| {
                    let first = editor.push_test_tab(
                        session,
                        Some("root@example.test:22".to_owned()),
                        "/etc/app.conf",
                        "port = 80",
                        window,
                        cx,
                    );
                    let second = editor.push_test_tab(
                        session,
                        Some("root@example.test:22".to_owned()),
                        "/etc/other.conf",
                        "enabled = true",
                        window,
                        cx,
                    );
                    let buffer = editor.tabs[0].buffer.clone();
                    buffer.update(cx, |state, cx| {
                        state.insert("# edited\n", window, cx);
                    });
                    (first, second)
                })
            })
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            let blocked = view.update(cx, |editor, cx| {
                assert_eq!(editor.unsaved_count(), 1);
                let blocked = editor.should_close_window(window, cx);
                assert!(matches!(editor.close_confirm, Some(CloseConfirm::Window)));
                blocked
            });
            assert!(!blocked);
            window.render_frame(cx);
            window.find("editor-confirm-cancel");
        })
        .unwrap();
        cx.simulate_keystrokes(handle.into(), "escape");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("editor-confirm-cancel").is_none());
            assert!(view.read(cx).close_confirm.is_none());
            window.click(("editor-tab-close", element_key(first)), cx);
            window.render_frame(cx);
            let editor = view.read(cx);
            assert!(matches!(
                editor.close_confirm,
                Some(CloseConfirm::Tab(id)) if id == first
            ));
            assert_ne!(editor.active, Some(first));
            window.find("editor-confirm-discard");
            window.click("editor-confirm-discard", cx);
        })
        .unwrap();

        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            let editor = view.read(cx);
            assert_eq!(editor.tabs.len(), 1);
            assert_eq!(editor.tabs[0].remote, "/etc/other.conf");
            window.remove_window();
        })
        .unwrap();
    }
}
