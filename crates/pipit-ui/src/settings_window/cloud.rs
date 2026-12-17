use std::sync::Arc;

use chrono::{Local, TimeZone};
use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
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
use super::{BannerTone, SettingsWindow};
use crate::actions::ui_mono_font;
use crate::cloud_sync::{
    CloudOperation as Operation, CloudOperationKind as OperationKind, CloudSyncRuntime,
    build_cloud_engine, run_cloud_operation,
};
use crate::design_tokens::{
    FONT_CAPTION_PX, FONT_ITEM_PX, FONT_MICRO_PX, SPACE_1, SPACE_2, SPACE_3,
};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, inset_group_card, inset_group_divider, modal_shell, reset_secret_input,
    segmented_option, segmented_shell, setting_group_title, small_input, small_switch, status_chip,
    truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

#[derive(Default)]
pub(super) struct CloudPreferences {
    editor: Option<Editor>,
    review: Option<SyncReport>,
    choices: Decisions,
    rotation: Option<[Entity<InputState>; 2]>,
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
        VaultRecordKind::Snippet => tr(lang, "Snippet", "代码片段"),
        VaultRecordKind::Note => tr(lang, "Note", "笔记"),
        VaultRecordKind::KnownHost => tr(lang, "Known Host", "已知主机"),
        _ => kind.as_str(),
    }
}

fn format_last_sync(ms: u64, lang: ResolvedLanguage) -> String {
    let secs = (ms / 1000) as i64;
    if let Some(dt) = Local.timestamp_opt(secs, 0).single() {
        format!(
            "{} {}",
            tr(lang, "Last synced", "上次同步"),
            dt.format("%H:%M:%S")
        )
    } else {
        tr(lang, "Synced", "已同步").into()
    }
}

impl SettingsWindow {
    pub(super) fn has_open_cloud_editor(&self) -> bool {
        self.cloud.editor.is_some() || self.cloud.rotation.is_some()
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
        if let Some(inputs) = &self.cloud.rotation {
            for input in inputs {
                reset_secret_input(input, "", window, cx);
            }
        }
        self.cloud.review = None;
        self.cloud.choices.clear();
        self.cloud.rotation = None;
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
                    Ok(Ok(())) => this.set_banner(
                        BannerTone::Success,
                        tr(l, "Connection test succeeded.", "连接测试通过。"),
                    ),
                    Ok(Err(error)) => this.set_banner(BannerTone::Danger, error.to_string()),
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
                        "留空以保留已保存的凭证",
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
            self.set_banner(
                BannerTone::Info,
                tr(
                    self.lang(),
                    "Wait for the current cloud operation to finish.",
                    "请等待当前云同步操作完成后再修改目标。",
                ),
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
                        "无法读取已保存的云端凭证",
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
                    self.set_banner(
                        BannerTone::Success,
                        tr(
                            self.lang(),
                            "Cloud sync destination saved.",
                            "云同步目标已保存。",
                        ),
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
            let engine = build_cloud_engine(Arc::clone(&vault), &config, current.cloud_sync_scope)?;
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
                        this.set_banner(
                            BannerTone::Success,
                            tr(
                                lang,
                                "Legacy cloud data migrated and verified.",
                                "旧版云端数据已转换并验证，同步设置已迁移。",
                            ),
                        );
                    }
                    Ok(Err(error)) => this.set_banner(BannerTone::Danger, error.to_string()),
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
                            this.set_banner(
                                BannerTone::Warning,
                                tr(
                                    lang,
                                    "Concurrent changes detected. Choose how to resolve each conflict below.",
                                    "检测到并发修改，请在下方选择每项冲突的处理方式。",
                                ),
                            );
                        } else {
                            let msg = match kind {
                                OperationKind::Test => {
                                    tr(lang, "Cloud connection verified.", "云端连接测试通过。")
                                }
                                OperationKind::Sync => {
                                    tr(lang, "Cloud synchronization finished.", "云同步已完成。")
                                }
                                OperationKind::Push => {
                                    tr(lang, "Pushed local data to remote.", "已同步到远端。")
                                }
                                OperationKind::Restore => {
                                    tr(lang, "Restored selected data from remote.", "已从远端恢复。")
                                }
                                OperationKind::Resolve => tr(
                                    lang,
                                    "Conflict resolution applied and synced.",
                                    "冲突已解决并完成同步。",
                                ),
                                OperationKind::Rotate => tr(
                                    lang,
                                    "Synchronization passphrase rotated and verified.",
                                    "同步口令已轮换并验证通过。",
                                ),
                            };
                            this.set_banner(BannerTone::Success, msg);
                        }
                    }
                    Ok(Err(error)) => {
                        let msg = error.to_string();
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
        let locked = self.vault.status() != VaultStatus::Unlocked;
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
            .gap(px(16.0))
            .child(section_header(
                tr(lang, "Data & Cloud Sync", "数据与云同步"),
                tr(
                    lang,
                    "End-to-end encrypted Vault cloud sync.",
                    "端到端加密的保险库云同步。",
                ),
                &palette,
            ));

        // Legacy WebDAV one-click migration notice.
        if has_legacy_webdav {
            let legacy_url = self.settings.webdav_sync.endpoint_url.clone();
            page = page.child(
                inset_group_card(&palette).child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px(px(14.0))
                        .py(px(11.0))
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
                                        .text_size(px(FONT_ITEM_PX))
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
                                        .text_size(px(FONT_CAPTION_PX))
                                        .text_color(palette.text_secondary),
                                ),
                        )
                        .child(
                            Button::new("migrate-legacy-webdav")
                                .small()
                                .primary()
                                .disabled(locked)
                                .label(tr(lang, "Migrate…", "一键迁移…"))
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

        // Single-row compact 6-provider bar (no verbose descriptions)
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
                let bg_c = if is_editing {
                    palette.accent_soft
                } else if is_configured {
                    palette.accent_soft.opacity(0.6)
                } else {
                    palette.bg_2
                };
                let hover_border = palette.accent;
                v_flex()
                    .id(("cloud-provider", index))
                    .flex_1()
                    .min_w_0()
                    .py(px(10.0))
                    .px(px(6.0))
                    .gap(px(5.0))
                    .items_center()
                    .justify_center()
                    .rounded(palette.radius_card())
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
                                    .text_size(px(FONT_MICRO_PX))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if highlighted {
                                        palette.accent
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
                            .text_size(px(FONT_CAPTION_PX + 0.5))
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
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .p(px(10.0))
                                .gap(px(6.0))
                                .children(provider_tiles),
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
                    tr(lang, "Vault Locked", "保险库已锁定"),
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
                                    .px(px(16.0))
                                    .py(px(14.0))
                                    .gap(px(12.0))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(12.0))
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
                                                            .text_color(palette.accent),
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
                                                                .text_size(px(FONT_ITEM_PX + 1.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(palette.text_primary),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .flex_shrink_0()
                                                                    .items_center()
                                                                    .gap(px(6.0))
                                                                    .child(
                                                                        status_chip(
                                                                            config.filename.clone(),
                                                                            StatusChip::Neutral,
                                                                            &palette,
                                                                        )
                                                                        .font_family(ui_mono_font()),
                                                                    )
                                                                    .child(sync_chip),
                                                            ),
                                                    )
                                                    .child(
                                                        truncate_text(config.endpoint.clone())
                                                            .font_family(ui_mono_font())
                                                            .text_size(px(FONT_CAPTION_PX))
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
                                                .text_size(px(FONT_CAPTION_PX))
                                                .text_color(palette.danger_fg)
                                                .child(err),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(SPACE_2))
                                            .child(
                                                h_flex()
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
                                                                "同步到远端",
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
                                                                "从远端恢复",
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
                                                    .ghost()
                                                    .disabled(!enabled)
                                                    .label(tr(lang, "Remove", "移除目标"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        let l = this.lang();
                                                        let shared =
                                                            CloudSyncRuntime::shared_or_detached(cx);
                                                        let Ok(_guard) =
                                                            shared.sync_lock.try_lock()
                                                        else {
                                                            this.set_banner(
                                                                BannerTone::Info,
                                                                tr(
                                                                    l,
                                                                    "Wait for the current operation to finish.",
                                                                    "请等待当前云同步操作完成后再移除目标。",
                                                                ),
                                                            );
                                                            return;
                                                        };
                                                        let old_id = this
                                                            .settings
                                                            .cloud_destination
                                                            .as_ref()
                                                            .map(|d| d.id);
                                                        this.clear_cloud_inputs(window, cx);
                                                        this.cloud.editor = None;
                                                        if this.mutate_settings(cx, |s| {
                                                            s.cloud_destination = None;
                                                            s.cloud_auto_sync.enabled = false;
                                                        }) {
                                                            if let Some(id) = old_id {
                                                                let _ = this
                                                                    .vault
                                                                    .delete_cloud_destination_data(
                                                                        id,
                                                                    );
                                                            }
                                                            CloudSyncRuntime::shared_or_detached(
                                                                cx,
                                                            )
                                                            .clear_for_removed_destination();
                                                            this.set_banner(
                                                                BannerTone::Info,
                                                                tr(
                                                                    l,
                                                                    "Cloud destination removed.",
                                                                    "已移除云同步目标。",
                                                                ),
                                                            );
                                                        }
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::CloudAutoSync,
                                tr(lang, "Sync unlocked Vault automatically.", "解锁后按周期自动同步。"),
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
                                        tr(lang, "Remote check frequency.", "检查远端更新的时间间隔。"),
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
        ); 5] = [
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
                tr(lang, "Snippets", "快捷命令"),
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
                                .px(px(14.0))
                                .py(px(12.0))
                                .gap(px(10.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(SPACE_2))
                                        .child(
                                            truncate_text(tr(
                                                lang,
                                                "Choose Vault categories included in cloud sync.",
                                                "选择参与云同步与恢复的保险库数据类别。",
                                            ))
                                            .text_size(px(FONT_CAPTION_PX))
                                            .text_color(palette.text_muted),
                                        )
                                        .child(status_chip(
                                            if enabled_scope_count == 0 {
                                                tr(lang, "Select at least 1", "请至少选 1 项")
                                                    .to_string()
                                            } else if lang.is_zh() {
                                                format!("已选 {enabled_scope_count} / 5")
                                            } else {
                                                format!("{enabled_scope_count} / 5")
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
                                                    .text_size(px(FONT_ITEM_PX))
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
                        .px(px(14.0))
                        .py(px(11.0))
                        .child(
                            div()
                                .text_size(px(FONT_ITEM_PX))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(format!(
                                    "{} · {}",
                                    record_kind_label(conflict.kind, lang),
                                    conflict.label
                                )),
                        )
                        .children(conflict.fields.iter().map(|field| {
                            v_flex()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .text_size(px(FONT_CAPTION_PX))
                                        .text_color(palette.text_muted)
                                        .child(field.name.clone()),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(SPACE_2))
                                        .items_start()
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(px(FONT_CAPTION_PX))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(lang, "Local", "本地")),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(FONT_ITEM_PX))
                                                        .text_color(palette.text_primary)
                                                        .child(field.local.clone()),
                                                ),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(px(FONT_CAPTION_PX))
                                                        .text_color(palette.text_muted)
                                                        .child(tr(lang, "Remote", "远端")),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(FONT_ITEM_PX))
                                                        .text_color(palette.text_primary)
                                                        .child(field.remote.clone()),
                                                ),
                                        ),
                                )
                        }))
                        .child(
                            h_flex().gap(px(SPACE_2)).children(
                                decisions
                                    .into_iter()
                                    .enumerate()
                                    .filter(|(_, (choice, _))| {
                                        *choice != Resolution::Both
                                            || (matches!(
                                                key.0,
                                                VaultRecordKind::Note | VaultRecordKind::Snippet
                                            ) && !conflict
                                                .fields
                                                .iter()
                                                .any(|f| f.name == "deleted"))
                                    })
                                    .map(|(choice_index, (choice, label))| {
                                        let picked = self.cloud.choices.get(&key) == Some(&choice);
                                        let mut btn = Button::new((
                                            "cloud-conflict",
                                            index * 3 + choice_index,
                                        ))
                                        .small()
                                        .disabled(running)
                                        .label(label);
                                        btn = if picked { btn.primary() } else { btn.outline() };
                                        btn.on_click(cx.listener(move |this, _, _, cx| {
                                            this.cloud.choices.insert(key, choice);
                                            cx.notify();
                                        }))
                                    }),
                            ),
                        ),
                );
            }
            let report_for_apply = report.clone();
            conflicts_card = conflicts_card.child(inset_group_divider(&palette)).child(
                h_flex()
                    .w_full()
                    .px(px(14.0))
                    .py(px(11.0))
                    .justify_end()
                    .child(
                        Button::new("apply-cloud-conflicts")
                            .small()
                            .primary()
                            .disabled(
                                !enabled || self.cloud.choices.len() != report.conflicts.len(),
                            )
                            .label(tr(lang, "Apply Resolutions", "应用冲突处理"))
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

        let field_block = |label: &str, state: &Entity<InputState>, is_secret: bool| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(SPACE_1))
                .child(
                    div()
                        .text_size(px(FONT_CAPTION_PX))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(label.to_string()),
                )
                .child(if is_secret {
                    small_input(state).mask_toggle()
                } else {
                    small_input(state)
                })
        };

        let two_col = |left: Div, right: Div| {
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_3))
                .child(left)
                .child(right)
        };

        let provider_hint = if provider.is_git() {
            Some(tr(
                lang,
                "Use an HTTPS Git repository URL. Ensure `git` is available on your system PATH.",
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
                    .text_size(px(FONT_MICRO_PX))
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
            .p(px(12.0))
            .gap(px(SPACE_3))
            .rounded(palette.radius_card())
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
                            .text_size(px(FONT_MICRO_PX))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                lang,
                                "AUTHENTICATION & E2E ENCRYPTION",
                                "账号凭证与端到端加密",
                            )),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .when(has_saved_secret, |row| {
                                row.child(status_chip(
                                    tr(lang, "Credentials Saved", "已保存凭证"),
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
            auth_section = auth_section.child(two_col(
                field_block(
                    tr(
                        lang,
                        "OAuth Access Token (appDataFolder)",
                        "Drive OAuth 访问令牌",
                    ),
                    &editor.token,
                    true,
                ),
                field_block(
                    tr(lang, "End-to-End Sync Passphrase", "端到端同步加密口令"),
                    &editor.passphrase,
                    true,
                ),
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
                                    .text_color(palette.accent),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(FONT_ITEM_PX + 1.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "{} · {}",
                                        tr(lang, "Configure", "配置"),
                                        provider.label()
                                    )),
                            )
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
                                .text_size(px(FONT_CAPTION_PX))
                                .text_color(palette.info_fg)
                                .child(hint),
                        ),
                )
            })
            .child(conn_section)
            .child(auth_section);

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

    pub(super) fn render_cloud_rotation_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let [first, second] = self.cloud.rotation.as_ref()?;
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let locked = self.vault.status() != VaultStatus::Unlocked;
        let running = self.cloud.running.is_some();
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let operation_busy = running || shared.sync_lock.try_lock().is_err();
        let enabled = !operation_busy && !locked;

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3))
            .child(
                div()
                    .text_size(px(FONT_ITEM_PX + 1.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(tr(lang, "Rotate Sync Passphrase", "轮换端到端同步口令")),
            )
            .child(
                Button::new("close-cloud-rotation")
                    .ghost()
                    .xsmall()
                    .icon(SettingsIcon::Close.icon())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clear_cloud_inputs(window, cx);
                        cx.notify();
                    })),
            );

        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(12.0))
            .when_some(self.render_status_banner(&palette, cx), |col, b| {
                col.child(b)
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_3))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(tr(lang, "New Passphrase", "新同步口令")),
                            )
                            .child(small_input(first).mask_toggle()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(tr(lang, "Confirm Passphrase", "确认新口令")),
                            )
                            .child(small_input(second).mask_toggle()),
                    ),
            );

        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("cancel-cloud-rotation")
                    .small()
                    .ghost()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clear_cloud_inputs(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("confirm-cloud-rotation")
                    .small()
                    .primary()
                    .disabled(!enabled)
                    .label(tr(lang, "Rotate & Verify", "轮换并验证"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some([first, second]) = &this.cloud.rotation {
                            let new = SecretText::new(first.read(cx).value().to_string());
                            if new.expose().chars().count() < 8 {
                                this.set_banner(
                                    BannerTone::Warning,
                                    tr(
                                        this.lang(),
                                        "Use a synchronization passphrase of at least 8 characters.",
                                        "同步口令长度至少为 8 个字符。",
                                    ),
                                );
                                cx.notify();
                                return;
                            }
                            if new.expose() != second.read(cx).value().as_ref() {
                                this.set_banner(
                                    BannerTone::Warning,
                                    tr(
                                        this.lang(),
                                        "Passphrases do not match.",
                                        "两次输入的口令不一致。",
                                    ),
                                );
                                cx.notify();
                                return;
                            }
                            reset_secret_input(first, "", window, cx);
                            reset_secret_input(second, "", window, cx);
                            this.cloud.rotation = None;
                            this.start_cloud(Operation::Rotate(new), cx);
                        }
                    })),
            )
            .into_any_element();

        Some(
            modal_shell(
                "pref-cloud-rotation-modal",
                px(480.0),
                viewport,
                &palette,
                header,
                body,
                Some(footer),
            )
            .into_any_element(),
        )
    }
}
