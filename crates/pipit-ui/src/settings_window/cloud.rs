use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Local, TimeZone};
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::cloud::{CloudDestination, CloudProvider, CloudSyncMode, CloudSyncScope};
use pipit_core::{ResolvedLanguage, SecretText, SyncStatus, VaultRecordKind, VaultStatus};
use pipit_sync::{CloudCredentials, Decisions, Resolution, SyncReport, cloud_remote};
use pipit_ui_controls::Button;
use uuid::Uuid;

use super::icons::SettingsIcon;
use super::panes::section_header;
use super::search::SettingItem;
use super::{BannerTone, SettingsWindow, settings_input};
use crate::actions::ui_mono_font;
use crate::cloud_sync::{
    CloudOperation as Operation, CloudOperationKind as OperationKind, CloudSyncRuntime,
    build_cloud_engine, localize_cloud_sync_error, run_cloud_operation, run_sync_all_enabled,
};
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::smooth_scroll::SmoothScrollExt;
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
    /// Currently selected destination whose conflicts are shown in the review card.
    conflict_target: Option<Uuid>,
    /// Per-destination manual review reports returned by the last explicit action.
    manual_reviews: BTreeMap<Uuid, SyncReport>,
    /// Per-destination resolution choices keyed by destination UUID.
    review_choices: BTreeMap<Uuid, Decisions>,
    /// Currently running single-destination operation `(token, dest_id)`.
    running: Option<(Uuid, Uuid)>,
    /// Whether a global "Sync All" operation is running.
    syncing_all: bool,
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
    use pipit_core::cloud::{CloudSyncMode, CloudSyncScope};
    use pipit_vault::VaultService;
    use std::prelude::rust_2024::test;
    use std::sync::Arc;

    #[gpui_kit::test]
    fn all_six_providers_coexist_save_and_reopen_their_configuration(cx: &mut TestAppContext) {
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
            for (idx, provider) in CloudProvider::ALL.into_iter().enumerate() {
                settings.update(cx, |this, cx| {
                    let mut config = CloudDestination::for_provider(provider);
                    config.name = format!("Service {}", idx + 1);
                    config.mode = if idx % 2 == 0 {
                        CloudSyncMode::Bidirectional
                    } else {
                        CloudSyncMode::MirrorPush
                    };
                    config.sync_scope = (idx == 1).then_some(CloudSyncScope {
                        credentials: false,
                        ..Default::default()
                    });
                    config.endpoint = if provider == CloudProvider::Gist {
                        "https://gist.github.com/example-id.git".into()
                    } else if provider.is_git() {
                        "https://git.example.com/user/vault.git".into()
                    } else {
                        format!("https://cloud-{}.example.com/pipit", idx + 1)
                    };
                    config.username = "fixture".into();
                    config.bucket = "fixture-bucket".into();
                    this.edit_cloud(config, true, None, false, window, cx);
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
                    assert_eq!(this.settings.cloud_destinations.len(), idx + 1);
                    let saved = this.settings.cloud_destinations[idx].clone();
                    assert_eq!(saved.provider, provider);
                    assert_eq!(saved.name, format!("Service {}", idx + 1));
                    assert!(vault.load_cloud_secret(saved.id).unwrap().is_some());
                    assert!(vault.load_cloud_passphrase(saved.id).unwrap().is_some());
                    this.edit_cloud(saved, false, None, false, window, cx);
                    this.save_cloud_config(window, cx);
                    assert!(
                        this.cloud.editor.is_none(),
                        "blank credential edit failed for {}",
                        provider.label()
                    );
                });
                window.render_frame(cx);
                assert_eq!(store.snapshot().cloud_destinations.len(), idx + 1);
                assert_eq!(store.snapshot().cloud_destinations[idx].provider, provider);
            }
        })
        .unwrap();
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }

    #[gpui_kit::test]
    fn uninitialized_cloud_sync_opens_setup_modal_and_disables_controls_until_initialized(
        cx: &mut TestAppContext,
    ) {
        use pipit_core::VaultStatus;
        use std::time::{Duration, Instant};

        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        store
            .update(|s| {
                s.reduce_motion = true;
                let mut dest = CloudDestination::for_provider(CloudProvider::WebDav);
                dest.endpoint = "https://dav.example.com/pipit".into();
                s.cloud_destinations.push(dest);
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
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
            window.render_frame(cx);
            assert!(settings.read(cx).vault_setup_open);
            assert!(window.find("vault-setup-why").visible());
            assert!(window.find("vault-setup-password").visible());
            assert!(window.find("vault-setup-confirm").visible());

            // Dismissing the setup modal leaves every Cloud Sync control disabled.
            window.click("vault-setup-cancel", cx);
            window.render_frame(cx);
            assert!(!settings.read(cx).vault_setup_open);
            window.click("cloud-scope-hosts", cx);
            window.click(("cloud-provider", 0usize), cx);
            window.click(("cloud-edit", 0usize), cx);
            window.click(("cloud-enable-toggle", 0usize), cx);
            window.render_frame(cx);
            assert!(store.snapshot().cloud_sync_scope.hosts);
            assert!(store.snapshot().cloud_destinations[0].enabled);
            assert!(!settings.read(cx).has_open_cloud_editor());

            // Clicking Cloud Sync in the nav re-opens the shared setup modal.
            window.click("pref-nav-cloud", cx);
            window.render_frame(cx);
            assert!(settings.read(cx).vault_setup_open);

            let (pw_input, confirm_input) = {
                let s = settings.read(cx);
                (
                    s.vault_setup_password_input.clone(),
                    s.vault_setup_confirm_input.clone(),
                )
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
                && cx.update(|cx| !settings.read(cx).vault_setup_open)
            {
                break;
            }
            assert!(Instant::now() < deadline, "vault setup did not complete");
            runtime.block_on(async {
                tokio::time::sleep(Duration::from_millis(10)).await;
            });
        }

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("cloud-scope-hosts", cx);
            window.render_frame(cx);
            assert!(!store.snapshot().cloud_sync_scope.hosts);
            window.click(("cloud-provider", 0usize), cx);
            window.render_frame(cx);
            assert!(settings.read(cx).has_open_cloud_editor());
            window.remove_window();
        })
        .unwrap();
    }
}

struct Editor {
    config: CloudDestination,
    is_new: bool,
    name: Entity<InputState>,
    mode: CloudSyncMode,
    auto_enabled: bool,
    auto_interval_secs: u64,
    use_custom_scope: bool,
    custom_scope: CloudSyncScope,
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

fn unique_destination_name(provider: CloudProvider, existing: &[CloudDestination]) -> String {
    let base = provider.short_label();
    if !existing
        .iter()
        .any(|d| d.display_name().eq_ignore_ascii_case(base))
    {
        return base.to_owned();
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{base} {index}");
        if !existing
            .iter()
            .any(|d| d.display_name().eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
        index += 1;
    }
}

fn interval_short_label(secs: u64, lang: ResolvedLanguage) -> String {
    match secs {
        60 => tr(lang, "1m", "1 分钟").into(),
        300 => tr(lang, "5m", "5 分钟").into(),
        900 => tr(lang, "15m", "15 分钟").into(),
        1800 => tr(lang, "30m", "30 分钟").into(),
        3600 => tr(lang, "1h", "1 小时").into(),
        other if other >= 3600 => format!("{}h", other / 3600),
        other => format!("{}m", (other / 60).max(1)),
    }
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
        format!("{} {}", tr(lang, "Synced", "同步于"), stamp)
    } else {
        tr(lang, "Synced", "已同步").into()
    }
}

fn scope_items(
    lang: ResolvedLanguage,
    scope: CloudSyncScope,
) -> [(&'static str, &'static str, bool, fn(&mut CloudSyncScope)); 7] {
    [
        (
            "hosts",
            tr(lang, "Hosts & Groups", "主机信息与分组"),
            scope.hosts,
            |sc| sc.hosts = !sc.hosts,
        ),
        (
            "credentials",
            tr(lang, "Passwords & Keys", "主机密码与密钥"),
            scope.credentials,
            |sc| sc.credentials = !sc.credentials,
        ),
        (
            "snippets",
            tr(lang, "Snippets", "快捷片段"),
            scope.snippets,
            |sc| sc.snippets = !sc.snippets,
        ),
        ("notes", tr(lang, "Notes", "笔记库"), scope.notes, |sc| {
            sc.notes = !sc.notes
        }),
        (
            "known-hosts",
            tr(lang, "Known Hosts", "已知主机指纹"),
            scope.known_hosts,
            |sc| sc.known_hosts = !sc.known_hosts,
        ),
        (
            "ai-keys",
            tr(lang, "AI Services & API Keys", "AI 服务与 API Key"),
            scope.ai_keys,
            |sc| sc.ai_keys = !sc.ai_keys,
        ),
        (
            "mcp-token",
            tr(lang, "MCP Fixed Token", "MCP 固定令牌"),
            scope.mcp_token,
            |sc| sc.mcp_token = !sc.mcp_token,
        ),
    ]
}

impl SettingsWindow {
    pub(crate) fn has_open_cloud_editor(&self) -> bool {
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
        self.cloud.manual_reviews.clear();
        self.cloud.review_choices.clear();
        self.cloud.conflict_target = None;
        self.cloud.running = None;
        self.cloud.syncing_all = false;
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
                    Ok(Ok(())) => {
                        this.show_toast(BannerTone::Success, tr(l, "Connected", "连接成功"), cx)
                    }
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
        cx.notify();
    }

    fn edit_cloud(
        &mut self,
        config: CloudDestination,
        is_new: bool,
        prefill_token: Option<String>,
        migrating_legacy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        let lang = self.lang();
        let placeholder = endpoint_placeholder(config.provider);
        let name_default = if !config.name.trim().is_empty() {
            config.name.clone()
        } else if is_new {
            unique_destination_name(config.provider, &self.settings.cloud_destinations)
        } else {
            config.provider.label().to_owned()
        };
        let token_val = prefill_token.unwrap_or_default();
        let use_custom_scope = config.sync_scope.is_some();
        let custom_scope = config.sync_scope.unwrap_or(self.settings.cloud_sync_scope);
        self.cloud.migrating_legacy_webdav = migrating_legacy;
        self.cloud.editor = Some(Editor {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(config.provider.label())
                    .default_value(name_default)
            }),
            mode: config.mode,
            auto_enabled: config.auto_sync.enabled,
            auto_interval_secs: config.auto_sync.interval_secs.clamp(60, 86_400),
            use_custom_scope,
            custom_scope,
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
            is_new,
        });
        cx.notify();
    }

    fn save_cloud_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let Ok(_guard) = shared.sync_lock.try_lock() else {
            self.show_toast(
                BannerTone::Info,
                tr(self.lang(), "Please wait", "请稍候"),
                cx,
            );
            return;
        };
        let Some(editor) = &self.cloud.editor else {
            return;
        };
        let value = |state: &Entity<InputState>| state.read(cx).value().trim().to_owned();
        let mut config = editor.config.clone();
        let is_new = editor.is_new;
        config.name = value(&editor.name);
        config.mode = editor.mode;
        config.auto_sync.enabled = editor.auto_enabled;
        config.auto_sync.interval_secs = editor.auto_interval_secs.clamp(60, 86_400);
        config.sync_scope = editor.use_custom_scope.then_some(editor.custom_scope);
        config.endpoint = value(&editor.endpoint);
        config.filename = value(&editor.filename);
        config.username = value(&editor.username);
        config.branch = value(&editor.branch);
        config.bucket = value(&editor.bucket);
        config.region = value(&editor.region);
        let lang = self.lang();
        if editor.use_custom_scope && !editor.custom_scope.any_enabled() {
            self.set_banner(
                BannerTone::Danger,
                tr(
                    lang,
                    "Select at least one sync content category.",
                    "自定义同步范围至少选择 1 项数据类别。",
                ),
            );
            cx.notify();
            return;
        }
        let original_id = config.id;
        let previous_saved = if is_new {
            None
        } else {
            self.settings
                .cloud_destinations
                .iter()
                .find(|d| d.id == original_id)
                .cloned()
        };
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
        let destination_changed = previous_saved
            .as_ref()
            .is_some_and(|saved| !saved.same_location(&config) || passphrase_changed);
        if destination_changed {
            config.id = Uuid::new_v4();
        }
        let saved_secret = self.vault.load_cloud_secret(config.id).ok().flatten();
        let saved_passphrase = self.vault.load_cloud_passphrase(config.id).ok().flatten();
        let prepared_id = config.id;
        let same_endpoint_prev = previous_saved
            .as_ref()
            .is_some_and(|saved| saved.endpoint == config.endpoint);
        let result = (|| -> Result<CloudDestination, String> {
            let source_id = if destination_changed && same_endpoint_prev {
                original_id
            } else {
                config.id
            };
            let mut credentials: CloudCredentials = self
                .vault
                .load_cloud_secret(source_id)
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
                    .load_cloud_passphrase(source_id)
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
                    self.start_legacy_cloud_migration(config, original_id, cx);
                    return;
                }
                let new_id = config.id;
                let active_config = config.clone();
                if self.mutate_settings(cx, move |s| {
                    if let Some(slot) = s
                        .cloud_destinations
                        .iter_mut()
                        .find(|d| d.id == original_id)
                    {
                        *slot = config;
                    } else {
                        s.cloud_destinations.push(config);
                    }
                }) {
                    if let Some(prev) = previous_saved
                        && prev.id != new_id
                    {
                        let _ = self.vault.delete_cloud_destination_data(prev.id);
                        shared.remove_destination(prev.id);
                        self.cloud.manual_reviews.remove(&prev.id);
                        self.cloud.review_choices.remove(&prev.id);
                        if self.cloud.conflict_target == Some(prev.id) {
                            self.cloud.conflict_target = None;
                        }
                    }
                    self.clear_cloud_inputs_only(window, cx);
                    self.cloud.editor = None;
                    self.cloud.migrating_legacy_webdav = false;
                    shared.activate_destination(&active_config);
                    shared.notify_wake();
                    self.show_toast(BannerTone::Success, tr(self.lang(), "Saved", "已保存"), cx);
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

    fn clear_cloud_inputs_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.cloud.editor {
            for input in [&editor.token, &editor.s3_secret, &editor.passphrase] {
                reset_secret_input(input, "", window, cx);
            }
        }
        self.cloud.testing = false;
    }

    fn start_legacy_cloud_migration(
        &mut self,
        config: CloudDestination,
        original_id: Uuid,
        cx: &mut Context<Self>,
    ) {
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let shared_task = Arc::clone(&shared);
        let vault = Arc::clone(&self.vault);
        let store = Arc::clone(&self.settings_store);
        let legacy = self.settings.webdav_sync.clone();
        let token = Uuid::new_v4();
        let target_id = config.id;
        self.cloud.running = Some((token, target_id));
        let task = self.tokio_handle.spawn(async move {
            let _guard = shared_task.sync_lock.lock().await;
            let current = store.snapshot();
            if current.webdav_sync != legacy {
                return Err(pipit_sync::SyncError::Config(
                    "The legacy cloud configuration changed".into(),
                ));
            }
            let mut persisted = config.clone();
            persisted.auto_sync.enabled = false;
            store
                .update(|settings| {
                    if let Some(slot) = settings
                        .cloud_destinations
                        .iter_mut()
                        .find(|d| d.id == original_id || d.id == persisted.id)
                    {
                        *slot = persisted.clone();
                    } else {
                        settings.cloud_destinations.push(persisted.clone());
                    }
                })
                .map_err(|error| pipit_sync::SyncError::Config(error.to_string()))?;
            let scope = shared_task.activate_destination(&persisted);
            let effective_scope = persisted.effective_scope(current.cloud_sync_scope);
            let engine = build_cloud_engine(
                Arc::clone(&vault),
                Arc::clone(&store),
                &persisted,
                effective_scope,
            )?;
            engine.migrate_legacy_container().await?;
            let report = engine.sync_once().await?;
            let mut committed = false;
            store
                .update(|settings| {
                    if settings.webdav_sync != legacy {
                        return;
                    }
                    if let Some(slot) = settings
                        .cloud_destinations
                        .iter_mut()
                        .find(|d| d.id == persisted.id)
                    {
                        if legacy.enabled {
                            slot.auto_sync.enabled = true;
                            slot.auto_sync.interval_secs =
                                legacy.auto_sync_interval_secs.clamp(60, 86_400);
                        }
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
                shared_task.record_sync_report(persisted.id, scope, Some(report.clone()));
            } else {
                shared_task.clear_for_locked_vault();
            }
            shared_task.notify_wake();
            Ok::<_, pipit_sync::SyncError>(report)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.cloud.running != Some((token, target_id)) {
                    return;
                }
                this.cloud.running = None;
                let lang = this.lang();
                match result {
                    Ok(Ok(_)) => {
                        this.settings = (*this.settings_store.snapshot()).clone();
                        this.cloud.editor = None;
                        this.cloud.migrating_legacy_webdav = false;
                        this.show_toast(BannerTone::Success, tr(lang, "Migrated", "迁移完成"), cx);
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

    fn start_cloud(&mut self, dest_id: Uuid, operation: Operation, cx: &mut Context<Self>) {
        if self.cloud.running.is_some()
            || self.cloud.syncing_all
            || self.vault.status() != VaultStatus::Unlocked
        {
            return;
        }
        let Some(config) = self
            .settings
            .cloud_destinations
            .iter()
            .find(|d| d.id == dest_id)
            .cloned()
        else {
            return;
        };
        let vault = Arc::clone(&self.vault);
        let settings_store = Arc::clone(&self.settings_store);
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let token = Uuid::new_v4();
        let generation = shared.activate_destination(&config);
        self.cloud.running = Some((token, dest_id));
        let shared_task = Arc::clone(&shared);
        let task = self.tokio_handle.spawn(run_cloud_operation(
            shared_task,
            settings_store,
            vault,
            config,
            generation,
            operation,
        ));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if result.is_err() {
                shared.record_sync_error(
                    dest_id,
                    generation,
                    "Cloud synchronization was interrupted".into(),
                );
            }
            let _ = this.update(cx, |this, cx| {
                if this.cloud.running != Some((token, dest_id)) {
                    return;
                }
                this.cloud.running = None;
                if this.vault.status() != VaultStatus::Unlocked {
                    return;
                }
                let lang = this.lang();
                match result {
                    Ok(Ok((kind, report))) => {
                        if let Some(report) = report.filter(|r| !r.conflicts.is_empty()) {
                            this.cloud.manual_reviews.insert(dest_id, report);
                            this.cloud.review_choices.remove(&dest_id);
                            this.cloud.conflict_target = Some(dest_id);
                            this.show_toast(
                                BannerTone::Warning,
                                tr(lang, "Conflicts found", "有冲突需处理"),
                                cx,
                            );
                        } else {
                            this.cloud.manual_reviews.remove(&dest_id);
                            this.cloud.review_choices.remove(&dest_id);
                            if this.cloud.conflict_target == Some(dest_id) {
                                this.cloud.conflict_target = None;
                            }
                            let msg = match kind {
                                OperationKind::Test => tr(lang, "Connected", "连接成功"),
                                OperationKind::Sync => tr(lang, "Sync complete", "同步完成"),
                                OperationKind::Push => tr(lang, "Pushed", "已推送"),
                                OperationKind::Restore => tr(lang, "Restored", "已恢复"),
                                OperationKind::Resolve => tr(lang, "Resolved", "冲突已解决"),
                                OperationKind::Rotate => {
                                    tr(lang, "Passphrase rotated", "口令已轮换")
                                }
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

    fn start_sync_all(&mut self, cx: &mut Context<Self>) {
        if self.cloud.running.is_some()
            || self.cloud.syncing_all
            || self.vault.status() != VaultStatus::Unlocked
        {
            return;
        }
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let settings_store = Arc::clone(&self.settings_store);
        let vault = Arc::clone(&self.vault);
        self.cloud.syncing_all = true;
        let task = self
            .tokio_handle
            .spawn(run_sync_all_enabled(shared, settings_store, vault));
        cx.spawn(async move |this, cx| {
            let summary = task.await;
            let _ = this.update(cx, |this, cx| {
                this.cloud.syncing_all = false;
                if this.vault.status() != VaultStatus::Unlocked {
                    cx.notify();
                    return;
                }
                let lang = this.lang();
                match summary {
                    Ok(summary) => {
                        if summary.conflicts > 0 {
                            let msg = if lang.is_zh() {
                                format!(
                                    "已完成 {} 个，{} 个存在冲突，{} 个失败",
                                    summary.succeeded, summary.conflicts, summary.failed
                                )
                            } else {
                                format!(
                                    "{} synced, {} conflicted, {} failed",
                                    summary.succeeded, summary.conflicts, summary.failed
                                )
                            };
                            this.show_toast(BannerTone::Warning, msg, cx);
                        } else if summary.failed > 0 {
                            let msg = if lang.is_zh() {
                                format!(
                                    "已完成 {} 个，{} 个失败",
                                    summary.succeeded, summary.failed
                                )
                            } else {
                                format!("{} synced, {} failed", summary.succeeded, summary.failed)
                            };
                            this.show_toast(BannerTone::Warning, msg, cx);
                        } else {
                            this.show_toast(
                                BannerTone::Success,
                                tr(lang, "All services synced", "全部服务已同步"),
                                cx,
                            );
                        }
                    }
                    Err(_) => {
                        this.set_banner(
                            BannerTone::Danger,
                            tr(
                                lang,
                                "Cloud synchronization was interrupted.",
                                "云同步操作已中断。",
                            ),
                        );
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
        let running_target = self.cloud.running.map(|(_, id)| id);
        let syncing_all = self.cloud.syncing_all;
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let live_snapshot = shared.snapshot();
        let operation_busy =
            running_target.is_some() || syncing_all || shared.sync_lock.try_lock().is_err();
        let enabled_global = !operation_busy && !locked;
        let has_legacy_webdav = !self.settings.webdav_sync.endpoint_url.trim().is_empty();
        let destinations = &self.settings.cloud_destinations;
        let default_scope = self.settings.cloud_sync_scope;
        let enabled_dest_count = destinations.iter().filter(|d| d.enabled).count();

        let mut page = v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "Cloud Sync", "云同步"),
                tr(
                    lang,
                    "Configure end-to-end encrypted cloud sync and backup destinations.",
                    "配置一个或多个端到端加密的云同步与异地备份服务。",
                ),
                &palette,
            ));

        if vault_status == VaultStatus::Locked {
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
                                .child(tr(lang, "Unlock the Workspace First", "请先解锁工作台")),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "Cloud credentials and the synchronization passphrase are stored inside the encrypted Vault. Unlock the workspace before configuring or restoring cloud sync.",
                                    "云服务凭据与同步口令保存在加密保险库中，请先解锁工作台后再配置或恢复云同步。",
                                )),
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
                                .disabled(!enabled_global)
                                .label(tr(lang, "Migrate…", "一键迁移"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.vault.status() != VaultStatus::Unlocked {
                                        return;
                                    }
                                    let wd = &this.settings.webdav_sync;
                                    let existing = this
                                        .settings
                                        .cloud_destinations
                                        .iter()
                                        .find(|config| {
                                            config.provider == CloudProvider::WebDav
                                                && config.endpoint == wd.endpoint_url
                                        })
                                        .cloned();
                                    let is_new = existing.is_none();
                                    let mut config = existing.unwrap_or_else(|| {
                                        CloudDestination::for_provider(CloudProvider::WebDav)
                                    });
                                    config.endpoint = wd.endpoint_url.clone();
                                    if !wd.remote_filename.trim().is_empty() {
                                        config.filename = wd.remote_filename.clone();
                                    }
                                    config.username = wd.username.clone();
                                    let pw = this.vault.load_webdav_password().ok().flatten();
                                    this.edit_cloud(config, is_new, pw, true, window, cx);
                                })),
                        ),
                ),
            );
        }

        // Configured services list card
        let mut services_card = inset_group_card(&palette);
        if destinations.is_empty() {
            services_card = services_card.child(
                v_flex()
                    .w_full()
                    .px(palette.style.inset_row_px())
                    .py(px(18.0))
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                lang,
                                "No cloud sync services configured yet.",
                                "尚未配置任何云同步服务。",
                            )),
                    )
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "Select a provider below to add your first encrypted destination.",
                                "点击下方任意服务类型，即可添加首个加密同步目标。",
                            )),
                    ),
            );
        } else {
            for (idx, config) in destinations.iter().enumerate() {
                if idx > 0 {
                    services_card = services_card.child(inset_group_divider(&palette));
                }
                let dest_id = config.id;
                let dest_state = live_snapshot.for_destination(dest_id);
                let syncing_this = running_target == Some(dest_id)
                    || dest_state.is_some_and(|s| matches!(s.status, SyncStatus::Syncing));
                let effective_scope = config.effective_scope(default_scope);
                let can_transfer = enabled_global && effective_scope.any_enabled();
                let is_push_only = config.mode == CloudSyncMode::MirrorPush;
                let sync_chip = if !config.enabled {
                    status_chip(tr(lang, "Paused", "已停用"), StatusChip::Neutral, &palette)
                } else if syncing_this {
                    status_chip(
                        tr(lang, "Syncing…", "同步中…"),
                        StatusChip::Accent,
                        &palette,
                    )
                } else if locked {
                    status_chip(
                        if vault_status == VaultStatus::Uninitialized {
                            tr(lang, "No Master Key", "未设主密码")
                        } else {
                            tr(lang, "Locked", "已锁定")
                        },
                        StatusChip::Warn,
                        &palette,
                    )
                } else if let Some(state) = dest_state {
                    match &state.status {
                        SyncStatus::Synced => status_chip(
                            state
                                .last_sync_ms
                                .map(|ms| format_last_sync(ms, lang))
                                .unwrap_or_else(|| tr(lang, "Synced", "已同步").into()),
                            StatusChip::Ok,
                            &palette,
                        ),
                        SyncStatus::Conflict(count) => status_chip(
                            if lang.is_zh() {
                                format!("{count} 个冲突")
                            } else {
                                format!("{count} Conflict")
                            },
                            StatusChip::Warn,
                            &palette,
                        ),
                        SyncStatus::Offline(_) => status_chip(
                            tr(lang, "Sync Error", "同步失败"),
                            StatusChip::Error,
                            &palette,
                        ),
                        SyncStatus::Disabled | SyncStatus::Syncing => {
                            status_chip(tr(lang, "Ready", "已就绪"), StatusChip::Neutral, &palette)
                        }
                    }
                } else {
                    status_chip(tr(lang, "Ready", "已就绪"), StatusChip::Neutral, &palette)
                };

                let last_error = if config.enabled && !locked {
                    dest_state.and_then(|s| s.last_error.clone())
                } else {
                    None
                };
                let conflict_count = if config.enabled && !locked {
                    self.cloud
                        .manual_reviews
                        .get(&dest_id)
                        .or_else(|| dest_state.and_then(|s| s.pending_conflicts.as_ref()))
                        .map(|r| r.conflicts.len())
                        .unwrap_or(0)
                } else {
                    0
                };
                let edit_cfg = config.clone();
                let restore_label = config.display_name().to_owned();
                let custom_scope_count = config.sync_scope.map(|s| s.enabled_count());
                let auto_label = config
                    .auto_sync
                    .enabled
                    .then(|| interval_short_label(config.auto_sync.interval_secs, lang));

                services_card = services_card.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .gap(px(SPACE_2))
                        .when(!config.enabled, |el| el.opacity(0.75))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap(px(SPACE_3))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(7.0))
                                        .py(px(5.0))
                                        .min_w(px(40.0))
                                        .rounded(palette.radius_control())
                                        .bg(if config.enabled {
                                            palette.accent_soft
                                        } else {
                                            palette.bg_3
                                        })
                                        .border_1()
                                        .border_color(if config.enabled {
                                            palette.accent_line
                                        } else {
                                            palette.border_subtle
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if config.enabled {
                                            palette.accent_ink(
                                                palette.card.blend(palette.accent_soft),
                                            )
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(provider_badge_tag(config.provider)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(3.0))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .min_w_0()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(SPACE_2))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            truncate_text(
                                                                config.display_name().to_owned(),
                                                            )
                                                            .text_size(palette.font_body())
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.text_primary),
                                                        )
                                                        .child(status_chip(
                                                            if is_push_only {
                                                                tr(lang, "Push-Only", "仅推送")
                                                            } else {
                                                                tr(lang, "Two-Way", "双向")
                                                            },
                                                            if is_push_only {
                                                                StatusChip::Accent
                                                            } else {
                                                                StatusChip::Neutral
                                                            },
                                                            &palette,
                                                        ))
                                                        .when_some(auto_label, |row, lbl| {
                                                            row.child(status_chip(
                                                                if lang.is_zh() {
                                                                    format!("自动 {lbl}")
                                                                } else {
                                                                    format!("Auto {lbl}")
                                                                },
                                                                StatusChip::Neutral,
                                                                &palette,
                                                            ))
                                                        })
                                                        .when_some(
                                                            custom_scope_count,
                                                            |row, cnt| {
                                                                row.child(status_chip(
                                                                    if lang.is_zh() {
                                                                        format!("范围 {cnt}/7")
                                                                    } else {
                                                                        format!("Scope {cnt}/7")
                                                                    },
                                                                    StatusChip::Neutral,
                                                                    &palette,
                                                                ))
                                                            },
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(sync_chip)
                                                        .child(
                                                            small_switch((
                                                                "cloud-enable-toggle",
                                                                idx,
                                                            ))
                                                            .checked(config.enabled)
                                                            .disabled(locked)
                                                            .on_click(cx.listener(
                                                                move |this,
                                                                      checked: &bool,
                                                                      _,
                                                                      cx| {
                                                                    if this.vault.status()
                                                                        != VaultStatus::Unlocked
                                                                    {
                                                                        return;
                                                                    }
                                                                    let enabled_val = *checked;
                                                                    let mut updated_cfg = None;
                                                                    if this.mutate_settings(
                                                                        cx,
                                                                        |s| {
                                                                            if let Some(slot) = s
                                                                                .cloud_destinations
                                                                                .iter_mut()
                                                                                .find(|d| {
                                                                                    d.id == dest_id
                                                                                })
                                                                            {
                                                                                slot.enabled =
                                                                                    enabled_val;
                                                                                updated_cfg = Some(
                                                                                    slot.clone(),
                                                                                );
                                                                            }
                                                                        },
                                                                    ) {
                                                                        let shared = CloudSyncRuntime::shared_or_detached(cx);
                                                                        if let Some(cfg) =
                                                                            updated_cfg
                                                                        {
                                                                            shared
                                                                                .activate_destination(
                                                                                    &cfg,
                                                                                );
                                                                        }
                                                                        shared.notify_wake();
                                                                    }
                                                                },
                                                            )),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .min_w_0()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    truncate_text(config.endpoint.clone())
                                                        .font_family(ui_mono_font())
                                                        .text_size(palette.font_caption())
                                                        .text_color(palette.text_muted),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px(px(5.0))
                                                        .py(px(1.0))
                                                        .rounded(palette.radius_badge())
                                                        .bg(palette.bg_4)
                                                        .font_family(ui_mono_font())
                                                        .text_size(palette.font_micro())
                                                        .text_color(palette.text_secondary)
                                                        .child(config.filename.clone()),
                                                ),
                                        ),
                                ),
                        )
                        .when_some(last_error, |col, err| {
                            col.child(
                                div()
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(6.0))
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
                                            Button::new(("cloud-sync-now", idx))
                                                .small()
                                                .primary()
                                                .disabled(!can_transfer)
                                                .loading(syncing_this)
                                                .label(if is_push_only {
                                                    tr(lang, "Push Now", "立即推送")
                                                } else {
                                                    tr(lang, "Sync Now", "立即同步")
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let op = if is_push_only {
                                                        Operation::Push
                                                    } else {
                                                        Operation::Sync
                                                    };
                                                    this.start_cloud(dest_id, op, cx);
                                                })),
                                        )
                                        .when(!is_push_only, |row| {
                                            row.child(
                                                Button::new(("cloud-push", idx))
                                                    .small()
                                                    .outline()
                                                    .disabled(!can_transfer)
                                                    .label(tr(lang, "Push", "推送"))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.start_cloud(
                                                                dest_id,
                                                                Operation::Push,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .child(
                                            Button::new(("cloud-restore", idx))
                                                .small()
                                                .outline()
                                                .disabled(!can_transfer)
                                                .label(tr(lang, "Restore", "恢复"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        if !is_push_only {
                                                            this.start_cloud(
                                                                dest_id,
                                                                Operation::Restore,
                                                                cx,
                                                            );
                                                            return;
                                                        }
                                                        let l = this.lang();
                                                        let name = restore_label.clone();
                                                        let answer = this.request_confirmation(
                                                            ConfirmAction::new(
                                                                if l.is_zh() {
                                                                    format!(
                                                                        "从备份「{name}」恢复？"
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "Restore from backup \"{name}\"?"
                                                                    )
                                                                },
                                                                tr(l, "Restore", "确认恢复"),
                                                                ConfirmTone::Warning,
                                                            )
                                                            .message(tr(
                                                                l,
                                                                "This service is set to Push-Only Backup. Restoring will overwrite matching local categories with the remote snapshot.",
                                                                "该服务为「仅推送备份」模式，恢复操作将使用远端快照覆盖对应类别的本地数据。",
                                                            )),
                                                            cx,
                                                        );
                                                        cx.spawn_in(
                                                            window,
                                                            async move |this, cx| {
                                                                if answer.await.ok() != Some(true) {
                                                                    return;
                                                                }
                                                                let _ = this.update_in(
                                                                    cx,
                                                                    |this, _, cx| {
                                                                        this.start_cloud(
                                                                            dest_id,
                                                                            Operation::Restore,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                            },
                                                        )
                                                        .detach();
                                                    },
                                                )),
                                        )
                                        .when(conflict_count > 0, |row| {
                                            row.child(
                                                Button::new(("cloud-review-conflict", idx))
                                                    .small()
                                                    .warning()
                                                    .label(if lang.is_zh() {
                                                        format!("处理冲突 ({conflict_count})")
                                                    } else {
                                                        format!("Resolve ({conflict_count})")
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.cloud.conflict_target =
                                                                Some(dest_id);
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap(px(SPACE_1))
                                        .child(
                                            Button::new(("cloud-edit", idx))
                                                .small()
                                                .ghost()
                                                .disabled(!enabled_global)
                                                .label(tr(lang, "Edit", "编辑"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.edit_cloud(
                                                            edit_cfg.clone(),
                                                            false,
                                                            None,
                                                            false,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new(("cloud-remove", idx))
                                                .small()
                                                .danger()
                                                .disabled(!enabled_global)
                                                .label(tr(lang, "Remove", "移除"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let l = this.lang();
                                                        let answer = this.request_confirmation(
                                                            ConfirmAction::new(
                                                                tr(
                                                                    l,
                                                                    "Remove this cloud destination?",
                                                                    "移除此云同步目标？",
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
                                                        cx.spawn_in(
                                                            window,
                                                            async move |this, cx| {
                                                                if answer.await.ok() != Some(true) {
                                                                    return;
                                                                }
                                                                let _ = this.update_in(
                                                                    cx,
                                                                    |this, window, cx| {
                                                                        let l = this.lang();
                                                                        let shared = CloudSyncRuntime::shared_or_detached(cx);
                                                                        let Ok(_guard) = shared
                                                                            .sync_lock
                                                                            .try_lock()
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
                                                                        if this
                                                                            .cloud
                                                                            .editor
                                                                            .as_ref()
                                                                            .is_some_and(|e| {
                                                                                e.config.id
                                                                                    == dest_id
                                                                            })
                                                                        {
                                                                            this.clear_cloud_inputs_only(window, cx);
                                                                            this.cloud.editor =
                                                                                None;
                                                                        }
                                                                        if this.mutate_settings(
                                                                            cx,
                                                                            |s| {
                                                                                s.cloud_destinations
                                                                                    .retain(|d| {
                                                                                        d.id != dest_id
                                                                                    });
                                                                            },
                                                                        ) {
                                                                            let _ = this
                                                                                .vault
                                                                                .delete_cloud_destination_data(dest_id);
                                                                            this.cloud
                                                                                .manual_reviews
                                                                                .remove(&dest_id);
                                                                            this.cloud
                                                                                .review_choices
                                                                                .remove(&dest_id);
                                                                            if this
                                                                                .cloud
                                                                                .conflict_target
                                                                                == Some(dest_id)
                                                                            {
                                                                                this.cloud
                                                                                    .conflict_target =
                                                                                    None;
                                                                            }
                                                                            shared
                                                                                .remove_destination(
                                                                                    dest_id,
                                                                                );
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
                                                            },
                                                        )
                                                        .detach();
                                                    },
                                                )),
                                        ),
                                ),
                        ),
                );
            }
        }

        page = page.child(
            self.searchable_block(
                SettingItem::CloudDestinations,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_2))
                            .child(setting_group_title(
                                tr(lang, "Configured Services", "已配置的云服务"),
                                &palette,
                            ))
                            .when(enabled_dest_count > 0, |row| {
                                row.child(
                                    div().pb(px(SPACE_1)).child(
                                        Button::new("cloud-sync-all")
                                            .small()
                                            .outline()
                                            .disabled(!enabled_global)
                                            .loading(syncing_all)
                                            .label(tr(lang, "Sync All", "全部同步"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.start_sync_all(cx);
                                            })),
                                    ),
                                )
                            }),
                    )
                    .child(services_card),
            ),
        );

        // Add Cloud Service 3x2 (2x3 narrow) tile grid
        let providers_per_row = if is_narrow { 2 } else { 3 };
        let provider_tiles: Vec<AnyElement> = CloudProvider::ALL
            .into_iter()
            .enumerate()
            .map(|(index, provider)| {
                let count = destinations
                    .iter()
                    .filter(|d| d.provider == provider)
                    .count();
                let is_editing = self
                    .cloud
                    .editor
                    .as_ref()
                    .is_some_and(|e| e.config.provider == provider);
                let border_c = if is_editing {
                    palette.accent
                } else if count > 0 {
                    palette.accent_line
                } else {
                    palette.border_subtle
                };
                let bg_c = if is_editing {
                    palette.accent_soft
                } else {
                    palette.bg_2
                };
                let surface = if is_editing {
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
                    .when(enabled_global, |tile| {
                        tile.cursor_pointer()
                            .hover(move |st| st.border_color(hover_border))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.vault.status() != VaultStatus::Unlocked {
                                    return;
                                }
                                let config = CloudDestination::for_provider(provider);
                                this.edit_cloud(config, true, None, false, window, cx);
                            }))
                    })
                    .when(!enabled_global, |tile| tile.cursor_default().opacity(0.5))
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
                                    .bg(if count > 0 || is_editing {
                                        palette.accent.opacity(0.16)
                                    } else {
                                        palette.bg_4
                                    })
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if count > 0 || is_editing {
                                        palette.accent_ink(surface)
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(provider_badge_tag(provider)),
                            )
                            .when(count > 0, |row| {
                                row.child(
                                    div()
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette.text_muted)
                                        .child(format!("×{count}")),
                                )
                            }),
                    )
                    .child(
                        truncate_text(format!("+ {}", provider.short_label()))
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary),
                    )
                    .test_support()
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
                SettingItem::CloudAddDestination,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Add Cloud Service", "添加云服务"),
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

        // Default Sync Content Scope selector card
        let enabled_scope_count = default_scope.enabled_count();
        page = page.child(
            self.searchable_block(
                SettingItem::CloudSyncScope,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Default Sync Content", "默认同步内容"),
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
                                                    "Default encrypted categories inherited by services without a custom scope. AI includes provider settings and API keys; MCP includes only the fixed token.",
                                                    "未自定义范围的服务默认继承以下数据类别。AI 会同步提供商配置与 API Key；MCP 仅同步固定令牌。",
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
                                    scope_items(lang, default_scope).into_iter().map(
                                        |(id_suffix, label, checked, toggle)| {
                                            let hover_border = palette.accent;
                                            h_flex()
                                                .id(format!("cloud-scope-{id_suffix}"))
                                                .px(px(10.0))
                                                .py(px(7.0))
                                                .gap(px(7.0))
                                                .items_center()
                                                .rounded(palette.radius_control())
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
                                                .when(!locked, |opt| {
                                                    opt.cursor_pointer()
                                                        .hover(move |st| {
                                                            st.border_color(hover_border)
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if this.vault.status()
                                                                    != VaultStatus::Unlocked
                                                                {
                                                                    return;
                                                                }
                                                                if this.mutate_settings(cx, |s| {
                                                                    toggle(&mut s.cloud_sync_scope);
                                                                }) {
                                                                    CloudSyncRuntime::shared_or_detached(cx)
                                                                        .notify_wake();
                                                                }
                                                            },
                                                        ))
                                                })
                                                .when(locked, |opt| {
                                                    opt.cursor_default().opacity(0.5)
                                                })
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
                                                .test_support()
                                        },
                                    ),
                                )),
                        ),
                    ),
            ),
        );

        // Per-destination conflict resolution card
        if !locked {
            let mut conflict_sources: Vec<(Uuid, SyncReport)> =
                live_snapshot.conflicting_destinations();
            for (id, report) in &self.cloud.manual_reviews {
                if !report.conflicts.is_empty()
                    && !conflict_sources.iter().any(|(eid, _)| eid == id)
                {
                    conflict_sources.push((*id, report.clone()));
                }
            }
            if !conflict_sources.is_empty() {
                let active_id = self
                    .cloud
                    .conflict_target
                    .filter(|id| conflict_sources.iter().any(|(cid, _)| cid == id))
                    .unwrap_or(conflict_sources[0].0);
                let report = conflict_sources
                    .iter()
                    .find(|(cid, _)| *cid == active_id)
                    .map(|(_, r)| r.clone())
                    .unwrap();
                let active_dest_name = destinations
                    .iter()
                    .find(|d| d.id == active_id)
                    .map(|d| d.display_name().to_owned())
                    .unwrap_or_else(|| tr(lang, "Cloud Service", "云服务").into());
                let current_choices = self
                    .cloud
                    .review_choices
                    .get(&active_id)
                    .cloned()
                    .unwrap_or_default();
                let running_this = running_target == Some(active_id);

                let mut conflicts_card = inset_group_card(&palette);
                if conflict_sources.len() > 1 {
                    conflicts_card = conflicts_card
                        .child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .px(palette.style.inset_row_px())
                                .py(px(SPACE_2))
                                .gap(px(SPACE_2))
                                .children(conflict_sources.iter().enumerate().map(
                                    |(c_idx, (cid, rep))| {
                                        let cid = *cid;
                                        let label = destinations
                                            .iter()
                                            .find(|d| d.id == cid)
                                            .map(|d| d.display_name().to_owned())
                                            .unwrap_or_else(|| "Service".into());
                                        let selected = cid == active_id;
                                        segmented_option(
                                            ("conflict-dest-tab", c_idx),
                                            format!("{label} ({})", rep.conflicts.len()),
                                            selected,
                                            &palette,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.cloud.conflict_target = Some(cid);
                                                cx.notify();
                                            }),
                                        )
                                    },
                                )),
                        )
                        .child(inset_group_divider(&palette));
                }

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
                            .children(conflict.fields.iter().enumerate().map(
                                |(field_idx, field)| {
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
                                                                .child(field.local.clone())
                                                                .smooth_y_scroll((
                                                                    "cloud-conflict-local",
                                                                    index * 32 + field_idx,
                                                                )),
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
                                                                .child(field.remote.clone())
                                                                .smooth_y_scroll((
                                                                    "cloud-conflict-remote",
                                                                    index * 32 + field_idx,
                                                                )),
                                                        ),
                                                ),
                                        )
                                },
                            ))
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
                                                    current_choices.get(&key) == Some(&choice);
                                                segmented_option_with_state(
                                                    ("cloud-conflict", index * 3 + choice_index),
                                                    label,
                                                    picked,
                                                    running_this,
                                                    &palette,
                                                )
                                                .when(!running_this, |opt| {
                                                    opt.on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.cloud
                                                                .review_choices
                                                                .entry(active_id)
                                                                .or_default()
                                                                .insert(key, choice);
                                                            cx.notify();
                                                        },
                                                    ))
                                                })
                                            }),
                                    ),
                                ),
                            ),
                    );
                }

                let report_for_apply = report.clone();
                let choices_complete = current_choices.len() == report.conflicts.len();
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
                                .disabled(!enabled_global || !choices_complete)
                                .label(tr(lang, "Apply Resolutions", "应用处理"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let choices = this
                                        .cloud
                                        .review_choices
                                        .get(&active_id)
                                        .cloned()
                                        .unwrap_or_default();
                                    this.start_cloud(
                                        active_id,
                                        Operation::Resolve(report_for_apply.clone(), choices),
                                        cx,
                                    );
                                })),
                        ),
                );

                let title = format!(
                    "{} · {}",
                    tr(lang, "Concurrent Changes", "并发修改冲突"),
                    active_dest_name
                );
                page = page.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(setting_group_title(&title, &palette))
                        .child(conflicts_card),
                );
            }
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
        let shared = CloudSyncRuntime::shared_or_detached(cx);
        let operation_busy = self.cloud.running.is_some()
            || self.cloud.syncing_all
            || shared.sync_lock.try_lock().is_err();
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

        // General section: Name + Sync Mode
        let general_section = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(
                div()
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_faint)
                    .child(tr(lang, "GENERAL", "基本信息")),
            )
            .child(two_col(
                field_block(tr(lang, "Service Name", "服务备注名"), &editor.name, false),
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(SPACE_1))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_secondary)
                            .child(tr(lang, "Sync Mode", "同步模式")),
                    )
                    .child(segmented_shell(&palette).w_full().children(
                        CloudSyncMode::ALL.into_iter().enumerate().map(|(i, mode)| {
                            let label = match mode {
                                CloudSyncMode::Bidirectional => tr(lang, "Two-Way", "双向同步"),
                                CloudSyncMode::MirrorPush => tr(lang, "Push-Only", "仅推送备份"),
                            };
                            segmented_option(
                                ("cloud-editor-mode", i),
                                label,
                                editor.mode == mode,
                                &palette,
                            )
                            .flex_1()
                            .justify_center()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(ed) = this.cloud.editor.as_mut() {
                                    ed.mode = mode;
                                    cx.notify();
                                }
                            }))
                        }),
                    )),
            ))
            .child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(match editor.mode {
                        CloudSyncMode::Bidirectional => tr(
                            lang,
                            "Two-Way Sync performs three-way merges across devices and flags concurrent conflicts.",
                            "双向同步会在多设备间执行三方合并，并在并发修改时提示处理冲突。",
                        ),
                        CloudSyncMode::MirrorPush => tr(
                            lang,
                            "Push-Only Backup only uploads local snapshots and never pulls automatically (ideal for secondary backups).",
                            "仅推送备份只向远端上传快照、不自动拉取合并（适合作为异地备份目标）。",
                        ),
                    }),
            );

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

        if provider == CloudProvider::WebDav || provider == CloudProvider::Drive {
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

        // Per-destination auto-sync & scope section
        let intervals: [(u64, &str); 5] = [
            (60, tr(lang, "1m", "1 分钟")),
            (300, tr(lang, "5m", "5 分钟")),
            (900, tr(lang, "15m", "15 分钟")),
            (1800, tr(lang, "30m", "30 分钟")),
            (3600, tr(lang, "1h", "1 小时")),
        ];
        let schedule_section = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(
                div()
                    .text_size(palette.font_micro())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_faint)
                    .child(tr(lang, "SCHEDULE & SCOPE", "自动同步与数据范围")),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        v_flex()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(palette.font_item())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(tr(lang, "Background Auto-Sync", "后台自动同步")),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        lang,
                                        "Only while unlocked.",
                                        "仅在解锁后自动执行。",
                                    )),
                            ),
                    )
                    .child(
                        small_switch("cloud-editor-auto-toggle")
                            .checked(editor.auto_enabled)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ed) = this.cloud.editor.as_mut() {
                                    ed.auto_enabled = *checked;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when(editor.auto_enabled, |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(SPACE_2))
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_secondary)
                                .child(tr(lang, "Interval", "同步间隔")),
                        )
                        .child(
                            segmented_shell(&palette).children(
                                intervals
                                    .into_iter()
                                    .enumerate()
                                    .map(|(idx, (secs, label))| {
                                        segmented_option(
                                            ("cloud-editor-interval", idx),
                                            label,
                                            editor.auto_interval_secs == secs,
                                            &palette,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if let Some(ed) = this.cloud.editor.as_mut() {
                                                    ed.auto_interval_secs = secs;
                                                    cx.notify();
                                                }
                                            }),
                                        )
                                    }),
                            ),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_item())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Sync Content", "同步内容")),
                    )
                    .child(
                        segmented_shell(&palette).children(
                            [
                                (false, tr(lang, "Use Default", "跟随全局默认")),
                                (true, tr(lang, "Custom", "自定义")),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(idx, (custom, label))| {
                                segmented_option(
                                    ("cloud-editor-scope-mode", idx),
                                    label,
                                    editor.use_custom_scope == custom,
                                    &palette,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(ed) = this.cloud.editor.as_mut() {
                                            ed.use_custom_scope = custom;
                                            cx.notify();
                                        }
                                    },
                                ))
                            }),
                        ),
                    ),
            )
            .when(editor.use_custom_scope, |col| {
                col.child(h_flex().w_full().flex_wrap().gap(px(6.0)).children(
                    scope_items(lang, editor.custom_scope).into_iter().map(
                        |(id_suffix, label, checked, toggle)| {
                            let hover_border = palette.accent;
                            h_flex()
                                .id(format!("cloud-editor-scope-{id_suffix}"))
                                .px(px(8.0))
                                .py(px(5.0))
                                .gap(px(6.0))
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
                                    if let Some(ed) = this.cloud.editor.as_mut() {
                                        toggle(&mut ed.custom_scope);
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(14.0))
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
                                        .text_size(palette.font_caption())
                                        .text_color(if checked {
                                            palette.text_primary
                                        } else {
                                            palette.text_secondary
                                        })
                                        .child(label),
                                )
                        },
                    ),
                ))
            });

        let modal_verb = if editor.is_new {
            tr(lang, "Add", "添加")
        } else {
            tr(lang, "Edit", "编辑")
        };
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
                            .child(SettingsIcon::Cloud.icon().xsmall().text_color(
                                palette.accent_ink(palette.popover.blend(palette.accent_soft)),
                            )),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(modal_header_title(
                                format!("{modal_verb} · {}", provider.label()),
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
            .when_some(self.render_status_banner(&palette, cx), |col, b| col.child(b))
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
                            div()
                                .flex_shrink_0()
                                .pt(px(1.0))
                                .child(SettingsIcon::Info.icon().xsmall().text_color(palette.info_fg)),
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
            .child(general_section)
            .child(conn_section)
            .child(auth_section)
            .child(schedule_section)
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
                            .label(tr(lang, "Save Service", "保存服务"))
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
                px(580.0),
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
