use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Placement;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{
    AuthPromptKind, AuthPromptResponse, HostKeyChallenge, HostKeyDecision, SecretText, SessionId,
    VaultStatus,
};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::actions::{shortcut_label, ui_mono_font};
use crate::design_tokens::{
    MODAL_WIDTH_LG_PX, MODAL_WIDTH_MD_PX, MODAL_WIDTH_SM_PX, SPACE_1, SPACE_2, SPACE_3,
    environment_colors,
};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
use crate::motion;
use crate::ui_kit::clamp_popup_origin;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, StatusChip, confirm_dialog_shell, inset_group_card,
    inset_group_divider, kbd_cap, menu_card, menu_divider, menu_header, modal_header_title,
    modal_shell, section_header_rule, small_input, status_chip,
};
use crate::ui_theme::UiSemanticPalette;

use super::vault_password::VaultPasswordEntry;
use super::vault_views::PaletteCommand;
use super::{ActiveContextMenu, ActiveModal, AppShell};
use super::host_editor;

impl AppShell {
    pub(crate) fn open_encoding_menu(
        &mut self,
        session_id: pipit_core::SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .registry
            .get(session_id)
            .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
        else {
            return;
        };
        self.context_menu_selected = session.encoding() as usize;
        self.active_context_menu = Some(ActiveContextMenu::Encoding {
            session_id,
            position: window.mouse_position(),
            anchor: self.status_bar_anchors.encoding.get(),
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn set_session_encoding(
        &mut self,
        session_id: pipit_core::SessionId,
        encoding: pipit_terminal::TerminalEncoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self
            .registry
            .get(session_id)
            .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
        {
            session.set_encoding(encoding);
        }
        self.active_context_menu = None;
        self.restore_workspace_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_theme_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = {
            let reg = self.themes.read();
            let active_id = reg.active().id.as_str();
            reg.list()
                .iter()
                .position(|theme| theme.id == active_id)
                .unwrap_or(0)
        };
        self.context_menu_selected = selected;
        self.active_context_menu = Some(ActiveContextMenu::Theme {
            position: window.mouse_position(),
            anchor: self.status_bar_anchors.theme.get(),
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn set_active_theme(
        &mut self,
        theme_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(is_dark) = self
            .themes
            .read()
            .find_by_id(theme_id)
            .map(|theme| theme.is_dark)
        else {
            self.active_context_menu = None;
            self.restore_workspace_focus(window, cx);
            cx.notify();
            return;
        };
        let target_mode = if is_dark {
            pipit_core::AppearanceMode::Dark
        } else {
            pipit_core::AppearanceMode::Light
        };
        let next_dark = if is_dark {
            theme_id.to_owned()
        } else {
            self.settings.dark_theme_id.clone()
        };
        let next_light = if !is_dark {
            theme_id.to_owned()
        } else {
            self.settings.light_theme_id.clone()
        };
        let system_is_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let resolved = {
            let mut reg = self.themes.write();
            reg.resolve_active_theme(target_mode, &next_dark, &next_light, system_is_dark)
                .clone()
        };
        let _ = self.settings_store.update(|s| {
            s.appearance_mode = target_mode;
            s.dark_theme_id = next_dark;
            s.light_theme_id = next_light;
            s.palette = resolved.palette.clone();
        });
        self.active_context_menu = None;
        self.restore_workspace_focus(window, cx);
        cx.refresh_windows();
        cx.notify();
    }

    pub(crate) fn open_font_size_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.settings.font_size;
        let options = status_font_size_options(current);
        self.context_menu_selected = options
            .iter()
            .position(|size| (*size - current).abs() < 0.05)
            .unwrap_or(0);
        self.active_context_menu = Some(ActiveContextMenu::FontSize {
            position: window.mouse_position(),
            anchor: self.status_bar_anchors.font_size.get(),
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn set_terminal_font_size(
        &mut self,
        font_size: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clamped = font_size.clamp(
            pipit_core::AppSettings::MIN_FONT_SIZE,
            pipit_core::AppSettings::MAX_FONT_SIZE,
        );
        let _ = self.settings_store.update(|s| {
            s.font_size = clamped;
        });
        self.active_context_menu = None;
        self.restore_workspace_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_vault_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_menu = None;
        if self.vault.status() == VaultStatus::Uninitialized
            && let Some(ActiveModal::VaultSetup { password_input, .. }) = &self.active_modal
        {
            let focus = password_input.focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        self.cancel_vault_password_attempt();
        self.clear_vault_password_inputs(window, cx);
        self.home_vault_error = None;
        let lang = self.lang();
        match self.vault.status() {
            VaultStatus::Uninitialized => {
                let password_input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(crate::ui_kit::vault_setup_password_placeholder(lang))
                        .masked(true)
                });
                let confirm_input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(crate::ui_kit::vault_setup_confirm_placeholder(lang))
                        .masked(true)
                });
                let sub_pw = cx.subscribe(&password_input, |this, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        if let Some(ActiveModal::VaultSetup { error, .. }) =
                            this.active_modal.as_mut()
                        {
                            *error = None;
                        }
                        cx.notify();
                    }
                });
                let sub_confirm = cx.subscribe(&confirm_input, |this, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        if let Some(ActiveModal::VaultSetup { error, .. }) =
                            this.active_modal.as_mut()
                        {
                            *error = None;
                        }
                        cx.notify();
                    }
                });
                let focus = password_input.focus_handle(cx);
                window.focus(&focus, cx);
                self.active_modal = Some(ActiveModal::VaultSetup {
                    password_input,
                    confirm_input,
                    error: None,
                    _subs: [sub_pw, sub_confirm],
                });
            }
            VaultStatus::Locked => {
                self.focus_vault_unlock_entry(window, cx);
            }
            VaultStatus::Unlocked if self.vault_lock_screen => {
                self.focus_vault_unlock_entry(window, cx);
            }
            VaultStatus::Unlocked if self.workspace_lock_enabled() => {
                self.lock_ui(window, cx);
            }
            VaultStatus::Unlocked => {}
        }
        cx.notify();
    }

    /// Hide the workspace behind the password gate. The Vault itself stays
    /// unlocked, so MCP requests and background jobs keep running.
    pub(crate) fn lock_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace_lock_enabled()
            || self.vault.status() != VaultStatus::Unlocked
            || self.workspace_ui_locked()
        {
            return;
        }
        self.cancel_vault_password_attempt();
        self.clear_vault_password_inputs(window, cx);
        self.home_vault_error = None;
        self.active_context_menu = None;
        self.last_context_menu = None;
        self.active_right_tool = None;
        self.last_right_tool = None;
        self.toast_message = None;
        self.last_toast = None;
        self.rename_tab = None;
        self.vault_lock_screen = true;
        self.dismiss_modal(window, cx);
        self.active_modal = None;
        self.closing_modal = None;
        self.command_bar.snippet_lines = None;
        self.broadcast_targets.write().clear();
        self.paused_sync_group.clear();
        self.sync_broadcast_borders(cx);
        crate::ui_kit::reset_secret_input(
            &self.cred_secret_input,
            tr(
                self.lang(),
                "Password or ~/.ssh/id_ed25519",
                "密码或私钥路径 ~/.ssh/id_ed25519",
            ),
            window,
            cx,
        );
        for panel in self.panels.values() {
            panel.update(cx, |panel, cx| panel.clear_vault_suggestions(cx));
        }
        self.set_terminal_snippet_access(false, cx);
        super::editor_window::EditorWindowManager::set_locked(true, cx);
        self.focus_vault_unlock_entry(window, cx);
        cx.notify();
    }

    /// Show the password gate on the hosts page and focus its password field.
    pub(crate) fn focus_vault_unlock_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_menu = None;
        self.last_context_menu = None;
        if self.active_modal.is_some() {
            self.dismiss_modal(window, cx);
        }
        self.active_modal = None;
        self.closing_modal = None;
        self.rename_tab = None;
        self.files.close();
        self.notes.library = false;
        self.snippets.library = false;
        self.active_view = super::ActiveWorkspaceView::HostsHome;
        if self.home_group_filter == super::home_page::HomeGroupFilter::Recent {
            self.home_group_filter = super::home_page::HomeGroupFilter::All;
        }
        self.home_selected_hosts.clear();
        self.home_focused_host = None;
        self.home_focused_group = None;
        self.home_search_collapsed_groups.clear();
        self.inventory_filters = Default::default();
        let focus = self.home_vault_password_input.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(crate) fn open_group_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent_id = match self.home_group_filter {
            super::home_page::HomeGroupFilter::Group(id)
                if matches!(self.active_view, super::ActiveWorkspaceView::HostsHome) =>
            {
                Some(id)
            }
            _ => None,
        };
        self.open_group_editor_in(parent_id, window, cx);
    }

    pub(super) fn open_group_editor_in(
        &mut self,
        parent_id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_group_editor_for(parent_id, None, String::new(), window, cx);
    }

    pub(super) fn open_group_rename(
        &mut self,
        group: pipit_core::HostGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_group_editor_for(group.parent_id, Some(group.meta.id), group.name, window, cx);
    }

    fn open_group_editor_for(
        &mut self,
        parent_id: Option<Uuid>,
        group_id: Option<Uuid>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_menu = None;
        if !self.workspace_ui_unlocked() {
            self.open_vault_modal(window, cx);
            return;
        }
        let lang = self.lang();
        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(
                    lang,
                    "Group name (e.g. Production)",
                    "分组名称（如 生产环境）",
                ))
                .default_value(name)
        });
        let focus = name_input.focus_handle(cx);
        window.focus(&focus, cx);
        self.active_modal = Some(ActiveModal::GroupEditor {
            name_input,
            parent_id,
            group_id,
            error: None,
        });
        cx.notify();
    }

    pub(crate) fn dismiss_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_context_menu = None;
        self.cancel_vault_password_attempt();
        self.clear_vault_password_inputs(window, cx);
        if matches!(self.active_modal, Some(ActiveModal::Android)) {
            self.close_android_operation(window, cx);
        }
        let mut previous_focus = None;
        let mut resume_editor = None;
        if let Some(mut modal) = self.active_modal.take() {
            match &mut modal {
                ActiveModal::QuickConnect {
                    previous_focus: focus,
                    ..
                } => {
                    previous_focus = focus.take();
                }
                ActiveModal::HostEditor(editor) => {
                    editor.clear_test();
                    editor.clear_adb_secret(window, cx);
                }
                ActiveModal::HostImport(import_modal) => {
                    import_modal.clear_secrets(window, cx);
                }
                ActiveModal::RemoteConfirmation => self.remote_views.cancel_pending(),
                #[cfg(any(windows, target_os = "macos"))]
                ActiveModal::ExternalTool(id) => self.cancel_external_tool(*id),
                ActiveModal::RemoteEditor(id) => self.dismiss_remote_editor(*id),
                ActiveModal::FileConflict { job, .. } => {
                    self.files.deferred_conflict = Some(job.id)
                }
                ActiveModal::HostKeyChallenge {
                    reply,
                    resume_editor: editor,
                    ..
                } => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(HostKeyDecision::Reject);
                    }
                    resume_editor = editor.take();
                }
                ActiveModal::AuthPrompt {
                    reply,
                    secret_input,
                    resume_editor: editor,
                    ..
                } => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(None);
                    }
                    crate::ui_kit::reset_secret_input(secret_input, "", window, cx);
                    resume_editor = editor.take();
                }
                ActiveModal::ConfirmPrompt { reply, .. } => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(false);
                    }
                }
                _ => {}
            }
            self.closing_modal = Some(modal);
        }
        if matches!(self.closing_modal, Some(ActiveModal::Android)) {
            self.finish_android_modal_close();
        }
        self.restore_workspace_focus(window, cx);
        if let Some(editor) = resume_editor {
            editor.focus_target(window, cx);
            self.active_modal = Some(ActiveModal::HostEditor(editor));
            self.closing_modal = None;
        }
        if let Some(focus) = previous_focus {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Open a themed confirmation dialog and return the caller's async answer channel.
    pub(crate) fn request_confirmation(
        &mut self,
        action: ConfirmAction,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<bool> {
        if self.active_modal.is_some() {
            if let Some(ActiveModal::ConfirmPrompt { reply, .. }) = self.active_modal.as_mut() {
                if let Some(tx) = reply.take() {
                    let _ = tx.send(false);
                }
            } else {
                let (reply, receiver) = oneshot::channel();
                let _ = reply.send(false);
                return receiver;
            }
        }
        let (reply, receiver) = oneshot::channel();
        self.active_modal = Some(ActiveModal::ConfirmPrompt {
            action,
            reply: Some(reply),
        });
        cx.notify();
        receiver
    }

    /// Resolve the active themed confirmation dialog as accepted or cancelled.
    pub(crate) fn resolve_confirmation(
        &mut self,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ActiveModal::ConfirmPrompt { reply, .. }) = self.active_modal.as_mut() {
            if let Some(tx) = reply.take() {
                let _ = tx.send(confirmed);
            }
            self.dismiss_modal(window, cx);
        }
    }

    fn close_without_future_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.active_modal.as_ref(),
            Some(ActiveModal::ConfirmPrompt { action, .. })
                if action.allow_disable_close_confirmation
        ) {
            return;
        }
        match self.settings_store.update(|settings| {
            settings.confirm_close_active_session = false;
        }) {
            Ok(_) => {
                self.settings.confirm_close_active_session = false;
                self.resolve_confirmation(true, window, cx);
            }
            Err(error) => {
                self.toast_message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(super) fn replace_pending_connection_modal(
        &mut self,
        resume_editor: Option<Box<host_editor::HostEditor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Box<host_editor::HostEditor>> {
        let mut carried_editor = resume_editor;
        if let Some(mut existing) = self.active_modal.take() {
            match &mut existing {
                ActiveModal::HostKeyChallenge {
                    reply,
                    resume_editor: prev_editor,
                    ..
                } => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(HostKeyDecision::Reject);
                    }
                    if carried_editor.is_none() {
                        carried_editor = prev_editor.take();
                    }
                }
                ActiveModal::AuthPrompt {
                    reply,
                    secret_input,
                    resume_editor: prev_editor,
                    ..
                } => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(None);
                    }
                    crate::ui_kit::reset_secret_input(secret_input, "", window, cx);
                    if carried_editor.is_none() {
                        carried_editor = prev_editor.take();
                    }
                }
                ActiveModal::HostEditor(editor) => {
                    editor.clear_test();
                }
                ActiveModal::HostImport(import_modal) => {
                    import_modal.clear_secrets(window, cx);
                }
                ActiveModal::RemoteConfirmation => self.remote_views.cancel_pending(),
                ActiveModal::RemoteEditor(id) => self.dismiss_remote_editor(*id),
                ActiveModal::FileConflict { job, .. } => {
                    self.files.deferred_conflict = Some(job.id);
                }
                ActiveModal::ConfirmPrompt { reply, .. } => {
                    if let Some(tx) = reply.take() {
                        let _ = tx.send(false);
                    }
                }
                _ => {}
            }
        }
        carried_editor
    }

    fn copy_command_block(
        &mut self,
        session_id: SessionId,
        block_id: Option<u64>,
        output: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = block_id else {
            return;
        };
        if let Some(text) = self
            .registry
            .get(session_id)
            .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
            .and_then(|session| session.engine().copy_command_block(id, output))
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(crate) fn context_menu_item_count(&self, cx: &App) -> usize {
        match self.active_context_menu {
            Some(ActiveContextMenu::Terminal {
                session_id,
                block_id,
                ..
            }) => {
                9 + 2 * usize::from(block_id.is_some())
                    + 4 * usize::from(self.is_serial_session(session_id))
            }
            Some(ActiveContextMenu::ActionLink {
                session_id,
                ref target,
                ..
            }) => {
                let drawer_sid = self.sftp_drawer_session(session_id);
                1 + usize::from(
                    target.sftp_directory().is_some() && self.session_supports_sftp(drawer_sid),
                )
            }
            Some(ActiveContextMenu::Host { ref host, .. }) => self.host_menu_actions(host).len(),
            Some(ActiveContextMenu::HostGroup { .. }) => 3,
            Some(ActiveContextMenu::SessionTab { session_id, .. }) => {
                self.session_tab_actions(session_id, cx).len()
            }
            Some(ActiveContextMenu::SnippetFolder { folder_id, .. }) => {
                if folder_id.is_some() { 3 } else { 1 }
            }
            Some(ActiveContextMenu::NoteFolder { folder_id, .. }) => {
                if folder_id.is_some() { 4 } else { 1 }
            }
            Some(ActiveContextMenu::SnippetItem { .. }) => 6,
            Some(ActiveContextMenu::NoteItem { .. }) => 6,
            Some(ActiveContextMenu::Encoding { .. }) => 5,
            Some(ActiveContextMenu::Theme { .. }) => self.themes.read().list().len(),
            Some(ActiveContextMenu::FontSize { .. }) => {
                status_font_size_options(self.settings.font_size).len()
            }
            Some(ActiveContextMenu::LocalEntry { upload, .. }) => 3 + usize::from(upload),
            Some(ActiveContextMenu::SftpEntry { ref entry, .. }) => {
                super::sftp_browser::sftp_menu_actions(entry).len()
            }
            Some(ActiveContextMenu::SftpBlank { .. }) => {
                super::sftp_browser::SftpBlankMenuAction::ALL.len()
            }
            Some(ActiveContextMenu::WorkspaceTools { .. }) => self.workspace_tools().count(),
            None => 0,
        }
    }

    pub(crate) fn activate_selected_context_menu_item(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.active_context_menu.take() else {
            return;
        };
        let idx = self.context_menu_selected;
        self.context_menu_selected = 0;
        match menu {
            ActiveContextMenu::WorkspaceTools { .. } => {
                let action = self.workspace_tools().nth(idx);
                if let Some(action) = action {
                    self.run_workspace_tool(action, window, cx);
                }
            }
            ActiveContextMenu::ActionLink {
                session_id, target, ..
            } => {
                self.activate_action_link(session_id, &target, idx, window, cx);
            }
            ActiveContextMenu::Terminal {
                session_id,
                block_id,
                ..
            } => match idx {
                0 => {
                    if let Some(p) = self.panels.get(&session_id) {
                        p.update(cx, |panel, cx| panel.copy_selection(cx));
                    }
                }
                1 => {
                    if let Some(p) = self.panels.get(&session_id) {
                        p.update(cx, |panel, cx| panel.paste_clipboard(cx));
                    }
                }
                2 => {
                    if let Some(p) = self.panels.get(&session_id) {
                        p.update(cx, |panel, cx| panel.clear_scrollback(cx));
                    }
                }
                3 => {
                    if let Some(p) = self.panels.get(&session_id) {
                        p.update(cx, |panel, cx| panel.toggle_search(window, cx));
                    }
                }
                4 => self.split_session(session_id, Placement::Right, window, cx),
                5 => self.split_session(session_id, Placement::Bottom, window, cx),
                6 => self.open_credential_fill(session_id, window, cx),
                7 => self.prepare_ai_context(session_id, true, window, cx),
                8 => self.prepare_ai_context(session_id, false, window, cx),
                9 | 10 if block_id.is_some() => {
                    self.copy_command_block(session_id, block_id, idx == 10, cx)
                }
                index
                    if self.is_serial_session(session_id)
                        && index >= 9 + 2 * usize::from(block_id.is_some()) =>
                {
                    self.start_serial_file_transfer(
                        session_id,
                        index - 9 - 2 * usize::from(block_id.is_some()),
                        cx,
                    );
                }
                _ => {}
            },
            ActiveContextMenu::Host { host, .. } => {
                if let Some(action) = self.host_menu_actions(&host).get(idx).copied() {
                    self.run_host_menu_action(&host, action, window, cx);
                }
            }
            ActiveContextMenu::HostGroup { group_id, .. } => {
                self.host_group_action(group_id, idx, window, cx);
            }
            ActiveContextMenu::SessionTab { session_id, .. } => {
                if let Some(action) = self.session_tab_actions(session_id, cx).get(idx).copied() {
                    self.run_session_tab_action(session_id, action, window, cx);
                }
            }
            ActiveContextMenu::SnippetFolder { folder_id, .. } => {
                self.snippet_folder_action(folder_id, idx, window, cx);
            }
            ActiveContextMenu::NoteFolder { folder_id, .. } => {
                self.note_folder_action(folder_id, idx, window, cx);
            }
            ActiveContextMenu::SnippetItem { snippet_id, .. } => {
                self.snippet_item_action(snippet_id, idx, window, cx);
            }
            ActiveContextMenu::NoteItem { note_id, .. } => {
                self.note_item_action(note_id, idx, window, cx);
            }
            ActiveContextMenu::Encoding { session_id, .. } => {
                if let Some(encoding) = pipit_terminal::TerminalEncoding::ALL.get(idx) {
                    self.set_session_encoding(session_id, *encoding, window, cx);
                }
            }
            ActiveContextMenu::Theme { .. } => {
                let theme_id = self
                    .themes
                    .read()
                    .list()
                    .get(idx)
                    .map(|theme| theme.id.clone());
                if let Some(theme_id) = theme_id {
                    self.set_active_theme(&theme_id, window, cx);
                }
            }
            ActiveContextMenu::FontSize { .. } => {
                if let Some(font_size) = status_font_size_options(self.settings.font_size)
                    .get(idx)
                    .copied()
                {
                    self.set_terminal_font_size(font_size, window, cx);
                }
            }
            ActiveContextMenu::LocalEntry { entry, .. } => {
                self.run_local_menu_action(&entry, idx, cx)
            }
            ActiveContextMenu::SftpEntry {
                session_id, entry, ..
            } => {
                if let Some(action) = super::sftp_browser::sftp_menu_actions(&entry)
                    .get(idx)
                    .copied()
                {
                    self.run_sftp_menu_action(session_id, entry, action, window, cx);
                }
            }
            ActiveContextMenu::SftpBlank {
                session_id,
                directory,
                ..
            } => {
                if let Some(action) = super::sftp_browser::SftpBlankMenuAction::ALL
                    .get(idx)
                    .copied()
                {
                    self.run_sftp_blank_menu_action(session_id, directory, action, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn activate_action_link(
        &mut self,
        session_id: pipit_core::SessionId,
        target: &pipit_terminal_gpui::LinkTarget,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_context_menu = None;
        if index == 0 {
            cx.write_to_clipboard(ClipboardItem::new_string(target.clipboard_text()));
            self.restore_workspace_focus(window, cx);
        } else if index == 1
            && let Some(directory) = target.sftp_directory()
        {
            let drawer_sid = self.sftp_drawer_session(session_id);
            if self.session_supports_sftp(drawer_sid) {
                self.select_session_tab(session_id, window, cx);
                if let Some(state) = self.session_drawers.get_mut(&drawer_sid) {
                    state.sftp_visible = true;
                }
                self.load_sftp_dir(drawer_sid, Some(directory.to_owned()), cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn render_context_menu(
        &self,
        viewport: Size<Pixels>,
        (menu, selected_idx): (ActiveContextMenu, usize),
        active: bool,
        progress: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        // Context menus float directly over the terminal, so the surface must be an
        // opaque `bg_2` sheet — never a translucent wash that lets text bleed through.
        let border = palette.border_strong;

        let lang = self.lang();
        let is_grouped_menu = matches!(
            menu,
            ActiveContextMenu::Host { .. }
                | ActiveContextMenu::HostGroup { .. }
                | ActiveContextMenu::LocalEntry { .. }
                | ActiveContextMenu::SftpEntry { .. }
                | ActiveContextMenu::SftpBlank { .. }
                | ActiveContextMenu::Theme { .. }
                | ActiveContextMenu::FontSize { .. }
        );
        let is_encoding_menu = matches!(menu, ActiveContextMenu::Encoding { .. });
        let is_theme_menu = matches!(menu, ActiveContextMenu::Theme { .. });
        let is_font_size_menu = matches!(menu, ActiveContextMenu::FontSize { .. });
        let menu_anchor: Option<Bounds<Pixels>> = match &menu {
            ActiveContextMenu::Encoding { anchor, .. }
            | ActiveContextMenu::Theme { anchor, .. }
            | ActiveContextMenu::FontSize { anchor, .. } => *anchor,
            _ => None,
        };
        let compact_anchored = menu_anchor.is_some();
        let show_anchored_header = menu_anchor
            .map(|bounds| f32::from(bounds.size.width) >= 110.0)
            .unwrap_or(true);
        let (pos, items): (Point<Pixels>, Vec<AnyElement>) = match menu {
            ActiveContextMenu::HostGroup { group_id, position } => {
                let group =
                    self.vault.list_groups().ok().and_then(|groups| {
                        groups.into_iter().find(|group| group.meta.id == group_id)
                    });
                let title = group
                    .as_ref()
                    .map(|group| group.name.clone())
                    .unwrap_or_else(|| tr(lang, "Group", "分组").to_string());
                let color = group
                    .as_ref()
                    .and_then(|group| environment_colors(&group.name, palette.is_dark))
                    .map_or(palette.text_muted, |colors| colors.edge);
                let header = self.grouped_menu_header(IconName::Folder, color, title, &palette);
                let actions = [
                    (
                        0usize,
                        "ctx-host-group-new",
                        IconName::Plus,
                        tr(lang, "Add Subgroup", "添加子分组"),
                        false,
                        0u8,
                    ),
                    (
                        1usize,
                        "ctx-host-group-rename",
                        IconName::Settings2,
                        tr(lang, "Rename Group", "重命名分组"),
                        false,
                        0u8,
                    ),
                    (
                        2usize,
                        "ctx-host-group-delete",
                        IconName::Delete,
                        tr(lang, "Delete Group", "删除分组"),
                        true,
                        1u8,
                    ),
                ];
                let rows = actions
                    .into_iter()
                    .map(|(index, id, icon, label, danger, group)| {
                        let row = self.grouped_menu_item(
                            index,
                            selected_idx,
                            id,
                            icon,
                            label,
                            danger,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.host_group_action(group_id, index, window, cx);
                            }),
                        );
                        (group, row)
                    });
                (position, self.grouped_menu_items(header, rows, &palette))
            }
            ActiveContextMenu::NoteFolder {
                folder_id,
                position,
            } => {
                let actions: &[(usize, &'static str, &str, bool)] = if folder_id.is_some() {
                    &[
                        (
                            0,
                            "ctx-note-folder-new",
                            tr(lang, "New sub-notebook", "新建子目录"),
                            false,
                        ),
                        (
                            1,
                            "ctx-note-folder-rename",
                            tr(lang, "Rename", "重命名"),
                            false,
                        ),
                        (
                            2,
                            "ctx-note-folder-export",
                            tr(lang, "Export Markdown", "导出目录"),
                            false,
                        ),
                        (
                            3,
                            "ctx-note-folder-delete",
                            tr(lang, "Delete", "删除目录"),
                            true,
                        ),
                    ]
                } else {
                    &[(
                        0,
                        "ctx-note-folder-new",
                        tr(lang, "New notebook", "新建笔记本"),
                        false,
                    )]
                };
                let items = actions
                    .iter()
                    .map(|&(index, id, label, danger)| {
                        self.ctx_item_styled(
                            index,
                            selected_idx,
                            id,
                            label,
                            danger,
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.active_context_menu = None;
                                this.note_folder_action(folder_id, index, window, cx);
                            }),
                        )
                    })
                    .collect();
                (position, items)
            }
            ActiveContextMenu::SnippetFolder {
                folder_id,
                position,
            } => {
                let actions: &[(usize, &'static str, &str, bool)] = if folder_id.is_some() {
                    &[
                        (
                            0,
                            "ctx-snippet-folder-new",
                            tr(lang, "New subfolder", "新建子文件夹"),
                            false,
                        ),
                        (
                            1,
                            "ctx-snippet-folder-rename",
                            tr(lang, "Rename folder", "重命名"),
                            false,
                        ),
                        (
                            2,
                            "ctx-snippet-folder-delete",
                            tr(lang, "Delete folder", "删除文件夹"),
                            true,
                        ),
                    ]
                } else {
                    &[(
                        0,
                        "ctx-snippet-folder-new",
                        tr(lang, "New folder", "新建文件夹"),
                        false,
                    )]
                };
                let items = actions
                    .iter()
                    .map(|&(index, id, label, danger)| {
                        self.ctx_item_styled(
                            index,
                            selected_idx,
                            id,
                            label,
                            danger,
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.active_context_menu = None;
                                this.snippet_folder_action(folder_id, index, window, cx);
                            }),
                        )
                    })
                    .collect();
                (position, items)
            }
            ActiveContextMenu::SnippetItem {
                snippet_id,
                favorite,
                line_by_line,
                position,
            } => {
                let actions = [
                    (
                        0usize,
                        "ctx-snippet-item-fill",
                        if line_by_line {
                            tr(lang, "Send lines", "逐行发送")
                        } else {
                            tr(lang, "Insert into terminal", "填入终端")
                        },
                        false,
                    ),
                    (
                        1,
                        "ctx-snippet-item-copy",
                        tr(lang, "Copy command", "复制命令"),
                        false,
                    ),
                    (
                        2,
                        "ctx-snippet-item-edit",
                        tr(lang, "Edit snippet", "编辑片段"),
                        false,
                    ),
                    (
                        3,
                        "ctx-snippet-item-favorite",
                        if favorite {
                            tr(lang, "Unfavorite", "取消收藏")
                        } else {
                            tr(lang, "Favorite", "收藏")
                        },
                        false,
                    ),
                    (
                        4,
                        "ctx-snippet-item-duplicate",
                        tr(lang, "Create a copy", "创建副本"),
                        false,
                    ),
                    (
                        5,
                        "ctx-snippet-item-delete",
                        tr(lang, "Delete snippet", "删除片段"),
                        true,
                    ),
                ];
                let items = actions
                    .into_iter()
                    .map(|(index, id, label, danger)| {
                        self.ctx_item_styled(
                            index,
                            selected_idx,
                            id,
                            label,
                            danger,
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.active_context_menu = None;
                                this.snippet_item_action(snippet_id, index, window, cx);
                            }),
                        )
                    })
                    .collect();
                (position, items)
            }
            ActiveContextMenu::NoteItem {
                note_id,
                pinned,
                position,
            } => {
                let actions = [
                    (
                        0usize,
                        "ctx-note-item-edit",
                        tr(lang, "Edit document", "编辑文档"),
                        false,
                    ),
                    (
                        1,
                        "ctx-note-item-pin",
                        if pinned {
                            tr(lang, "Unpin", "取消置顶")
                        } else {
                            tr(lang, "Pin", "置顶")
                        },
                        false,
                    ),
                    (
                        2,
                        "ctx-note-item-hosts",
                        tr(lang, "Link hosts", "关联主机"),
                        false,
                    ),
                    (
                        3,
                        "ctx-note-item-duplicate",
                        tr(lang, "Create a copy", "创建副本"),
                        false,
                    ),
                    (
                        4,
                        "ctx-note-item-export",
                        tr(lang, "Export Markdown", "导出文档"),
                        false,
                    ),
                    (
                        5,
                        "ctx-note-item-delete",
                        tr(lang, "Delete note", "删除笔记"),
                        true,
                    ),
                ];
                let items = actions
                    .into_iter()
                    .map(|(index, id, label, danger)| {
                        self.ctx_item_styled(
                            index,
                            selected_idx,
                            id,
                            label,
                            danger,
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.active_context_menu = None;
                                this.note_item_action(note_id, index, window, cx);
                            }),
                        )
                    })
                    .collect();
                (position, items)
            }
            ActiveContextMenu::WorkspaceTools { position } => (
                position,
                self.workspace_tools()
                    .enumerate()
                    .map(|(index, action)| {
                        self.ctx_item_styled(
                            index,
                            selected_idx,
                            action.id(),
                            action.label(lang),
                            false,
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.run_workspace_tool(action, window, cx)
                            }),
                        )
                    })
                    .collect(),
            ),
            ActiveContextMenu::ActionLink {
                session_id,
                position,
                target,
            } => {
                let drawer_sid = self.sftp_drawer_session(session_id);
                let locatable =
                    target.sftp_directory().is_some() && self.session_supports_sftp(drawer_sid);
                let copy = target.clone();
                let mut items = vec![self.ctx_item_styled(
                    0,
                    selected_idx,
                    "ctx-link-copy",
                    tr(lang, "Copy Address", "复制地址"),
                    false,
                    false,
                    &palette,
                    cx.listener(move |this, _, window, cx| {
                        this.activate_action_link(session_id, &copy, 0, window, cx);
                    }),
                )];
                if locatable {
                    items.push(self.ctx_item_styled(
                        1,
                        selected_idx,
                        "ctx-link-sftp",
                        tr(lang, "Locate in SFTP", "在 SFTP 中定位"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.activate_action_link(session_id, &target, 1, window, cx);
                        }),
                    ));
                }
                (position, items)
            }
            ActiveContextMenu::Encoding {
                session_id,
                position,
                ..
            } => {
                let current_encoding = self
                    .registry
                    .get(session_id)
                    .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
                    .map(|session| session.encoding());
                (
                    position,
                    pipit_terminal::TerminalEncoding::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, encoding)| {
                            let id = [
                                "ctx-encoding-utf8",
                                "ctx-encoding-gbk",
                                "ctx-encoding-gb18030",
                                "ctx-encoding-shiftjis",
                                "ctx-encoding-latin1",
                            ][index];
                            if compact_anchored {
                                self.ctx_picker_item(
                                    index,
                                    selected_idx,
                                    id,
                                    None,
                                    encoding.label(),
                                    true,
                                    current_encoding == Some(encoding),
                                    true,
                                    &palette,
                                    cx.listener(move |this, _, window, cx| {
                                        this.set_session_encoding(session_id, encoding, window, cx)
                                    }),
                                )
                            } else {
                                self.ctx_item_styled(
                                    index,
                                    selected_idx,
                                    id,
                                    encoding.label(),
                                    false,
                                    current_encoding == Some(encoding),
                                    &palette,
                                    cx.listener(move |this, _, window, cx| {
                                        this.set_session_encoding(session_id, encoding, window, cx)
                                    }),
                                )
                            }
                        })
                        .collect(),
                )
            }
            ActiveContextMenu::Theme { position, .. } => {
                let (active_id, themes): (String, Vec<(String, String, u32, u32)>) = {
                    let reg = self.themes.read();
                    (
                        reg.active().id.clone(),
                        reg.list()
                            .iter()
                            .map(|theme| {
                                (
                                    theme.id.clone(),
                                    theme.name.clone(),
                                    theme.palette.background.to_u32(),
                                    theme.palette.ansi[4].to_u32(),
                                )
                            })
                            .collect(),
                    )
                };
                let mut items = Vec::new();
                if show_anchored_header {
                    items.push(self.grouped_menu_header(
                        IconName::Palette,
                        palette.accent_ink(palette.popover),
                        tr(lang, "Theme", "主题").to_owned(),
                        &palette,
                    ));
                }
                let swatch_px = if compact_anchored { 8.0 } else { 12.0 };
                for (index, (id, name, bg_hex, accent_hex)) in themes.into_iter().enumerate() {
                    let is_active = id == active_id;
                    let target_id = id.clone();
                    let swatch = div()
                        .size(px(swatch_px))
                        .rounded_full()
                        .bg(rgb(bg_hex))
                        .border_1()
                        .border_color(if is_active {
                            palette.accent
                        } else {
                            rgb(accent_hex).into()
                        })
                        .into_any_element();
                    items.push(self.ctx_picker_item(
                        index,
                        selected_idx,
                        format!("ctx-theme-{id}"),
                        Some(swatch),
                        name,
                        false,
                        is_active,
                        compact_anchored,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.set_active_theme(&target_id, window, cx);
                        }),
                    ));
                }
                (position, items)
            }
            ActiveContextMenu::FontSize { position, .. } => {
                let current = self.settings.font_size;
                let options = status_font_size_options(current);
                let mut items = Vec::new();
                if show_anchored_header {
                    items.push(self.grouped_menu_header_mark(
                        Icon::new(LucideIcon::SlidersHorizontal)
                            .xsmall()
                            .text_color(palette.accent_ink(palette.popover))
                            .into_any_element(),
                        tr(lang, "Font Size", "字体大小").to_owned(),
                        &palette,
                    ));
                }
                for (index, size) in options.into_iter().enumerate() {
                    let label = format_font_size_label(size);
                    let is_active = (size - current).abs() < 0.05;
                    items.push(self.ctx_picker_item(
                        index,
                        selected_idx,
                        format!("ctx-font-size-{index}"),
                        None,
                        label,
                        true,
                        is_active,
                        compact_anchored,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.set_terminal_font_size(size, window, cx);
                        }),
                    ));
                }
                (position, items)
            }
            ActiveContextMenu::Terminal {
                session_id,
                position,
                block_id,
            } => {
                let mut items = vec![
                    self.ctx_item_styled(
                        0,
                        selected_idx,
                        "ctx-term-copy",
                        tr(lang, "Copy Selection", "复制选中"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, _, cx| {
                            this.active_context_menu = None;
                            if let Some(p) = this.panels.get(&session_id) {
                                p.update(cx, |panel, cx| panel.copy_selection(cx));
                            }
                            cx.notify();
                        }),
                    ),
                    self.ctx_item_styled(
                        1,
                        selected_idx,
                        "ctx-term-paste",
                        tr(lang, "Paste", "粘贴"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, _, cx| {
                            this.active_context_menu = None;
                            if let Some(p) = this.panels.get(&session_id) {
                                p.update(cx, |panel, cx| panel.paste_clipboard(cx));
                            }
                            cx.notify();
                        }),
                    ),
                    self.ctx_item_styled(
                        2,
                        selected_idx,
                        "ctx-term-clear",
                        tr(lang, "Clear Scrollback", "清空滚屏"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, _, cx| {
                            this.active_context_menu = None;
                            if let Some(p) = this.panels.get(&session_id) {
                                p.update(cx, |panel, cx| panel.clear_scrollback(cx));
                            }
                            cx.notify();
                        }),
                    ),
                    self.ctx_item_styled(
                        3,
                        selected_idx,
                        "ctx-term-find",
                        format!(
                            "{} ({})",
                            tr(lang, "Find in Terminal", "终端内查找"),
                            shortcut_label("⌘F", "Ctrl+F")
                        ),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.active_context_menu = None;
                            if let Some(p) = this.panels.get(&session_id) {
                                p.update(cx, |panel, cx| panel.toggle_search(window, cx));
                            }
                            cx.notify();
                        }),
                    ),
                    self.ctx_item_styled(
                        4,
                        selected_idx,
                        "ctx-term-split-h",
                        format!(
                            "{} ({})",
                            tr(lang, "Split Right", "向右分屏"),
                            shortcut_label("⌘D", "Ctrl+Shift+D")
                        ),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.active_context_menu = None;
                            this.split_session(session_id, Placement::Right, window, cx);
                        }),
                    ),
                    self.ctx_item_styled(
                        5,
                        selected_idx,
                        "ctx-term-split-v",
                        format!(
                            "{} ({})",
                            tr(lang, "Split Down", "向下分屏"),
                            shortcut_label("⌘⇧D", "Ctrl+Shift+E")
                        ),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.active_context_menu = None;
                            this.split_session(session_id, Placement::Bottom, window, cx);
                        }),
                    ),
                    self.ctx_item_styled(
                        6,
                        selected_idx,
                        "ctx-term-credential-fill",
                        tr(lang, "Fill Credential…", "填充凭据…"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.open_credential_fill(session_id, window, cx)
                        }),
                    ),
                    self.ctx_item_styled(
                        7,
                        selected_idx,
                        "ctx-term-ai-explain",
                        tr(lang, "AI: Explain Selection", "AI 解释选中输出"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.prepare_ai_context(session_id, true, window, cx)
                        }),
                    ),
                    self.ctx_item_styled(
                        8,
                        selected_idx,
                        "ctx-term-ai-diagnose",
                        tr(lang, "AI: Diagnose Recent Output", "AI 诊断最近报错"),
                        false,
                        false,
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.prepare_ai_context(session_id, false, window, cx)
                        }),
                    ),
                ];
                if block_id.is_some() {
                    for (index, id, label, output) in [
                        (
                            9,
                            "ctx-copy-block-command",
                            tr(lang, "Copy Command", "复制命令"),
                            false,
                        ),
                        (
                            10,
                            "ctx-copy-block-output",
                            tr(lang, "Copy Command Output", "复制命令输出"),
                            true,
                        ),
                    ] {
                        items.push(self.ctx_item_styled(
                            index,
                            selected_idx,
                            id,
                            label,
                            false,
                            false,
                            &palette,
                            cx.listener(move |this, _, _, cx| {
                                this.active_context_menu = None;
                                this.copy_command_block(session_id, block_id, output, cx);
                                cx.notify();
                            }),
                        ));
                    }
                }
                if self.is_serial_session(session_id) {
                    let first = items.len();
                    for (action, (id, label)) in [
                        (
                            "ctx-xmodem-send",
                            tr(lang, "Send via Xmodem", "通过 Xmodem 发送"),
                        ),
                        (
                            "ctx-xmodem-receive",
                            tr(lang, "Receive via Xmodem", "通过 Xmodem 接收"),
                        ),
                        (
                            "ctx-ymodem-send",
                            tr(lang, "Send via Ymodem", "通过 Ymodem 发送"),
                        ),
                        (
                            "ctx-ymodem-receive",
                            tr(lang, "Receive via Ymodem", "通过 Ymodem 接收"),
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        items.push(self.ctx_item_styled(
                            first + action,
                            selected_idx,
                            id,
                            label,
                            false,
                            false,
                            &palette,
                            cx.listener(move |this, _, _, cx| {
                                this.active_context_menu = None;
                                this.start_serial_file_transfer(session_id, action, cx);
                            }),
                        ));
                    }
                }
                (position, items)
            }
            ActiveContextMenu::LocalEntry {
                entry,
                position,
                upload,
            } => {
                let icon = if entry.is_dir {
                    IconName::Folder
                } else {
                    IconName::FileText
                };
                let header = self.grouped_menu_header(
                    icon,
                    palette.accent_ink(palette.popover),
                    entry.name.clone(),
                    &palette,
                );
                let rows = [
                    ("local-open", IconName::FolderOpen, tr(lang, "Open", "打开")),
                    (
                        "local-reveal",
                        IconName::ExternalLink,
                        tr(lang, "Show in file manager", "在文件管理器中显示"),
                    ),
                    (
                        "local-copy",
                        IconName::Copy,
                        tr(lang, "Copy Path", "复制路径"),
                    ),
                    (
                        "local-upload",
                        IconName::ArrowUp,
                        tr(lang, "Upload selection", "上传选中项"),
                    ),
                ]
                .into_iter()
                .take(3 + usize::from(upload))
                .enumerate()
                .map(|(index, (id, icon, label))| {
                    let target = entry.clone();
                    (
                        u8::from(index == 3),
                        self.grouped_menu_item(
                            index,
                            selected_idx,
                            id,
                            icon,
                            label,
                            false,
                            &palette,
                            cx.listener(move |shell, _, _, cx| {
                                shell.active_context_menu = None;
                                shell.run_local_menu_action(&target, index, cx);
                            }),
                        ),
                    )
                });
                (position, self.grouped_menu_items(header, rows, &palette))
            }
            ActiveContextMenu::SftpEntry {
                session_id,
                entry,
                position,
            } => {
                let (icon, color) = super::sftp_browser::sftp_entry_icon(&entry, &palette);
                let header = self.grouped_menu_header(icon, color, entry.name.clone(), &palette);
                let rows = super::sftp_browser::sftp_menu_actions(&entry)
                    .into_iter()
                    .enumerate()
                    .map(|(index, action)| {
                        let target_entry = entry.clone();
                        let row = self.grouped_menu_item(
                            index,
                            selected_idx,
                            action.id(),
                            action.icon(),
                            action.label(lang),
                            action.is_danger(),
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.active_context_menu = None;
                                this.run_sftp_menu_action(
                                    session_id,
                                    target_entry.clone(),
                                    action,
                                    window,
                                    cx,
                                );
                            }),
                        );
                        (action.group(), row)
                    });
                (position, self.grouped_menu_items(header, rows, &palette))
            }
            ActiveContextMenu::SftpBlank {
                session_id,
                directory,
                position,
            } => {
                let (show_hidden, follow_cwd) = self
                    .session_drawers
                    .get(&session_id)
                    .map(|st| (st.browser.hidden, st.follow_terminal_cwd))
                    .unwrap_or((false, false));
                let header = self.grouped_menu_header(
                    IconName::FolderOpen,
                    palette.info_fg,
                    directory.clone(),
                    &palette,
                );
                let rows = super::sftp_browser::SftpBlankMenuAction::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, action)| {
                        let target_dir = directory.clone();
                        let row = self.grouped_menu_item(
                            index,
                            selected_idx,
                            action.id(),
                            action.icon(show_hidden),
                            action.label(lang, show_hidden, follow_cwd),
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.active_context_menu = None;
                                this.run_sftp_blank_menu_action(
                                    session_id,
                                    target_dir.clone(),
                                    action,
                                    window,
                                    cx,
                                );
                            }),
                        );
                        (action.group(), row)
                    });
                (position, self.grouped_menu_items(header, rows, &palette))
            }
            ActiveContextMenu::Host { host, position } => {
                let (icon, _, _) = self.host_icon_meta(&host);
                let color = super::host_color::resolved_host_icon_color(
                    host.appearance.color,
                    palette.accent,
                    palette.text_secondary,
                );
                let color = super::home_page::contrast_safe_icon_color(
                    color.into(),
                    &[palette.popover],
                    palette.text_secondary,
                );
                let mark = if let Some(image) = self
                    .host_os(&host)
                    .and_then(super::host_os_icon::host_os_image)
                {
                    img(image)
                        .size(px(14.0))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                } else {
                    Icon::new(
                        if matches!(host.protocol, pipit_core::ProtocolConfig::Adb(_))
                            && host.appearance.icon.is_none()
                        {
                            gpui_kit::assets::IconName::Smartphone
                        } else {
                            icon.into()
                        },
                    )
                    .xsmall()
                    .text_color(color)
                    .into_any_element()
                };
                let header = self.grouped_menu_header_mark(
                    mark,
                    self.home_host_display_name(&host),
                    &palette,
                );
                let actions = self.host_menu_actions(&host);
                let rows = actions.into_iter().enumerate().map(|(index, action)| {
                    let target = host.clone();
                    let row = self.grouped_menu_item(
                        index,
                        selected_idx,
                        action.id(),
                        action.icon(),
                        action.label(lang),
                        action.is_danger(),
                        &palette,
                        cx.listener(move |this, _, window, cx| {
                            this.run_host_menu_action(&target, action, window, cx)
                        }),
                    );
                    (action.group(), row)
                });
                (position, self.grouped_menu_items(header, rows, &palette))
            }
            ActiveContextMenu::SessionTab {
                session_id,
                position,
            } => {
                let items = self
                    .session_tab_actions(session_id, cx)
                    .into_iter()
                    .enumerate()
                    .map(|(index, action)| {
                        self.ctx_item_styled(
                            index,
                            selected_idx,
                            action.id(),
                            action.label(lang),
                            false,
                            false,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.run_session_tab_action(session_id, action, window, cx)
                            }),
                        )
                    })
                    .collect();
                (position, items)
            }
        };

        // When anchored to a status bar button, match its width with a compact minimum
        // so every option label fits without truncation, and pin the menu's bottom edge
        // straight above the button. Otherwise clamp at the cursor.
        let (menu_width, max_menu_h, clamped_x, clamped_y, anchored_bottom) =
            if let Some(bounds) = menu_anchor {
                let min_w = if is_theme_menu {
                    116.0
                } else if is_encoding_menu {
                    100.0
                } else if is_font_size_menu {
                    80.0
                } else {
                    1.0
                };
                let w = f32::from(bounds.size.width).max(min_w);
                let max_h = (f32::from(bounds.origin.y) - 14.0).max(80.0);
                let raw_x = if is_theme_menu || is_font_size_menu {
                    f32::from(bounds.right()) - w
                } else {
                    f32::from(bounds.origin.x)
                };
                let x = raw_x.clamp(8.0, (f32::from(viewport.width) - w - 8.0).max(8.0));
                let bottom = f32::from(viewport.height - bounds.origin.y) + 6.0
                    - 4.0 * (1.0 - progress);
                (w, max_h, x, 0.0, Some(bottom))
            } else {
                let w = if is_font_size_menu {
                    136.0
                } else if is_grouped_menu {
                    218.0
                } else {
                    196.0
                };
                let max_h = (f32::from(viewport.height) - 16.0).max(120.0);
                let est_h = ((items.len() as f32) * 30.0 + 14.0).min(max_h);
                let (x, y) = clamp_popup_origin(
                    (f32::from(pos.x), f32::from(pos.y) + 4.0 * (1.0 - progress)),
                    (w, est_h),
                    (f32::from(viewport.width), f32::from(viewport.height)),
                    8.0,
                );
                (w, max_h, x, y, None)
            };

        div()
            .id("pipit-context-menu-backdrop")
            .absolute()
            .inset_0()
            .when(active, |el| {
                [MouseButton::Left, MouseButton::Right].into_iter().fold(
                    el.occlude(),
                    |el, button| {
                        el.on_mouse_down(
                            button,
                            cx.listener(|this, _, window, cx| {
                                this.active_context_menu = None;
                                this.context_menu_selected = 0;
                                this.restore_workspace_focus(window, cx);
                                cx.notify();
                            }),
                        )
                    },
                )
            })
            .child(
                menu_card(&palette)
                    .id("pipit-context-menu-card")
                    .debug_selector(|| "pipit-context-menu-card".into())
                    .absolute()
                    .left(px(clamped_x))
                    .map(|el| match anchored_bottom {
                        Some(bottom) => el.bottom(px(bottom)),
                        None => el.top(px(clamped_y)),
                    })
                    .w(px(menu_width))
                    .max_h(px(max_menu_h))
                    .opacity(progress)
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .when(compact_anchored, |el| el.p(px(3.0)))
                    .when(!is_grouped_menu && !compact_anchored, |el| {
                        el.p(px(SPACE_1))
                            .gap(px(2.0))
                            .border_color(border)
                    })
                    // `clamped_x` / `clamped_y` / `anchored_bottom` keep the menu inside
                    // the viewport so it never overflows past the window edge.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(is_grouped_menu || compact_anchored, |el| {
                        el.role(Role::Menu)
                    })
                    .children(items)
                    .when(!active, |el| el.child(motion::exiting_shield()))
                    .smooth_y_scroll("pipit-context-menu-card"),
            )
            .into_any_element()
    }

    fn grouped_menu_items(
        &self,
        header: AnyElement,
        rows: impl IntoIterator<Item = (u8, AnyElement)>,
        palette: &UiSemanticPalette,
    ) -> Vec<AnyElement> {
        let mut items = vec![header];
        let mut previous_group = None;
        for (group, row) in rows {
            if previous_group.is_some_and(|previous| previous != group) {
                items.push(menu_divider(palette));
            }
            items.push(row);
            previous_group = Some(group);
        }
        items
    }

    fn grouped_menu_header(
        &self,
        icon: IconName,
        icon_color: Hsla,
        title: String,
        palette: &UiSemanticPalette,
    ) -> AnyElement {
        self.grouped_menu_header_mark(
            Icon::new(icon)
                .xsmall()
                .text_color(icon_color)
                .into_any_element(),
            title,
            palette,
        )
    }

    fn grouped_menu_header_mark(
        &self,
        mark: AnyElement,
        title: String,
        palette: &UiSemanticPalette,
    ) -> AnyElement {
        menu_header(mark, title, palette)
    }

    #[allow(clippy::too_many_arguments)]
    fn grouped_menu_item(
        &self,
        index: usize,
        selected_index: usize,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        danger: bool,
        palette: &UiSemanticPalette,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let is_selected = index == selected_index;
        let text_color = if danger {
            palette.danger_fg
        } else {
            palette.text_primary
        };
        let icon_color = if danger {
            palette.danger_fg
        } else {
            palette.text_secondary
        };
        let hover_bg = if danger {
            palette.danger_fg.opacity(0.12)
        } else {
            palette.hover
        };

        h_flex()
            .id(id)
            .debug_selector(|| id.into())
            .role(Role::MenuItem)
            .aria_label(label)
            .w_full()
            .h(palette.style.row_height(28.0, 24.0))
            .px(px(SPACE_2))
            .gap(px(SPACE_2))
            .items_center()
            .rounded(palette.radius_control_inner())
            .cursor_pointer()
            .bg(if is_selected {
                hover_bg
            } else {
                transparent_black()
            })
            .hover(move |el| el.bg(hover_bg))
            .child(
                div()
                    .w(px(14.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(Icon::new(icon).xsmall().text_color(icon_color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_size(palette.font_item())
                    .font_weight(if danger {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(text_color)
                    .child(label),
            )
            .on_click(on_click)
            .test_support()
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn ctx_picker_item(
        &self,
        index: usize,
        selected_index: usize,
        id: impl Into<SharedString>,
        mark: Option<AnyElement>,
        label: impl Into<SharedString>,
        mono: bool,
        checked: bool,
        compact: bool,
        palette: &UiSemanticPalette,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let is_selected = index == selected_index;
        let id = id.into();
        let debug_id = id.clone();
        let label = label.into();
        let hover_bg = palette.hover;
        let active_bg = palette.accent_soft;
        let active_fg = palette.accent_ink(palette.popover.blend(palette.accent_soft));
        let check_color = palette.accent_ink(palette.popover);
        let row_bg = if compact && checked {
            active_bg
        } else if is_selected {
            hover_bg
        } else {
            transparent_black()
        };
        let row_fg = if compact && checked {
            active_fg
        } else {
            palette.text_primary
        };
        let mark_w = if compact { px(10.0) } else { px(14.0) };
        h_flex()
            .id(id)
            .debug_selector(move || debug_id.to_string())
            .role(Role::MenuItem)
            .aria_label(label.clone())
            .w_full()
            .h(palette.style.row_height(28.0, 24.0))
            .px(if compact { px(5.0) } else { px(SPACE_2) })
            .gap(if compact { px(4.0) } else { px(SPACE_2) })
            .items_center()
            .rounded(palette.radius_control_inner())
            .cursor_pointer()
            .bg(row_bg)
            .hover(move |el| {
                el.bg(if compact && checked {
                    active_bg
                } else {
                    hover_bg
                })
            })
            .when_some(mark, |row, mark| {
                row.child(
                    div()
                        .w(mark_w)
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(mark),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .when(mono, |el| el.font_family(ui_mono_font()))
                    .text_size(palette.font_item())
                    .font_weight(if checked {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(row_fg)
                    .child(label),
            )
            .when(checked && !compact, |row| {
                row.child(
                    Icon::new(IconName::Check)
                        .xsmall()
                        .flex_shrink_0()
                        .text_color(check_color),
                )
            })
            .on_click(on_click)
            .test_support()
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn ctx_item_styled(
        &self,
        index: usize,
        selected_index: usize,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        danger: bool,
        checked: bool,
        palette: &UiSemanticPalette,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let is_selected = index == selected_index;
        let id = id.into();
        let debug_id = id.clone();
        let label = label.into();
        let text_color = if danger {
            palette.danger_fg
        } else {
            palette.text_primary
        };
        let hover_bg = if danger {
            palette.danger_fg.opacity(0.12)
        } else {
            palette.hover
        };
        let check_color = palette.accent_ink(palette.popover);
        h_flex()
            .id(id)
            .debug_selector(move || debug_id.to_string())
            .role(Role::MenuItem)
            .aria_label(label.clone())
            .w_full()
            .h(palette.style.row_height(28.0, 24.0))
            .px(px(SPACE_2))
            .gap(px(SPACE_2))
            .items_center()
            .justify_between()
            .rounded(palette.radius_control_inner())
            .cursor_pointer()
            .bg(if is_selected {
                hover_bg
            } else {
                transparent_black()
            })
            .hover(move |el| el.bg(hover_bg))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_size(palette.font_item())
                    .font_weight(if danger || checked {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(text_color)
                    .child(label),
            )
            .when(checked, |row| {
                row.child(
                    Icon::new(IconName::Check)
                        .xsmall()
                        .flex_shrink_0()
                        .text_color(check_color),
                )
            })
            .on_click(on_click)
            .test_support()
            .into_any_element()
    }

    pub(crate) fn render_modal(
        &self,
        modal: &ActiveModal,
        active: bool,
        progress: f32,
        viewport: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let border = palette.border_subtle;

        // Build complex dialogs in separate stack frames for Windows debug renders.
        let card: AnyElement = match modal {
            ActiveModal::ConfirmPrompt { action, .. } => {
                let footer = h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .child(kbd_cap("ESC", false, &palette))
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(muted)
                                    .child(tr(lang, "cancels", "取消")),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .when(action.allow_disable_close_confirmation, |buttons| {
                                buttons.child(
                                    Button::new("confirm-prompt-close-without-asking")
                                        .outline()
                                        .small()
                                        .label(tr(
                                            lang,
                                            "Close and Don't Ask Again",
                                            "关闭并不再提示",
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_without_future_confirmation(window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("confirm-prompt-cancel")
                                    .ghost()
                                    .small()
                                    .label(tr(lang, "Cancel", "取消"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dismiss_modal(window, cx);
                                    })),
                            )
                            .child(
                                match action.tone {
                                    ConfirmTone::Primary | ConfirmTone::Warning => {
                                        Button::new("confirm-prompt-accept").primary().small()
                                    }
                                    ConfirmTone::Danger => {
                                        Button::new("confirm-prompt-accept").danger().small()
                                    }
                                }
                                .label(action.confirm_label.clone())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.resolve_confirmation(true, window, cx);
                                })),
                            ),
                    )
                    .into_any_element();

                confirm_dialog_shell(
                    "modal-confirm-prompt-scroll",
                    viewport,
                    &palette,
                    action,
                    footer,
                )
                .into_any_element()
            }
            ActiveModal::SnippetLinesConfirm {
                request,
                text,
                draft_targets,
                draft_source,
            } => self.render_snippet_lines_confirmation(
                request.as_ref(),
                text,
                draft_targets,
                *draft_source,
                viewport,
                cx,
            ),
            ActiveModal::SessionHistoryPreferences => self.render_history_preferences(viewport, cx),
            ActiveModal::HistoryCleanup {
                selector,
                include_recordings,
            } => self.render_history_cleanup(selector, *include_recordings, viewport, cx),
            ActiveModal::RecordingConsent { session, host } => {
                self.render_recording_consent(*session, *host, viewport, cx)
            }
            ActiveModal::ExternalLink(link) => self.render_external_link(link, viewport, cx),
            #[cfg(any(windows, target_os = "macos"))]
            ActiveModal::ExternalTool(id) => self.render_external_tool(*id, viewport, cx),
            ActiveModal::Android => self.render_android(viewport, cx),
            ActiveModal::RemoteEditor(id) => self.render_remote_editor(*id, viewport, cx),
            ActiveModal::FileConflict { job, all } => {
                self.render_file_conflict(job, *all, viewport, cx)
            }
            ActiveModal::SftpPermissions {
                session_id,
                entry,
                mode,
                mode_input,
                ..
            } => self.render_sftp_permissions_modal(
                *session_id,
                entry,
                *mode,
                mode_input,
                viewport,
                cx,
            ),
            ActiveModal::RemoteConfirmation => self.render_remote_confirmation(viewport, cx),
            ActiveModal::Diagnostics(report) => self.render_diagnostics(report, viewport, cx),
            ActiveModal::WorkspaceName { existing, input } => {
                self.render_workspace_name(*existing, input, viewport, cx)
            }
            ActiveModal::RepairWorkspacePane(id) => self.render_workspace_repair(*id, viewport, cx),
            ActiveModal::CredentialFill {
                session_id,
                selected,
            } => self.render_credential_fill(*session_id, *selected, viewport, cx),
            ActiveModal::VaultSetup {
                password_input,
                confirm_input,
                error,
                ..
            } => self.render_vault_setup_modal(password_input, confirm_input, error, viewport, cx),

            ActiveModal::QuickConnect {
                query_input,
                temporary,
                open_files,
                selected,
                ..
            } => self.render_quick_connect_modal(
                query_input,
                *temporary,
                *open_files,
                selected.as_ref(),
                viewport,
                cx,
            ),

            ActiveModal::HostEditor(editor) => {
                self.render_host_editor(editor, viewport, window, cx)
            }

            ActiveModal::HostImport(import_modal) => {
                self.render_host_import_modal(import_modal, viewport, window, cx)
            }

            ActiveModal::LegacyMosh(host) => {
                let header = modal_header_title(
                    tr(lang, "Mosh is unavailable", "当前版本暂不支持 Mosh"),
                    &palette,
                );
                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(host.name.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .font_family(ui_mono_font())
                            .text_size(palette.font_caption())
                            .text_color(muted)
                            .child(host.connection_address()),
                    );
                let footer = h_flex()
                    .w_full()
                    .gap(px(SPACE_2))
                    .justify_end()
                    .child(
                        Button::new("legacy-mosh-cancel")
                            .small()
                            .ghost()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("legacy-mosh-use-ssh")
                            .small()
                            .primary()
                            .label(tr(lang, "Connect using SSH", "切换连接"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let Some(ActiveModal::LegacyMosh(host)) =
                                    this.active_modal.as_ref()
                                else {
                                    return;
                                };
                                let mut profile = (**host).clone();
                                if let pipit_core::ProtocolConfig::Mosh(mosh) = profile.protocol {
                                    profile.protocol = pipit_core::ProtocolConfig::Ssh(mosh.ssh);
                                    this.dismiss_modal(window, cx);
                                    this.launch_saved_host(&profile, window, cx);
                                }
                            })),
                    );
                modal_shell(
                    "legacy-mosh-scroll",
                    px(MODAL_WIDTH_MD_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer.into_any_element()),
                )
                .into_any_element()
            }

            ActiveModal::CommandPalette { query_input, .. } => {
                self.render_command_palette_modal(query_input, viewport, cx)
            }

            ActiveModal::ConfirmDeleteHost { host_id, host_name } => {
                let hid = *host_id;
                let hname = host_name.clone();
                let header = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(22.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(palette.radius_badge())
                            .bg(palette.danger_bg)
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(palette.danger_fg),
                            ),
                    )
                    .child(modal_header_title(
                        tr(lang, "Delete Host", "删除主机"),
                        &palette,
                    ));

                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(hname),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .line_height(palette.style.line_height(17.5))
                            .text_color(muted)
                            .child(tr(
                                lang,
                                "Are you sure you want to delete this host? This action cannot be undone.",
                                "确定要删除此主机吗？此操作无法撤销。",
                            )),
                    );

                let footer = h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("del-host-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("del-host-confirm")
                            .danger()
                            .small()
                            .label(tr(lang, "Delete", "确认删除"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                match this.vault.delete_host(hid) {
                                    Ok(()) => {
                                        this.reconcile_home_inventory_selection();
                                        this.dismiss_modal(window, cx);
                                    }
                                    Err(err) => {
                                        this.toast_message = Some(format!(
                                            "{}: {err}",
                                            tr(
                                                this.lang(),
                                                "Failed to delete host",
                                                "删除主机失败"
                                            )
                                        ));
                                        this.dismiss_modal(window, cx);
                                    }
                                }
                            })),
                    )
                    .into_any_element();

                modal_shell(
                    "modal-confirm-delete-host-scroll",
                    px(MODAL_WIDTH_SM_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .into_any_element()
            }

            ActiveModal::GroupEditor {
                name_input,
                parent_id,
                group_id,
                error,
            } => {
                let parent_name = parent_id.and_then(|id| {
                    let groups = self.vault.list_groups().ok()?;
                    let paths = super::home_page::ancestry(&groups);
                    Some(super::home_page::group_path_labels(paths.get(&id), &groups).join(" / "))
                });
                let header = modal_header_title(
                    if group_id.is_some() {
                        tr(lang, "Rename Group", "重命名分组")
                    } else if parent_id.is_some() {
                        tr(lang, "New Subgroup", "新建子分组")
                    } else {
                        tr(lang, "New Host Group", "新建主机分组")
                    },
                    &palette,
                );

                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .when_some(parent_name, |el, name| {
                        el.child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(format!("{}: {name}", tr(lang, "Parent group", "上级分组"))),
                        )
                    })
                    .child(small_input(name_input))
                    .when_some(error.clone(), |el, msg| {
                        el.child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.danger_fg)
                                .child(msg),
                        )
                    });

                let footer = h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("group-editor-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("group-editor-save")
                            .primary()
                            .small()
                            .label(if group_id.is_some() {
                                tr(lang, "Save", "保存")
                            } else {
                                tr(lang, "Create Group", "创建分组")
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_group_editor(window, cx);
                            })),
                    )
                    .into_any_element();

                modal_shell(
                    "modal-group-editor-scroll",
                    px(MODAL_WIDTH_SM_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .into_any_element()
            }

            ActiveModal::ConfirmDeleteGroup {
                group_id,
                group_name,
            } => {
                let id = *group_id;
                let header = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(22.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(palette.radius_badge())
                            .bg(palette.danger_bg)
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(palette.danger_fg),
                            ),
                    )
                    .child(modal_header_title(
                        tr(lang, "Delete Group", "删除分组"),
                        &palette,
                    ));
                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(group_name.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .line_height(palette.style.line_height(17.5))
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Hosts and subgroups will move to the parent group, or to the top level if there is no parent. Hosts will not be deleted.",
                                "主机和子分组会移到上级分组；没有上级时移到根目录。主机不会被删除。",
                            )),
                    );
                let footer = h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("del-group-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("del-group-confirm")
                            .danger()
                            .small()
                            .label(tr(lang, "Delete", "确认删除"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let parent = this.vault.list_groups().ok().and_then(|groups| {
                                    groups
                                        .into_iter()
                                        .find(|group| group.meta.id == id)
                                        .and_then(|group| group.parent_id)
                                });
                                match this.vault.delete_group(id) {
                                    Ok(()) => {
                                        this.home_nav_collapsed_groups.remove(&id);
                                        if this.home_group_filter
                                            == super::home_page::HomeGroupFilter::Group(id)
                                        {
                                            this.set_home_group(
                                                parent.map_or(
                                                    super::home_page::HomeGroupFilter::All,
                                                    super::home_page::HomeGroupFilter::Group,
                                                ),
                                                cx,
                                            );
                                        }
                                    }
                                    Err(error) => {
                                        this.toast_message = Some(format!(
                                            "{}: {error}",
                                            tr(
                                                this.lang(),
                                                "Failed to delete group",
                                                "删除分组失败"
                                            )
                                        ))
                                    }
                                }
                                this.dismiss_modal(window, cx);
                            })),
                    )
                    .into_any_element();
                modal_shell(
                    "modal-confirm-delete-group-scroll",
                    px(MODAL_WIDTH_SM_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .into_any_element()
            }

            ActiveModal::TabColor { session_id } => {
                let id = *session_id;
                let current_color = self
                    .registry
                    .get(id)
                    .and_then(|handle| handle.metadata().tab_color)
                    .map(|c| (c.r, c.g, c.b));
                let header = modal_header_title(tr(lang, "Tab Color", "标签颜色"), &palette);
                let colors = [
                    (None, tr(lang, "None", "无标记")),
                    (Some(0xD55757), tr(lang, "Red", "红色")),
                    (Some(0xD69843), tr(lang, "Orange", "橙色")),
                    (Some(0x419765), tr(lang, "Green", "绿色")),
                    (Some(0x517FCB), tr(lang, "Blue", "蓝色")),
                    (Some(0x9663BA), tr(lang, "Purple", "紫色")),
                ];
                let hover_bg = palette.hover;
                let active_bg = palette.active_pill;
                let accent_border = palette.accent_line;
                let accent_ink = palette.accent_ink(palette.popover.blend(palette.active_pill));
                let body = h_flex().flex_wrap().gap(px(SPACE_2)).children(
                    colors
                        .into_iter()
                        .enumerate()
                        .map(|(index, (color, label))| {
                            let rgb_tuple = color
                                .map(pipit_core::RgbColor::from_hex)
                                .map(|c| (c.r, c.g, c.b));
                            let selected = current_color == rgb_tuple;
                            h_flex()
                                .id(("tab-color-option", index))
                                .role(Role::Button)
                                .aria_label(label)
                                .h(palette.style.control_h_sm())
                                .px(px(SPACE_3))
                                .gap(px(SPACE_2))
                                .items_center()
                                .rounded(palette.radius_control())
                                .border_1()
                                .border_color(if selected {
                                    accent_border
                                } else {
                                    palette.border_subtle
                                })
                                .bg(if selected {
                                    active_bg
                                } else {
                                    palette.bg_2
                                })
                                .cursor_pointer()
                                .hover(move |s| {
                                    if selected {
                                        s.bg(active_bg)
                                    } else {
                                        s.bg(hover_bg)
                                    }
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let _ = this.registry.update_metadata(id, |meta| {
                                        meta.tab_color =
                                            color.map(pipit_core::RgbColor::from_hex)
                                    });
                                    this.dismiss_modal(window, cx);
                                }))
                                .child(match color {
                                    Some(hex) => div()
                                        .size(px(12.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(rgb(hex)),
                                    None => div()
                                        .size(px(12.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(palette.border_strong),
                                })
                                .child(
                                    div()
                                        .text_size(palette.font_item())
                                        .font_weight(if selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(fg)
                                        .child(label),
                                )
                                .when(selected, |el| {
                                    el.child(
                                        Icon::new(IconName::Check)
                                            .xsmall()
                                            .flex_shrink_0()
                                            .text_color(accent_ink),
                                    )
                                })
                        }),
                );
                let footer = h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("tab-color-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx)),
                            ),
                    )
                    .into_any_element();
                modal_shell(
                    "tab-color-scroll",
                    px(MODAL_WIDTH_SM_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .into_any_element()
            }

            ActiveModal::MoveHosts { ids } => {
                let groups = self.vault.list_groups().unwrap_or_default();
                let paths = super::home_page::ancestry(&groups);
                let mut ordered_groups: Vec<_> = groups.iter().collect();
                ordered_groups.sort_by_cached_key(|group| {
                    super::home_page::group_path_labels(paths.get(&group.meta.id), &groups)
                });
                let header = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(SPACE_2))
                            .items_center()
                            .child(modal_header_title(
                                tr(lang, "Move Hosts", "移动主机"),
                                &palette,
                            ))
                            .child(status_chip(
                                ids.len().to_string(),
                                StatusChip::Neutral,
                                &palette,
                            )),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Choose a destination. The hosts move immediately.",
                                "选择目标位置后，所选主机将立即移动。",
                            )),
                    );
                let mut destinations = inset_group_card(&palette).child(move_host_destination_row(
                    "move-hosts-root",
                    tr(lang, "Top Level", "顶层（无分组）"),
                    None,
                    0,
                    IconName::FolderOpen,
                    &palette,
                    cx.listener(|this, _, window, cx| this.move_inventory_hosts(None, window, cx)),
                ));
                for group in ordered_groups {
                    let id = group.meta.id;
                    let path = paths.get(&id).cloned().unwrap_or_else(|| vec![id]);
                    let depth = path.len().saturating_sub(1).min(6);
                    let label = if group.name.trim().is_empty() {
                        tr(lang, "Group", "分组").to_owned()
                    } else {
                        group.name.clone()
                    };
                    let parent_path = path
                        .get(..path.len().saturating_sub(1))
                        .filter(|path| !path.is_empty())
                        .map(|path| {
                            super::home_page::group_path_labels(Some(&path.to_vec()), &groups)
                                .join(" / ")
                        });
                    destinations = destinations.child(inset_group_divider(&palette)).child(
                        move_host_destination_row(
                            SharedString::from(format!("move-hosts-{id}")),
                            label,
                            parent_path,
                            depth,
                            IconName::Folder,
                            &palette,
                            cx.listener(move |this, _, window, cx| {
                                this.move_inventory_hosts(Some(id), window, cx)
                            }),
                        ),
                    );
                }
                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(tr(lang, "Destination", "目标分组")),
                    )
                    .child(destinations);
                let footer = h_flex()
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("move-hosts-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx)),
                            ),
                    )
                    .into_any_element();
                modal_shell(
                    "move-hosts-scroll",
                    px(MODAL_WIDTH_MD_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .into_any_element()
            }

            ActiveModal::SyncGroup { members } => self.render_sync_group(members, viewport, cx),

            ActiveModal::HostKeyChallenge {
                challenge,
                resume_editor,
                error,
                ..
            } => self.render_host_key_modal(
                challenge,
                resume_editor.is_some(),
                error.as_deref(),
                viewport,
                cx,
            ),

            ActiveModal::AuthPrompt {
                request,
                secret_input,
                ..
            } => {
                let (heading, submit_label) = match request.kind {
                    AuthPromptKind::Password => (
                        tr(lang, "Enter SSH Password", "输入 SSH 密码"),
                        tr(lang, "Connect", "连接"),
                    ),
                    AuthPromptKind::KeyPassphrase => (
                        tr(lang, "SSH Private Key Passphrase", "输入 SSH 私钥口令"),
                        tr(lang, "Unlock", "解锁"),
                    ),
                    AuthPromptKind::KeyboardInteractive => (
                        tr(lang, "SSH Verification", "SSH 身份验证"),
                        tr(lang, "Verify", "验证"),
                    ),
                };
                let target = format!("{}@{}:{}", request.username, request.host, request.port);
                let header = modal_header_title(heading, &palette);

                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(SPACE_2))
                            .py(px(6.0))
                            .rounded(palette.radius_control())
                            .bg(palette.bg_2)
                            .border_1()
                            .border_color(palette.border_hairline)
                            .id("auth-prompt-target-scroll")
                            .overflow_x_scroll()
                            .whitespace_nowrap()
                            .font_family(ui_mono_font())
                            .text_size(palette.font_caption())
                            .text_color(palette.text_secondary)
                            .child(target),
                    )
                    .child(
                        crate::ui_kit::form_input(secret_input, &palette)
                            .id("auth-prompt-secret")
                            .mask_toggle(),
                    );

                let footer = h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("auth-prompt-cancel")
                            .ghost()
                            .small()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("auth-prompt-submit")
                            .primary()
                            .small()
                            .label(submit_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_auth_prompt(window, cx);
                            })),
                    )
                    .into_any_element();

                modal_shell(
                    "modal-auth-prompt-scroll",
                    px(MODAL_WIDTH_SM_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .into_any_element()
            }

            ActiveModal::MultilinePasteConfirm {
                session_id,
                text,
                line_count,
            } => {
                let sid = *session_id;
                let max_preview_lines = 200usize;
                let preview_lines: Vec<&str> = text.lines().take(max_preview_lines).collect();
                let extra = text.lines().count().saturating_sub(max_preview_lines);
                let mut preview = preview_lines.join("\n");
                if extra > 0 {
                    preview.push_str(&format!(
                        "\n… (+{extra} {})",
                        tr(lang, "more lines", "行未展开")
                    ));
                }
                let payload = text.clone();

                let header = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(palette.radius_badge())
                                    .bg(palette.warning_bg)
                                    .child(
                                        Icon::new(IconName::TriangleAlert)
                                            .xsmall()
                                            .text_color(palette.warning_fg),
                                    ),
                            )
                            .child(modal_header_title(
                                if lang.is_zh() {
                                    format!("确认多行粘贴（共 {line_count} 行）")
                                } else {
                                    format!("Confirm Multi-Line Paste ({line_count} lines)")
                                },
                                &palette,
                            )),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(muted)
                            .child(tr(
                                lang,
                                "Review commands before sending them to the active terminal:",
                                "发送到当前终端前请检查以下多行内容：",
                            )),
                    );

                let body = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .id("multiline-paste-preview-scroll")
                            .w_full()
                            .max_h(px(190.0))
                            .overflow_y_scroll()
                            .overflow_x_scroll()
                            .p(px(SPACE_3))
                            .rounded(palette.radius_control())
                            .bg(palette.canvas)
                            .border_1()
                            .border_color(border)
                            .font_family(ui_mono_font())
                            .text_size(palette.font_caption())
                            .line_height(palette.style.line_height(17.5))
                            .text_color(fg)
                            .child(preview)
                            .smooth_y_scroll("multiline-paste-preview-scroll"),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Sending this pastes every line as typed; nothing is auto-run by Pipit.",
                                "粘贴会按原样发送全部行；Pipit 不会自动执行。",
                            )),
                    );

                let footer = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_1))
                            .child(kbd_cap("ESC", false, &palette))
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(muted)
                                    .child(tr(lang, "cancels", "取消")),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                Button::new("paste-guard-cancel")
                                    .ghost()
                                    .small()
                                    .label(tr(lang, "Cancel", "取消"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dismiss_modal(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("paste-guard-confirm")
                                    .primary()
                                    .small()
                                    .label(tr(lang, "Paste", "确认粘贴"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.dismiss_modal(window, cx);
                                        if let Some(panel) = this.panels.get(&sid) {
                                            panel.update(cx, |p, cx| {
                                                p.paste_text_confirmed(&payload, cx);
                                            });
                                        }
                                    })),
                            ),
                    )
                    .into_any_element();

                modal_shell(
                    "modal-multiline-paste-scroll",
                    px(MODAL_WIDTH_MD_PX),
                    viewport,
                    &palette,
                    header,
                    body,
                    Some(footer),
                )
                .border_color(palette.warning_fg.opacity(0.45))
                .into_any_element()
            }
        };

        let mut scrim = palette.scrim();
        scrim.a *= progress;
        div()
            .id("pipit-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .bg(scrim)
            .when(active, |el| {
                el.occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.dismiss_modal(window, cx);
                        cx.stop_propagation();
                    }),
                )
            })
            .child(
                div()
                    .relative()
                    .top(motion::overlay_offset(progress))
                    .opacity(progress)
                    .occlude()
                    .child(card),
            )
            .when(!active, |el| el.child(motion::exiting_shield()))
            .into_any_element()
    }

    fn render_vault_setup_modal(
        &self,
        password_input: &Entity<InputState>,
        confirm_input: &Entity<InputState>,
        error: &Option<String>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let busy = self.vault_auth_attempt.is_some();

        crate::ui_kit::vault_setup_dialog_shell(
            "modal-vault-setup-scroll",
            viewport,
            lang,
            &palette,
            password_input,
            confirm_input,
            error.as_deref(),
            busy,
            cx.listener(|this, _, window, cx| {
                this.dismiss_modal(window, cx);
            }),
            cx.listener(|this, _, window, cx| {
                this.dismiss_modal(window, cx);
            }),
            cx.listener(|this, _, window, cx| {
                this.submit_vault_password(VaultPasswordEntry::Setup, window, cx);
            }),
            cx,
        )
        .into_any_element()
    }

    fn render_command_palette_modal(
        &self,
        query_input: &Entity<InputState>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let muted = palette.text_muted;
        let hover_bg = palette.hover;
        let active_pill = palette.active_pill;
        let accent_ink = palette.accent_ink(palette.popover.blend(palette.accent_soft));

        let q = query_input.read(cx).value().trim().to_lowercase();
        let commands: Vec<_> = PaletteCommand::ALL
            .into_iter()
            .filter(|(cmd, en, zh, _)| {
                (*cmd != PaletteCommand::ToggleVaultLock || self.workspace_lock_enabled())
                    && (q.is_empty()
                        || en.to_lowercase().contains(&q)
                        || zh.to_lowercase().contains(&q))
            })
            .collect();
        let snippets: Vec<_> = self
            .vault
            .list_snippets()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| {
                q.is_empty()
                    || s.name.to_lowercase().contains(&q)
                    || s.trigger
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(&q))
            })
            .take(30)
            .collect();

        let header = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .h(px(36.0))
                    .gap(px(SPACE_2))
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(22.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(palette.radius_badge())
                                    .bg(palette.accent_soft)
                                    .child(
                                        Icon::new(IconName::Search)
                                            .xsmall()
                                            .text_color(accent_ink),
                                    ),
                            )
                            .child(modal_header_title(
                                tr(lang, "Command Palette", "命令面板"),
                                &palette,
                            )),
                    )
                    .child(kbd_cap(
                        shortcut_label("⌘⇧P", "Ctrl+Shift+P"),
                        false,
                        &palette,
                    )),
            )
            .child(small_input(query_input).cleanable(true));

        let no_commands = commands.is_empty();
        let mut body = v_flex().w_full().min_w_0().gap(px(SPACE_1));
        if commands.is_empty() && snippets.is_empty() {
            let q_input = query_input.clone();
            body = body.child(
                h_flex()
                    .w_full()
                    .px(px(10.0))
                    .py(px(14.0))
                    .justify_between()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(muted)
                            .child(tr(
                                lang,
                                "No matching commands found.",
                                "未找到匹配的命令。",
                            )),
                    )
                    .child(
                        Button::new("pal-clear-query")
                            .outline()
                            .xsmall()
                            .label(tr(lang, "Clear Search", "清空搜索"))
                            .on_click(cx.listener(move |_, _, window, cx| {
                                q_input.update(cx, |s, cx| {
                                    s.set_value(String::new(), window, cx);
                                });
                                let focus = q_input.focus_handle(cx);
                                window.focus(&focus, cx);
                                cx.notify();
                            })),
                    ),
            );
        }
        if !commands.is_empty() {
            body = body.child(
                div().pt(px(SPACE_1)).pb(px(2.0)).child(section_header_rule(
                    tr(lang, "Commands", "命令"),
                    commands.len(),
                    &palette,
                )),
            );
            for (idx, (cmd, en, zh, shortcut)) in commands.into_iter().enumerate() {
                let display_label = tr(lang, en, zh);
                let is_focused = idx == 0;
                body = body.child(
                    h_flex()
                        .id(SharedString::from(format!("pal-cmd-{en}")))
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_2))
                        .py(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .justify_between()
                        .items_center()
                        .cursor_pointer()
                        .bg(if is_focused {
                            active_pill
                        } else {
                            transparent_black()
                        })
                        .hover(move |s| {
                            if is_focused {
                                s.bg(active_pill)
                            } else {
                                s.bg(hover_bg)
                            }
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.dismiss_modal(window, cx);
                            this.execute_palette_command(cmd, window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(palette.font_item())
                                .font_weight(if is_focused {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(fg)
                                .child(display_label),
                        )
                        .when(!shortcut.is_empty(), |el| {
                            el.child(kbd_cap(shortcut, false, &palette))
                        }),
                );
            }
        }

        if !snippets.is_empty() {
            body = body.child(
                div().pt(px(SPACE_2)).pb(px(2.0)).child(section_header_rule(
                    tr(lang, "Snippets", "快捷片段"),
                    snippets.len(),
                    &palette,
                )),
            );
            for (idx, snippet) in snippets.into_iter().enumerate() {
                let id = snippet.meta.id;
                let trigger = snippet.trigger.clone().unwrap_or_default();
                let is_focused = no_commands && idx == 0;
                body = body.child(
                    h_flex()
                        .id(SharedString::from(format!("pal-snippet-{id}")))
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_2))
                        .py(px(SPACE_2))
                        .rounded(palette.radius_control())
                        .justify_between()
                        .items_center()
                        .cursor_pointer()
                        .bg(if is_focused {
                            active_pill
                        } else {
                            transparent_black()
                        })
                        .hover(move |s| {
                            if is_focused {
                                s.bg(active_pill)
                            } else {
                                s.bg(hover_bg)
                            }
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(palette.font_item())
                                .font_weight(if is_focused {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(fg)
                                .child(snippet.name),
                        )
                        .when(!trigger.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(palette.radius_badge())
                                    .bg(palette.bg_4)
                                    .border_1()
                                    .border_color(palette.border_hairline)
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .child(trigger),
                            )
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.dismiss_modal(window, cx);
                            this.show_snippets_library(cx);
                            this.select_snippet(id, window, cx);
                        })),
                );
            }
        }

        let footer = h_flex()
            .w_full()
            .min_w_0()
            .justify_between()
            .items_center()
            .gap(px(SPACE_2))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .child(kbd_cap("↵", false, &palette))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(muted)
                            .child(tr(lang, "Run command", "执行命令")),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_1))
                    .child(kbd_cap("ESC", false, &palette))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(lang, "Close", "关闭")),
                    ),
            )
            .into_any_element();

        modal_shell(
            "modal-command-palette-scroll",
            px(MODAL_WIDTH_LG_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .into_any_element()
    }

    fn render_host_key_modal(
        &self,
        challenge: &HostKeyChallenge,
        test_only: bool,
        error: Option<&str>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let fg = palette.text_primary;
        let mismatch = matches!(challenge, HostKeyChallenge::Mismatch { .. });
        let can_save = !test_only && self.vault.status() == VaultStatus::Unlocked;

        let (
            title,
            accent_fg,
            accent_bg,
            host_addr,
            key_type,
            expected_fp,
            fingerprint,
            trust_label,
        ) = match challenge {
            HostKeyChallenge::Unknown {
                host,
                port,
                key_type,
                fingerprint_sha256,
                ..
            } => (
                if key_type == pipit_desktop::RDP_TLS_KEY_TYPE {
                    tr(
                        lang,
                        "Verify RDP Server Certificate (First Connection)",
                        "验证 RDP 服务器证书（首次连接）",
                    )
                } else {
                    tr(
                        lang,
                        "Verify SSH Host Key (First Connection)",
                        "验证 SSH 主机密钥（首次连接）",
                    )
                },
                palette.accent_ink(palette.popover.blend(palette.accent_soft)),
                palette.accent_soft,
                format!("{host}:{port}"),
                key_type.clone(),
                None,
                fingerprint_sha256.clone(),
                if can_save {
                    tr(lang, "Trust & Save", "信任保存")
                } else {
                    tr(lang, "Trust Once", "本次信任")
                },
            ),
            HostKeyChallenge::Mismatch {
                host,
                port,
                key_type,
                expected_fingerprint,
                received_fingerprint,
                ..
            } => (
                if key_type == pipit_desktop::RDP_TLS_KEY_TYPE {
                    tr(
                        lang,
                        "RDP Server Certificate Changed",
                        "RDP 服务器证书已发生变更",
                    )
                } else {
                    tr(
                        lang,
                        "Remote Host Key Changed",
                        "远程主机密钥已发生变更",
                    )
                },
                palette.danger_fg,
                palette.danger_bg,
                format!("{host}:{port}"),
                key_type.clone(),
                Some(expected_fingerprint.clone()),
                received_fingerprint.clone(),
                if can_save {
                    tr(lang, "Trust & Connect", "信任并连接")
                } else {
                    tr(lang, "Trust Once", "本次信任")
                },
            ),
        };
        let copy_fp = fingerprint.clone();

        let header = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(2.0))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(22.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(palette.radius_badge())
                            .bg(accent_bg)
                            .child(if mismatch {
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(accent_fg)
                            } else {
                                Icon::new(LucideIcon::ShieldCheck)
                                    .xsmall()
                                    .text_color(accent_fg)
                            }),
                    )
                    .child(modal_header_title(title, &palette).flex_1())
                    .child(status_chip(
                        if mismatch {
                            tr(lang, "Changed", "已变更")
                        } else {
                            tr(lang, "Unknown", "未知")
                        },
                        if mismatch {
                            StatusChip::Error
                        } else {
                            StatusChip::Accent
                        },
                        &palette,
                    )),
            )
            .child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Compare the SHA-256 fingerprint before trusting this host.",
                        "在信任此主机前，请核对 SHA-256 指纹。",
                    )),
            );

        let info_row = |label: &str, value: String| {
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(SPACE_3))
                .px(px(SPACE_3))
                .py(px(SPACE_2))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("modal-detail-value-{label}")))
                        .min_w_0()
                        .overflow_x_scroll()
                        .whitespace_nowrap()
                        .font_family(ui_mono_font())
                        .text_size(palette.font_caption())
                        .text_color(fg)
                        .child(value),
                )
        };

        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_2))
            .when(mismatch, |col| {
                col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(SPACE_3))
                        .rounded(palette.radius_control())
                        .bg(accent_bg)
                        .border_1()
                        .border_color(accent_fg.opacity(0.45))
                        .text_size(palette.font_caption())
                        .line_height(palette.style.line_height(17.5))
                        .text_color(fg)
                        .child(tr(
                            lang,
                            "This could indicate a Man-in-the-Middle attack. Verify the key change with your server administrator.",
                            "这可能意味着存在中间人攻击，请与服务器管理员核实密钥变更。",
                        )),
                )
            })
            .when_some(error, |col, error| {
                col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(SPACE_3))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .border_1()
                        .border_color(palette.danger_fg.opacity(0.45))
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(error.to_owned()),
                )
            })
            .child(
                inset_group_card(&palette)
                    .child(info_row(tr(lang, "Host", "主机"), host_addr))
                    .child(inset_group_divider(&palette))
                    .child(info_row(tr(lang, "Algorithm", "算法"), key_type))
                    .when_some(expected_fp, |card, expected| {
                        card.child(inset_group_divider(&palette))
                            .child(info_row(tr(lang, "Expected", "预期指纹"), expected))
                    })
                    .child(inset_group_divider(&palette))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .px(px(SPACE_3))
                            .py(px(SPACE_2))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(palette.font_caption())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_muted)
                                    .child("SHA-256"),
                            )
                            .child(
                                div()
                                    .id("host-key-fingerprint-scroll")
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_x_scroll()
                                    .whitespace_nowrap()
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .child(fingerprint),
                            )
                            .child(
                                Button::new("hk-copy-fp")
                                    .ghost()
                                    .xsmall()
                                    .flex_shrink_0()
                                    .icon(IconName::Copy)
                                    .tooltip(tr(lang, "Copy Fingerprint", "复制指纹"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_fp.clone(),
                                        ));
                                        this.toast_message = Some(
                                            tr(
                                                this.lang(),
                                                "Fingerprint copied",
                                                "已复制指纹",
                                            )
                                            .into(),
                                        );
                                        cx.notify();
                                    })),
                            ),
                    ),
            );

        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("hk-reject")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dismiss_modal(window, cx);
                    })),
            )
            .child(
                Button::new("hk-trust")
                    .primary()
                    .small()
                    .label(trust_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if mismatch {
                            this.trust_changed_host_key(can_save, window, cx);
                            return;
                        }
                        if let Some(ActiveModal::HostKeyChallenge { reply, .. }) =
                            this.active_modal.as_mut()
                            && let Some(tx) = reply.take()
                        {
                            let decision = if can_save {
                                HostKeyDecision::TrustAndSave
                            } else {
                                HostKeyDecision::TrustOnce
                            };
                            let _ = tx.send(decision);
                            this.dismiss_modal(window, cx);
                        }
                    })),
            )
            .into_any_element();

        modal_shell(
            "modal-host-key-scroll",
            px(MODAL_WIDTH_MD_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .border_color(accent_fg.opacity(0.45))
        .into_any_element()
    }

    fn trust_changed_host_key(
        &mut self,
        can_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let Some(ActiveModal::HostKeyChallenge {
            challenge:
                HostKeyChallenge::Mismatch {
                    host,
                    port,
                    key_type,
                    expected_vault_pin,
                    expected_fingerprint,
                    received_fingerprint,
                    public_key_base64,
                },
            ..
        }) = self.active_modal.as_ref()
        else {
            return;
        };
        let (
            host,
            port,
            key_type,
            expected_vault_pin,
            expected_fingerprint,
            received_fingerprint,
            public_key_base64,
        ) = (
            host.clone(),
            *port,
            key_type.clone(),
            *expected_vault_pin,
            expected_fingerprint.clone(),
            received_fingerprint.clone(),
            public_key_base64.clone(),
        );
        let decision = if can_save {
            match self.vault.replace_known_host(
                host,
                port,
                key_type,
                public_key_base64,
                received_fingerprint,
                expected_vault_pin.then_some(expected_fingerprint.as_str()),
            ) {
                Ok(_) => HostKeyDecision::TrustAndSave,
                Err(error) => {
                    let message = match error {
                        pipit_vault::VaultError::KnownHostChanged => tr(
                            lang,
                            "The saved host key changed again. Reconnect to verify the current fingerprint.",
                            "已保存的主机密钥再次发生变化，请重新连接以核对当前指纹。",
                        )
                        .to_owned(),
                        other => format!(
                            "{}: {other}",
                            tr(
                                lang,
                                "Could not update the trusted host key",
                                "无法更新已信任的主机密钥"
                            )
                        ),
                    };
                    if let Some(ActiveModal::HostKeyChallenge {
                        error: modal_error, ..
                    }) = self.active_modal.as_mut()
                    {
                        *modal_error = Some(message);
                    }
                    cx.notify();
                    return;
                }
            }
        } else {
            HostKeyDecision::TrustOnce
        };
        if let Some(ActiveModal::HostKeyChallenge { reply, .. }) = self.active_modal.as_mut()
            && let Some(tx) = reply.take()
        {
            let _ = tx.send(decision);
        }
        self.dismiss_modal(window, cx);
    }

    pub(super) fn submit_group_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, parent_id, group_id) = match &self.active_modal {
            Some(ActiveModal::GroupEditor {
                name_input,
                parent_id,
                group_id,
                ..
            }) => (
                name_input.read(cx).value().trim().to_string(),
                *parent_id,
                *group_id,
            ),
            _ => return,
        };
        if name.is_empty() {
            let lang = self.lang();
            if let Some(ActiveModal::GroupEditor { error, .. }) = self.active_modal.as_mut() {
                *error = Some(tr(lang, "Group name is required", "请输入分组名称").to_string());
            }
            cx.notify();
            return;
        }
        let result = if let Some(id) = group_id {
            self.vault.upsert_group(name, Some(id))
        } else {
            self.vault.create_group_in(name, parent_id)
        };
        match result {
            Ok(_) => {
                if let Some(parent_id) = parent_id {
                    self.home_nav_collapsed_groups.remove(&parent_id);
                }
            }
            Err(error) => {
                if let Some(ActiveModal::GroupEditor { error: field, .. }) =
                    self.active_modal.as_mut()
                {
                    *field = Some(error.to_string());
                }
                cx.notify();
                return;
            }
        }
        self.dismiss_modal(window, cx);
    }

    pub(super) fn submit_auth_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ActiveModal::AuthPrompt {
            secret_input,
            reply,
            ..
        }) = self.active_modal.as_mut()
            && let Some(tx) = reply.take()
        {
            let sec = secret_input.read(cx).value().to_string();
            let _ = tx.send(Some(AuthPromptResponse {
                secret: SecretText::new(sec),
                save_to_vault: false,
            }));
            self.dismiss_modal(window, cx);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn move_host_destination_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    detail: Option<String>,
    depth: usize,
    icon: IconName,
    palette: &UiSemanticPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let hover = palette.hover;
    let accent = palette.accent_ink(palette.card);
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .h(palette.style.row_height(42.0, 34.0))
        .pl(px(10.0 + depth as f32 * 18.0))
        .pr(px(10.0))
        .gap(px(SPACE_2))
        .items_center()
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .border_1()
        .border_color(transparent_black())
        .hover(move |style| style.bg(hover))
        .focus_visible(move |style| style.bg(palette.accent_soft).border_color(accent))
        .child(
            Icon::new(icon)
                .size(px(15.0))
                .flex_shrink_0()
                .text_color(accent),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(palette.font_item())
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(label),
        )
        .when_some(detail, |row, detail| {
            row.child(
                div()
                    .max_w(px(150.0))
                    .flex_shrink_0()
                    .truncate()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(detail),
            )
        })
        .child(
            Icon::new(IconName::ChevronRight)
                .size(px(14.0))
                .flex_shrink_0()
                .text_color(palette.text_muted),
        )
        .on_click(on_click)
        .test_support()
}

pub(super) fn format_font_size_label(size: f32) -> String {
    if (size - size.round()).abs() < 0.05 {
        format!("{:.0}px", size.round())
    } else {
        format!("{size:.1}px")
    }
}

fn status_font_size_options(current: f32) -> Vec<f32> {
    const PRESETS: [f32; 11] = [
        10.0, 11.0, 12.0, 13.0, 13.5, 14.0, 15.0, 16.0, 18.0, 20.0, 24.0,
    ];
    let mut options = PRESETS.to_vec();
    let clamped = current.clamp(
        pipit_core::AppSettings::MIN_FONT_SIZE,
        pipit_core::AppSettings::MAX_FONT_SIZE,
    );
    if options.iter().all(|size| (*size - clamped).abs() >= 0.05) {
        options.push(clamped);
        options.sort_by(|a, b| a.total_cmp(b));
    }
    options
}

#[cfg(all(test, debug_assertions))]
mod context_menu_tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Modifiers, MouseButton, SharedString, TestAppContext,
        VisualTestContext, WindowBounds, WindowOptions, point, px, size,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        HostKeyChallenge, HostKeyDecision, HostProfile, HostsViewMode, ProtocolConfig, SessionId,
        SessionRegistry, SettingsStore, TelnetConfig, VaultRecordMeta,
    };
    use pipit_transport::SftpEntry;
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{ActiveContextMenu, ActiveModal, AppShell};
    use crate::themes::ThemeRegistry;
    use crate::ui_kit::{ConfirmAction, ConfirmTone};

    #[gpui_kit::test]
    fn host_menu_triggers_use_sftp_layout_and_keep_actions_clickable(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|s| {
                s.reduce_motion = true;
                s.vault_security.workspace_lock_enabled = false;
            })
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
        let host_id = host.meta.id;
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(520.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.active_context_menu = Some(ActiveContextMenu::SftpEntry {
                    session_id: SessionId::new(),
                    entry: SftpEntry {
                        name: "fixture.txt".into(),
                        path: "/fixture.txt".into(),
                        is_dir: false,
                        size: 0,
                        permissions: None,
                        mtime: None,
                    },
                    position: point(px(20.), px(20.)),
                });
                window.focus(&shell.focus_handle, cx);
                cx.notify();
            });
            window.render_frame(cx);
        });
        let menu_id = "pipit-context-menu-card";
        let menu_width = visual.debug_bounds(menu_id).unwrap().size.width;
        let item_height = visual.debug_bounds("sftp-ctx-delete").unwrap().size.height;
        visual.update(|window, cx| window.press("escape", cx));

        let more = SharedString::from(format!("host-more-{host_id}"));
        let modifiers = Modifiers::default();
        for mode in [HostsViewMode::CardGrid, HostsViewMode::CompactList] {
            let row_position = visual.update(|window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.settings.hosts_view_mode = mode;
                    cx.notify();
                });
                window.render_frame(cx);
                window.find(more.clone()).bounds().center() - point(px(48.), px(0.))
            });
            visual.simulate_mouse_down(row_position, MouseButton::Right, modifiers);
            visual.simulate_mouse_up(row_position, MouseButton::Right, modifiers);
            visual.update(|window, cx| window.render_frame(cx));
            let menu = visual.debug_bounds(menu_id).unwrap();
            assert_eq!(menu.size.width, menu_width);
            let delete = visual.debug_bounds("ctx-host-del").unwrap();
            assert_eq!(delete.size.height, item_height);
            visual.update(|window, cx| window.press("escape", cx));
            assert!(visual.debug_bounds(menu_id).is_none());

            visual.update(|window, cx| window.click(more.clone(), cx));
            assert_eq!(visual.debug_bounds(menu_id).unwrap().size, menu.size);
            let delete_position = visual.debug_bounds("ctx-host-del").unwrap().center();
            visual.simulate_click(delete_position, modifiers);
            visual.update(|window, cx| {
                assert!(matches!(
                    shell.read(cx).active_modal,
                    Some(ActiveModal::ConfirmDeleteHost { host_id: id, .. }) if id == host_id
                ));
                window.press("escape", cx);
            });
        }
    }

    #[gpui_kit::test]
    fn themed_confirmation_prompt_handles_click_enter_and_escape(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings.update(|s| s.reduce_motion = true).unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(520.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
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
        let mut visual = VisualTestContext::from_window(handle, cx);
        let request = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                let receiver = shell.update(cx, |shell, cx| {
                    shell.request_confirmation(
                        ConfirmAction::new(
                            "Delete fixture?",
                            "Delete",
                            ConfirmTone::Danger,
                        )
                        .message("This action cannot be undone."),
                        cx,
                    )
                });
                window.render_frame(cx);
                receiver
            })
        };

        let answer = request(&mut visual);
        visual.update(|window, cx| {
            assert!(window.try_find("confirm-prompt-close-without-asking").is_none());
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::ConfirmPrompt { .. })
            ));
        });
        visual.update(|window, cx| window.click("confirm-prompt-accept", cx));
        assert_eq!(runtime.block_on(answer).unwrap(), true);
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).active_modal.is_none());
        });

        let answer = request(&mut visual);
        visual.update(|window, cx| window.press("enter", cx));
        assert_eq!(runtime.block_on(answer).unwrap(), true);

        let answer = request(&mut visual);
        visual.update(|window, cx| window.press("escape", cx));
        assert_eq!(runtime.block_on(answer).unwrap(), false);

        visual.update(|_, cx| {
            shell.update(cx, |shell, _| {
                shell.active_modal = Some(ActiveModal::Diagnostics("keep".into()));
            });
        });
        let answer = visual.update(|_, cx| {
            shell.update(cx, |shell, cx| {
                shell.request_confirmation(
                    ConfirmAction::new("Replace?", "Replace", ConfirmTone::Primary),
                    cx,
                )
            })
        });
        assert_eq!(runtime.block_on(answer).unwrap(), false);
        visual.update(|_, cx| {
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::Diagnostics(_))
            ));
        });
    }

    #[gpui_kit::test]
    fn changed_host_key_trust_connects_without_opening_settings(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings
            .update(|s| {
                s.reduce_motion = true;
                s.vault_security.workspace_lock_enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        vault
            .upsert_known_host("127.0.0.1", 22, "ssh-ed25519", "AAAAOLD==", "SHA256:old")
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(520.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        Arc::clone(&vault),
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
        let (reply_tx, mut reply_rx) = tokio::sync::oneshot::channel();
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.active_modal = Some(ActiveModal::HostKeyChallenge {
                    source: super::super::ssh_sessions::PromptSource::Live {
                        session: SessionId::new(),
                        attempt: Uuid::new_v4(),
                        interactive: true,
                    },
                    challenge: HostKeyChallenge::Mismatch {
                        host: "127.0.0.1".into(),
                        port: 22,
                        key_type: "ssh-ed25519".into(),
                        expected_vault_pin: true,
                        expected_fingerprint: "SHA256:old".into(),
                        received_fingerprint: "SHA256:new".into(),
                        public_key_base64: "AAAANEW==".into(),
                    },
                    reply: Some(reply_tx),
                    resume_editor: None,
                    error: None,
                });
                window.focus(&shell.focus_handle, cx);
                cx.notify();
            });
            window.render_frame(cx);
        });
        visual.update(|window, cx| window.click("hk-trust", cx));
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).active_modal.is_none());
            assert!(shell.read(cx).settings_tab.is_none());
        });
        assert_eq!(
            runtime.block_on(&mut reply_rx).unwrap(),
            HostKeyDecision::TrustAndSave
        );
        let stored = vault.find_known_host("127.0.0.1", 22).unwrap().unwrap();
        assert_eq!(stored.public_key_base64, "AAAANEW==");
        assert_eq!(stored.fingerprint_sha256, "SHA256:new");
    }

    #[gpui_kit::test]
    fn status_bar_theme_and_font_size_menus_apply_directly_and_hide_recording(
        cx: &mut TestAppContext,
    ) {
        assert_eq!(super::format_font_size_label(14.0), "14px");
        assert_eq!(super::format_font_size_label(13.5), "13.5px");
        let opts = super::status_font_size_options(17.5);
        assert!(opts.contains(&17.5));
        assert!(opts.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(super::status_font_size_options(13.5).len(), 11);

        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        settings_store
            .update(|s| {
                s.reduce_motion = true;
                s.vault_security.workspace_lock_enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1200.), px(520.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault,
                        settings_store.clone(),
                        themes.clone(),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let anchor = Bounds::new(point(px(900.0), px(496.0)), size(px(72.0), px(20.0)));
        visual.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.status_bar_anchors.theme.set(Some(anchor));
                shell.open_theme_menu(window, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("status-rec-indicator").is_none());
        });
        let menu_card = visual
            .debug_bounds("pipit-context-menu-card")
            .expect("context menu card missing");
        assert!(
            (menu_card.size.width - px(116.0)).abs() <= px(0.5),
            "theme menu width should use compact minimum: {menu_card:?} vs {anchor:?}"
        );
        assert!(
            (menu_card.right() - anchor.right()).abs() <= px(0.5),
            "theme menu right edge should align with trigger: {menu_card:?} vs {anchor:?}"
        );
        assert!(
            menu_card.bottom() <= anchor.origin.y
                && (anchor.origin.y - menu_card.bottom() - px(6.0)).abs() <= px(1.0),
            "menu bottom should sit directly above trigger: {menu_card:?} vs {anchor:?}"
        );
        let abyss_pos = visual
            .debug_bounds("ctx-theme-abyss")
            .expect("ctx-theme-abyss missing")
            .center();
        assert!(visual.debug_bounds("ctx-theme-cloud").is_some());
        visual.simulate_click(abyss_pos, Modifiers::default());
        let font_anchor = Bounds::new(point(px(980.0), px(496.0)), size(px(58.0), px(20.0)));
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).active_context_menu.is_none());
            assert!(shell.read(cx).settings_tab.is_none());
            assert_eq!(settings_store.snapshot().dark_theme_id, "abyss");
            assert_eq!(
                settings_store.snapshot().appearance_mode,
                pipit_core::AppearanceMode::Dark
            );
            assert_eq!(themes.read().active().id, "abyss");

            shell.update(cx, |shell, cx| {
                shell.status_bar_anchors.font_size.set(Some(font_anchor));
                shell.open_font_size_menu(window, cx);
            });
            window.render_frame(cx);
        });
        let font_card = visual
            .debug_bounds("pipit-context-menu-card")
            .expect("font menu card missing");
        assert!(
            (font_card.size.width - px(80.0)).abs() <= px(0.5),
            "font menu width should use compact minimum: {font_card:?} vs {font_anchor:?}"
        );
        assert!(
            (font_card.right() - font_anchor.right()).abs() <= px(0.5),
            "font menu right edge should align with trigger: {font_card:?} vs {font_anchor:?}"
        );
        assert!(
            font_card.bottom() <= font_anchor.origin.y
                && (font_anchor.origin.y - font_card.bottom() - px(6.0)).abs() <= px(1.0),
            "font menu bottom should sit directly above trigger: {font_card:?} vs {font_anchor:?}"
        );
        // Preset index 7 is 16px (includes default 13.5px).
        let size_pos = visual
            .debug_bounds("ctx-font-size-7")
            .expect("ctx-font-size-7 missing")
            .center();
        visual.simulate_click(size_pos, Modifiers::default());
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(shell.read(cx).active_context_menu.is_none());
            assert!(shell.read(cx).settings_tab.is_none());
            assert_eq!(settings_store.snapshot().font_size, 16.0);
        });
    }
}
