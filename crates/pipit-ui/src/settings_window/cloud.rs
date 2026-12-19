use std::sync::Arc;

use chrono::{Local, TimeZone};
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::cloud::{CloudDestination, CloudProvider};
use pipit_core::{ResolvedLanguage, SecretText, SyncStatus, VaultRecordKind, VaultStatus};
use pipit_sync::{CloudCredentials, Decisions, Resolution, SyncReport, cloud_remote};
use uuid::Uuid;

use super::icons::SettingsIcon;
use super::panes::section_header;
use super::search::SettingItem;
use super::{BannerTone, SettingsWindow, settings_input};
use crate::actions::ui_mono_font;
use crate::cloud_sync::{
    CloudOperation as Operation, CloudOperationKind as OperationKind, CloudSyncRuntime,
    build_cloud_engine, localize_cloud_sync_error, run_cloud_operation,
};
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, StatusChip, inset_group_card, inset_group_divider,
    modal_header_title, modal_shell, reset_secret_input, segmented_option,
    segmented_option_with_state, segmented_shell, setting_group_title, small_switch, status_chip,
    truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

#[derive(Default)]
pub(super) struct CloudPreferences {
    editor: Option<Editor>,
    review: Option<SyncReport>,
    choices: Decisions,
    running: Option<Uuid>,
    testing: bool,
    migrating_legacy_webdav: bool,
}

#[cfg(test)]
mod tests {
    use super::{CloudDestination, CloudProvider, SettingsWindow};
    use crate::{SettingsSection, ThemeRegistry};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::SettingsStore;
    use pipit_vault::VaultService;
    use std::prelude::rust_2024::test;
    use std::sync::Arc;

    #[gpui_kit::test]
    fn all_six_providers_open_save_and_reopen_their_configuration(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault
            .initialize("disposable provider acceptance fixture")
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::Cloud,
                        Arc::clone(&store),
                        Arc::clone(&vault),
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
            for provider in CloudProvider::ALL {
                settings.update(cx, |this, cx| {
                    let mut config = CloudDestination::for_provider(provider);
                    config.endpoint = if provider == CloudProvider::Gist {
                        "https://gist.github.com/example-id.git".into()
                    } else if provider.is_git() {
                        "https://git.example.com/user/vault.git".into()
                    } else {
                        "https://cloud.example.com/pipit".into()
                    };
                    config.username = "fixture".into();
                    config.bucket = "fixture-bucket".into();
                    this.edit_cloud(config, None, false, window, cx);
                    let editor = this.cloud.editor.as_ref().unwrap();
                    editor
                        .token
                        .update(cx, |state, cx| state.set_value("fixturetoken", window, cx));
                    editor
                        .s3_secret
                        .update(cx, |state, cx| state.set_value("fixturesecret", window, cx));
                    editor.passphrase.update(cx, |state, cx| {
                        state.set_value("fixture sync passphrase", window, cx)
                    });
                    this.save_cloud_config(window, cx);
                    assert!(
                        this.cloud.editor.is_none(),
                        "failed to save {}",
                        provider.label()
                    );
                    let saved = this.settings.cloud_destination.clone().unwrap();
                    assert_eq!(saved.provider, provider);
                    assert!(vault.load_cloud_secret(saved.id).unwrap().is_some());
                    assert!(vault.load_cloud_passphrase(saved.id).unwrap().is_some());
                    this.edit_cloud(saved, None, false, window, cx);
                    this.save_cloud_config(window, cx);
                    assert!(
                        this.cloud.editor.is_none(),
                        "blank credential edit failed for {}",
                        provider.label()
                    );
                });
                window.render_frame(cx);
                assert_eq!(
                    store
                        .snapshot()
                        .cloud_destination
                        .as_ref()
                        .unwrap()
                        .provider,
                    provider
                );
            }
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }
}

struct Editor {
    config: CloudDestination,
    endpoint: Entity<InputState>,
    filename: Entity<InputState>,
    username: Entity<InputState>,
    branch: Entity<InputState>,
    bucket: Entity<InputState>,
    region: Entity<InputState>,
    token: Entity<InputState>,
    s3_secret: Entity<InputState>,
    passphrase: Entity<InputState>,
}

fn endpoint_placeholder(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::WebDav => "https://dav.example.com/pipit",
        CloudProvider::Gist => "https://gist.github.com/<gist-id>.git",
        CloudProvider::GitLab => "https://gitlab.com/<user>/<repo>.git",
        CloudProvider::Gitea => "https://git.example.com/<user>/<repo>.git",
        CloudProvider::S3 => "https://s3.amazonaws.com",
        CloudProvider::Drive => "https://www.googleapis.com",
    }
}

fn provider_badge_tag(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::WebDav => "DAV",
        CloudProvider::Gist => "GIST",
        CloudProvider::GitLab => "GIT",
        CloudProvider::Gitea => "GIT",
        CloudProvider::S3 => "S3",
        CloudProvider::Drive => "API",
    }
}

fn same_cloud_location(left: &CloudDestination, right: &CloudDestination) -> bool {
    left.provider == right.provider
        && left.endpoint == right.endpoint
        && left.filename == right.filename
        && left.username == right.username
        && left.branch == right.branch
        && left.region == right.region
        && left.bucket == right.bucket
}

fn record_kind_label(kind: VaultRecordKind, lang: ResolvedLanguage) -> &'static str {
    match kind {
        VaultRecordKind::Host => tr(lang, "Host", "主机"),
        VaultRecordKind::Group => tr(lang, "Group", "分组"),
        VaultRecordKind::Credential => tr(lang, "Credential", "凭据"),
        VaultRecordKind::Snippet => tr(lang, "Snippet", "快捷片段"),
        VaultRecordKind::Note => tr(lang, "Note", "笔记"),
        VaultRecordKind::KnownHost => tr(lang, "Known Host", "已知主机"),
        _ => kind.as_str(),
    }
}

fn format_last_sync(ms: u64, lang: ResolvedLanguage) -> String {
    let secs = (ms / 1000) as i64;
    if let Some(dt) = Local.timestamp_opt(secs, 0).single() {
        let same_day = dt.date_naive() == Local::now().date_naive();
        let stamp = if same_day {
            dt.format("%H:%M:%S")
        } else {
            dt.format("%m-%d %H:%M")
        };
        format!(
            "{} {}",
            tr(lang, "Last synced", "上次同步"),
            stamp
        )
    } else {
        tr(lang, "Synced", "已同步").into()
    }
}

impl SettingsWindow {
    pub(super) fn has_open_cloud_editor(&self) -> bool {
        self.cloud.editor.is_some()
    }

    pub(super) fn close_cloud_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_cloud_inputs(window, cx);
        self.cloud.editor = None;
        self.cloud.migrating_legacy_webdav = false;
        cx.notify();
    }

    pub(super) fn clear_cloud_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.cloud.editor {
            for input in [&editor.token, &editor.s3_secret, &editor.passphrase] {
                reset_secret_input(input, "", window, cx);
            }
        }
        self.cloud.review = None;
        self.cloud.choices.clear();
        self.cloud.running = None;
        self.cloud.testing = false;
    }

    fn test_cloud_editor(&mut self, cx: &mut Context<Self>) {
        if self.cloud.testing || self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        let Some(editor) = &self.cloud.editor else {
            return;
        };
        let lang = self.lang();
        let value = |state: &Entity<InputState>| state.read(cx).value().trim().to_owned();
        let mut config = editor.config.clone();
        config.endpoint = value(&editor.endpoint);
        config.filename = value(&editor.filename);
        config.username = value(&editor.username);
        config.branch = value(&editor.branch);
        config.bucket = value(&editor.bucket);
        config.region = value(&editor.region);

        let token = SecretText::new(editor.token.read(cx).value().to_string());
        let s3_secret = SecretText::new(editor.s3_secret.read(cx).value().to_string());

        let mut credentials: CloudCredentials = self
            .vault
            .load_cloud_secret(config.id)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if !token.is_empty() {
            credentials.token = token;
        }
        if !s3_secret.is_empty() {
            credentials.s3_secret = s3_secret;
        }

        let remote = match cloud_remote(&config, credentials) {
            Ok(remote) => remote,
            Err(error) => {
                self.set_banner(BannerTone::Danger, error.to_string());
                cx.notify();
                return;
            }
        };

        self.cloud.testing = true;
        let task = self
            .tokio_handle
            .spawn(async move { remote.test_connection().await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.cloud.testing = false;
                let l = this.lang();
                match result {
                    Ok(Ok(())) => this.show_toast(
                        BannerTone::Success,
                        tr(l, "Connected", "连接成功"),
                        cx,
                    ),
                    Ok(Err(error)) => {
                        this.set_banner(
                            BannerTone::Danger,
                            localize_cloud_sync_error(&error.to_string(), lang),
                        );
                    }
                    Err(_) => this.set_banner(
                        BannerTone::Danger,
                        tr(l, "Connection test interrupted.", "连接测试已中断。"),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
        let _ = lang;
        cx.notify();
    }

    fn edit_cloud(
        &mut self,
        config: CloudDestination,
        prefill_token: Option<String>,
        migrating_legacy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let placeholder = endpoint_placeholder(config.provider);
        let token_val = prefill_token.unwrap_or_default();
        self.cloud.migrating_legacy_webdav = migrating_legacy;
        self.cloud.editor = Some(Editor {
            endpoint: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(config.endpoint.clone())
            }),
            filename: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("vault.pipit")
                    .default_value(config.filename.clone())
            }),
            username: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(lang, "Username or account", "用户名或账号"))
                    .default_value(config.username.clone())
            }),
            branch: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("main")
                    .default_value(config.branch.clone())
            }),
            bucket: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("my-vault-bucket")
                    .default_value(config.bucket.clone())
            }),
            region: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("us-east-1")
                    .default_value(config.region.clone())
            }),
            token: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(
                        lang,
                        "Leave blank to keep saved credential",
                        "留空以保留已保存的凭据",
                    ))
                    .default_value(token_val)
                    .masked(true)
            }),
            s3_secret: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(
                        lang,
                        "Leave blank to keep saved secret",
                        "留空以保留已保存密钥",
                    ))
                    .masked(true)
            }),
            passphrase: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(
                        lang,
                        "Min 8 chars (leave blank if already set)",
                        "至少 8 位（已设置过可留空）",
                    ))
                    .masked(true)
            }),
            config,
        });
        cx.notify();
    }

    fn save_cloud_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let Ok(_guard) = shared.sync_lock.try_lock() else {
            self.show_toast(
                BannerTone::Info,
                tr(
                    self.lang(),
                    "Please wait",
                    "请稍候",
                ),
                cx,
            );
            return;
        };
        let Some(editor) = &self.cloud.editor else {
            return;
        };
        let value = |state: &Entity<InputState>| state.read(cx).value().trim().to_owned();
        let mut config = editor.config.clone();
        config.endpoint = value(&editor.endpoint);
        config.filename = value(&editor.filename);
        config.username = value(&editor.username);
        config.branch = value(&editor.branch);
        config.bucket = value(&editor.bucket);
        config.region = value(&editor.region);
        let lang = self.lang();
        let previous_saved = self.settings.cloud_destination.clone();
        let original_id = config.id;
        let token = SecretText::new(editor.token.read(cx).value().to_string());
        let s3_secret = SecretText::new(editor.s3_secret.read(cx).value().to_string());
        let passphrase = SecretText::new(editor.passphrase.read(cx).value().to_string());
        let passphrase_changed = !passphrase.is_empty()
            && self
                .vault
                .load_cloud_passphrase(original_id)
                .ok()
                .flatten()
                .is_some_and(|saved| saved.as_slice() != passphrase.expose().as_bytes());
        let destination_changed = previous_saved.as_ref().is_some_and(|saved| {
            saved.id == original_id && (!same_cloud_location(saved, &config) || passphrase_changed)
        });
        if destination_changed {
            config.id = Uuid::new_v4();
        }
        let saved_secret = self.vault.load_cloud_secret(config.id).ok().flatten();
        let saved_passphrase = self.vault.load_cloud_passphrase(config.id).ok().flatten();
        let prepared_id = config.id;
        let result = (|| -> Result<CloudDestination, String> {
            let mut credentials: CloudCredentials = self
                .vault
                .load_cloud_secret(
                    if destination_changed
                        && previous_saved
                            .as_ref()
                            .is_some_and(|saved| saved.endpoint == config.endpoint)
                    {
                        original_id
                    } else {
                        config.id
                    },
                )
                .map_err(|error| error.to_string())?
                .map(|bytes| serde_json::from_slice(&bytes))
                .transpose()
                .map_err(|_| {
                    tr(
                        lang,
                        "Stored cloud credentials could not be read",
                        "无法读取已保存的云端凭据",
                    )
                    .to_owned()
                })?
                .unwrap_or_default();
            if !token.is_empty() {
                credentials.token = token;
            }
            if !s3_secret.is_empty() {
                credentials.s3_secret = s3_secret;
            }
            let bytes = zeroize::Zeroizing::new(
                serde_json::to_vec(&credentials).map_err(|error| error.to_string())?,
            );
            cloud_remote(&config, credentials).map_err(|error| error.to_string())?;
            if passphrase.is_empty() {
                let saved_passphrase = self
                    .vault
                    .load_cloud_passphrase(
                        if destination_changed
                            && previous_saved
                                .as_ref()
                                .is_some_and(|saved| saved.endpoint == config.endpoint)
                        {
                            original_id
                        } else {
                            config.id
                        },
                    )
                    .map_err(|error| error.to_string())?;
                if let Some(saved) = saved_passphrase {
                    if destination_changed {
                        self.vault
                            .store_cloud_passphrase(config.id, &saved)
                            .map_err(|error| error.to_string())?;
                    }
                } else {
                    return Err(tr(
                        lang,
                        "Enter a synchronization passphrase (at least 8 characters).",
                        "请输入此同步目标的加密口令（至少 8 个字符）。",
                    )
                    .into());
                }
            } else if passphrase.expose().chars().count() < 8 {
                return Err(tr(
                    lang,
                    "Use a synchronization passphrase of at least 8 characters.",
                    "同步口令长度至少为 8 个字符。",
                )
                .into());
            } else {
                self.vault
                    .store_cloud_passphrase(config.id, passphrase.expose().as_bytes())
                    .map_err(|error| error.to_string())?;
            }
            self.vault
                .store_cloud_secret(config.id, &bytes)
                .map_err(|error| error.to_string())?;
            Ok(config)
        })();
        match result {
            Ok(config) => {
                if self.cloud.migrating_legacy_webdav {
                    drop(_guard);
                    self.start_legacy_cloud_migration(config, cx);
                    return;
                }
                let new_id = config.id;
                let active_config = config.clone();
                if self.mutate_settings(cx, move |s| {
                    s.cloud_destination = Some(config);
                }) {
                    if let Some(prev) = previous_saved
                        && prev.id != new_id
                    {
                        let _ = self.vault.delete_cloud_destination_data(prev.id);
                    }
                    self.clear_cloud_inputs(window, cx);
                    self.cloud.editor = None;
                    self.cloud.migrating_legacy_webdav = false;
                    shared.activate_destination(&active_config);
                    shared.notify_wake();
                    self.show_toast(
                        BannerTone::Success,
                        tr(
                            self.lang(),
                            "Saved",
                            "已保存",
                        ),
                        cx,
                    );
                } else {
                    let _ = self.vault.store_cloud_secret(
                        prepared_id,
                        saved_secret
                            .as_deref()
                            .map(Vec::as_slice)
                            .unwrap_or_default(),
                    );
                    let _ = self.vault.store_cloud_passphrase(
                        prepared_id,
                        saved_passphrase
                            .as_deref()
                            .map(Vec::as_slice)
                            .unwrap_or_default(),
                    );
                }
            }
            Err(error) => {
                let _ = self.vault.store_cloud_secret(
                    prepared_id,
                    saved_secret
                        .as_deref()
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                );
                let _ = self.vault.store_cloud_passphrase(
                    prepared_id,
                    saved_passphrase
                        .as_deref()
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                );
                self.set_banner(BannerTone::Danger, error);
            }
        }
        cx.notify();
    }

    fn start_legacy_cloud_migration(&mut self, config: CloudDestination, cx: &mut Context<Self>) {
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let shared_task = Arc::clone(&shared);
        let vault = Arc::clone(&self.vault);
        let store = Arc::clone(&self.settings_store);
        let legacy = self.settings.webdav_sync.clone();
        let expected_destination = self.settings.cloud_destination.clone();
        let generation = Uuid::new_v4();
        self.cloud.running = Some(generation);
        let task = self.tokio_handle.spawn(async move {
            let _guard = shared_task.sync_lock.lock().await;
            let current = store.snapshot();
            if current.webdav_sync != legacy || current.cloud_destination != expected_destination {
                return Err(pipit_sync::SyncError::Config(
                    "The legacy cloud configuration changed".into(),
                ));
            }
            // Persist the new destination and its already encrypted credentials before
            // converting the remote data, so a failed final save remains recoverable.
            store
                .update(|settings| {
                    settings.cloud_destination = Some(config.clone());
                    settings.cloud_auto_sync.enabled = false;
                })
                .map_err(|error| pipit_sync::SyncError::Config(error.to_string()))?;
            let scope = shared_task.activate_destination(&config);
            let engine = build_cloud_engine(
                Arc::clone(&vault),
                Arc::clone(&store),
                &config,
                current.cloud_sync_scope,
            )?;
            engine.migrate_legacy_container().await?;
            let report = engine.sync_once().await?;
            let mut committed = false;
            store
                .update(|settings| {
                    if settings.webdav_sync != legacy
                        || settings.cloud_destination.as_ref() != Some(&config)
                    {
                        return;
                    }
                    settings.cloud_destination = Some(config.clone());
                    if legacy.enabled {
                        settings.cloud_auto_sync.enabled = true;
                        settings.cloud_auto_sync.interval_secs =
                            legacy.auto_sync_interval_secs.clamp(60, 86_400);
                    }
                    settings.webdav_sync = Default::default();
                    committed = true;
                })
                .map_err(|error| pipit_sync::SyncError::Config(error.to_string()))?;
            if !committed {
                return Err(pipit_sync::SyncError::Config(
                    "The legacy cloud configuration changed".into(),
                ));
            }
            let _ = vault.store_webdav_password("");
            if vault.status() == VaultStatus::Unlocked {
                shared_task.record_sync_report(scope, Some(report.clone()));
            } else {
                shared_task.clear_for_locked_vault();
            }
            shared_task.notify_wake();
            Ok::<_, pipit_sync::SyncError>(report)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.cloud.running != Some(generation) {
                    return;
                }
                this.cloud.running = None;
                let lang = this.lang();
                match result {
                    Ok(Ok(_)) => {
                        this.settings = (*this.settings_store.snapshot()).clone();
                        this.cloud.editor = None;
                        this.cloud.migrating_legacy_webdav = false;
                        this.show_toast(
                            BannerTone::Success,
                            tr(
                                lang,
                                "Migrated",
                                "迁移完成",
                            ),
                            cx,
                        );
                    }
                    Ok(Err(error)) => {
                        this.set_banner(
                            BannerTone::Danger,
                            localize_cloud_sync_error(&error.to_string(), lang),
                        );
                    }
                    Err(_) => this.set_banner(
                        BannerTone::Danger,
                        tr(
                            lang,
                            "Migration was interrupted. The legacy settings were kept.",
                            "迁移已中止，旧版同步设置已保留。",
                        ),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_cloud(&mut self, operation: Operation, cx: &mut Context<Self>) {
        if self.cloud.running.is_some() || self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        let Some(config) = self.settings.cloud_destination.clone() else {
            return;
        };
        let vault = Arc::clone(&self.vault);
        let settings_store = Arc::clone(&self.settings_store);
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let generation = Uuid::new_v4();
        let scope = shared.activate_destination(&config);
        self.cloud.running = Some(generation);
        let shared_task = Arc::clone(&shared);
        let task = self.tokio_handle.spawn(run_cloud_operation(
            shared_task,
            settings_store,
            vault,
            config,
            scope,
            operation,
        ));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if result.is_err() {
                shared.record_sync_error(scope, "Cloud synchronization was interrupted".into());
            }
            let _ = this.update(cx, |this, cx| {
                if this.cloud.running != Some(generation) {
                    return;
                }
                this.cloud.running = None;
                if this.vault.status() != VaultStatus::Unlocked {
                    return;
                }
                let lang = this.lang();
                match result {
                    Ok(Ok((kind, report))) => {
                        this.cloud.review = report.filter(|r| !r.conflicts.is_empty());
                        this.cloud.choices.clear();
                        if this.cloud.review.is_some() {
                            this.show_toast(
                                BannerTone::Warning,
                                tr(
                                    lang,
                                    "Conflicts found",
                                    "有冲突需处理",
                                ),
                                cx,
                            );
                        } else {
                            let msg = match kind {
                                OperationKind::Test => {
                                    tr(lang, "Connected", "连接成功")
                                }
                                OperationKind::Sync => {
                                    tr(lang, "Sync complete", "同步完成")
                                }
                                OperationKind::Push => {
                                    tr(lang, "Pushed", "已推送")
                                }
                                OperationKind::Restore => {
                                    tr(lang, "Restored", "已恢复")
                                }
                                OperationKind::Resolve => tr(
                                    lang,
                                    "Resolved",
                                    "冲突已解决",
                                ),
                                OperationKind::Rotate => tr(
                                    lang,
                                    "Passphrase rotated",
                                    "口令已轮换",
                                ),
                            };
                            this.show_toast(BannerTone::Success, msg, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        let msg = localize_cloud_sync_error(&error.to_string(), lang);
                        this.set_banner(BannerTone::Danger, msg);
                    }
                    Err(_) => {
                        let msg = tr(
                            lang,
                            "Cloud synchronization was interrupted.",
                            "云同步操作已中断。",
                        );
                        this.set_banner(BannerTone::Danger, msg);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_cloud(&self, is_narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let vault_status = self.vault.status();
        let locked = vault_status != VaultStatus::Unlocked;
        let running = self.cloud.running.is_some();
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let live_snapshot = shared.snapshot();
        let operation_busy = running || shared.sync_lock.try_lock().is_err();
        let enabled = !operation_busy && !locked;
        let active_review = if locked {
            None
        } else {
            self.cloud
                .review
                .clone()
                .or_else(|| live_snapshot.pending_conflicts.clone())
        };
        let configured_provider = self.settings.cloud_destination.as_ref().map(|d| d.provider);
        let editing_provider = self.cloud.editor.as_ref().map(|e| e.config.provider);
        let has_legacy_webdav = !self.settings.webdav_sync.endpoint_url.trim().is_empty();

        let mut page = v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "Data & Cloud Sync", "数据与云同步"),
                tr(
                    lang,
                    "End-to-end encrypted Vault cloud sync.",
                    "端到端加密的保险库云同步。",
                ),
                &palette,
            ));

        if locked {
            let (title, detail) = if vault_status == VaultStatus::Uninitialized {
                (
                    tr(lang, "Set a Master Password First", "请先设置主密码"),
                    tr(
                        lang,
                        "On a new device, set a local Master Password first. Then add this device's cloud credentials and the synchronization passphrase to restore encrypted data.",
                        "在新设备上，请先设置本机主密码，再填写此设备的云服务凭据与同步口令，即可恢复云端加密数据。",
                    ),
                )
            } else {
                (
                    tr(lang, "Unlock the Workspace First", "请先解锁工作台"),
                    tr(
                        lang,
                        "Cloud credentials and the synchronization passphrase are stored inside the encrypted Vault. Unlock the workspace before configuring or restoring cloud sync.",
                        "云服务凭据与同步口令保存在加密保险库中，请先解锁工作台后再配置或恢复云同步。",
                    ),
                )
            };
            page = page.child(
                inset_group_card(&palette).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(palette.font_item())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(detail),
                        ),
                ),
            );
        }

        // Legacy WebDAV one-click migration notice.
        if has_legacy_webdav {
            let legacy_url = self.settings.webdav_sync.endpoint_url.clone();
            page = page.child(
                inset_group_card(&palette).child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .gap(px(SPACE_3))
                        .items_center()
                        .justify_between()
                        .bg(palette.info_bg)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.info_fg)
                                        .child(tr(
                                            lang,
                                            "Migrate Legacy WebDAV",
                                            "迁移旧版 WebDAV 配置",
                                        )),
                                )
                                .child(
                                    truncate_text(legacy_url)
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_secondary),
                                ),
                        )
                        .child(
                            Button::new("migrate-legacy-webdav")
                                .small()
                                .primary()
                                .disabled(locked)
                                .label(tr(lang, "Migrate…", "一键迁移"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let wd = &this.settings.webdav_sync;
                                    let mut config = this
                                        .settings
                                        .cloud_destination
                                        .as_ref()
                                        .filter(|config| {
                                            config.provider == CloudProvider::WebDav
                                                && config.endpoint == wd.endpoint_url
                                        })
                                        .cloned()
                                        .unwrap_or_else(|| {
                                            CloudDestination::for_provider(CloudProvider::WebDav)
                                        });
                                    config.endpoint = wd.endpoint_url.clone();
                                    if !wd.remote_filename.trim().is_empty() {
                                        config.filename = wd.remote_filename.clone();
                                    }
                                    config.username = wd.username.clone();
                                    let pw = this.vault.load_webdav_password().ok().flatten();
                                    this.edit_cloud(config, pw, true, window, cx);
                                })),
                        ),
                ),
            );
        }

        // Responsive 3x2 (2x3 narrow) provider tile grid
        let providers_per_row = if is_narrow { 2 } else { 3 };
        let provider_tiles: Vec<AnyElement> = CloudProvider::ALL
            .into_iter()
            .enumerate()
            .map(|(index, provider)| {
                let is_configured = configured_provider == Some(provider);
                let is_editing = editing_provider == Some(provider);
                let highlighted = is_editing || is_configured;
                let border_c = if is_editing {
                    palette.accent
                } else if is_configured {
                    palette.accent_line
                } else {
                    palette.border_subtle
                };
                let bg_c = if highlighted {
                    palette.accent_soft
                } else {
                    palette.bg_2
                };
                let surface = if highlighted {
                    palette.card.blend(palette.accent_soft)
                } else {
                    palette.bg_2
                };
                let hover_border = palette.accent;
                v_flex()
                    .id(("cloud-provider", index))
                    .flex_1()
                    .min_w_0()
                    .py(px(10.0))
                    .px(px(10.0))
                    .gap(px(5.0))
                    .items_center()
                    .justify_center()
                    .rounded(palette.radius_control())
                    .bg(bg_c)
                    .border_1()
                    .border_color(border_c)
                    .when(!operation_busy, |tile| {
                        tile.cursor_pointer()
                            .hover(move |st| st.border_color(hover_border))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let config = this
                                    .settings
                                    .cloud_destination
                                    .as_ref()
                                    .filter(|value| value.provider == provider)
                                    .cloned()
                                    .unwrap_or_else(|| CloudDestination::for_provider(provider));
                                this.edit_cloud(config, None, false, window, cx);
                            }))
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.5))
                                    .rounded(palette.radius_badge())
                                    .bg(if highlighted {
                                        palette.accent.opacity(0.16)
                                    } else {
                                        palette.bg_4
                                    })
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if highlighted {
                                        palette.accent_ink(surface)
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(provider_badge_tag(provider)),
                            )
                            .when(is_configured, |row| {
                                row.child(
                                    div()
                                        .size(px(6.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(palette.success_dot),
                                )
                            }),
                    )
                    .child(
                        truncate_text(provider.short_label())
                            .text_size(palette.font_caption())
                            .font_weight(if highlighted {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if highlighted {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let mut provider_rows: Vec<Div> = Vec::new();
        let mut p_iter = provider_tiles.into_iter().peekable();
        while p_iter.peek().is_some() {
            let chunk: Vec<AnyElement> = p_iter.by_ref().take(providers_per_row).collect();
            let missing = providers_per_row.saturating_sub(chunk.len());
            provider_rows.push(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .children(chunk)
                    .children((0..missing).map(|_| div().flex_1().min_w_0().into_any_element())),
            );
        }

        page = page.child(
            self.searchable_block(
                SettingItem::CloudDestinations,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Cloud Providers", "云同步服务"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .px(palette.style.inset_row_px())
                                .py(palette.style.inset_row_py())
                                .gap(px(SPACE_2))
                                .children(provider_rows),
                        ),
                    ),
            ),
        );

        let sync_scope = self.settings.cloud_sync_scope;

        // Active destination + Background Auto-Sync card
        if let Some(config) = &self.settings.cloud_destination {
            let syncing_now = running || matches!(live_snapshot.status, SyncStatus::Syncing);
            let sync_chip = if syncing_now {
                status_chip(
                    tr(lang, "Syncing…", "同步中…"),
                    StatusChip::Accent,
                    &palette,
                )
            } else if locked {
                status_chip(
                    if vault_status == VaultStatus::Uninitialized {
                        tr(lang, "Master Password Not Set", "未设置主密码")
                    } else {
                        tr(lang, "Workspace Locked", "工作台已锁定")
                    },
                    StatusChip::Warn,
                    &palette,
                )
            } else {
                match &live_snapshot.status {
                    SyncStatus::Synced => status_chip(
                        live_snapshot
                            .last_sync_ms
                            .map(|ms| format_last_sync(ms, lang))
                            .unwrap_or_else(|| tr(lang, "Synced", "已同步").into()),
                        StatusChip::Ok,
                        &palette,
                    ),
                    SyncStatus::Conflict(_) => {
                        status_chip(tr(lang, "Conflict", "存在冲突"), StatusChip::Warn, &palette)
                    }
                    SyncStatus::Offline(_) => status_chip(
                        tr(lang, "Sync Error", "同步失败"),
                        StatusChip::Error,
                        &palette,
                    ),
                    SyncStatus::Disabled | SyncStatus::Syncing => {
                        status_chip(tr(lang, "Ready", "已就绪"), StatusChip::Neutral, &palette)
                    }
                }
            };
            let auto = &self.settings.cloud_auto_sync;
            let intervals: [(u64, &str); 5] = [
                (60, tr(lang, "1m", "1 分钟")),
                (300, tr(lang, "5m", "5 分钟")),
                (900, tr(lang, "15m", "15 分钟")),
                (1800, tr(lang, "30m", "30 分钟")),
                (3600, tr(lang, "1h", "1 小时")),
            ];
            let can_transfer = enabled && sync_scope.any_enabled();

            page = page.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Active Destination", "当前同步目标"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px(palette.style.inset_row_px())
                                    .py(palette.style.inset_row_py())
                                    .gap(px(SPACE_3))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(SPACE_3))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .size(px(36.0))
                                                    .rounded(palette.radius_control())
                                                    .bg(palette.accent_soft)
                                                    .border_1()
                                                    .border_color(palette.accent_line)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        SettingsIcon::Cloud
                                                            .icon()
                                                            .xsmall()
                                                            .text_color(palette.accent_ink(
                                                                palette.card.blend(palette.accent_soft),
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap(px(3.0))
                                                    .child(
                                                        // Aligned horizontal baseline: provider name on left,
                                                        // filename chip + last-sync status chip aligned on right.
                                                        h_flex()
                                                            .w_full()
                                                            .min_w_0()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap(px(SPACE_2))
                                                            .child(
                                                                truncate_text(
                                                                    config.provider.label(),
                                                                )
                                                                .text_size(palette.font_body())
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(palette.text_primary),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .flex_shrink_0()
                                                                    .items_center()
                                                                    .gap(px(6.0))
                                                                    .child(
                                                                        div()
                                                                            .flex()
                                                                            .items_center()
                                                                            .max_w(px(180.0))
                                                                            .min_w_0()
                                                                            .px(px(SPACE_2))
                                                                            .py(px(2.0))
                                                                            .rounded(palette.radius_badge())
                                                                            .bg(palette.bg_4)
                                                                            .border_1()
                                                                            .border_color(
                                                                                palette.border_hairline,
                                                                            )
                                                                            .child(
                                                                                truncate_text(
                                                                                    config
                                                                                        .filename
                                                                                        .clone(),
                                                                                )
                                                                                .font_family(
                                                                                    ui_mono_font(),
                                                                                )
                                                                                .text_size(
                                                                                    palette
                                                                                        .font_micro(),
                                                                                )
                                                                                .text_color(
                                                                                    palette
                                                                                        .text_secondary,
                                                                                ),
                                                                            ),
                                                                    )
                                                                    .child(sync_chip),
                                                            ),
                                                    )
                                                    .child(
                                                        truncate_text(config.endpoint.clone())
                                                            .font_family(ui_mono_font())
                                                            .text_size(palette.font_caption())
                                                            .text_color(palette.text_muted),
                                                    ),
                                            ),
                                    )
                                    .when_some(live_snapshot.last_error.clone(), |col, err| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .px(px(10.0))
                                                .py(px(7.0))
                                                .rounded(palette.radius_control())
                                                .bg(palette.danger_bg)
                                                .border_1()
                                                .border_color(palette.danger_dot.opacity(0.35))
                                                .text_size(palette.font_caption())
                                                .text_color(palette.danger_fg)
                                                .child(localize_cloud_sync_error(&err, lang)),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(SPACE_2))
                                            .child(
                                                h_flex()
                                                    .flex_wrap()
                                                    .gap(px(SPACE_2))
                                                    .child(
                                                        Button::new("sync-cloud")
                                                            .small()
                                                            .primary()
                                                            .disabled(!can_transfer)
                                                            .loading(syncing_now)
                                                            .label(tr(
                                                                lang,
                                                                "Push to Remote",
                                                                "推送远端",
                                                            ))
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.start_cloud(
                                                                        Operation::Push,
                                                                        cx,
                                                                    )
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("restore-cloud")
                                                            .small()
                                                            .outline()
                                                            .disabled(!can_transfer)
                                                            .label(tr(
                                                                lang,
                                                                "Restore from Remote",
                                                                "远端恢复",
                                                            ))
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.start_cloud(
                                                                        Operation::Restore,
                                                                        cx,
                                                                    )
                                                                },
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                Button::new("cloud-remove")
                                                    .small()
                                                    .danger()
                                                    .disabled(!enabled)
                                                    .label(tr(lang, "Remove", "移除目标"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        let l = this.lang();
                                                        let answer = this.request_confirmation(
                                                            ConfirmAction::new(
                                                                tr(
                                                                    l,
                                                                    "Remove this cloud destination?",
                                                                    "移除当前云同步目标？",
                                                                ),
                                                                tr(l, "Remove", "移除"),
                                                                ConfirmTone::Danger,
                                                            )
                                                            .message(tr(
                                                                l,
                                                                "Local destination settings and stored cloud credentials will be deleted. Remote encrypted files are not removed.",
                                                                "将删除本机的同步目标配置与保存的云端凭据，远端已上传的加密文件不会被删除。",
                                                            )),
                                                            cx,
                                                        );
                                                        cx.spawn_in(window, async move |this, cx| {
                                                            if answer.await.ok() != Some(true) {
                                                                return;
                                                            }
                                                            let _ = this.update_in(
                                                                cx,
                                                                |this, window, cx| {
                                                                    let l = this.lang();
                                                                    let shared =
                                                                        CloudSyncRuntime::shared_or_detached(
                                                                            cx,
                                                                        );
                                                                    let Ok(_guard) =
                                                                        shared.sync_lock.try_lock()
                                                                    else {
                                                                        this.show_toast(
                                                                            BannerTone::Info,
                                                                            tr(
                                                                                l,
                                                                                "Please wait",
                                                                                "请稍候",
                                                                            ),
                                                                            cx,
                                                                        );
                                                                        return;
                                                                    };
                                                                    let old_id = this
                                                                        .settings
                                                                        .cloud_destination
                                                                        .as_ref()
                                                                        .map(|d| d.id);
                                                                    this.clear_cloud_inputs(
                                                                        window, cx,
                                                                    );
                                                                    this.cloud.editor = None;
                                                                    if this.mutate_settings(
                                                                        cx,
                                                                        |s| {
                                                                            s.cloud_destination =
                                                                                None;
                                                                            s.cloud_auto_sync
                                                                                .enabled = false;
                                                                        },
                                                                    ) {
                                                                        if let Some(id) = old_id {
                                                                            let _ = this
                                                                                .vault
                                                                                .delete_cloud_destination_data(
                                                                                    id,
                                                                                );
                                                                        }
                                                                        CloudSyncRuntime::shared_or_detached(cx)
                                                                            .clear_for_removed_destination();
                                                                        this.show_toast(
                                                                            BannerTone::Info,
                                                                            tr(
                                                                                l,
                                                                                "Removed",
                                                                                "已移除",
                                                                            ),
                                                                            cx,
                                                                        );
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            );
                                                        })
                                                        .detach();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::CloudAutoSync,
                                tr(lang, "Only while unlocked.", "仅解锁后同步。"),
                                &palette,
                                false,
                                small_switch("cloud-auto-sync-toggle")
                                    .checked(auto.enabled)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        if this.mutate_settings(cx, |s| {
                                            s.cloud_auto_sync.enabled = *checked
                                        }) {
                                            CloudSyncRuntime::shared_or_detached(cx).notify_wake();
                                        }
                                    })),
                            ))
                            .when(auto.enabled, |card| {
                                card.child(inset_group_divider(&palette)).child(
                                    self.searchable_inset_row(
                                        SettingItem::CloudSyncInterval,
                                        "",
                                        &palette,
                                        is_narrow,
                                        segmented_shell(&palette).children(
                                            intervals.into_iter().enumerate().map(
                                                |(idx, (secs, label))| {
                                                    segmented_option(
                                                        ("cloud-sync-interval", idx),
                                                        label,
                                                        auto.interval_secs == secs,
                                                        &palette,
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if this.mutate_settings(cx, |s| {
                                                                s.cloud_auto_sync.interval_secs =
                                                                    secs
                                                            }) {
                                                                CloudSyncRuntime::shared_or_detached(
                                                                    cx,
                                                                )
                                                                .notify_wake();
                                                            }
                                                        },
                                                    ))
                                                },
                                            ),
                                        ),
                                    ),
                                )
                            }),
                    ),
            );
        }

        // Sync Content Scope selector card
        let scope_items: [(
            &'static str,
            &'static str,
            bool,
            fn(&mut pipit_core::cloud::CloudSyncScope),
        ); 7] = [
            (
                "cloud-scope-hosts",
                tr(lang, "Hosts & Groups", "主机信息与分组"),
                sync_scope.hosts,
                |sc| sc.hosts = !sc.hosts,
            ),
            (
                "cloud-scope-credentials",
                tr(lang, "Passwords & Keys", "主机密码与密钥"),
                sync_scope.credentials,
                |sc| sc.credentials = !sc.credentials,
            ),
            (
                "cloud-scope-snippets",
                tr(lang, "Snippets", "快捷片段"),
                sync_scope.snippets,
                |sc| sc.snippets = !sc.snippets,
            ),
            (
                "cloud-scope-notes",
                tr(lang, "Notes", "笔记库"),
                sync_scope.notes,
                |sc| sc.notes = !sc.notes,
            ),
            (
                "cloud-scope-known-hosts",
                tr(lang, "Known Hosts", "已知主机指纹"),
                sync_scope.known_hosts,
                |sc| sc.known_hosts = !sc.known_hosts,
            ),
            (
                "cloud-scope-ai-keys",
                tr(lang, "AI Services & API Keys", "AI 服务与 API Key"),
                sync_scope.ai_keys,
                |sc| sc.ai_keys = !sc.ai_keys,
            ),
            (
                "cloud-scope-mcp-token",
                tr(lang, "MCP Fixed Token", "MCP 固定令牌"),
                sync_scope.mcp_token,
                |sc| sc.mcp_token = !sc.mcp_token,
            ),
        ];

        let enabled_scope_count = sync_scope.enabled_count();
        page = page.child(
            self.searchable_block(
                SettingItem::CloudSyncScope,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Sync Content", "同步内容"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .px(palette.style.inset_row_px())
                                .py(palette.style.inset_row_py())
                                .gap(px(10.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_start()
                                        .justify_between()
                                        .gap(px(SPACE_2))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(palette.font_caption())
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    lang,
                                                    "Choose encrypted categories included in cloud sync. AI sync includes provider settings and API keys; MCP sync includes only the fixed token, not ports or authorization policy.",
                                                    "选择参与加密云同步与恢复的数据类别。AI 会同步提供商配置与 API Key；MCP 仅同步固定令牌，不包含端口与授权策略。",
                                                )),
                                        )
                                        .child(status_chip(
                                            if enabled_scope_count == 0 {
                                                tr(lang, "Select at least 1", "请至少选 1 项")
                                                    .to_string()
                                            } else if lang.is_zh() {
                                                format!("已选 {enabled_scope_count} / 7")
                                            } else {
                                                format!("{enabled_scope_count} / 7")
                                            },
                                            if enabled_scope_count == 0 {
                                                StatusChip::Warn
                                            } else {
                                                StatusChip::Accent
                                            },
                                            &palette,
                                        )),
                                )
                                .child(h_flex().w_full().flex_wrap().gap(px(SPACE_2)).children(
                                    scope_items.into_iter().map(|(id, label, checked, toggle)| {
                                        let hover_border = palette.accent;
                                        h_flex()
                                            .id(id)
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .gap(px(7.0))
                                            .items_center()
                                            .rounded(palette.radius_control())
                                            .cursor_pointer()
                                            .bg(if checked {
                                                palette.accent_soft.opacity(0.65)
                                            } else {
                                                palette.bg_2
                                            })
                                            .border_1()
                                            .border_color(if checked {
                                                palette.accent_line
                                            } else {
                                                palette.border_subtle
                                            })
                                            .hover(move |st| st.border_color(hover_border))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.mutate_settings(cx, |s| {
                                                    toggle(&mut s.cloud_sync_scope);
                                                }) {
                                                    CloudSyncRuntime::shared_or_detached(cx)
                                                        .notify_wake();
                                                }
                                            }))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .size(px(15.0))
                                                    .rounded(palette.radius_badge())
                                                    .border_1()
                                                    .border_color(if checked {
                                                        palette.accent
                                                    } else {
                                                        palette.border_strong
                                                    })
                                                    .bg(if checked {
                                                        palette.accent
                                                    } else {
                                                        transparent_black()
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .when(checked, |cb| {
                                                        cb.child(
                                                            SettingsIcon::Check
                                                                .icon()
                                                                .xsmall()
                                                                .text_color(palette.accent_fg),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.font_item())
                                                    .font_weight(if checked {
                                                        FontWeight::MEDIUM
                                                    } else {
                                                        FontWeight::NORMAL
                                                    })
                                                    .text_color(if checked {
                                                        palette.text_primary
                                                    } else {
                                                        palette.text_secondary
                                                    })
                                                    .child(label),
                                            )
                                    }),
                                )),
                        ),
                    ),
            ),
        );

        // Conflict resolution card (covers both manual and background auto-sync conflicts)
        if let Some(report) = active_review {
            let mut conflicts_card = inset_group_card(&palette);
            for (index, conflict) in report.conflicts.iter().enumerate() {
                if index > 0 {
                    conflicts_card = conflicts_card.child(inset_group_divider(&palette));
                }
                let key = (conflict.kind, conflict.id);
                let decisions = [
                    (Resolution::Local, tr(lang, "Keep Local", "保留本地")),
                    (Resolution::Remote, tr(lang, "Use Remote", "采用远端")),
                    (Resolution::Both, tr(lang, "Keep Both", "保留两者")),
                ];
                conflicts_card = conflicts_card.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_2))
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .child(
                            div()
                                .text_size(palette.font_item())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(format!(
                                    "{} · {}",
                                    record_kind_label(conflict.kind, lang),
                                    conflict.label
                                )),
                        )
                        .children(conflict.fields.iter().enumerate().map(|(field_idx, field)| {
                            v_flex()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_muted)
                                        .child(field.name.clone()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .when(is_narrow, |el| el.flex_col())
                                        .when(!is_narrow, |el| el.flex_row())
                                        .gap(px(SPACE_2))
                                        .items_stretch()
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(SPACE_1))
                                                .p(px(SPACE_2))
                                                .rounded(palette.radius_control())
                                                .bg(palette.bg_2)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    div()
                                                        .text_size(palette.font_micro())
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_muted)
                                                        .child(tr(lang, "Local", "本地")),
                                                )
                                                .child(
                                                    div()
                                                        .id((
                                                            "cloud-conflict-local",
                                                            index * 32 + field_idx,
                                                        ))
                                                        .w_full()
                                                        .max_h(px(160.0))
                                                        .overflow_y_scroll()
                                                        .text_size(palette.font_item())
                                                        .text_color(palette.text_primary)
                                                        .child(field.local.clone()),
                                                ),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(SPACE_1))
                                                .p(px(SPACE_2))
                                                .rounded(palette.radius_control())
                                                .bg(palette.bg_2)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(
                                                    div()
                                                        .text_size(palette.font_micro())
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_muted)
                                                        .child(tr(lang, "Remote", "远端")),
                                                )
                                                .child(
                                                    div()
                                                        .id((
                                                            "cloud-conflict-remote",
                                                            index * 32 + field_idx,
                                                        ))
                                                        .w_full()
                                                        .max_h(px(160.0))
                                                        .overflow_y_scroll()
                                                        .text_size(palette.font_item())
                                                        .text_color(palette.text_primary)
                                                        .child(field.remote.clone()),
                                                ),
                                        ),
                                )
                        }))
                        .child(
                            h_flex().w_full().child(
                                segmented_shell(&palette).children(
                                    decisions
                                        .into_iter()
                                        .enumerate()
                                        .filter(|(_, (choice, _))| {
                                            *choice != Resolution::Both
                                                || (matches!(
                                                    key.0,
                                                    VaultRecordKind::Note
                                                        | VaultRecordKind::Snippet
                                                ) && !conflict
                                                    .fields
                                                    .iter()
                                                    .any(|f| f.name == "deleted"))
                                        })
                                        .map(|(choice_index, (choice, label))| {
                                            let picked =
                                                self.cloud.choices.get(&key) == Some(&choice);
                                            segmented_option_with_state(
                                                ("cloud-conflict", index * 3 + choice_index),
                                                label,
                                                picked,
                                                running,
                                                &palette,
                                            )
                                            .when(!running, |opt| {
                                                opt.on_click(cx.listener(move |this, _, _, cx| {
                                                    this.cloud.choices.insert(key, choice);
                                                    cx.notify();
                                                }))
                                            })
                                        }),
                                ),
                            ),
                        ),
                );
            }
            let report_for_apply = report.clone();
            conflicts_card = conflicts_card.child(inset_group_divider(&palette)).child(
                h_flex()
                    .w_full()
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .justify_end()
                    .child(
                        Button::new("apply-cloud-conflicts")
                            .small()
                            .primary()
                            .disabled(
                                !enabled || self.cloud.choices.len() != report.conflicts.len(),
                            )
                            .label(tr(lang, "Apply Resolutions", "应用处理"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_cloud(
                                    Operation::Resolve(
                                        report_for_apply.clone(),
                                        this.cloud.choices.clone(),
                                    ),
                                    cx,
                                );
                            })),
                    ),
            );
            page = page.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Concurrent Changes", "并发修改冲突"),
                        &palette,
                    ))
                    .child(conflicts_card),
            );
        }

        page
    }

    pub(super) fn render_cloud_editor_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.cloud.editor.as_ref()?;
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let locked = self.vault.status() != VaultStatus::Unlocked;
        let running = self.cloud.running.is_some();
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let operation_busy = running || shared.sync_lock.try_lock().is_err();
        let enabled = !operation_busy && !locked;
        let provider = editor.config.provider;
        let has_saved_secret = !locked
            && self
                .vault
                .load_cloud_secret(editor.config.id)
                .ok()
                .flatten()
                .is_some();
        let has_saved_passphrase = !locked
            && self
                .vault
                .load_cloud_passphrase(editor.config.id)
                .ok()
                .flatten()
                .is_some();

        let is_narrow = viewport.width < px(540.0);
        let field_block = |label: &str, state: &Entity<InputState>, is_secret: bool| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(SPACE_1))
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(label.to_string()),
                )
                .child(if is_secret {
                    settings_input(state, &palette).max_w_full().mask_toggle()
                } else {
                    settings_input(state, &palette).max_w_full()
                })
        };

        let two_col = |left: Div, right: Div| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .when(is_narrow, |el| el.flex_col())
                .when(!is_narrow, |el| el.flex_row())
                .gap(px(SPACE_3))
                .child(left)
                .child(right)
        };

        let provider_hint = if provider.is_git() {
            Some(tr(
                lang,
                "Use an HTTPS Git repository URL. Ensure git is available on your system PATH.",
                "填写 HTTPS Git 仓库地址，并确保系统 PATH 中可运行 git 命令。",
            ))
        } else if provider == CloudProvider::Drive {
            Some(tr(
                lang,
                "Use a Drive appDataFolder token from the same OAuth application on every device.",
                "各设备需使用同一 OAuth 应用签发的 Drive appDataFolder 访问令牌。",
            ))
        } else if provider == CloudProvider::S3 {
            Some(tr(
                lang,
                "Provide your bucket endpoint and signing region with object read, conditional write, and list permissions.",
                "填写存储桶对应的端点与签名区域，并授予对象读取、条件写入与列举权限。",
            ))
        } else {
            None
        };

        let mut conn_section = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(
                div()
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_faint)
                    .child(tr(lang, "CONNECTION & STORAGE", "连接与存储路径")),
            )
            .child(field_block(
                tr(lang, "Endpoint URL", "服务端点 URL"),
                &editor.endpoint,
                false,
            ));

        if provider == CloudProvider::WebDav {
            conn_section = conn_section.child(field_block(
                tr(lang, "Encrypted Filename", "密文文件名"),
                &editor.filename,
                false,
            ));
        } else if provider.is_git() {
            conn_section = conn_section.child(two_col(
                field_block(
                    tr(lang, "Encrypted Filename", "密文文件名"),
                    &editor.filename,
                    false,
                ),
                field_block(
                    tr(lang, "Branch (optional)", "分支（留空默认）"),
                    &editor.branch,
                    false,
                ),
            ));
        } else if provider == CloudProvider::S3 {
            conn_section = conn_section
                .child(two_col(
                    field_block(tr(lang, "Bucket", "存储桶名称"), &editor.bucket, false),
                    field_block(
                        tr(lang, "Signing Region", "签名区域"),
                        &editor.region,
                        false,
                    ),
                ))
                .child(field_block(
                    tr(lang, "Encrypted Filename", "密文对象文件名"),
                    &editor.filename,
                    false,
                ));
        } else {
            conn_section = conn_section.child(field_block(
                tr(lang, "Encrypted Filename", "密文文件名"),
                &editor.filename,
                false,
            ));
        }

        let mut auth_section = v_flex()
            .w_full()
            .min_w_0()
            .p(px(SPACE_3))
            .gap(px(SPACE_3))
            .rounded(palette.radius_control())
            .bg(palette.bg_2)
            .border_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_micro())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                lang,
                                "AUTHENTICATION & E2E ENCRYPTION",
                                "账号凭据与端到端加密",
                            )),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .when(has_saved_secret, |row| {
                                row.child(status_chip(
                                    tr(lang, "Credentials Saved", "已保存凭据"),
                                    StatusChip::Ok,
                                    &palette,
                                ))
                            })
                            .when(has_saved_passphrase, |row| {
                                row.child(status_chip(
                                    tr(lang, "Passphrase Saved", "已保存口令"),
                                    StatusChip::Ok,
                                    &palette,
                                ))
                            }),
                    ),
            );

        if provider == CloudProvider::S3 {
            auth_section = auth_section
                .child(two_col(
                    field_block(
                        tr(lang, "Access Key ID", "访问密钥 ID"),
                        &editor.token,
                        true,
                    ),
                    field_block(
                        tr(lang, "Secret Access Key", "访问密钥 Secret"),
                        &editor.s3_secret,
                        true,
                    ),
                ))
                .child(field_block(
                    tr(lang, "End-to-End Sync Passphrase", "端到端同步加密口令"),
                    &editor.passphrase,
                    true,
                ));
        } else if provider == CloudProvider::WebDav || provider.is_git() {
            let user_label = if provider.is_git() {
                tr(lang, "Git Account", "Git 账号")
            } else {
                tr(lang, "Account Name", "账号名称")
            };
            auth_section = auth_section
                .child(two_col(
                    field_block(user_label, &editor.username, false),
                    field_block(
                        tr(lang, "Access Token / App Password", "访问令牌 / 应用密码"),
                        &editor.token,
                        true,
                    ),
                ))
                .child(field_block(
                    tr(lang, "End-to-End Sync Passphrase", "端到端同步加密口令"),
                    &editor.passphrase,
                    true,
                ));
        } else {
            auth_section = auth_section
                .child(field_block(
                    tr(
                        lang,
                        "OAuth Access Token (appDataFolder)",
                        "Drive OAuth 访问令牌",
                    ),
                    &editor.token,
                    true,
                ))
                .child(field_block(
                    tr(lang, "End-to-End Sync Passphrase", "端到端同步加密口令"),
                    &editor.passphrase,
                    true,
                ));
        }

        let header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(30.0))
                            .rounded(palette.radius_control())
                            .bg(palette.accent_soft)
                            .border_1()
                            .border_color(palette.accent_line)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                SettingsIcon::Cloud
                                    .icon()
                                    .xsmall()
                                    .text_color(palette.accent_ink(
                                        palette.popover.blend(palette.accent_soft),
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(modal_header_title(
                                format!("{} · {}", tr(lang, "Configure", "配置"), provider.label()),
                                &palette,
                            ))
                            .child(status_chip(
                                provider_badge_tag(provider),
                                StatusChip::Accent,
                                &palette,
                            )),
                    ),
            )
            .child(
                Button::new("close-cloud-editor")
                    .ghost()
                    .xsmall()
                    .icon(SettingsIcon::Close.icon())
                    .accessibility_label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_cloud_editors(window, cx);
                    })),
            );

        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(14.0))
            .when_some(self.render_status_banner(&palette, cx), |col, b| {
                col.child(b)
            })
            .when_some(provider_hint, |col, hint| {
                col.child(
                    h_flex()
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .gap(px(SPACE_2))
                        .items_start()
                        .rounded(palette.radius_control())
                        .bg(palette.info_bg)
                        .border_1()
                        .border_color(palette.info_fg.opacity(0.25))
                        .child(
                            div().flex_shrink_0().pt(px(1.0)).child(
                                SettingsIcon::Info
                                    .icon()
                                    .xsmall()
                                    .text_color(palette.info_fg),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.font_caption())
                                .text_color(palette.info_fg)
                                .child(hint),
                        ),
                )
            })
            .child(conn_section)
            .child(auth_section)
            .child(
                div()
                    .w_full()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Use at least 8 characters; a longer or randomly generated passphrase is strongly recommended. The passphrase never leaves this device and is independent of the Master Password.",
                        "同步口令至少 8 位，强烈建议使用更长或随机生成的密码。口令不会上传，且与主密码相互独立。",
                    )),
            );

        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                Button::new("test-cloud-editor")
                    .small()
                    .outline()
                    .disabled(locked || self.cloud.testing)
                    .loading(self.cloud.testing)
                    .label(tr(lang, "Test Connection", "测试连接"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.test_cloud_editor(cx);
                    })),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("cancel-cloud-editor")
                            .small()
                            .ghost()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_cloud_editors(window, cx);
                            })),
                    )
                    .child(
                        Button::new("save-cloud")
                            .small()
                            .primary()
                            .label(tr(lang, "Save Destination", "保存目标"))
                            .disabled(!enabled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_cloud_config(window, cx)
                            })),
                    ),
            )
            .into_any_element();

        Some(
            modal_shell(
                "pref-cloud-editor-modal",
                px(560.0),
                viewport,
                &palette,
                header,
                body,
                Some(footer),
            )
            .into_any_element(),
        )
    }

    /// Unwired passphrase-rotation modal is intentionally hidden; kept as a stub because
    /// `settings_window/mod.rs` invokes it in `render_active_modal_overlay`.
    pub(super) fn render_cloud_rotation_modal(
        &self,
        _viewport: Size<Pixels>,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }
}
