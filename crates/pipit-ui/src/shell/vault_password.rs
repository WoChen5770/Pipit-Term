use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::{App, Context, Entity, Focusable, Window};
use pipit_core::{SecretText, SessionId, VaultStatus};
use pipit_vault::{VaultError, VaultResult, VaultUnlockAttempt};

use crate::i18n::tr;
use crate::ui_kit::reset_secret_input as reset_password_input;

use super::{ActiveModal, ActiveWorkspaceView, AppShell, ShellAsyncMessage, VaultAuthOutcome};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VaultPasswordEntry {
    Workspace,
    Setup,
}

impl AppShell {
    pub(super) fn session_is_locked(&self, id: SessionId) -> bool {
        self.workspace_ui_locked()
            && self
                .registry
                .get(id)
                .is_some_and(|session| session.metadata().destination.is_some())
    }

    fn workspace_vault_gate_visible(&self) -> bool {
        self.workspace_ui_locked()
            && !matches!(
                self.active_view,
                ActiveWorkspaceView::Session(id) if self.is_local_terminal_session(id)
            )
    }

    pub(crate) fn leave_workspace_password_entry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .vault_auth_attempt
            .is_some_and(|(_, entry)| entry == VaultPasswordEntry::Workspace)
        {
            self.cancel_vault_password_attempt();
        }
        reset_password_input(
            &self.home_vault_password_input,
            tr(self.lang(), "Enter Master Password", "输入主密码"),
            window,
            cx,
        );
        self.home_vault_error = None;
    }

    pub(crate) fn clear_vault_password_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        reset_password_input(
            &self.home_vault_password_input,
            tr(lang, "Enter Master Password", "输入主密码"),
            window,
            cx,
        );
        for modal in [&self.active_modal, &self.closing_modal]
            .into_iter()
            .flatten()
        {
            match modal {
                ActiveModal::VaultSetup {
                    password_input,
                    confirm_input,
                    ..
                } => {
                    reset_password_input(
                        password_input,
                        crate::ui_kit::vault_setup_password_placeholder(lang),
                        window,
                        cx,
                    );
                    reset_password_input(
                        confirm_input,
                        crate::ui_kit::vault_setup_confirm_placeholder(lang),
                        window,
                        cx,
                    );
                }
                _ => {}
            }
        }
    }

    pub(crate) fn cancel_vault_password_attempt(&mut self) {
        if let Some((attempt, _)) = self.vault_auth_attempt.take() {
            self.vault.cancel_unlock_attempt(attempt);
        }
    }

    pub(crate) fn vault_password_is_composing(&self, entry: VaultPasswordEntry, cx: &App) -> bool {
        match (entry, &self.active_modal) {
            (VaultPasswordEntry::Workspace, _) => {
                self.home_vault_password_input.read(cx).is_composing()
            }
            (
                VaultPasswordEntry::Setup,
                Some(ActiveModal::VaultSetup {
                    password_input,
                    confirm_input,
                    ..
                }),
            ) => password_input.read(cx).is_composing() || confirm_input.read(cx).is_composing(),
            _ => false,
        }
    }

    pub(crate) fn submit_vault_password(
        &mut self,
        entry: VaultPasswordEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault_auth_attempt.is_some() || self.vault_password_is_composing(entry, cx) {
            return;
        }
        let (password, confirm) = match (entry, &self.active_modal) {
            (VaultPasswordEntry::Workspace, None) if self.workspace_vault_gate_visible() => (
                SecretText::new(self.home_vault_password_input.read(cx).value().to_string()),
                None,
            ),
            (
                VaultPasswordEntry::Setup,
                Some(ActiveModal::VaultSetup {
                    password_input,
                    confirm_input,
                    ..
                }),
            ) => (
                SecretText::new(password_input.read(cx).value().to_string()),
                Some(SecretText::new(confirm_input.read(cx).value().to_string())),
            ),
            _ => return,
        };
        let lang = self.lang();
        let validation = if password.is_empty() {
            Some((
                false,
                tr(lang, "Enter your master password.", "请输入主密码。"),
            ))
        } else if entry == VaultPasswordEntry::Setup
            && password.expose().chars().count() < pipit_vault::MIN_MASTER_PASSWORD_CHARS
        {
            Some((
                false,
                tr(
                    lang,
                    "Master password must be at least 6 characters.",
                    "主密码长度至少为 6 个字符。",
                ),
            ))
        } else if confirm.as_ref().is_some_and(|value| value != &password) {
            Some((
                true,
                tr(lang, "Passwords do not match.", "两次输入的密码不一致。"),
            ))
        } else {
            None
        };
        drop(confirm);
        if let Some((confirm_mismatch, error)) = validation {
            if confirm_mismatch {
                if let Some(ActiveModal::VaultSetup { confirm_input, .. }) = &self.active_modal {
                    reset_password_input(
                        confirm_input,
                        crate::ui_kit::vault_setup_confirm_placeholder(lang),
                        window,
                        cx,
                    );
                }
            }
            self.set_vault_password_error(entry, Some(error.to_owned()), window, cx);
            if confirm_mismatch {
                if let Some(ActiveModal::VaultSetup { confirm_input, .. }) = &self.active_modal {
                    window.focus(&confirm_input.focus_handle(cx), cx);
                }
            }
            return;
        }
        self.clear_vault_password_inputs(window, cx);
        self.set_vault_password_error(entry, None, window, cx);
        let attempt = self.vault.begin_unlock_attempt();
        self.vault_auth_attempt = Some((attempt, entry));
        let vault = Arc::clone(&self.vault);
        let tx = self.async_tx.clone();
        let ui_only = self.vault.status() == VaultStatus::Unlocked;
        self.tokio_handle.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                if entry == VaultPasswordEntry::Setup {
                    vault
                        .prepare_initialize(attempt, password.expose())
                        .map(VaultAuthOutcome::Prepared)
                } else if ui_only {
                    vault
                        .verify_master_password(attempt, password.expose())
                        .map(|()| VaultAuthOutcome::UiUnlockVerified)
                } else {
                    vault
                        .prepare_unlock_with_password(attempt, password.expose())
                        .map(VaultAuthOutcome::Prepared)
                }
            })
            .await
            .unwrap_or_else(|_| {
                Err(VaultError::Crypto(
                    tr(
                        lang,
                        "Password verification could not complete.",
                        "密码验证未能完成。",
                    )
                    .to_owned(),
                ))
            });
            let _ = tx
                .send(ShellAsyncMessage::VaultPasswordChecked {
                    attempt,
                    entry,
                    result,
                })
                .await;
        });
        cx.notify();
    }

    pub(crate) fn submit_biometric_unlock(
        &mut self,
        entry: VaultPasswordEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault_auth_attempt.is_some() || !self.vault.has_biometric_unlock() {
            return;
        }
        self.clear_vault_password_inputs(window, cx);
        let attempt = self.vault.begin_unlock_attempt();
        self.vault_auth_attempt = Some((attempt, entry));
        let vault = Arc::clone(&self.vault);
        let tx = self.async_tx.clone();
        let ui_only = self.vault.status() == VaultStatus::Unlocked;
        self.tokio_handle.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                if ui_only {
                    vault
                        .verify_biometric_unlock(attempt)
                        .map(|()| VaultAuthOutcome::UiUnlockVerified)
                } else {
                    vault
                        .prepare_unlock_with_biometric(attempt)
                        .map(VaultAuthOutcome::Prepared)
                }
            })
            .await
            .unwrap_or(Err(VaultError::BiometricUnavailable));
            let _ = tx
                .send(ShellAsyncMessage::VaultPasswordChecked {
                    attempt,
                    entry,
                    result,
                })
                .await;
        });
        cx.notify();
    }

    pub(crate) fn finish_vault_password(
        &mut self,
        attempt: VaultUnlockAttempt,
        entry: VaultPasswordEntry,
        result: VaultResult<VaultAuthOutcome>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault_auth_attempt != Some((attempt, entry)) {
            return;
        }
        let entry_still_open = match (entry, &self.active_modal) {
            (VaultPasswordEntry::Workspace, None) => self.workspace_vault_gate_visible(),
            (VaultPasswordEntry::Setup, Some(ActiveModal::VaultSetup { .. })) => true,
            _ => false,
        };
        if !entry_still_open {
            self.cancel_vault_password_attempt();
            self.clear_vault_password_inputs(window, cx);
            cx.notify();
            return;
        }
        self.vault_auth_attempt = None;
        self.clear_vault_password_inputs(window, cx);
        let completion = result.and_then(|outcome| match outcome {
            VaultAuthOutcome::UiUnlockVerified => {
                if self.vault.status() == VaultStatus::Unlocked && self.workspace_ui_locked() {
                    Ok(())
                } else {
                    Err(VaultError::Canceled)
                }
            }
            VaultAuthOutcome::Prepared(prepared) => self.vault.complete_unlock(prepared),
        });
        match completion {
            Ok(()) => {
                self.vault_lock_screen = false;
                self.home_vault_error = None;
                self.vault.touch_activity();
                if !self.workspace_lock_enabled() {
                    let _ = self.vault.enable_device_auto_unlock();
                }
                self.set_terminal_snippet_access(true, cx);
                super::editor_window::EditorWindowManager::set_locked(false, cx);
                self.refresh_history_sessions(cx);
                if entry != VaultPasswordEntry::Workspace {
                    self.dismiss_modal(window, cx);
                } else {
                    self.restore_workspace_focus(window, cx);
                }
                self.present_external_link(window, cx);
            }
            Err(VaultError::Canceled) => {
                self.set_vault_password_error(entry, None, window, cx);
            }
            Err(error) => {
                let message = if matches!(error, VaultError::BiometricUnavailable) {
                    tr(self.lang(), "Biometric verification failed or was canceled. Enter your master password.", "生物识别验证失败或已取消，请输入主密码。").to_owned()
                } else if matches!(error, VaultError::InvalidPassword) {
                    tr(
                        self.lang(),
                        "Incorrect master password. Try again.",
                        "主密码错误，请重新输入。",
                    )
                    .to_owned()
                } else {
                    tr(
                        self.lang(),
                        "Could not verify the master password. Please try again.",
                        "无法验证主密码，请重试。",
                    )
                    .to_owned()
                };
                self.set_vault_password_error(entry, Some(message), window, cx);
            }
        }
        cx.notify();
    }

    fn set_vault_password_error(
        &mut self,
        entry: VaultPasswordEntry,
        message: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = match (entry, self.active_modal.as_mut()) {
            (VaultPasswordEntry::Workspace, _) => {
                self.home_vault_error = message;
                Some(&self.home_vault_password_input)
            }
            (
                VaultPasswordEntry::Setup,
                Some(ActiveModal::VaultSetup {
                    password_input,
                    error,
                    ..
                }),
            ) => {
                *error = message;
                Some(password_input as &Entity<InputState>)
            }
            _ => None,
        };
        if let Some(input) = input {
            window.focus(&input.focus_handle(cx), cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::component::input::Input;
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, EntityInputHandler, Render, SharedString, TestAppContext, WindowOptions, div,
    };
    use parking_lot::RwLock;
    use pipit_core::{
        HostProfile, NoteRecord, ProtocolConfig, SessionRegistry, SettingsStore,
        SnippetExecutionMode, SnippetRecord, TelnetConfig, VaultRecordMeta,
    };
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::*;
    use crate::settings_window::SettingsSection;
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn hosts_snippets_and_notes_share_the_vault_gate(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let password = "fixture master password";
        vault.initialize(password).unwrap();
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Fixture host".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Telnet(TelnetConfig::new("127.0.0.1", 23)),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Fixture note".into(),
                    folder_id: None,
                    tags: Vec::new(),
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("Private note body"),
                },
                None,
            )
            .unwrap();
        vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Fixture snippet".into(),
                group: None,
                tags: Vec::new(),
                body: "echo fixture".into(),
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
        vault.lock();

        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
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
        let note_row: SharedString = format!("edit-saved-note-{}", note.meta.id).into();
        let host_card: SharedString = format!("home-card-{}", host.meta.id).into();
        for (entry, content) in [
            ("rail-snippets", "snippet-copy".into()),
            ("rail-notes", note_row),
            ("tab-pinned-home", host_card.clone()),
        ] {
            cx.update_window(handle, |_, window, cx| {
                // The library can also be opened while a session owns the workspace.
                shell.update(cx, |shell, _| {
                    shell.active_view = ActiveWorkspaceView::Session(SessionId(Uuid::new_v4()));
                });
                window.render_frame(cx);
                window.click(entry, cx);
                window.render_frame(cx);
                assert!(window.find("home-vault-form").visible());
                assert!(window.try_find("hosts-hub-navigation").is_none());
                assert!(window.try_find(content.clone()).is_none());
            })
            .unwrap();

            let cold_locked = vault.status() == VaultStatus::Locked;
            for (attempt, expected_status) in [
                (
                    "incorrect password",
                    if cold_locked {
                        VaultStatus::Locked
                    } else {
                        VaultStatus::Unlocked
                    },
                ),
                (password, VaultStatus::Unlocked),
            ] {
                cx.update_window(handle, |_, window, cx| {
                    let input = shell.read(cx).home_vault_password_input.clone();
                    window.focus(&input.focus_handle(cx), cx);
                    window.render_frame(cx);
                    window.input(attempt, cx);
                    window.click("home-unlock-submit", cx);
                    assert!(shell.read(cx).vault_auth_attempt.is_some());
                })
                .unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    cx.run_until_parked();
                    if cx.update(|cx| shell.read(cx).vault_auth_attempt.is_none()) {
                        break;
                    }
                    assert!(Instant::now() < deadline, "password check did not complete");
                    runtime.block_on(async {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    });
                }
                assert_eq!(vault.status(), expected_status);
            }
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("home-vault-form").is_none());
                assert!(window.find("hosts-hub-navigation").visible());
                if entry == "tab-pinned-home" {
                    assert!(window.find(host_card.clone()).visible());
                } else {
                    window.click(entry, cx);
                    window.render_frame(cx);
                    assert!(window.find(content.clone()).visible());
                }
                window.click("rail-vault", cx);
                window.render_frame(cx);
                assert!(window.try_find("hosts-hub-navigation").is_none());
                assert_eq!(vault.status(), VaultStatus::Unlocked);
                assert!(shell.read(cx).vault_lock_screen);
                assert!(shell.read(cx).active_modal.is_none());
                window.click("rail-vault", cx);
                window.render_frame(cx);
                let input = shell.read(cx).home_vault_password_input.clone();
                assert!(input.focus_handle(cx).is_focused(window));
                assert!(shell.read(cx).active_modal.is_none());
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(vault.status(), VaultStatus::Unlocked);
                assert!(window.find("home-vault-form").visible());
                assert!(window.try_find("hosts-hub-navigation").is_none());
                assert!(window.try_find(content.clone()).is_none());
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn ui_lock_keeps_local_terminals_and_mcp_panel_available(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.mcp.enabled = false;
                settings.default_shell = if cfg!(windows) {
                    std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
                } else {
                    "/bin/sh".into()
                };
            })
            .unwrap();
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
        cx.update(|cx| crate::shell::WorkspaceServices::lock_ui(cx));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(vault.status(), VaultStatus::Unlocked);
            assert!(shell.read(cx).vault_lock_screen);
            assert!(window.find("home-vault-form").visible());

            for blocked in ["rail-settings", "rail-notes", "rail-snippets", "rail-files"] {
                window.click(blocked, cx);
                window.render_frame(cx);
                assert!(window.find("home-vault-form").visible());
                assert!(window.try_find("top-tab-settings").is_none());
                assert!(shell.read(cx).settings_tab.is_none());
                assert!(!shell.read(cx).notes.library);
                assert!(!shell.read(cx).snippets.library);
                assert!(!shell.read(cx).file_workspace_visible());
            }

            window.click("titlebar-command-jobs", cx);
            window.render_frame(cx);
            assert!(window.find("mcp-panel-open-settings").visible());

            window.click("rail-new-tab", cx);
            window.render_frame(cx);
            let sessions = shell.read(cx).registry.list();
            assert_eq!(sessions.len(), 1);
            let local_id = sessions[0].id;
            assert!(sessions[0].destination.is_none());
            assert!(shell.read(cx).is_local_terminal_session(local_id));
            assert!(window.try_find("home-vault-form").is_none());
            assert!(window.find("mcp-panel-open-settings").visible());

            window.click("tab-pinned-home", cx);
            window.render_frame(cx);
            assert!(window.find("home-vault-form").visible());
            assert!(window.find("mcp-panel-open-settings").visible());
            assert!(
                window
                    .try_find(SharedString::from(format!("top-tab-{local_id}")))
                    .is_some()
            );

            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn sidebar_lock_entry_hides_the_workspace_without_locking_the_vault(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture master password").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.mcp.enabled = false;
                settings.language = pipit_core::AppLanguage::En;
            })
            .unwrap();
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
                shell.open_settings_tab(SettingsSection::VaultSecurity, window, cx)
            });
            window.render_frame(cx);
            assert!(window.try_find("sec-lock-now").is_none());
            assert!(window.find("rail-vault").visible());
            window.click("rail-vault", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(vault.status(), VaultStatus::Unlocked);
            assert!(shell.read(cx).vault_lock_screen);
            assert!(window.find("home-vault-form").visible());
            assert!(window.try_find("sec-lock-now").is_none());
            window.remove_window();
        })
        .unwrap();
    }

    struct PasswordFixture {
        input: Entity<InputState>,
    }

    impl Render for PasswordFixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(Input::new(&self.input).id("password").mask_toggle())
        }
    }

    #[gpui_kit::test]
    fn password_reset_discards_visible_text_ime_and_undo(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, fixture) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| PasswordFixture {
                    input: cx.new(|cx| InputState::new(window, cx).masked(true)),
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            let input = fixture.read(cx).input.clone();
            window.render_frame(cx);
            window.click("password", cx);
            window.input("old master password", cx);
            input.update(cx, |state, cx| {
                state.set_masked(false, window, cx);
                state.replace_and_mark_text_in_range(None, "旧密码", None, window, cx);
                assert!(state.is_composing());
                assert!(!state.presentation().is_masked());
            });

            reset_password_input(&input, "Enter Master Password", window, cx);
            window.focus(&input.focus_handle(cx), cx);
            window.render_frame(cx);
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-z"
                } else {
                    "ctrl-z"
                },
                cx,
            );
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-shift-z"
                } else {
                    "ctrl-y"
                },
                cx,
            );
            assert!(input.read(cx).value().is_empty());
            assert!(input.read(cx).presentation().is_masked());
            assert!(!input.read(cx).is_composing());

            // A newly typed password can still be submitted after resetting the field.
            window.input("new master password", cx);
            assert_eq!(input.read(cx).value(), "new master password");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn fresh_install_defaults_to_abyss_theme_and_collapsed_sidebar(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings.clone(),
                        themes.clone(),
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
            assert_eq!(settings.snapshot().dark_theme_id, "abyss");
            assert_eq!(themes.read().active().id, "abyss");
            assert_eq!(
                shell.read(cx).sidebar_mode,
                pipit_core::SidebarMode::IconRail
            );
            assert!(window.find("rail-expand-sidebar").visible());
            assert!(window.try_find("rail-collapse-sidebar").is_none());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn embedded_cloud_sync_and_workspace_security_share_vault_setup_modal(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|s| {
                s.reduce_motion = true;
                s.mcp.enabled = false;
                let mut dest = pipit_core::cloud::CloudDestination::for_provider(
                    pipit_core::cloud::CloudProvider::WebDav,
                );
                dest.endpoint = "https://dav.example.com/pipit".into();
                s.cloud_destinations.push(dest);
            })
            .unwrap();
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
                        settings.clone(),
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });

        // 1. Opening Cloud Sync while uninitialized triggers AppShell's shared VaultSetup modal.
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.open_settings_tab(SettingsSection::Cloud, window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(matches!(
                shell.read(cx).active_modal,
                Some(ActiveModal::VaultSetup { .. })
            ));
            assert!(window.find("vault-setup-why").visible());
            assert!(window.find("vault-setup-password").visible());
            assert!(window.find("vault-setup-confirm").visible());

            // 2. Canceling the modal keeps every Cloud Sync control unclickable.
            window.click("vault-setup-cancel", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).active_modal.is_none());

            let settings_tab = shell.read(cx).settings_tab.clone().unwrap();
            assert!(settings.snapshot().cloud_sync_scope.hosts);
            assert!(settings.snapshot().cloud_destinations[0].enabled);
            window.click("cloud-scope-hosts", cx);
            window.click(("cloud-provider", 0usize), cx);
            window.click(("cloud-edit", 0usize), cx);
            window.click(("cloud-enable-toggle", 0usize), cx);
            window.render_frame(cx);
            assert!(settings.snapshot().cloud_sync_scope.hosts);
            assert!(settings.snapshot().cloud_destinations[0].enabled);
            assert!(!settings_tab.read(cx).has_open_cloud_editor());

            // 3. Workspace Security places Master Password at the top even before setup.
            window.click("pref-nav-vault", cx);
            window.render_frame(cx);
            let master_pw_top = window.find("pref-item-ChangeMasterPassword").bounds().top();
            let lock_switch_top = window.find("sec-workspace-lock-enabled").bounds().top();
            assert!(master_pw_top < lock_switch_top);
            assert!(window.find("sec-setup-master-pw").visible());
            assert!(window.try_find("sec-toggle-pw-form").is_none());

            // 4. Setting Master Password from Workspace Security opens the same shared modal.
            window.click("sec-setup-master-pw", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let (pw_input, confirm_input) = match &shell.read(cx).active_modal {
                Some(ActiveModal::VaultSetup {
                    password_input,
                    confirm_input,
                    ..
                }) => (password_input.clone(), confirm_input.clone()),
                _ => panic!("expected shared VaultSetup modal to open"),
            };
            pw_input.update(cx, |state, cx| {
                state.set_value("fixture master password", window, cx)
            });
            confirm_input.update(cx, |state, cx| {
                state.set_value("fixture master password", window, cx)
            });
            window.click("vault-setup-submit", cx);
        })
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if vault.status() == VaultStatus::Unlocked
                && cx.update(|cx| shell.read(cx).active_modal.is_none())
            {
                break;
            }
            assert!(Instant::now() < deadline, "vault setup did not complete");
            runtime.block_on(async {
                tokio::time::sleep(Duration::from_millis(10)).await;
            });
        }

        // 5. After setup, Workspace Security switches to Change Password (still at top) and Cloud Sync unlocks.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let master_pw_top = window.find("pref-item-ChangeMasterPassword").bounds().top();
            let lock_switch_top = window.find("sec-workspace-lock-enabled").bounds().top();
            assert!(master_pw_top < lock_switch_top);
            assert!(window.find("sec-toggle-pw-form").visible());
            assert!(window.try_find("sec-setup-master-pw").is_none());

            window.click("pref-nav-cloud", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).active_modal.is_none());
            window.click("cloud-scope-hosts", cx);
            window.render_frame(cx);
            assert!(!settings.snapshot().cloud_sync_scope.hosts);
            window.click(("cloud-provider", 0usize), cx);
            window.render_frame(cx);
            let settings_tab = shell.read(cx).settings_tab.clone().unwrap();
            assert!(settings_tab.read(cx).has_open_cloud_editor());
            window.remove_window();
        })
        .unwrap();
    }
}
