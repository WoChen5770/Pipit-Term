use std::collections::HashSet;
use std::path::PathBuf;

use chrono::{Local, TimeZone};
use gpui_kit::base::{Disableable, Popover};
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_ai::{AuditEvent, AuditLog, CommandSource, ProviderClient, ProviderSecrets};
use pipit_core::ai_settings::{
    AiProtocol, AiProvider, AiProxy, CommandRisk, McpAccessLevel, McpAuthorizationScope,
    McpClientExport, McpExportTransport, McpHeadlessMode, McpTokenMode, McpTransportMode,
};
use pipit_core::{ResolvedLanguage, SecretText, SessionKind, SessionState, VaultStatus};
use uuid::Uuid;

use super::icons::SettingsIcon;
use super::panes::section_header;
use super::search::SettingItem;
use super::{
    BannerTone, SETTINGS_WIDE_CONTROL_MAX_WIDTH_PX, SettingsWindow, SettingsWindowManager,
    settings_input,
};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, StatusChip, inset_group_card, inset_group_divider,
    modal_header_title, modal_shell, protocol_badge, reset_secret_input, segmented_option,
    segmented_shell, setting_group_title, setting_row, small_switch, status_chip, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

#[derive(Default)]
pub(super) struct AiPreferences {
    editor: Option<ProviderEditor>,
    audit: Vec<AuditEvent>,
    audit_loaded: bool,
    fetching_providers: HashSet<Uuid>,
    add_provider_menu_open: bool,
    open_model_dropdown: Option<Uuid>,
    row_model_filter: Option<(Uuid, Entity<InputState>, Subscription)>,
}

struct ProviderEditor {
    original: AiProvider,
    is_new: bool,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    proxy: Entity<InputState>,
    timeout: Entity<InputState>,
    key: Entity<InputState>,
    header: Entity<InputState>,
    header_value: Entity<InputState>,
    requires_credentials: bool,
    available_models: Vec<String>,
    enabled_models: Vec<String>,
    model_dropdown_open: bool,
    model_filter: Entity<InputState>,
    manual_model: Entity<InputState>,
    fetching_models: bool,
    fetch_status: Option<(BannerTone, String)>,
    _subscriptions: Vec<Subscription>,
}

fn unique_provider_name(protocol: AiProtocol, existing: &[AiProvider]) -> String {
    let base = protocol.label();
    if !existing
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case(base))
    {
        return base.to_owned();
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{base} {index}");
        if !existing
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
        index += 1;
    }
}

fn protocol_endpoint_placeholder(protocol: AiProtocol) -> &'static str {
    protocol.base_url()
}

fn protocol_model_placeholder(protocol: AiProtocol) -> &'static str {
    match protocol {
        AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => "gpt-4o",
        AiProtocol::Anthropic => "claude-sonnet-4-20250514",
        AiProtocol::Gemini => "gemini-2.5-flash",
        AiProtocol::DeepSeek => "deepseek-chat",
        AiProtocol::Ollama => "qwen2.5:14b",
    }
}

fn merge_unique_models(target: &mut Vec<String>, incoming: impl IntoIterator<Item = String>) {
    for raw in incoming {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !target.iter().any(|existing| existing == trimmed) {
            target.push(trimmed.to_owned());
        }
    }
    target.sort_unstable();
    target.dedup();
}

impl ProviderEditor {
    fn new(
        original: AiProvider,
        is_new: bool,
        lang: ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> Self {
        let proxy = match &original.proxy {
            AiProxy::System => String::new(),
            AiProxy::Direct => "direct".into(),
            AiProxy::Custom(url) => url.clone(),
        };
        let endpoint_placeholder = protocol_endpoint_placeholder(original.protocol);
        let model_placeholder = protocol_model_placeholder(original.protocol);
        let available_models = original.all_known_models();
        let enabled_models = original.effective_enabled_models();
        let model_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Search models…", "搜索模型…"))
        });
        let manual_model =
            cx.new(|cx| InputState::new(window, cx).placeholder(model_placeholder));
        let filter_sub = cx.subscribe(&model_filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let manual_sub = cx.subscribe_in(
            &manual_model,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_editor_manual_model(window, cx);
                }
            },
        );
        Self {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(lang, "e.g. OpenAI Production", "例如：OpenAI 生产环境"))
                    .default_value(original.name.clone())
            }),
            endpoint: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(endpoint_placeholder)
                    .default_value(original.endpoint.clone())
            }),
            proxy: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(
                        lang,
                        "System default, direct, or URL",
                        "留空跟随系统、direct 或代理地址",
                    ))
                    .default_value(proxy)
            }),
            timeout: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("90")
                    .default_value(original.timeout_secs.to_string())
            }),
            key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(
                        lang,
                        "Leave blank to keep saved key",
                        "留空保留已保存密钥",
                    ))
                    .masked(true)
            }),
            header: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr(
                    lang,
                    "e.g. X-Custom-Header",
                    "例如：X-Custom-Header",
                ))
            }),
            header_value: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(lang, "Header secret value", "请求头密钥值"))
                    .masked(true)
            }),
            requires_credentials: original.requires_credentials,
            available_models,
            enabled_models,
            model_dropdown_open: false,
            model_filter,
            manual_model,
            fetching_models: false,
            fetch_status: None,
            _subscriptions: vec![filter_sub, manual_sub],
            original,
            is_new,
        }
    }
}

fn audit_decision_label(decision: &str, lang: ResolvedLanguage) -> String {
    match decision {
        "allowed-once" => tr(lang, "Allowed once", "已允许一次"),
        "allowed-for-session" => tr(lang, "Allowed for session", "会话内允许"),
        "allowed-automatically" => tr(lang, "Auto-allowed", "自动放行"),
        "denied" => tr(lang, "Denied", "已拒绝"),
        "read-only-denied" => tr(lang, "Blocked (read-only)", "只读拦截"),
        "ai-denied" => tr(lang, "Denied by AI review", "AI 审核拒绝"),
        "approval-expired" => tr(lang, "Approval expired", "审批超时"),
        "approval-queue-full" => tr(lang, "Queue full", "审批队列已满"),
        "target-unavailable" => tr(lang, "Target unavailable", "目标不可用"),
        "vault-locked" => tr(lang, "Workspace locked", "工作台已锁定"),
        "emergency-stopped" => tr(lang, "Emergency stopped", "已紧急停止"),
        "session-closed" => tr(lang, "Session closed", "会话已关闭"),
        "scope-changed" => tr(lang, "Scope changed", "授权范围已变更"),
        "host-unavailable" => tr(lang, "Host unavailable", "主机不可用"),
        other => return other.to_owned(),
    }
    .to_owned()
}

fn risk_badge(risk: CommandRisk, lang: ResolvedLanguage) -> (&'static str, StatusChip) {
    match risk {
        CommandRisk::Low => (tr(lang, "Low", "低风险"), StatusChip::Ok),
        CommandRisk::Medium => (tr(lang, "Medium", "中风险"), StatusChip::Warn),
        CommandRisk::High => (tr(lang, "High", "高风险"), StatusChip::Error),
        CommandRisk::Critical => (tr(lang, "Critical", "极高风险"), StatusChip::Error),
    }
}

fn source_label(source: CommandSource, lang: ResolvedLanguage) -> &'static str {
    match source {
        CommandSource::Assistant => tr(lang, "AI", "AI"),
        CommandSource::Mcp => "MCP",
        CommandSource::HeadlessMcp => tr(lang, "MCP Service", "MCP 服务"),
    }
}

fn format_audit_time(timestamp_ms: i64) -> String {
    Local
        .timestamp_millis_opt(timestamp_ms)
        .single()
        .map(|dt| dt.format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn ai_protocol_tag(protocol: AiProtocol) -> &'static str {
    match protocol {
        AiProtocol::OpenAiChat => "CHAT",
        AiProtocol::OpenAiResponses => "RESP",
        AiProtocol::Anthropic => "CLAUDE",
        AiProtocol::Gemini => "GEMINI",
        AiProtocol::DeepSeek => "DEEPSEEK",
        AiProtocol::Ollama => "LOCAL",
    }
}

fn ai_protocol_hint(protocol: AiProtocol, lang: ResolvedLanguage) -> &'static str {
    match protocol {
        AiProtocol::OpenAiChat => tr(lang, "OpenAI & compatible gateways", "OpenAI 及兼容接口"),
        AiProtocol::OpenAiResponses => tr(lang, "OpenAI Responses API", "OpenAI Responses 协议"),
        AiProtocol::Anthropic => tr(lang, "Claude Messages API", "Anthropic Claude 接口"),
        AiProtocol::Gemini => tr(lang, "Google Gemini API", "Google Gemini 接口"),
        AiProtocol::DeepSeek => tr(lang, "DeepSeek Chat & Reasoner", "DeepSeek 模型服务"),
        AiProtocol::Ollama => tr(lang, "Local Ollama runtime", "本地 Ollama 推理服务"),
    }
}

impl SettingsWindow {
    pub(super) fn dismiss_ai_popovers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(editor) = self.ai_preferences.editor.as_mut()
            && editor.model_dropdown_open
        {
            editor.model_dropdown_open = false;
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return true;
        }
        if self.ai_preferences.add_provider_menu_open
            || self.ai_preferences.open_model_dropdown.is_some()
        {
            self.ai_preferences.add_provider_menu_open = false;
            self.ai_preferences.open_model_dropdown = None;
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn has_open_ai_editor(&self) -> bool {
        self.ai_preferences.editor.is_some()
    }

    pub(super) fn close_ai_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_ai_secrets(window, cx);
        self.ai_preferences.editor = None;
        cx.notify();
    }

    fn start_new_ai_provider(
        &mut self,
        protocol: AiProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ai_preferences.add_provider_menu_open = false;
        self.ai_preferences.open_model_dropdown = None;
        let mut provider = AiProvider::new(protocol);
        provider.name = unique_provider_name(protocol, &self.settings.ai.providers);
        let auto_fetch = !provider.requires_credentials;
        let lang = self.lang();
        self.ai_preferences.editor = Some(ProviderEditor::new(provider, true, lang, window, cx));
        if auto_fetch {
            self.fetch_editor_models(cx);
        }
        cx.notify();
    }

    fn switch_editor_protocol(
        &mut self,
        protocol: AiProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.ai_preferences.editor.as_mut() else {
            return;
        };
        if !editor.is_new || editor.original.protocol == protocol {
            return;
        }
        let prev_protocol = editor.original.protocol;
        let prev_default_name = unique_provider_name(prev_protocol, &self.settings.ai.providers);
        let current_name = editor.name.read(cx).value().trim().to_owned();
        let current_endpoint = editor.endpoint.read(cx).value().trim().to_owned();
        editor.original.protocol = protocol;
        editor.requires_credentials = protocol != AiProtocol::Ollama;
        editor.fetch_status = None;
        if current_name.is_empty()
            || current_name == prev_default_name
            || current_name == prev_protocol.label()
        {
            let next_name = unique_provider_name(protocol, &self.settings.ai.providers);
            editor.name.update(cx, |state, cx| {
                state.set_value(next_name, window, cx);
            });
        }
        if current_endpoint.is_empty() || current_endpoint == prev_protocol.base_url() {
            editor.endpoint.update(cx, |state, cx| {
                state.set_value(protocol.base_url().to_owned(), window, cx);
            });
        }
        editor.manual_model.update(cx, |state, cx| {
            state.set_placeholder(protocol_model_placeholder(protocol), window, cx);
        });
        cx.notify();
    }

    fn ensure_row_model_filter(
        &mut self,
        provider_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .ai_preferences
            .row_model_filter
            .as_ref()
            .is_some_and(|(id, _, _)| *id == provider_id)
        {
            return;
        }
        let lang = self.lang();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Search models…", "搜索模型…"))
        });
        let sub = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.ai_preferences.row_model_filter = Some((provider_id, input, sub));
    }

    fn add_editor_manual_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.ai_preferences.editor.as_mut() else {
            return;
        };
        let model = editor.manual_model.read(cx).value().trim().to_owned();
        if model.is_empty() || model.len() > 256 {
            return;
        }
        merge_unique_models(&mut editor.available_models, [model.clone()]);
        if !editor.enabled_models.iter().any(|m| m == &model) {
            editor.enabled_models.push(model);
        }
        editor.manual_model.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        cx.notify();
    }

    pub(super) fn refresh_ai_audit_silently(&mut self) {
        self.ai_preferences.audit = AuditLog::beside(self.settings_store.path())
            .list(self.settings.ai.audit_retention_days)
            .unwrap_or_default();
        self.ai_preferences.audit_loaded = true;
    }

    pub(super) fn clear_ai_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.ai_preferences.editor {
            reset_secret_input(&editor.key, "", window, cx);
            reset_secret_input(&editor.header_value, "", window, cx);
        }
    }

    fn fetch_editor_models(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.ai_preferences.editor.as_ref() else {
            return;
        };
        if editor.fetching_models {
            return;
        }
        let lang = self.lang();
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let mut draft = editor.original.clone();
        let editor_id = editor.original.id;
        draft.name = value(&editor.name);
        draft.endpoint = value(&editor.endpoint);
        draft.requires_credentials = editor.requires_credentials;
        draft.proxy = match value(&editor.proxy).as_str() {
            "" => AiProxy::System,
            "direct" => AiProxy::Direct,
            url => AiProxy::Custom(url.to_owned()),
        };
        let timeout_raw = value(&editor.timeout);
        draft.timeout_secs = if timeout_raw.is_empty() {
            90
        } else {
            match timeout_raw.parse::<u64>() {
                Ok(secs) if (5..=300).contains(&secs) => secs,
                _ => {
                    if let Some(editor) = self.ai_preferences.editor.as_mut() {
                        editor.fetch_status = Some((
                            BannerTone::Warning,
                            tr(lang, "Timeout must be between 5 and 300 seconds.", "超时时间需在 5 到 300 秒之间。").into(),
                        ));
                    }
                    cx.notify();
                    return;
                }
            }
        };
        draft.set_enabled_models(editor.enabled_models.clone());
        if let Err(error) = ProviderClient::validate_config(&draft) {
            if let Some(editor) = self.ai_preferences.editor.as_mut() {
                editor.fetch_status = Some((BannerTone::Danger, error.to_string()));
            }
            cx.notify();
            return;
        }
        let key = SecretText::new(value(&editor.key));
        let header = value(&editor.header);
        let header_value = SecretText::new(value(&editor.header_value));
        if header.is_empty() != header_value.is_empty() {
            if let Some(editor) = self.ai_preferences.editor.as_mut() {
                editor.fetch_status = Some((
                    BannerTone::Warning,
                    tr(
                        lang,
                        "Enter both the custom header name and value.",
                        "请同时填写自定义请求头名称与值。",
                    )
                    .into(),
                ));
            }
            cx.notify();
            return;
        }
        let endpoint_unchanged = !editor.is_new && editor.original.endpoint == draft.endpoint;
        let mut secrets = if endpoint_unchanged && self.vault.status() == VaultStatus::Unlocked {
            self.vault
                .load_ai_provider_secret(editor_id)
                .ok()
                .flatten()
                .and_then(|payload| serde_json::from_slice::<ProviderSecrets>(&payload).ok())
                .unwrap_or_default()
        } else {
            ProviderSecrets::default()
        };
        if !key.is_empty() {
            secrets.api_key = Some(key);
        }
        if !header.is_empty() {
            secrets
                .headers
                .insert(header.to_ascii_lowercase(), header_value);
        }
        let client = match ProviderClient::open_with_secrets(&draft, None, &secrets) {
            Ok(client) => client,
            Err(error) => {
                if let Some(editor) = self.ai_preferences.editor.as_mut() {
                    editor.fetch_status = Some((BannerTone::Danger, error.to_string()));
                }
                cx.notify();
                return;
            }
        };
        if let Some(editor) = self.ai_preferences.editor.as_mut() {
            editor.fetching_models = true;
            editor.fetch_status = None;
        }
        let task = self
            .tokio_handle
            .spawn(async move { client.models().await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let lang = this.lang();
                let Some(editor) = this
                    .ai_preferences
                    .editor
                    .as_mut()
                    .filter(|e| e.original.id == editor_id)
                else {
                    return;
                };
                editor.fetching_models = false;
                match result {
                    Ok(Ok(report)) => {
                        let count = report.models.len();
                        let mut merged = editor.available_models.clone();
                        merge_unique_models(&mut merged, report.models);
                        merge_unique_models(&mut merged, editor.enabled_models.iter().cloned());
                        editor.available_models = merged;
                        editor.fetch_status = Some((
                            BannerTone::Success,
                            if lang.is_zh() {
                                format!("已获取 {count} 个模型，请在下拉框勾选启用")
                            } else {
                                format!("Fetched {count} models — check models below to enable")
                            },
                        ));
                        editor.model_dropdown_open = true;
                    }
                    Ok(Err(error)) => {
                        editor.fetch_status = Some((BannerTone::Danger, error.to_string()));
                    }
                    Err(_) => {
                        editor.fetch_status = Some((
                            BannerTone::Danger,
                            tr(lang, "Model fetch was interrupted.", "获取模型已中止。").into(),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.ai_preferences.editor else {
            return;
        };
        let lang = self.lang();
        let mut provider = editor.original.clone();
        let original_id = provider.id;
        let value = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        provider.name = value(&editor.name);
        provider.endpoint = value(&editor.endpoint);
        let timeout_raw = value(&editor.timeout);
        let parsed_timeout = if timeout_raw.is_empty() {
            90
        } else {
            match timeout_raw.parse::<u64>() {
                Ok(secs) if (5..=300).contains(&secs) => secs,
                _ => {
                    self.show_toast(
                        BannerTone::Warning,
                        tr(lang, "Invalid timeout", "超时值无效"),
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
        };
        provider.timeout_secs = parsed_timeout;
        provider.requires_credentials = editor.requires_credentials;
        provider.proxy = match value(&editor.proxy).as_str() {
            "" => AiProxy::System,
            "direct" => AiProxy::Direct,
            url => AiProxy::Custom(url.to_owned()),
        };
        let pending_manual = value(&editor.manual_model);
        if provider.name.is_empty() || provider.name.len() > 120 || pending_manual.len() > 256 {
            self.show_toast(
                BannerTone::Warning,
                tr(lang, "Fill required fields", "请填写完整"),
                cx,
            );
            cx.notify();
            return;
        }
        if let Err(error) = ProviderClient::validate_config(&provider) {
            self.set_banner(BannerTone::Danger, error.to_string());
            cx.notify();
            return;
        }
        let key = SecretText::new(value(&editor.key));
        let header = value(&editor.header);
        let header_value = SecretText::new(value(&editor.header_value));
        let origin_changed = !editor.is_new
            && editor.original.endpoint != provider.endpoint
            && self
                .settings
                .ai
                .providers
                .iter()
                .any(|p| p.id == original_id);
        let mut available_models = editor.available_models.clone();
        let mut enabled_models = editor.enabled_models.clone();
        if !pending_manual.is_empty() {
            merge_unique_models(&mut available_models, [pending_manual.clone()]);
            if !enabled_models.iter().any(|m| m == &pending_manual) {
                enabled_models.push(pending_manual);
            }
        }
        if origin_changed {
            provider.id = Uuid::new_v4();
        }
        provider.models = available_models;
        provider.set_enabled_models(enabled_models);
        if !key.is_empty() || !header.is_empty() || !header_value.is_empty() {
            let result = (|| -> Result<(), String> {
                if header.is_empty() != header_value.is_empty() {
                    return Err(tr(
                        lang,
                        "Enter both the custom header name and value.",
                        "请同时填写自定义请求头名称与值。",
                    )
                    .into());
                }
                let mut secrets: ProviderSecrets = self
                    .vault
                    .load_ai_provider_secret(provider.id)
                    .map_err(|_| {
                        tr(
                            lang,
                            "Unlock the workspace before saving credentials.",
                            "请先解锁工作台再保存凭据。",
                        )
                        .to_owned()
                    })?
                    .map(|payload| serde_json::from_slice(&payload))
                    .transpose()
                    .map_err(|_| {
                        tr(
                            lang,
                            "Could not read saved provider credentials.",
                            "无法读取已保存的服务凭据。",
                        )
                        .to_owned()
                    })?
                    .unwrap_or_default();
                if !key.is_empty() {
                    secrets.api_key = Some(key);
                }
                if !header.is_empty() {
                    secrets
                        .headers
                        .insert(header.to_ascii_lowercase(), header_value);
                }
                secrets
                    .store(&provider, &self.vault)
                    .map_err(|error| error.to_string())
            })();
            if let Err(error) = result {
                self.set_banner(BannerTone::Danger, error);
                cx.notify();
                return;
            }
        }
        if self.mutate_settings(cx, move |config| {
            if let Some(existing) = config
                .ai
                .providers
                .iter_mut()
                .find(|entry| entry.id == original_id)
            {
                *existing = provider;
            } else {
                config.ai.providers.push(provider);
            }
            config.ai.sync_active_selection();
        }) {
            let cleared_old = if origin_changed {
                self.vault
                    .store_ai_provider_secret(original_id, &[])
                    .is_ok()
            } else {
                false
            };
            self.clear_ai_secrets(window, cx);
            self.ai_preferences.editor = None;
            if origin_changed {
                if cleared_old {
                    self.show_toast(
                        BannerTone::Success,
                        tr(lang, "Saved; keys cleared", "已保存并清凭据"),
                        cx,
                    );
                } else {
                    self.show_toast(
                        BannerTone::Warning,
                        tr(lang, "Saved; unlock to clear", "请解锁以清理"),
                        cx,
                    );
                }
            } else {
                self.show_toast(BannerTone::Success, tr(lang, "Saved", "已保存"), cx);
            }
            cx.notify();
        }
    }

    fn fetch_provider_models(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        if self.ai_preferences.fetching_providers.contains(&provider.id) {
            return;
        }
        let client = match ProviderClient::open(&provider, &self.vault) {
            Ok(client) => client,
            Err(error) => {
                self.set_banner(BannerTone::Danger, error.to_string());
                cx.notify();
                return;
            }
        };
        let provider_id = provider.id;
        self.ai_preferences.fetching_providers.insert(provider_id);
        let task = self
            .tokio_handle
            .spawn(async move { client.models().await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.ai_preferences.fetching_providers.remove(&provider_id);
                let lang = this.lang();
                if !this
                    .settings
                    .ai
                    .providers
                    .iter()
                    .any(|candidate| candidate.id == provider_id)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok(report)) => {
                        let count = report.models.len();
                        let models = report.models;
                        if let Some(editor) = &mut this.ai_preferences.editor
                            && editor.original.id == provider_id
                        {
                            let mut merged = editor.available_models.clone();
                            merge_unique_models(&mut merged, models.iter().cloned());
                            merge_unique_models(&mut merged, editor.enabled_models.iter().cloned());
                            editor.available_models = merged;
                        }
                        let saved = this.mutate_settings(cx, |settings| {
                            if let Some(item) = settings
                                .ai
                                .providers
                                .iter_mut()
                                .find(|item| item.id == provider_id)
                            {
                                item.merge_discovered_models(models);
                            }
                        });
                        if !saved {
                            cx.notify();
                            return;
                        }
                        this.show_toast(
                            BannerTone::Success,
                            if lang.is_zh() {
                                format!("已获取 {count} 个模型")
                            } else {
                                format!("Fetched {count} models")
                            },
                            cx,
                        );
                    }
                    Ok(Err(error)) => this.set_banner(BannerTone::Danger, error.to_string()),
                    Err(_) => this.set_banner(
                        BannerTone::Danger,
                        tr(lang, "Model fetch was interrupted.", "获取模型已中止。"),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_ai_settings(
        &self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let settings = &self.settings.ai;

        let mut add_popover = Popover::new("ai-add-provider-popover")
            .anchor(if is_narrow {
                Anchor::TopLeft
            } else {
                Anchor::TopRight
            })
            .offset(px(6.0))
            .open(self.ai_preferences.add_provider_menu_open)
            .trigger(
                Button::new("ai-add-provider-trigger")
                    .small()
                    .primary()
                    .icon(IconName::Plus)
                    .label(tr(lang, "Add Provider", "添加服务商"))
                    .dropdown_caret(true)
                    .aria_expanded(self.ai_preferences.add_provider_menu_open),
            )
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.ai_preferences.add_provider_menu_open = *open;
                if *open {
                    this.ai_preferences.open_model_dropdown = None;
                }
                cx.notify();
            }));

        if self.ai_preferences.add_provider_menu_open {
            let hover_bg = palette.hover;
            let menu_items: Vec<AnyElement> = AiProtocol::ALL
                .into_iter()
                .map(|protocol| {
                    h_flex()
                        .id(("add-ai-protocol", protocol as usize))
                        .test_support()
                        .w_full()
                        .min_w_0()
                        .px(px(10.0))
                        .py(px(8.0))
                        .gap(px(10.0))
                        .items_center()
                        .rounded(palette.radius_control_inner())
                        .cursor_pointer()
                        .hover(move |st| st.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_new_ai_provider(protocol, window, cx);
                        }))
                        .child(
                            div()
                                .flex_shrink_0()
                                .min_w(px(66.0))
                                .text_center()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(palette.radius_badge())
                                .bg(palette.bg_4)
                                .font_family(ui_mono_font())
                                .text_size(palette.font_micro())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_secondary)
                                .child(ai_protocol_tag(protocol)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.0))
                                .child(
                                    truncate_text(protocol.label())
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary),
                                )
                                .child(
                                    truncate_text(ai_protocol_hint(protocol, lang))
                                        .text_size(palette.font_micro())
                                        .text_color(palette.text_muted),
                                ),
                        )
                        .into_any_element()
                })
                .collect();

            let menu = v_flex()
                .id("ai-add-provider-menu")
                .test_support()
                .w(px(300.0))
                .p(px(4.0))
                .gap(px(2.0))
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_md()
                .children(menu_items);

            add_popover = add_popover.content(move |_, _, _| menu);
        }

        let mut providers_card = inset_group_card(&palette).child(
            h_flex()
                .w_full()
                .min_w_0()
                .px(palette.style.inset_row_px())
                .py(palette.style.inset_row_py())
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(SPACE_2))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Configure multiple model providers and check models to enable. API keys & custom headers are encrypted in Vault.",
                            "支持配置多个模型服务商并勾选启用多个模型；API Key 与自定义请求头均加密保存在保险库中。",
                        )),
                )
                .child(add_popover),
        );

        if self.settings.ai.providers.is_empty() {
            providers_card = providers_card
                .child(inset_group_divider(&palette))
                .child(
                    div()
                        .w_full()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "No AI providers configured yet. Click Add Provider above to get started.",
                            "尚未配置模型服务商，点击上方「添加服务商」开始配置。",
                        )),
                );
        } else {
            for provider in &self.settings.ai.providers {
                let id = provider.id;
                let edit = provider.clone();
                let fetch_clone = provider.clone();
                let fetch_for_dropdown = provider.clone();
                let fetch_for_empty = provider.clone();
                let fetch_for_open = provider.clone();
                let provider_name = provider.name.clone();
                let enabled = provider.effective_enabled_models();
                let all_models = provider.all_known_models();
                let enabled_count = enabled.len();
                let total_count = all_models.len();
                let is_fetching = self.ai_preferences.fetching_providers.contains(&id);
                let is_dropdown_open = self.ai_preferences.open_model_dropdown == Some(id);

                let dropdown_label = if enabled_count > 0 {
                    if lang.is_zh() {
                        format!("已选模型 ({enabled_count}/{total_count})")
                    } else {
                        format!("Models ({enabled_count}/{total_count})")
                    }
                } else if total_count > 0 {
                    if lang.is_zh() {
                        format!("选择启用模型 (0/{total_count})")
                    } else {
                        format!("Select Models (0/{total_count})")
                    }
                } else {
                    tr(lang, "Select Models", "选择启用模型").to_owned()
                };

                let mut models_popover = Popover::new(SharedString::from(format!(
                    "ai-row-models-popover-{id}"
                )))
                .anchor(Anchor::TopLeft)
                .offset(px(6.0))
                .open(is_dropdown_open)
                .trigger(
                    Button::new(SharedString::from(format!("ai-row-models-trigger-{id}")))
                        .small()
                        .outline()
                        .label(dropdown_label)
                        .dropdown_caret(true)
                        .aria_expanded(is_dropdown_open),
                )
                .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
                    if *open {
                        this.ai_preferences.add_provider_menu_open = false;
                        this.ai_preferences.open_model_dropdown = Some(id);
                        this.ensure_row_model_filter(id, window, cx);
                        if fetch_for_open.all_known_models().is_empty()
                            && !this.ai_preferences.fetching_providers.contains(&id)
                            && (!fetch_for_open.requires_credentials
                                || this.vault.status() == VaultStatus::Unlocked)
                        {
                            this.fetch_provider_models(fetch_for_open.clone(), cx);
                        }
                    } else if this.ai_preferences.open_model_dropdown == Some(id) {
                        this.ai_preferences.open_model_dropdown = None;
                    }
                    cx.notify();
                }));

                if is_dropdown_open {
                    let filter_state = self
                        .ai_preferences
                        .row_model_filter
                        .as_ref()
                        .filter(|(fid, _, _)| *fid == id)
                        .map(|(_, state, _)| state.clone());
                    let query = filter_state
                        .as_ref()
                        .map(|s| s.read(cx).value().trim().to_lowercase())
                        .unwrap_or_default();
                    let filtered_models: Vec<String> = all_models
                        .iter()
                        .filter(|m| query.is_empty() || m.to_lowercase().contains(&query))
                        .cloned()
                        .collect();
                    let hover_bg = palette.hover;

                    let mut list = v_flex()
                        .id(SharedString::from(format!("ai-row-models-list-{id}")))
                        .w_full()
                        .min_w_0()
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .gap(px(2.0));

                    if all_models.is_empty() {
                        list = list.child(
                            v_flex()
                                .w_full()
                                .px(px(8.0))
                                .py(px(12.0))
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(palette.font_caption())
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            lang,
                                            "No models loaded yet.",
                                            "尚未获取任何模型。",
                                        )),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "ai-row-models-fetch-empty-{id}"
                                    )))
                                    .xsmall()
                                    .primary()
                                    .loading(is_fetching)
                                    .disabled(is_fetching)
                                    .label(tr(lang, "Fetch Models", "立即获取模型"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.fetch_provider_models(fetch_for_empty.clone(), cx);
                                    })),
                                ),
                        );
                    } else if filtered_models.is_empty() {
                        list = list.child(
                            div()
                                .w_full()
                                .px(px(8.0))
                                .py(px(12.0))
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(lang, "No matching models", "没有匹配的模型")),
                        );
                    } else {
                        for (idx, model) in filtered_models.into_iter().enumerate() {
                            let checked = enabled.iter().any(|m| m == &model);
                            let model_toggle = model.clone();
                            list = list.child(
                                h_flex()
                                    .id(SharedString::from(format!(
                                        "ai-row-model-option-{id}-{idx}"
                                    )))
                                    .test_support()
                                    .aria_label(model.clone())
                                    .w_full()
                                    .min_w_0()
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .rounded(palette.radius_control_inner())
                                    .cursor_pointer()
                                    .bg(if checked {
                                        palette.accent_soft.opacity(0.45)
                                    } else {
                                        transparent_black()
                                    })
                                    .hover(move |st| st.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let m = model_toggle.clone();
                                        this.mutate_settings(cx, |settings| {
                                            if let Some(item) = settings
                                                .ai
                                                .providers
                                                .iter_mut()
                                                .find(|item| item.id == id)
                                            {
                                                item.set_model_enabled(&m, !checked);
                                            }
                                            settings.ai.sync_active_selection();
                                        });
                                    }))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .size(px(16.0))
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
                                        truncate_text(model)
                                            .font_family(ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_primary),
                                    ),
                            );
                        }
                    }

                    let mut panel = v_flex()
                        .id(SharedString::from(format!("ai-row-models-panel-{id}")))
                        .test_support()
                        .w(px(330.0))
                        .p(px(8.0))
                        .gap(px(8.0))
                        .rounded(palette.radius_control())
                        .bg(palette.popover)
                        .border_1()
                        .border_color(palette.border_strong)
                        .shadow_md();

                    if let Some(filter) = filter_state {
                        panel = panel.child(
                            h_flex()
                                .w_full()
                                .gap(px(6.0))
                                .items_center()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        settings_input(&filter, &palette)
                                            .max_w_full()
                                            .prefix(
                                                SettingsIcon::Search
                                                    .icon()
                                                    .xsmall()
                                                    .text_color(palette.text_muted),
                                            )
                                            .cleanable(true),
                                    ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "ai-row-models-refresh-{id}"
                                    )))
                                    .small()
                                    .outline()
                                    .loading(is_fetching)
                                    .disabled(is_fetching)
                                    .label(tr(lang, "Refresh", "刷新"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.fetch_provider_models(
                                            fetch_for_dropdown.clone(),
                                            cx,
                                        );
                                    })),
                                ),
                        );
                    }

                    panel = panel
                        .child(list)
                        .child(inset_group_divider(&palette))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(SPACE_2))
                                .child(
                                    div()
                                        .text_size(palette.font_micro())
                                        .text_color(palette.text_muted)
                                        .child(if lang.is_zh() {
                                            format!("已启用 {enabled_count} / {total_count}")
                                        } else {
                                            format!("{enabled_count} / {total_count} enabled")
                                        }),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "ai-row-models-clear-{id}"
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .disabled(enabled.is_empty())
                                    .label(tr(lang, "Clear", "清空"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.mutate_settings(cx, |settings| {
                                            if let Some(item) = settings
                                                .ai
                                                .providers
                                                .iter_mut()
                                                .find(|item| item.id == id)
                                            {
                                                item.set_enabled_models(Vec::new());
                                            }
                                            settings.ai.sync_active_selection();
                                        });
                                    })),
                                ),
                        );

                    models_popover = models_popover.content(move |_, _, _| panel);
                }

                providers_card = providers_card.child(inset_group_divider(&palette)).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .gap(px(10.0))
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
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .size(px(8.0))
                                                .rounded_full()
                                                .bg(if enabled_count > 0 {
                                                    palette.success_dot
                                                } else {
                                                    palette.border_strong
                                                }),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(3.0))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            truncate_text(provider.name.clone())
                                                                .text_size(palette.font_body())
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(palette.text_primary),
                                                        )
                                                        .child(status_chip(
                                                            ai_protocol_tag(provider.protocol),
                                                            StatusChip::Accent,
                                                            &palette,
                                                        )),
                                                )
                                                .child(
                                                    truncate_text(provider.endpoint.clone())
                                                        .font_family(ui_mono_font())
                                                        .text_size(palette.font_caption())
                                                        .text_color(palette.text_muted),
                                                ),
                                        ),
                                )
                                .child(status_chip(
                                    if enabled_count > 0 {
                                        if lang.is_zh() {
                                            format!("已启用 {enabled_count} 个模型")
                                        } else {
                                            format!("{enabled_count} enabled")
                                        }
                                    } else {
                                        tr(lang, "No models enabled", "未启用模型").to_owned()
                                    },
                                    if enabled_count > 0 {
                                        StatusChip::Ok
                                    } else {
                                        StatusChip::Neutral
                                    },
                                    &palette,
                                )),
                        )
                        .when(!enabled.is_empty(), |row| {
                            let extra = enabled.len().saturating_sub(6);
                            row.child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .gap(px(5.0))
                                    .children(enabled.iter().take(6).map(|model| {
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(palette.radius_badge())
                                            .bg(palette.bg_4)
                                            .font_family(ui_mono_font())
                                            .text_size(palette.font_micro())
                                            .text_color(palette.text_primary)
                                            .child(model.clone())
                                    }))
                                    .when(extra > 0, |chips| {
                                        chips.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(palette.radius_badge())
                                                .bg(palette.bg_4)
                                                .text_size(palette.font_micro())
                                                .text_color(palette.text_muted)
                                                .child(format!("+{extra}")),
                                        )
                                    }),
                            )
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(px(SPACE_2))
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(SPACE_2))
                                        .child(models_popover)
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "test-ai-{id}"
                                            )))
                                            .small()
                                            .outline()
                                            .loading(is_fetching)
                                            .disabled(is_fetching)
                                            .label(if all_models.is_empty() {
                                                tr(lang, "Fetch Models", "获取模型")
                                            } else {
                                                tr(lang, "Refresh Models", "刷新模型")
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.fetch_provider_models(
                                                    fetch_clone.clone(),
                                                    cx,
                                                )
                                            })),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "edit-ai-{id}"
                                            )))
                                            .small()
                                            .outline()
                                            .label(tr(lang, "Edit", "编辑"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let l = this.lang();
                                                let should_auto_fetch = edit.models.is_empty()
                                                    && (!edit.requires_credentials
                                                        || (this.vault.status()
                                                            == VaultStatus::Unlocked
                                                            && this
                                                                .vault
                                                                .load_ai_provider_secret(edit.id)
                                                                .ok()
                                                                .flatten()
                                                                .is_some()));
                                                this.ai_preferences.open_model_dropdown = None;
                                                this.ai_preferences.add_provider_menu_open = false;
                                                this.ai_preferences.editor = Some(
                                                    ProviderEditor::new(
                                                        edit.clone(),
                                                        false,
                                                        l,
                                                        window,
                                                        cx,
                                                    ),
                                                );
                                                if should_auto_fetch {
                                                    this.fetch_editor_models(cx);
                                                }
                                                cx.notify();
                                            })),
                                        ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("remove-ai-{id}")))
                                        .small()
                                        .danger()
                                        .label(tr(lang, "Remove", "移除"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let l = this.lang();
                                            let prompt_title = if l.is_zh() {
                                                format!("移除模型服务「{provider_name}」？")
                                            } else {
                                                format!("Remove provider \"{provider_name}\"?")
                                            };
                                            let answer = this.request_confirmation(
                                                ConfirmAction::new(
                                                    prompt_title,
                                                    tr(l, "Remove", "移除"),
                                                    ConfirmTone::Danger,
                                                )
                                                .message(tr(
                                                    l,
                                                    "Saved API keys and custom headers for this provider will also be removed from the workspace.",
                                                    "此模型服务已保存在工作台中的 API Key 与自定义请求头也将一并删除。",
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
                                                        if !this.mutate_settings(cx, |settings| {
                                                            settings
                                                                .ai
                                                                .providers
                                                                .retain(|item| item.id != id);
                                                            settings.ai.sync_active_selection();
                                                        }) {
                                                            return;
                                                        }
                                                        if this.vault.status()
                                                            == VaultStatus::Unlocked
                                                        {
                                                            let _ = this
                                                                .vault
                                                                .store_ai_provider_secret(id, &[]);
                                                        }
                                                        if this.ai_preferences.open_model_dropdown
                                                            == Some(id)
                                                        {
                                                            this.ai_preferences
                                                                .open_model_dropdown = None;
                                                        }
                                                        if this
                                                            .ai_preferences
                                                            .editor
                                                            .as_ref()
                                                            .is_some_and(|editor| {
                                                                editor.original.id == id
                                                            })
                                                        {
                                                            this.close_ai_editor(window, cx);
                                                        }
                                                    },
                                                );
                                            })
                                            .detach();
                                        })),
                                ),
                        ),
                );
            }
        }

        let content = v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "AI Assistant", "AI 助手"),
                tr(
                    lang,
                    "Model providers, privacy redaction, and audit.",
                    "模型服务、脱敏策略与审计。",
                ),
                &palette,
            ))
            .child(
                self.searchable_block(
                    SettingItem::AiProviders,
                    &palette,
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(setting_group_title(
                            tr(lang, "Model Providers", "模型服务"),
                            &palette,
                        ))
                        .child(providers_card),
                ),
            );

        // Privacy & Approvals card (uniform right-aligned switches + segmented_shell)
        content
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Privacy & Context", "隐私与上下文"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::AiRedactContext,
                                tr(lang, "Mask secrets before sending.", "发送前脱敏密钥。"),
                                &palette,
                                false,
                                small_switch("ai-redact")
                                    .checked(settings.redact_context)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.mutate_settings(cx, |s| {
                                            s.ai.redact_context = *checked
                                        });
                                    })),
                            ))
                            .when(!settings.redact_context, |el| {
                                el.child(inset_group_divider(&palette)).child(
                                    div()
                                        .w_full()
                                        .px(palette.style.inset_row_px())
                                        .py(px(10.0))
                                        .bg(palette.warning_bg)
                                        .text_size(palette.font_caption())
                                        .text_color(palette.warning_fg)
                                        .child(tr(
                                            lang,
                                            "Warning: Terminal output may contain credentials sent directly to the selected model.",
                                            "注意：关闭脱敏后，终端输出中的敏感凭据可能会被发送给所选模型。",
                                        )),
                                )
                            })
                            .child(inset_group_divider(&palette))
                            .child(self.searchable_inset_row(
                                SettingItem::AiContextLines,
                                "",
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children([50, 100, 200, 500].map(
                                    |lines| {
                                        segmented_option(
                                            ("ai-context-lines", lines),
                                            lines.to_string(),
                                            settings.context_lines == lines,
                                            &palette,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                this.mutate_settings(cx, |s| {
                                                    s.ai.context_lines = lines
                                                });
                                            },
                                        ))
                                    },
                                )),
                            )),
                    ),
            )
            // Command Audit card
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Command Audit", "命令审计日志"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette)
                            .child(self.searchable_inset_row(
                                SettingItem::AiAuditRetention,
                                "",
                                &palette,
                                is_narrow,
                                segmented_shell(&palette).children([7_u32, 30, 90].map(|days| {
                                    segmented_option(
                                        ("audit-retention", days as usize),
                                        if lang.is_zh() {
                                            format!("{days} 天")
                                        } else if days == 1 {
                                            "1 day".to_owned()
                                        } else {
                                            format!("{days} days")
                                        },
                                        settings.audit_retention_days == days,
                                        &palette,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.mutate_settings(cx, |s| {
                                            s.ai.audit_retention_days = days
                                        });
                                    }))
                                })),
                            ))
                            .child(inset_group_divider(&palette))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px(palette.style.inset_row_px())
                                    .py(palette.style.inset_row_py())
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(SPACE_2))
                                    .child(
                                        h_flex()
                                            .gap(px(SPACE_2))
                                            .child(
                                                Button::new("ai-show-audit")
                                                    .small()
                                                    .outline()
                                                    .label(tr(lang, "Refresh Audit", "刷新审计"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.refresh_ai_audit_silently();
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("ai-clear-audit")
                                                    .small()
                                                    .danger()
                                                    .disabled(self.ai_preferences.audit.is_empty())
                                                    .label(tr(lang, "Clear Audit", "清空审计"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        let l = this.lang();
                                                        match AuditLog::beside(
                                                            this.settings_store.path(),
                                                        )
                                                        .clear()
                                                        {
                                                            Ok(()) => {
                                                                this.ai_preferences.audit.clear();
                                                                this.show_toast(
                                                                    BannerTone::Success,
                                                                    tr(
                                                                        l,
                                                                        "Audit cleared",
                                                                        "审计已清空",
                                                                    ),
                                                                    cx,
                                                                );
                                                            }
                                                            Err(err) => {
                                                                this.set_banner(
                                                                    BannerTone::Danger,
                                                                    format!(
                                                                        "{}: {err}",
                                                                        tr(
                                                                            l,
                                                                            "Failed to clear audit log",
                                                                            "清空审计日志失败"
                                                                        )
                                                                    ),
                                                                );
                                                            }
                                                        }
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .child(status_chip(
                                        {
                                            let count = self.ai_preferences.audit.len();
                                            if lang.is_zh() {
                                                format!("{count} 条记录")
                                            } else if count == 1 {
                                                "1 entry".to_owned()
                                            } else {
                                                format!("{count} entries")
                                            }
                                        },
                                        StatusChip::Neutral,
                                        &palette,
                                    )),
                            )
                            .child(inset_group_divider(&palette))
                            .child(if self.ai_preferences.audit.is_empty() {
                                div()
                                    .w_full()
                                    .px(palette.style.inset_row_px())
                                    .py(palette.style.inset_row_py())
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_muted)
                                    .child(if self.ai_preferences.audit_loaded {
                                        tr(
                                            lang,
                                            "No command execution audit entries recorded in this retention window.",
                                            "当前留存周期内暂无命令审计记录。",
                                        )
                                    } else {
                                        tr(
                                            lang,
                                            "Click Refresh Audit to load recorded events.",
                                            "点击「刷新审计」加载已记录的命令事件。",
                                        )
                                    })
                                    .into_any_element()
                            } else {
                                let mut audit_list = v_flex()
                                    .id("ai-audit-scroll")
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(280.0))
                                    .overflow_y_scroll();
                                for (row_idx, event) in
                                    self.ai_preferences.audit.iter().rev().take(50).enumerate()
                                {
                                    if row_idx > 0 {
                                        audit_list = audit_list.child(inset_group_divider(&palette));
                                    }
                                    let (risk_text, risk_tone) = risk_badge(event.risk, lang);
                                    let meta = format!(
                                        "{} · {} · {}{}",
                                        format_audit_time(event.timestamp_ms),
                                        source_label(event.source, lang),
                                        audit_decision_label(&event.decision, lang),
                                        event
                                            .exit_code
                                            .map(|code| {
                                                if lang.is_zh() {
                                                    format!("（退出码 {code}）")
                                                } else {
                                                    format!(" (exit {code})")
                                                }
                                            })
                                            .unwrap_or_default()
                                    );
                                    audit_list = audit_list.child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .px(palette.style.inset_row_px())
                                            .py(px(9.0))
                                            .items_center()
                                            .gap(px(SPACE_2))
                                            .child(status_chip(risk_text, risk_tone, &palette))
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap(px(2.0))
                                                    .child(
                                                        truncate_text(event.command.clone())
                                                            .font_family(ui_mono_font())
                                                            .text_size(palette.font_caption())
                                                            .text_color(palette.text_primary),
                                                    )
                                                    .child(
                                                        truncate_text(meta)
                                                            .text_size(palette.font_micro())
                                                            .text_color(palette.text_muted),
                                                    ),
                                            ),
                                    );
                                }
                                audit_list.into_any_element()
                            }),
                    ),
            )
    }

    fn choose_mcp_transfer_root(&self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some(
                tr(
                    lang,
                    "Choose Local File Transfer Directory",
                    "选择本地文件传输根目录",
                )
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(paths) = choice.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = this.update_in(cx, |this, _, cx| {
                let mut added = 0usize;
                let mut invalid = false;
                let mut to_add = Vec::new();
                for path in paths {
                    let normalized = std::fs::canonicalize(&path).unwrap_or(path);
                    if !normalized.is_absolute() || !normalized.is_dir() {
                        invalid = true;
                        continue;
                    }
                    let s = normalized.to_string_lossy().into_owned();
                    // Strip Windows extended-length prefix \\?\ for clean display/storage.
                    let clean = s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned();
                    if !this.settings.mcp.transfer_roots.contains(&clean)
                        && !to_add.contains(&clean)
                    {
                        to_add.push(clean);
                        added += 1;
                    }
                }
                let l = this.lang();
                if added > 0 {
                    this.mutate_settings(cx, move |s| {
                        for p in to_add {
                            if !s.mcp.transfer_roots.contains(&p) {
                                s.mcp.transfer_roots.push(p);
                            }
                        }
                    });
                    this.show_toast(
                        BannerTone::Success,
                        if l.is_zh() {
                            "已添加目录".to_owned()
                        } else {
                            "Folders added".to_owned()
                        },
                        cx,
                    );
                } else if invalid {
                    this.show_toast(
                        BannerTone::Warning,
                        tr(
                            l,
                            "Invalid path",
                            "路径无效",
                        ),
                        cx,
                    );
                } else {
                    this.show_toast(
                        BannerTone::Info,
                        tr(
                            l,
                            "Already added",
                            "目录已存在",
                        ),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_mcp_settings(
        &self,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang();
        let mcp = &self.settings.mcp;
        let runtime = crate::shell::mcp_runtime_snapshot(cx);
        let sessions: Vec<_> = cx
            .try_global::<SettingsWindowManager>()
            .map(|manager| manager.registry.list())
            .unwrap_or_default()
            .into_iter()
            .filter(|session| {
                session.kind == SessionKind::Terminal && session.state == SessionState::Running
            })
            .collect();
        let connected_host_ids: HashSet<Uuid> = sessions
            .iter()
            .filter_map(|s| s.destination.as_ref().and_then(|d| d.host_profile_id))
            .collect();

        let vault_unlocked = self.vault.status() == VaultStatus::Unlocked;
        let saved_hosts = if vault_unlocked {
            self.vault
                .list_hosts()
                .unwrap_or_default()
                .into_iter()
                .filter(|h| !h.meta.is_deleted())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        let active_client = mcp.export_client.normalize_primary();
        let current = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pipit-term"));
        let binary = current.with_file_name(if cfg!(windows) {
            "pipit-mcp.exe"
        } else {
            "pipit-mcp"
        });
        let token_for_export = if runtime.token.is_empty() {
            "pipit_mcp_token_pending".to_owned()
        } else {
            runtime.token.clone()
        };
        let masked_preview = pipit_mcp::export_client_config(
            active_client,
            mcp.export_transport,
            mcp.port,
            &token_for_export,
            true,
            &binary,
            mcp.headless.max_mode,
        );
        let full_copy_snippet = pipit_mcp::export_client_config(
            active_client,
            mcp.export_transport,
            mcp.port,
            &token_for_export,
            false,
            &binary,
            mcp.headless.max_mode,
        );
        let palette = UiSemanticPalette::current(cx);

        let (status_label, status_tone, port_conflict_msg, is_warning_msg) = if !mcp.enabled {
            (
                tr(lang, "Stopped", "未启动").to_owned(),
                StatusChip::Neutral,
                None,
                false,
            )
        } else {
            match &runtime.status {
                crate::shell::McpRuntimeStatus::Listening {
                    http_port: Some(p), ..
                } => (
                    if lang.is_zh() {
                        format!("监听中 127.0.0.1:{p}")
                    } else {
                        format!("Listening 127.0.0.1:{p}")
                    },
                    StatusChip::Ok,
                    None,
                    false,
                ),
                crate::shell::McpRuntimeStatus::Listening {
                    http_port: None, ..
                } => (
                    tr(lang, "Stdio Ready", "Stdio 就绪").to_owned(),
                    StatusChip::Ok,
                    None,
                    false,
                ),
                crate::shell::McpRuntimeStatus::PortInUse(p) => (
                    if lang.is_zh() {
                        format!("端口 {p} 被占用")
                    } else {
                        format!("Port {p} In Use")
                    },
                    StatusChip::Error,
                    Some(if lang.is_zh() {
                        format!(
                            "本地端口 {p} 已被其他进程占用。不会静默更换端口，请修改端口后点击「应用」。"
                        )
                    } else {
                        format!(
                            "Local port {p} is already in use. Pipit Term will not silently switch ports — choose another port and click Apply."
                        )
                    }),
                    false,
                ),
                crate::shell::McpRuntimeStatus::Error(msg) => (
                    tr(lang, "Start Failed", "启动失败").to_owned(),
                    StatusChip::Error,
                    Some(msg.clone()),
                    false,
                ),
                crate::shell::McpRuntimeStatus::Stopped => (
                    tr(lang, "Starting", "启动中").to_owned(),
                    StatusChip::Warn,
                    None,
                    false,
                ),
                crate::shell::McpRuntimeStatus::WaitingForVault => (
                    tr(lang, "Paused (Workspace Locked)", "已暂停（工作台已锁定）").to_owned(),
                    StatusChip::Warn,
                    Some(
                        tr(
                            lang,
                            "The HTTP service is paused while the workspace is locked. Unlock it to resume with the same fixed token.",
                            "工作台锁定期间 HTTP 服务已暂停。解锁工作台后将以同一个固定令牌恢复服务。",
                        )
                        .to_owned(),
                    ),
                    true,
                ),
            }
        };

        let access_policy_desc = match mcp.access_level {
            McpAccessLevel::ReadOnly => tr(
                lang,
                "Read-only queries; blocks writes.",
                "仅允许读取与查询。",
            ),
            McpAccessLevel::AskEveryTime => tr(
                lang,
                "Queue every action for approval.",
                "所有写操作均需人工审批。",
            ),
            McpAccessLevel::AiApprove => tr(
                lang,
                "AI reviews medium/high-risk calls.",
                "AI 自动审核，高危转人工。",
            ),
            McpAccessLevel::AllowAll => tr(
                lang,
                "Auto-allow within authorized scope.",
                "授权范围内自动放行。",
            ),
        };
        let has_ai_provider = self.settings.ai.has_enabled_model();

        // --- Card 1: Service & Port (including Access Policy) ---
        let mut service_card = inset_group_card(&palette)
            .child(
                self.searchable_inset_row(
                    SettingItem::McpEnableBridge,
                    tr(
                        lang,
                        "Allow external client access.",
                        "供外部客户端接入。",
                    ),
                    &palette,
                    false,
                    h_flex()
                        .items_center()
                        .gap(px(SPACE_2))
                        .when(runtime.pending_approvals > 0, |row| {
                            row.child(status_chip(
                                if lang.is_zh() {
                                    format!("待审批 {}", runtime.pending_approvals)
                                } else {
                                    format!("Pending {}", runtime.pending_approvals)
                                },
                                StatusChip::Warn,
                                &palette,
                            ))
                        })
                        .child(status_chip(status_label, status_tone, &palette))
                        .child(small_switch("mcp-enabled").checked(mcp.enabled).on_click(
                            cx.listener(|this, checked: &bool, _, cx| {
                                this.mutate_settings(cx, |s| s.mcp.enabled = *checked);
                            }),
                        )),
                ),
            )
            .when_some(port_conflict_msg, |card, msg| {
                card.child(
                    div()
                        .w_full()
                        .px(palette.style.inset_row_px())
                        .pb(px(10.0))
                        .text_size(palette.font_caption())
                        .text_color(if is_warning_msg {
                            palette.warning_fg
                        } else {
                            palette.danger_fg
                        })
                        .child(msg),
                )
            })
            .child(inset_group_divider(&palette))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .child(setting_row(
                        tr(lang, "Transport Mode", "传输模式"),
                        "",
                        &palette,
                        is_narrow,
                        segmented_shell(&palette)
                            .child(
                                segmented_option(
                                    "mcp-mode-both",
                                    tr(lang, "HTTP + Stdio", "HTTP + Stdio"),
                                    mcp.transport_mode == McpTransportMode::HttpAndStdio,
                                    &palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.mutate_settings(cx, |s| {
                                            s.mcp.transport_mode = McpTransportMode::HttpAndStdio;
                                        });
                                    },
                                )),
                            )
                            .child(
                                segmented_option(
                                    "mcp-mode-http",
                                    tr(lang, "HTTP Only", "仅 HTTP"),
                                    mcp.transport_mode == McpTransportMode::StreamableHttp,
                                    &palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.mutate_settings(cx, |s| {
                                            s.mcp.transport_mode = McpTransportMode::StreamableHttp;
                                        });
                                    },
                                )),
                            )
                            .child(
                                segmented_option(
                                    "mcp-mode-stdio",
                                    tr(lang, "Stdio Only", "仅 Stdio"),
                                    mcp.transport_mode == McpTransportMode::StdioOnly,
                                    &palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.mutate_settings(cx, |s| {
                                            s.mcp.transport_mode = McpTransportMode::StdioOnly;
                                        });
                                    },
                                )),
                            ),
                    )),
            );

        if mcp.transport_mode.http_enabled() {
            let masked_token_str = pipit_mcp::mask_token(&token_for_export);
            service_card = service_card
                .child(inset_group_divider(&palette))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .child(
                            setting_row(
                                tr(lang, "Listening Port", "监听端口"),
                                tr(lang, "Loopback only.", "仅本机回环。"),
                                &palette,
                                is_narrow,
                            h_flex()
                                .items_center()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .w(px(84.0))
                                        .child(settings_input(&self.mcp_port_input, &palette)),
                                )
                                .child(
                                    Button::new("mcp-apply-port")
                                        .small()
                                        .outline()
                                        .label(tr(lang, "Apply", "应用"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let raw = this
                                                .mcp_port_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_owned();
                                            match raw.parse::<u16>() {
                                                Ok(port) if port >= 1024 => {
                                                    this.mutate_settings(cx, |s| s.mcp.port = port);
                                                    this.show_toast(
                                                        BannerTone::Success,
                                                        if this.lang().is_zh() {
                                                            "端口已更新".to_owned()
                                                        } else {
                                                            "Port updated".to_owned()
                                                        },
                                                        cx,
                                                    );
                                                }
                                                _ => {
                                                    this.set_banner(
                                                        BannerTone::Danger,
                                                        tr(
                                                            this.lang(),
                                                            "Port must be a number between 1024 and 65535.",
                                                            "端口必须为 1024 到 65535 之间的数字。",
                                                        ),
                                                    );
                                                }
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                    ),
                )
                .child(inset_group_divider(&palette))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(palette.style.inset_row_px())
                        .py(palette.style.inset_row_py())
                        .child(
                            setting_row(
                                tr(lang, "Bearer Token", "访问令牌"),
                                &format!(
                                    "{} {}",
                                    tr(lang, "Current:", "当前："),
                                    masked_token_str
                                ),
                                &palette,
                                is_narrow,
                            h_flex()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(
                                    segmented_shell(&palette)
                                        .child(
                                            segmented_option(
                                                "mcp-token-rotate",
                                                tr(lang, "Rotate", "重启轮换"),
                                                mcp.token_mode == McpTokenMode::RotateOnStart,
                                                &palette,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mutate_settings(cx, |s| {
                                                    s.mcp.token_mode = McpTokenMode::RotateOnStart;
                                                });
                                            })),
                                        )
                                        .child(
                                            segmented_option(
                                                "mcp-token-fixed",
                                                tr(lang, "Workspace Fixed", "固定令牌"),
                                                mcp.token_mode == McpTokenMode::FixedVault,
                                                &palette,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mutate_settings(cx, |s| {
                                                    s.mcp.token_mode = McpTokenMode::FixedVault;
                                                });
                                            })),
                                        ),
                                )
                                .child(
                                    Button::new("mcp-regen-token")
                                        .small()
                                        .outline()
                                        .label(tr(lang, "Regenerate", "重新生成"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.vault.status() != VaultStatus::Unlocked
                                                && this.settings.mcp.token_mode
                                                    == McpTokenMode::FixedVault
                                            {
                                                let l = this.lang();
                                                this.show_toast(
                                                    BannerTone::Warning,
                                                    tr(
                                                        l,
                                                        "Unlock first",
                                                        "请先解锁",
                                                    ),
                                                    cx,
                                                );
                                                return;
                                            }
                                            crate::shell::regenerate_mcp_token(cx);
                                            this.show_toast(
                                                BannerTone::Success,
                                                tr(
                                                    this.lang(),
                                                    "Token generated",
                                                    "已生成令牌",
                                                ),
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                    ),
                );
        }

        // Access Policy inside Service & Port card!
        service_card = service_card
            .child(inset_group_divider(&palette))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .gap(px(SPACE_2))
                    .child(setting_row(
                        tr(lang, "Access Policy", "调用策略"),
                        access_policy_desc,
                        &palette,
                        is_narrow,
                        segmented_shell(&palette)
                            .child(
                                segmented_option(
                                    "mcp-policy-readonly",
                                    tr(lang, "Read-Only", "只读"),
                                    mcp.access_level == McpAccessLevel::ReadOnly,
                                    &palette,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mutate_settings(cx, |s| {
                                        s.mcp.access_level = McpAccessLevel::ReadOnly;
                                    });
                                })),
                            )
                            .child(
                                segmented_option(
                                    "mcp-policy-ask",
                                    tr(lang, "Ask Every Time", "每次审批"),
                                    mcp.access_level == McpAccessLevel::AskEveryTime,
                                    &palette,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mutate_settings(cx, |s| {
                                        s.mcp.access_level = McpAccessLevel::AskEveryTime;
                                    });
                                })),
                            )
                            .child(
                                segmented_option(
                                    "mcp-policy-ai",
                                    tr(lang, "AI Approve", "AI 审批"),
                                    mcp.access_level == McpAccessLevel::AiApprove,
                                    &palette,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mutate_settings(cx, |s| {
                                        s.mcp.access_level = McpAccessLevel::AiApprove;
                                    });
                                })),
                            )
                            .child(
                                segmented_option(
                                    "mcp-policy-allowall",
                                    tr(lang, "Allow All", "全部允许"),
                                    mcp.access_level == McpAccessLevel::AllowAll,
                                    &palette,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mutate_settings(cx, |s| {
                                        s.mcp.access_level = McpAccessLevel::AllowAll;
                                    });
                                })),
                            ),
                    ))
                    .when(
                        mcp.access_level == McpAccessLevel::AiApprove && !has_ai_provider,
                        |el| {
                            el.child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.warning_fg)
                                    .child(tr(
                                        lang,
                                        "No active AI model configured in AI Assistant settings; calls will safely fall back to the manual approval queue in MCP Tasks.",
                                        "尚未在「AI 助手」中配置可用模型；当前请求将自动回退到右上角「MCP 任务」人工审批队列。",
                                    )),
                            )
                        },
                    ),
            );

        // --- Card 2: Authorized Scope (3 Radio Cards + Selected Hosts Multi-Select Dropdown + Transfer Roots Folder Picker + Headless) ---
        let current_scope = mcp.authorization_scope();
        let selected_count = saved_hosts
            .iter()
            .filter(|h| mcp.allowed_hosts.contains(&h.meta.id))
            .count();

        let scope_options: [(McpAuthorizationScope, &str, &str, String); 3] = [
            (
                McpAuthorizationScope::AllHosts,
                tr(lang, "Allow All Hosts", "允许所有主机"),
                tr(
                    lang,
                    "All saved Vault hosts and active sessions.",
                    "授权全部已保存主机与活跃会话。",
                ),
                if lang.is_zh() {
                    format!("{} 台主机", saved_hosts.len())
                } else if saved_hosts.len() == 1 {
                    "1 host".to_owned()
                } else {
                    format!("{} hosts", saved_hosts.len())
                },
            ),
            (
                McpAuthorizationScope::AllConnectedHosts,
                tr(lang, "Allow All Connected Hosts", "允许所有已连接主机"),
                tr(
                    lang,
                    "Only currently connected hosts and sessions.",
                    "仅授权当前已连接的主机与会话。",
                ),
                if lang.is_zh() {
                    format!("{} 个活跃", sessions.len())
                } else {
                    format!("{} live", sessions.len())
                },
            ),
            (
                McpAuthorizationScope::SelectedHosts,
                tr(lang, "Selected Hosts", "指定主机"),
                tr(
                    lang,
                    "Only hosts checked in the list below.",
                    "仅授权下方已勾选的主机。",
                ),
                if lang.is_zh() {
                    format!("已勾选 {selected_count} 台")
                } else {
                    format!("{selected_count} selected")
                },
            ),
        ];

        let mut scope_radios = v_flex().w_full().min_w_0().gap(px(SPACE_2));
        for (idx, (scope, title, desc, badge)) in scope_options.into_iter().enumerate() {
            let selected = current_scope == scope;
            let hover_border = palette.accent;
            scope_radios = scope_radios.child(
                h_flex()
                    .id(("mcp-scope-radio", idx))
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(10.0))
                    .gap(px(10.0))
                    .items_center()
                    .justify_between()
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .bg(if selected {
                        palette.accent_soft
                    } else {
                        palette.bg_2
                    })
                    .border_1()
                    .border_color(if selected {
                        palette.accent
                    } else {
                        palette.border_subtle
                    })
                    .hover(move |st| st.border_color(hover_border))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mutate_settings(cx, |s| s.mcp.set_authorization_scope(scope));
                        if scope != McpAuthorizationScope::SelectedHosts {
                            this.mcp_host_dropdown_open = false;
                        }
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(10.0))
                            // Radio indicator ring
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(16.0))
                                    .rounded(palette.radius_pill())
                                    .border_2()
                                    .border_color(if selected {
                                        palette.accent
                                    } else {
                                        palette.border_strong
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(selected, |ring| {
                                        ring.child(
                                            div().size(px(8.0)).rounded_full().bg(palette.accent),
                                        )
                                    }),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_size(palette.font_item())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_muted)
                                            .child(desc),
                                    ),
                            ),
                    )
                    .child(status_chip(
                        badge,
                        if selected {
                            StatusChip::Accent
                        } else {
                            StatusChip::Neutral
                        },
                        &palette,
                    )),
            );
        }

        let mut scope_body = v_flex()
            .w_full()
            .min_w_0()
            .px(palette.style.inset_row_px())
            .py(palette.style.inset_row_py())
            .gap(px(10.0))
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
                            .child(tr(lang, "Host Authorization Mode", "主机授权模式")),
                    )
                    .when(!mcp.enabled, |row| {
                        row.child(status_chip(
                            tr(lang, "Service Stopped", "服务未启用"),
                            StatusChip::Neutral,
                            &palette,
                        ))
                    }),
            )
            .child(scope_radios);

        // Selected Hosts picker trigger & chips (opens centered modal without shifting layout)
        if current_scope == McpAuthorizationScope::SelectedHosts {
            let checked_hosts: Vec<_> = saved_hosts
                .iter()
                .filter(|h| mcp.allowed_hosts.contains(&h.meta.id))
                .collect();
            let dropdown_open = self.mcp_host_dropdown_open;
            let trigger_summary = if !vault_unlocked {
                tr(
                    lang,
                    "Unlock the workspace to select hosts…",
                    "请先解锁工作台以选择主机…",
                )
                .to_string()
            } else if saved_hosts.is_empty() {
                tr(lang, "No saved hosts in Vault", "保险库中暂无已保存主机").to_string()
            } else if selected_count == 0 {
                tr(
                    lang,
                    "Click to choose authorized hosts (none selected)…",
                    "点击选择允许连接的主机（当前未勾选任何主机）…",
                )
                .to_string()
            } else if lang.is_zh() {
                format!("已授权 {selected_count} / {} 台主机", saved_hosts.len())
            } else {
                format!("{selected_count} of {} hosts authorized", saved_hosts.len())
            };

            let mut dropdown_box = v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_2))
                .pt(px(2.0))
                .child(
                    h_flex()
                        .id("mcp-host-dropdown-trigger")
                        .w_full()
                        .max_w(px(SETTINGS_WIDE_CONTROL_MAX_WIDTH_PX))
                        .min_w_0()
                        .h(palette.style.control_h_sm())
                        .px(px(10.0))
                        .py_0()
                        .gap(px(8.0))
                        .items_center()
                        .justify_between()
                        .rounded(palette.radius_control())
                        .cursor_pointer()
                        .bg(palette.card)
                        .border_1()
                        .border_color(if dropdown_open {
                            palette.accent
                        } else {
                            palette.border_subtle
                        })
                        .hover(move |st| st.bg(palette.card_hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.mcp_host_dropdown_open = !this.mcp_host_dropdown_open;
                            if this.mcp_host_dropdown_open {
                                window.focus(&this.mcp_host_filter_input.focus_handle(cx), cx);
                            }
                            cx.notify();
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(div().size(px(7.0)).flex_shrink_0().rounded_full().bg(
                                    if selected_count > 0 {
                                        palette.success_dot
                                    } else {
                                        palette.warning_dot
                                    },
                                ))
                                .child(
                                    truncate_text(trigger_summary)
                                        .text_size(palette.font_item())
                                        .font_weight(if selected_count > 0 {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if selected_count > 0 {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(palette.radius_badge())
                                .bg(palette.accent_soft)
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_ink(
                                    palette.card.blend(palette.accent_soft),
                                ))
                                .child(tr(lang, "Choose Hosts…", "选择主机…")),
                        ),
                );

            // Removable chips for currently checked hosts (separate close button prevents mis-clicks)
            if !checked_hosts.is_empty() {
                dropdown_box =
                    dropdown_box.child(h_flex().w_full().flex_wrap().gap(px(6.0)).children(
                        checked_hosts.into_iter().map(|host| {
                            let hid = host.meta.id;
                            let name = host.name.clone();
                            let remove_label = if lang.is_zh() {
                                format!("移除主机「{name}」授权")
                            } else {
                                format!("Revoke authorization for {name}")
                            };
                            let is_live = connected_host_ids.contains(&hid);
                            h_flex()
                                .pl(px(8.0))
                                .pr(px(3.0))
                                .py(px(2.0))
                                .gap(px(4.0))
                                .items_center()
                                .rounded(palette.radius_badge())
                                .bg(palette.accent_soft)
                                .border_1()
                                .border_color(palette.accent_line)
                                .when(is_live, |chip| {
                                    chip.child(
                                        div()
                                            .size(px(6.0))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(palette.success_dot),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(palette.font_caption())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(name),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("mcp-chip-{hid}")))
                                        .ghost()
                                        .xsmall()
                                        .icon(SettingsIcon::Close.icon())
                                        .accessibility_label(remove_label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.mutate_settings(cx, |s| {
                                                s.mcp.allowed_hosts.remove(&hid);
                                            });
                                        })),
                                )
                        }),
                    ));
            }

            scope_body = scope_body.child(dropdown_box);
        }

        let mut scope_card = inset_group_card(&palette).child(
            div()
                .id(SettingItem::McpAllowAllSessions.id())
                .w_full()
                .min_w_0()
                .child(scope_body),
        );

        // Local File Transfer Roots (Native directory picker dialog — Item 12)
        scope_card = scope_card
            .child(inset_group_divider(&palette))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .gap(px(10.0))
                    .child(setting_row(
                        tr(lang, "Local Transfer Roots", "本地文件传输根目录"),
                        "",
                        &palette,
                        is_narrow,
                        Button::new("mcp-choose-transfer-root")
                            .small()
                            .outline()
                            .label(tr(lang, "Choose Folder…", "选择目录"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_mcp_transfer_root(window, cx);
                            })),
                    ))
                    .child(if mcp.transfer_roots.is_empty() {
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(palette.radius_control())
                            .bg(palette.bg_2)
                            .border_1()
                            .border_color(palette.border_hairline)
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "No local transfer folders selected. Click \"Choose Folder…\" to authorize a directory.",
                                "尚未添加本地传输目录，点击「选择目录…」从系统弹窗中选择授权文件夹。",
                            ))
                            .into_any_element()
                    } else {
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.0))
                            .children(mcp.transfer_roots.iter().enumerate().map(|(idx, root)| {
                                let root_clone = root.clone();
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .gap(px(SPACE_2))
                                    .items_center()
                                    .justify_between()
                                    .rounded(palette.radius_control())
                                    .bg(palette.bg_2)
                                    .border_1()
                                    .border_color(palette.border_subtle)
                                    .child(
                                        truncate_text(root.clone())
                                            .font_family(ui_mono_font())
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_primary),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "mcp-rm-root-{idx}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(SettingsIcon::Close.icon())
                                        .accessibility_label(tr(lang, "Remove folder", "移除目录"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let target = root_clone.clone();
                                            this.mutate_settings(cx, |s| {
                                                s.mcp.transfer_roots.retain(|r| r != &target);
                                            });
                                        })),
                                    )
                            }))
                            .into_any_element()
                    }),
            )
            // Headless CLI direct-connect toggle
            .child(inset_group_divider(&palette))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(palette.style.inset_row_px())
                    .py(palette.style.inset_row_py())
                    .child(
                        setting_row(
                            tr(lang, "Headless CLI Direct-Connect", "无界面直连模式"),
                            tr(
                                lang,
                                "Allow pipit-mcp serve without UI.",
                                "允许独立运行 pipit-mcp serve。",
                            ),
                            &palette,
                            is_narrow,
                        h_flex()
                            .items_center()
                            .gap(px(SPACE_2))
                            .when(mcp.headless.enabled, |row| {
                                row.child(
                                    segmented_shell(&palette)
                                        .child(
                                            segmented_option(
                                                "mcp-hl-ro",
                                                tr(lang, "Read-Only", "只读"),
                                                mcp.headless.max_mode == McpHeadlessMode::ReadOnly,
                                                &palette,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mutate_settings(cx, |s| {
                                                    s.mcp.headless.max_mode =
                                                        McpHeadlessMode::ReadOnly;
                                                });
                                            })),
                                        )
                                        .child(
                                            segmented_option(
                                                "mcp-hl-low",
                                                tr(lang, "Low-Risk", "低风险"),
                                                mcp.headless.max_mode
                                                    == McpHeadlessMode::LowRiskCommands,
                                                &palette,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mutate_settings(cx, |s| {
                                                    s.mcp.headless.max_mode =
                                                        McpHeadlessMode::LowRiskCommands;
                                                });
                                            })),
                                        )
                                        .child(
                                            segmented_option(
                                                "mcp-hl-all",
                                                tr(lang, "Allow All", "全部允许"),
                                                mcp.headless.max_mode == McpHeadlessMode::AllowAll,
                                                &palette,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mutate_settings(cx, |s| {
                                                    s.mcp.headless.max_mode =
                                                        McpHeadlessMode::AllowAll;
                                                });
                                            })),
                                        ),
                                )
                            })
                            .child(
                                small_switch("mcp-headless-enabled")
                                    .checked(mcp.headless.enabled)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.mutate_settings(cx, |s| {
                                            s.mcp.headless.enabled = *checked;
                                        });
                                    })),
                            ),
                    ),
                ),
            );

        // --- Card 3: Redesigned Client Configuration Export (4 Primary Clients — Item 13) ---
        let copy_snippet = full_copy_snippet.clone();
        let format_badge = active_client.format_badge(mcp.export_transport);
        let file_hint = active_client.config_file_hint(mcp.export_transport);

        let client_per_row = if is_narrow { 2 } else { 4 };
        let client_cards: Vec<AnyElement> = McpClientExport::PRIMARY
            .into_iter()
            .map(|client| {
                let selected = active_client == client;
                let badge = client.format_badge(mcp.export_transport);
                let hover_border = palette.accent;
                let card_surface = if selected {
                    palette.card.blend(palette.accent_soft)
                } else {
                    palette.bg_2
                };
                v_flex()
                    .id(SharedString::from(format!("mcp-export-client-{client:?}")))
                    .flex_1()
                    .min_w_0()
                    .px(px(11.0))
                    .py(px(10.0))
                    .gap(px(4.0))
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .bg(if selected {
                        palette.accent_soft
                    } else {
                        palette.bg_2
                    })
                    .border_1()
                    .border_color(if selected {
                        palette.accent
                    } else {
                        palette.border_subtle
                    })
                    .hover(move |st| st.border_color(hover_border))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mutate_settings(cx, |s| {
                            s.mcp.export_client = client;
                        });
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.5))
                                    .rounded(palette.radius_badge())
                                    .bg(if selected {
                                        palette.accent.opacity(0.20)
                                    } else {
                                        palette.bg_4
                                    })
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if selected {
                                        palette.accent_ink(card_surface)
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(badge),
                            )
                            .when(selected, |row| {
                                row.child(div().size(px(7.0)).rounded_full().bg(palette.accent))
                            }),
                    )
                    .child(
                        truncate_text(client.label())
                            .text_size(palette.font_item())
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(palette.text_primary),
                    )
                    .into_any_element()
            })
            .collect();

        let mut client_rows: Vec<Div> = Vec::new();
        let mut c_iter = client_cards.into_iter().peekable();
        while c_iter.peek().is_some() {
            let chunk: Vec<AnyElement> = c_iter.by_ref().take(client_per_row).collect();
            let missing = client_per_row.saturating_sub(chunk.len());
            client_rows.push(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .children(chunk)
                    .children((0..missing).map(|_| div().flex_1().min_w_0().into_any_element())),
            );
        }

        v_flex()
            .w_full()
            .min_w_0()
            .gap(palette.style.section_gap())
            .child(section_header(
                tr(lang, "MCP Service", "MCP 服务"),
                tr(lang, "Local HTTP & Stdio MCP server and client config.", "本地 HTTP / Stdio MCP 服务与客户端配置。"),
                &palette,
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Service & Port", "服务与端口"),
                        &palette,
                    ))
                    .child(service_card),
            )
            .child(self.searchable_block(
                SettingItem::McpAuthorizedSessions,
                &palette,
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Authorized Scope", "授权范围"),
                        &palette,
                    ))
                    .child(scope_card),
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .child(setting_group_title(
                        tr(lang, "Client Configuration", "客户端接入配置"),
                        &palette,
                    ))
                    .child(
                        inset_group_card(&palette).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .px(palette.style.inset_row_px())
                                .py(palette.style.inset_row_py())
                                .gap(px(SPACE_3))
                                // 4 Primary Clients grid
                                .children(client_rows)
                                // Transport selector bar
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(SPACE_2))
                                        .child(
                                            segmented_shell(&palette)
                                                .child(
                                                    segmented_option(
                                                        "mcp-exp-http",
                                                        "Streamable HTTP",
                                                        mcp.export_transport
                                                            == McpExportTransport::Http,
                                                        &palette,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.mutate_settings(cx, |s| {
                                                            s.mcp.export_transport =
                                                                McpExportTransport::Http;
                                                        });
                                                    })),
                                                )
                                                .child(
                                                    segmented_option(
                                                        "mcp-exp-stdio",
                                                        tr(lang, "Stdio Bridge", "Stdio 桥接"),
                                                        mcp.export_transport
                                                            == McpExportTransport::Stdio,
                                                        &palette,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.mutate_settings(cx, |s| {
                                                            s.mcp.export_transport =
                                                                McpExportTransport::Stdio;
                                                        });
                                                    })),
                                                )
                                                .child(
                                                    segmented_option(
                                                        "mcp-exp-headless",
                                                        tr(lang, "Headless CLI", "无界面直连"),
                                                        mcp.export_transport
                                                            == McpExportTransport::Headless,
                                                        &palette,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.mutate_settings(cx, |s| {
                                                            s.mcp.export_transport =
                                                                McpExportTransport::Headless;
                                                        });
                                                    })),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.font_caption())
                                                .text_color(palette.text_muted)
                                                .child(tr(
                                                    lang,
                                                    "Token is masked below; copy includes full token.",
                                                    "下方预览已脱敏，点击复制将写入完整访问令牌。",
                                                )),
                                        ),
                                )
                                // Elevated Code Snippet Panel
                                .child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .rounded(palette.radius_control())
                                        .bg(palette.bg_2)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        // Code panel header bar
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .min_w_0()
                                                .px(px(12.0))
                                                .py(px(8.0))
                                                .bg(palette.bg_4.opacity(0.65))
                                                .border_b_1()
                                                .border_color(palette.border_hairline)
                                                .items_center()
                                                .justify_between()
                                                .gap(px(SPACE_2))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .child(status_chip(
                                                            format_badge,
                                                            StatusChip::Accent,
                                                            &palette,
                                                        ))
                                                        .child(
                                                            truncate_text(file_hint)
                                                                .font_family(ui_mono_font())
                                                                .text_size(palette.font_caption())
                                                                .text_color(palette.text_secondary),
                                                        ),
                                                )
                                                .child(
                                                    Button::new("copy-mcp-selected-config")
                                                        .xsmall()
                                                        .primary()
                                                        .label(tr(lang, "Copy Config", "复制配置"))
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        copy_snippet.clone(),
                                                                    ),
                                                                );
                                                                let l = this.lang();
                                                                this.show_toast(
                                                                    BannerTone::Success,
                                                                    if l.is_zh() {
                                                                        "已复制配置".to_owned()
                                                                    } else {
                                                                        "Copied".to_owned()
                                                                    },
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                        // Code body
                                        .child(
                                            div()
                                                .id("mcp-export-code-scroll")
                                                .w_full()
                                                .min_w_0()
                                                .overflow_x_scroll()
                                                .whitespace_nowrap()
                                                .px(px(14.0))
                                                .py(px(12.0))
                                                .font_family(ui_mono_font())
                                                .text_size(palette.font_caption())
                                                .line_height(palette.style.line_height(18.0))
                                                .text_color(palette.text_primary)
                                                .child(masked_preview),
                                        ),
                                ),
                        ),
                    ),
            )
    }

    pub(super) fn render_ai_provider_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.ai_preferences.editor.as_ref()?;
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let is_narrow = viewport.width < px(540.0);
        let id = editor.original.id;
        let is_existing = self.settings.ai.providers.iter().any(|item| item.id == id);
        let has_saved_creds = self.vault.status() == VaultStatus::Unlocked
            && self
                .vault
                .load_ai_provider_secret(id)
                .ok()
                .flatten()
                .is_some();

        let field_block = |label: &str, field: &Entity<InputState>, is_secret: bool| {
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
                    settings_input(field, &palette).max_w_full().mask_toggle()
                } else {
                    settings_input(field, &palette).max_w_full()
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

        let mut all_editor_models = editor.available_models.clone();
        merge_unique_models(&mut all_editor_models, editor.enabled_models.iter().cloned());
        let enabled_count = editor.enabled_models.len();
        let total_count = all_editor_models.len();
        let dropdown_summary = if enabled_count == 1 {
            editor.enabled_models[0].clone()
        } else if enabled_count > 1 {
            if lang.is_zh() {
                format!("已启用 {enabled_count} 个模型")
            } else {
                format!("{enabled_count} models enabled")
            }
        } else if total_count > 0 {
            if lang.is_zh() {
                format!("选择要启用的模型（共 {total_count} 个）")
            } else {
                format!("Select models to enable ({total_count} available)")
            }
        } else {
            tr(
                lang,
                "Select models to enable…",
                "选择要启用的模型…",
            )
            .to_owned()
        };

        let mut editor_models_popover = Popover::new("ai-editor-models-popover")
            .w_full()
            .anchor(Anchor::TopLeft)
            .offset(px(6.0))
            .open(editor.model_dropdown_open)
            .trigger_with({
                let accent = palette.accent;
                let border_color = if editor.model_dropdown_open {
                    accent
                } else {
                    palette.border_subtle
                };
                let text_color = if enabled_count > 0 {
                    palette.text_primary
                } else {
                    palette.text_muted
                };
                let chevron = if editor.model_dropdown_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                };
                let card_bg = palette.card;
                let hover_bg = palette.card_hover;
                let h = palette.style.control_h_sm();
                let radius = palette.radius_control();
                let font_size = palette.font_item();
                let muted = palette.text_muted;
                move |_, _, _| {
                    h_flex()
                        .id("ai-editor-models-trigger")
                        .test_support()
                        .w_full()
                        .min_w_0()
                        .h(h)
                        .px(px(10.0))
                        .gap(px(8.0))
                        .items_center()
                        .justify_between()
                        .rounded(radius)
                        .cursor_pointer()
                        .bg(card_bg)
                        .border_1()
                        .border_color(border_color)
                        .hover(move |st| st.bg(hover_bg))
                        .child(
                            truncate_text(dropdown_summary.clone())
                                .flex_1()
                                .min_w_0()
                                .text_size(font_size)
                                .text_color(text_color),
                        )
                        .child(
                            Icon::new(chevron)
                                .xsmall()
                                .flex_shrink_0()
                                .text_color(muted),
                        )
                        .into_any_element()
                }
            })
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                let mut closed = false;
                if let Some(editor) = this.ai_preferences.editor.as_mut() {
                    editor.model_dropdown_open = *open;
                    if *open {
                        window.focus(&editor.model_filter.focus_handle(cx), cx);
                    } else {
                        closed = true;
                    }
                }
                if closed {
                    window.focus(&this.focus_handle, cx);
                }
                cx.notify();
            }));

        if editor.model_dropdown_open {
            let query = editor.model_filter.read(cx).value().trim().to_lowercase();
            let filtered: Vec<String> = all_editor_models
                .iter()
                .filter(|m| query.is_empty() || m.to_lowercase().contains(&query))
                .cloned()
                .collect();
            let hover_bg = palette.hover;
            let mut list = v_flex()
                .id("ai-editor-models-list")
                .w_full()
                .min_w_0()
                .max_h(px(200.0))
                .overflow_y_scroll()
                .gap(px(2.0));

            if all_editor_models.is_empty() {
                list = list.child(
                    div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(12.0))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Click Fetch Models or add a model ID below.",
                            "点击「获取模型」或在下方手动添加模型 ID。",
                        )),
                );
            } else if filtered.is_empty() {
                list = list.child(
                    div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(12.0))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(lang, "No matching models", "没有匹配的模型")),
                );
            } else {
                for (idx, model) in filtered.into_iter().enumerate() {
                    let checked = editor.enabled_models.iter().any(|m| m == &model);
                    let model_val = model.clone();
                    list = list.child(
                        h_flex()
                            .id(SharedString::from(format!("ai-editor-model-option-{idx}")))
                            .test_support()
                            .aria_label(model.clone())
                            .w_full()
                            .min_w_0()
                            .px(px(8.0))
                            .py(px(6.0))
                            .gap(px(8.0))
                            .items_center()
                            .rounded(palette.radius_control_inner())
                            .cursor_pointer()
                            .bg(if checked {
                                palette.accent_soft.opacity(0.45)
                            } else {
                                transparent_black()
                            })
                            .hover(move |st| st.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) = this.ai_preferences.editor.as_mut() {
                                    if checked {
                                        editor.enabled_models.retain(|m| m != &model_val);
                                    } else if !editor
                                        .enabled_models
                                        .iter()
                                        .any(|m| m == &model_val)
                                    {
                                        editor.enabled_models.push(model_val.clone());
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(16.0))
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
                                truncate_text(model)
                                    .font_family(ui_mono_font())
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_primary),
                            ),
                    );
                }
            }

            let popover_width = if is_narrow { px(310.0) } else { px(380.0) };
            let panel = v_flex()
                .id("ai-editor-models-panel")
                .test_support()
                .w(popover_width)
                .p(px(8.0))
                .gap(px(8.0))
                .rounded(palette.radius_control())
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_md()
                .child(
                    settings_input(&editor.model_filter, &palette)
                        .max_w_full()
                        .prefix(
                            SettingsIcon::Search
                                .icon()
                                .xsmall()
                                .text_color(palette.text_muted),
                        )
                        .cleanable(true),
                )
                .child(list)
                .child(inset_group_divider(&palette))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(settings_input(&editor.manual_model, &palette).max_w_full()),
                        )
                        .child(
                            Button::new("ai-editor-manual-model-add")
                                .small()
                                .outline()
                                .icon(IconName::Plus)
                                .label(tr(lang, "Add", "添加"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_editor_manual_model(window, cx);
                                })),
                        ),
                );
            editor_models_popover = editor_models_popover.content(move |_, _, _| panel);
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
                                SettingsIcon::Ai
                                    .icon()
                                    .xsmall()
                                    .text_color(palette.accent_ink(
                                        palette.popover.blend(palette.accent_soft),
                                    )),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(modal_header_title(
                                        format!(
                                            "{} · {}",
                                            if is_existing {
                                                tr(lang, "Edit Provider", "编辑模型服务")
                                            } else {
                                                tr(lang, "New Provider", "添加模型服务")
                                            },
                                            editor.original.protocol.label()
                                        ),
                                        &palette,
                                    ))
                                    .when(has_saved_creds, |row| {
                                        row.child(status_chip(
                                            tr(lang, "Vault Credentials", "已存保险库凭据"),
                                            StatusChip::Ok,
                                            &palette,
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_muted)
                                    .child(ai_protocol_hint(editor.original.protocol, lang)),
                            ),
                    ),
            )
            .child(
                Button::new("ai-close-provider-editor")
                    .ghost()
                    .xsmall()
                    .icon(SettingsIcon::Close.icon())
                    .accessibility_label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_ai_editor(window, cx);
                    })),
            );

        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(14.0))
            .when_some(self.render_status_banner(&palette, cx), |col, b| {
                col.child(b)
            })
            // Section 1: Basic Configuration & Endpoint
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_micro())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_faint)
                            .child(tr(lang, "BASIC INFO & ENDPOINT", "基础配置与端点")),
                    )
                    .when(editor.is_new, |col| {
                        col.child(h_flex().w_full().flex_wrap().gap(px(5.0)).children(
                            AiProtocol::ALL.into_iter().map(|proto| {
                                let active = editor.original.protocol == proto;
                                Button::new(("ai-editor-proto", proto as usize))
                                    .xsmall()
                                    .map(|b| if active { b.primary() } else { b.outline() })
                                    .label(ai_protocol_tag(proto))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.switch_editor_protocol(proto, window, cx);
                                    }))
                            }),
                        ))
                    })
                    .child(two_col(
                        field_block(tr(lang, "Provider Name", "服务名称"), &editor.name, false),
                        field_block(
                            tr(lang, "Base URL", "服务地址（Base URL）"),
                            &editor.endpoint,
                            false,
                        ),
                    )),
            )
            // Section 2: Authentication (Vault Encrypted)
            .child(
                v_flex()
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
                                        "AUTHENTICATION (VAULT ENCRYPTED)",
                                        "访问凭据（保险库加密存储）",
                                    )),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(palette.font_caption())
                                            .text_color(palette.text_muted)
                                            .child(tr(lang, "Require Credentials", "强制鉴权")),
                                    )
                                    .child(
                                        small_switch("ai-requires-auth")
                                            .checked(editor.requires_credentials)
                                            .on_click(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if let Some(editor) =
                                                        &mut this.ai_preferences.editor
                                                    {
                                                        editor.requires_credentials = *checked;
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            ),
                    )
                    .child(field_block(
                        tr(
                            lang,
                            "API Key (leave blank to keep saved)",
                            "API Key（留空保留已保存密钥）",
                        ),
                        &editor.key,
                        true,
                    ))
                    .child(two_col(
                        field_block(
                            tr(
                                lang,
                                "Custom Header Name (optional)",
                                "自定义请求头名称（可选）",
                            ),
                            &editor.header,
                            false,
                        ),
                        field_block(
                            tr(lang, "Custom Header Value", "自定义请求头值"),
                            &editor.header_value,
                            true,
                        ),
                    )),
            )
            // Section 3: Models (auto-fetch + multi-select checkbox dropdown)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_micro())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_faint)
                            .child(tr(
                                lang,
                                "MODELS (AUTO-FETCH & CHECK TO ENABLE)",
                                "模型选择（自动获取并勾选启用）",
                            )),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_2))
                            .items_center()
                            .child(div().flex_1().min_w_0().child(editor_models_popover))
                            .child(
                                Button::new("ai-editor-fetch-models")
                                    .small()
                                    .outline()
                                    .flex_shrink_0()
                                    .loading(editor.fetching_models)
                                    .disabled(editor.fetching_models)
                                    .label(tr(lang, "Fetch Models", "获取模型"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.fetch_editor_models(cx);
                                    })),
                            ),
                    )
                    .when_some(editor.fetch_status.as_ref(), |col, (tone, msg)| {
                        let color = match tone {
                            BannerTone::Success => palette.success_fg,
                            BannerTone::Warning => palette.warning_fg,
                            BannerTone::Danger => palette.danger_fg,
                            BannerTone::Info => palette.text_secondary,
                        };
                        col.child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(color)
                                .child(msg.clone()),
                        )
                    })
                    .when(!editor.enabled_models.is_empty(), |col| {
                        col.child(
                            h_flex().w_full().flex_wrap().gap(px(5.0)).children(
                                editor.enabled_models.iter().enumerate().map(|(idx, model)| {
                                    let model_rm = model.clone();
                                    h_flex()
                                        .pl(px(7.0))
                                        .pr(px(3.0))
                                        .py(px(1.5))
                                        .gap(px(4.0))
                                        .items_center()
                                        .rounded(palette.radius_badge())
                                        .bg(palette.accent_soft)
                                        .border_1()
                                        .border_color(palette.accent_line)
                                        .child(
                                            div()
                                                .font_family(ui_mono_font())
                                                .text_size(palette.font_micro())
                                                .text_color(palette.text_primary)
                                                .child(model.clone()),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "ai-editor-model-chip-rm-{idx}"
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .size(px(16.0))
                                            .p_0()
                                            .icon(Icon::new(IconName::Close).size(px(10.0)))
                                            .accessibility_label(tr(
                                                lang,
                                                "Disable model",
                                                "禁用模型",
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(editor) =
                                                    this.ai_preferences.editor.as_mut()
                                                {
                                                    editor
                                                        .enabled_models
                                                        .retain(|m| m != &model_rm);
                                                    cx.notify();
                                                }
                                            })),
                                        )
                                }),
                            ),
                        )
                    }),
            )
            // Section 4: Network & Timeout
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .text_size(palette.font_micro())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_faint)
                            .child(tr(lang, "NETWORK & TIMEOUT", "网络与超时设置")),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .when(is_narrow, |el| el.flex_col())
                            .when(!is_narrow, |el| el.flex_row())
                            .gap(px(SPACE_3))
                            .child(field_block(
                                tr(
                                    lang,
                                    "Proxy (empty = system, direct, or URL)",
                                    "代理（留空跟随系统，可填 direct 或代理 URL）",
                                ),
                                &editor.proxy,
                                false,
                            ))
                            .child(
                                v_flex()
                                    .when(is_narrow, |d| d.w_full())
                                    .when(!is_narrow, |d| d.w(px(140.0)))
                                    .flex_shrink_0()
                                    .gap(px(SPACE_1))
                                    .child(
                                        div()
                                            .text_size(palette.font_caption())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .child(tr(lang, "Timeout (sec)", "超时时间（秒）")),
                                    )
                                    .child(settings_input(&editor.timeout, &palette).max_w_full()),
                            ),
                    ),
            );

        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                Button::new("ai-clear-provider-credentials")
                    .small()
                    .danger()
                    .disabled(!has_saved_creds)
                    .label(tr(lang, "Clear Credentials", "清除凭据"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let l = this.lang();
                        let answer = this.request_confirmation(
                            ConfirmAction::new(
                                tr(
                                    l,
                                    "Clear saved provider credentials?",
                                    "清除已保存的服务凭据？",
                                ),
                                tr(l, "Clear", "清除"),
                                ConfirmTone::Danger,
                            )
                            .message(tr(
                                l,
                                "Saved API keys and custom headers for this provider will be deleted from the workspace.",
                                "此模型服务已保存在工作台中的 API Key 与自定义请求头将被永久删除。",
                            )),
                            cx,
                        );
                        cx.spawn_in(window, async move |this, cx| {
                            if answer.await.ok() != Some(true) {
                                return;
                            }
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.clear_ai_secrets(window, cx);
                                let l = this.lang();
                                match this.vault.store_ai_provider_secret(id, &[]) {
                                    Ok(()) => this.show_toast(
                                        BannerTone::Success,
                                        tr(l, "Credentials cleared", "凭据已清除"),
                                        cx,
                                    ),
                                    Err(_) => this.show_toast(
                                        BannerTone::Warning,
                                        tr(l, "Unlock first", "请先解锁"),
                                        cx,
                                    ),
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("ai-cancel-provider")
                            .small()
                            .ghost()
                            .label(tr(lang, "Cancel", "取消"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_ai_editor(window, cx);
                            })),
                    )
                    .child(
                        Button::new("ai-save-provider")
                            .small()
                            .primary()
                            .label(tr(lang, "Save Provider", "保存服务"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_provider(window, cx)),
                            ),
                    ),
            )
            .into_any_element();

        Some(
            modal_shell(
                "pref-ai-provider-modal",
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

    pub(super) fn render_mcp_host_picker_modal(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let mcp = &self.settings.mcp;

        let sessions: Vec<_> = cx
            .try_global::<SettingsWindowManager>()
            .map(|manager| manager.registry.list())
            .unwrap_or_default()
            .into_iter()
            .filter(|session| {
                session.kind == SessionKind::Terminal && session.state == SessionState::Running
            })
            .collect();
        let connected_host_ids: HashSet<Uuid> = sessions
            .iter()
            .filter_map(|s| s.destination.as_ref().and_then(|d| d.host_profile_id))
            .collect();

        let vault_unlocked = self.vault.status() == VaultStatus::Unlocked;
        let saved_hosts = if vault_unlocked {
            self.vault
                .list_hosts()
                .unwrap_or_default()
                .into_iter()
                .filter(|h| !h.meta.is_deleted())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        let selected_count = saved_hosts
            .iter()
            .filter(|h| mcp.allowed_hosts.contains(&h.meta.id))
            .count();
        let filter_raw = self
            .mcp_host_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let filtered_hosts: Vec<_> = saved_hosts
            .iter()
            .filter(|h| {
                filter_raw.is_empty()
                    || h.name.to_lowercase().contains(&filter_raw)
                    || h.connection_address().to_lowercase().contains(&filter_raw)
            })
            .collect();
        let all_host_ids: Vec<Uuid> = saved_hosts.iter().map(|h| h.meta.id).collect();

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
                                SettingsIcon::Mcp
                                    .icon()
                                    .xsmall()
                                    .text_color(palette.accent_ink(
                                        palette.popover.blend(palette.accent_soft),
                                    )),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(modal_header_title(
                                        tr(lang, "Authorized Hosts", "选择授权主机"),
                                        &palette,
                                    ))
                                    .child(status_chip(
                                        if lang.is_zh() {
                                            format!("已选 {selected_count} / {}", saved_hosts.len())
                                        } else {
                                            format!(
                                                "{selected_count} / {} selected",
                                                saved_hosts.len()
                                            )
                                        },
                                        if selected_count > 0 {
                                            StatusChip::Accent
                                        } else {
                                            StatusChip::Neutral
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
                                        "Only checked hosts are authorized for MCP access.",
                                        "只有勾选的主机才会被授权允许 MCP 客户端接入。",
                                    )),
                            ),
                    ),
            )
            .child(
                Button::new("mcp-close-host-picker")
                    .ghost()
                    .xsmall()
                    .icon(SettingsIcon::Close.icon())
                    .accessibility_label(tr(lang, "Close", "关闭"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mcp_host_dropdown_open = false;
                        cx.notify();
                    })),
            );

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(10.0))
            .when_some(self.render_status_banner(&palette, cx), |col, b| {
                col.child(b)
            });

        if !vault_unlocked {
            body = body.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(12.0))
                    .rounded(palette.radius_control())
                    .text_size(palette.font_caption())
                    .text_color(palette.warning_fg)
                    .bg(palette.warning_bg)
                    .child(tr(
                        lang,
                        "Unlock your workspace in the main window to view and check saved hosts.",
                        "请先在主窗口解锁工作台，随后即可查看并勾选需要授权的主机。",
                    )),
            );
        } else if saved_hosts.is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(14.0))
                    .rounded(palette.radius_control())
                    .bg(palette.bg_2)
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "No saved hosts found. Add hosts in the Hosts page first.",
                        "暂无已保存主机，请先在主界面添加主机配置。",
                    )),
            );
        } else {
            body = body.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            settings_input(&self.mcp_host_filter_input, &palette)
                                .max_w_full()
                                .prefix(
                                    SettingsIcon::Search
                                        .icon()
                                        .xsmall()
                                        .text_color(palette.text_muted),
                                )
                                .cleanable(true),
                        ),
                    )
                    .child(
                        Button::new("mcp-hosts-select-all")
                            .small()
                            .outline()
                            .label(tr(lang, "Select All", "全选"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let ids = all_host_ids.clone();
                                this.mutate_settings(cx, |s| {
                                    for id in ids {
                                        s.mcp.allowed_hosts.insert(id);
                                    }
                                });
                            })),
                    )
                    .child(
                        Button::new("mcp-hosts-clear-all")
                            .small()
                            .ghost()
                            .disabled(selected_count == 0)
                            .label(tr(lang, "Clear", "清空"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mutate_settings(cx, |s| {
                                    s.mcp.allowed_hosts.clear();
                                });
                            })),
                    ),
            );

            let mut list_card = v_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .rounded(palette.radius_control())
                .bg(palette.bg_2)
                .border_1()
                .border_color(palette.border_subtle);

            if filtered_hosts.is_empty() {
                list_card = list_card.child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(14.0))
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "No saved hosts match your filter.",
                            "没有匹配当前筛选条件的主机。",
                        )),
                );
            } else {
                for (idx, host) in filtered_hosts.into_iter().enumerate() {
                    let host_id = host.meta.id;
                    let checked = mcp.allowed_hosts.contains(&host_id);
                    let is_live = connected_host_ids.contains(&host_id);
                    let hover_bg = palette.hover;
                    if idx > 0 {
                        list_card = list_card.child(inset_group_divider(&palette));
                    }
                    list_card = list_card.child(
                        h_flex()
                            .id(SharedString::from(format!("mcp-host-{host_id}")))
                            .w_full()
                            .min_w_0()
                            .px(px(12.0))
                            .py(px(9.0))
                            .gap(px(10.0))
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .bg(if checked {
                                palette.accent_soft.opacity(0.45)
                            } else {
                                transparent_black()
                            })
                            .hover(move |st| st.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mutate_settings(cx, |s| {
                                    if s.mcp.allowed_hosts.contains(&host_id) {
                                        s.mcp.allowed_hosts.remove(&host_id);
                                    } else {
                                        s.mcp.allowed_hosts.insert(host_id);
                                    }
                                });
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .size(px(16.0))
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
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(1.0))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        truncate_text(host.name.clone())
                                                            .text_size(palette.font_item())
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(palette.text_primary),
                                                    )
                                                    .child(protocol_badge(
                                                        host.protocol.protocol_label(),
                                                        &palette,
                                                    )),
                                            )
                                            .child(
                                                truncate_text(host.connection_address())
                                                    .font_family(ui_mono_font())
                                                    .text_size(palette.font_caption())
                                                    .text_color(palette.text_muted),
                                            ),
                                    ),
                            )
                            .when(is_live, |row| {
                                row.child(status_chip(
                                    tr(lang, "Connected", "已连接"),
                                    StatusChip::Ok,
                                    &palette,
                                ))
                            }),
                    );
                }
            }

            body = body.child(list_card);
        }

        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                div()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Changes are saved immediately.",
                        "勾选变更会立即生效并保存。",
                    )),
            )
            .child(
                Button::new("mcp-host-picker-done")
                    .small()
                    .primary()
                    .label(tr(lang, "Done", "完成"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mcp_host_dropdown_open = false;
                        cx.notify();
                    })),
            )
            .into_any_element();

        modal_shell(
            "pref-mcp-host-picker-modal",
            px(520.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod multi_provider_tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use parking_lot::RwLock;
    use pipit_core::ai_settings::{AiProtocol, AiProvider};
    use pipit_core::{AppLanguage, SettingsStore};
    use pipit_vault::VaultService;

    use crate::settings_window::{SettingsSection, SettingsWindow};
    use crate::themes::ThemeRegistry;

    #[gpui_kit::test]
    fn add_provider_replaces_six_cards_and_checkbox_dropdown_toggles_models(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings_store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        let mut provider = AiProvider::new(AiProtocol::OpenAiChat);
        provider.name = "Gateway".into();
        provider.models = vec!["gpt-4o".into(), "gpt-4o-mini".into()];
        let provider_id = provider.id;
        settings_store
            .update(|s| {
                s.reduce_motion = true;
                s.language = AppLanguage::En;
                s.ai.providers = vec![provider];
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let (handle, settings) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    SettingsWindow::new(
                        SettingsSection::Ai,
                        settings_store.clone(),
                        vault,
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
            window.draw(cx).clear(cx);
            assert!(window.find("ai-add-provider-trigger").visible());
            assert!(
                !window.try_find("ai-add-provider-menu").is_some_and(|e| e.visible()),
                "protocol menu should start collapsed"
            );

            // Open the single Add Provider menu and verify all 6 protocols appear
            window.click("ai-add-provider-trigger", cx);
            window.draw(cx).clear(cx);
            assert!(window.find("ai-add-provider-menu").visible());
            for protocol in AiProtocol::ALL {
                assert!(
                    window.find(("add-ai-protocol", protocol as usize)).visible(),
                    "missing protocol option {protocol:?}"
                );
            }

            // Pick Anthropic to open the new provider modal
            window.click(("add-ai-protocol", AiProtocol::Anthropic as usize), cx);
            window.draw(cx).clear(cx);
            assert!(settings.read(cx).has_open_ai_editor());
            assert!(window.find("ai-editor-models-trigger").visible());

            // Open model dropdown inside modal; Escape closes dropdown first, then modal
            window.click("ai-editor-models-trigger", cx);
            window.draw(cx).clear(cx);
            assert!(window.find("ai-editor-models-panel").visible());

            window.press("escape", cx);
            window.draw(cx).clear(cx);
            assert!(
                settings.read(cx).has_open_ai_editor(),
                "first Escape must only close the model dropdown"
            );

            window.press("escape", cx);
            window.draw(cx).clear(cx);
            assert!(
                !settings.read(cx).has_open_ai_editor(),
                "second Escape should close the provider editor modal"
            );

            // Open row checkbox dropdown and enable BOTH models
            let trigger_id = gpui_kit::SharedString::from(format!("ai-row-models-trigger-{provider_id}"));
            let panel_id = gpui_kit::SharedString::from(format!("ai-row-models-panel-{provider_id}"));
            let opt0 = gpui_kit::SharedString::from(format!("ai-row-model-option-{provider_id}-0"));
            let opt1 = gpui_kit::SharedString::from(format!("ai-row-model-option-{provider_id}-1"));
            window.click(trigger_id, cx);
            window.draw(cx).clear(cx);
            assert!(window.find(panel_id).visible());

            window.click(opt0.clone(), cx);
            window.draw(cx).clear(cx);
            window.click(opt1, cx);
            window.draw(cx).clear(cx);

            let snap = settings_store.snapshot();
            assert_eq!(
                snap.ai.providers[0].effective_enabled_models(),
                vec!["gpt-4o", "gpt-4o-mini"]
            );
            assert_eq!(snap.ai.active_provider, Some(provider_id));
            assert_eq!(snap.ai.active_model.as_deref(), Some("gpt-4o"));

            // Uncheck first model
            window.click(opt0, cx);
            window.draw(cx).clear(cx);
            let snap = settings_store.snapshot();
            assert_eq!(
                snap.ai.providers[0].effective_enabled_models(),
                vec!["gpt-4o-mini"]
            );
            assert_eq!(snap.ai.active_model.as_deref(), Some("gpt-4o-mini"));

            window.remove_window();
        })
        .unwrap();
    }
}
