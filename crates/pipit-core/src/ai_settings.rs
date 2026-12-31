use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::SessionId;

pub const DEFAULT_MCP_HTTP_PORT: u16 = 19222;
pub const DEFAULT_MCP_APPROVAL_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiProtocol {
    #[default]
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
    DeepSeek,
    Ollama,
}

impl AiProtocol {
    pub const ALL: [Self; 6] = [
        Self::OpenAiChat,
        Self::OpenAiResponses,
        Self::Anthropic,
        Self::Gemini,
        Self::DeepSeek,
        Self::Ollama,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenAiChat => "OpenAI Chat / Compatible",
            Self::OpenAiResponses => "OpenAI Responses",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
            Self::DeepSeek => "DeepSeek",
            Self::Ollama => "Ollama",
        }
    }

    pub const fn base_url(self) -> &'static str {
        match self {
            Self::OpenAiChat | Self::OpenAiResponses => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::DeepSeek => "https://api.deepseek.com/v1",
            Self::Ollama => "http://127.0.0.1:11434",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiProxy {
    #[default]
    System,
    Direct,
    Custom(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiModelSelection {
    pub provider_id: Uuid,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProvider {
    pub id: Uuid,
    pub name: String,
    pub protocol: AiProtocol,
    pub endpoint: String,
    pub model: String,
    pub models: Vec<String>,
    #[serde(default)]
    pub enabled_models: Vec<String>,
    pub proxy: AiProxy,
    pub timeout_secs: u64,
    pub requires_credentials: bool,
}

fn dedup_trimmed(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

impl AiProvider {
    pub fn new(protocol: AiProtocol) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: protocol.label().into(),
            protocol,
            endpoint: protocol.base_url().into(),
            model: String::new(),
            models: Vec::new(),
            enabled_models: Vec::new(),
            proxy: AiProxy::System,
            timeout_secs: 90,
            requires_credentials: protocol != AiProtocol::Ollama,
        }
    }

    pub fn effective_enabled_models(&self) -> Vec<String> {
        if !self.enabled_models.is_empty() {
            dedup_trimmed(self.enabled_models.iter().cloned())
        } else if !self.model.trim().is_empty() {
            vec![self.model.trim().to_owned()]
        } else {
            Vec::new()
        }
    }

    pub fn all_known_models(&self) -> Vec<String> {
        dedup_trimmed(
            self.models
                .iter()
                .cloned()
                .chain(self.effective_enabled_models()),
        )
    }

    pub fn is_model_enabled(&self, model: &str) -> bool {
        let trimmed = model.trim();
        !trimmed.is_empty()
            && self
                .effective_enabled_models()
                .iter()
                .any(|entry| entry == trimmed)
    }

    pub fn set_enabled_models(&mut self, enabled: Vec<String>) {
        self.enabled_models = dedup_trimmed(enabled);
        for model in &self.enabled_models {
            if !self.models.iter().any(|existing| existing == model) {
                self.models.push(model.clone());
            }
        }
        let current = self.model.trim();
        if current.is_empty() || !self.enabled_models.iter().any(|m| m == current) {
            self.model = self.enabled_models.first().cloned().unwrap_or_default();
        }
    }

    pub fn set_model_enabled(&mut self, model: &str, enabled: bool) {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut list = self.effective_enabled_models();
        if enabled {
            if !list.iter().any(|m| m == trimmed) {
                list.push(trimmed.to_owned());
            }
        } else {
            list.retain(|m| m != trimmed);
        }
        self.set_enabled_models(list);
    }

    pub fn merge_discovered_models(&mut self, discovered: Vec<String>) {
        let mut combined = dedup_trimmed(
            discovered
                .into_iter()
                .chain(self.effective_enabled_models()),
        );
        combined.sort_unstable();
        combined.dedup();
        self.models = combined;
    }

    pub fn primary_model(&self) -> Option<String> {
        let enabled = self.effective_enabled_models();
        let current = self.model.trim();
        if !current.is_empty() && enabled.iter().any(|m| m == current) {
            Some(current.to_owned())
        } else {
            enabled.into_iter().next()
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CommandRisk {
    #[default]
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiApprovalMode {
    #[serde(alias = "chat_only")]
    SuggestOnly,
    #[default]
    #[serde(alias = "ask_every_time")]
    Confirm,
    #[serde(alias = "ai_approve")]
    Smart,
    #[serde(alias = "full_access")]
    FullAccess,
}

impl AiApprovalMode {
    pub const ALL: [Self; 4] = [
        Self::SuggestOnly,
        Self::Confirm,
        Self::Smart,
        Self::FullAccess,
    ];

    pub const fn allows_tools(self) -> bool {
        !matches!(self, Self::SuggestOnly)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub providers: Vec<AiProvider>,
    pub active_provider: Option<Uuid>,
    #[serde(default)]
    pub active_model: Option<String>,
    pub redact_context: bool,
    pub context_lines: usize,
    pub approval: AiApprovalMode,
    pub smart_auto_read_only: bool,
    pub audit_retention_days: u32,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            providers: Vec::new(),
            active_provider: None,
            active_model: None,
            redact_context: true,
            context_lines: 200,
            approval: AiApprovalMode::Confirm,
            smart_auto_read_only: true,
            audit_retention_days: 30,
        }
    }
}

impl AiSettings {
    pub fn enabled_model_options(&self) -> Vec<(&AiProvider, Vec<String>)> {
        self.providers
            .iter()
            .filter_map(|provider| {
                let enabled = provider.effective_enabled_models();
                (!enabled.is_empty()).then_some((provider, enabled))
            })
            .collect()
    }

    pub fn resolve_selection(
        &self,
        requested: Option<&AiModelSelection>,
    ) -> Option<(&AiProvider, String)> {
        if let Some(sel) = requested
            && let Some(provider) = self.providers.iter().find(|p| p.id == sel.provider_id)
            && provider.is_model_enabled(&sel.model)
        {
            return Some((provider, sel.model.trim().to_owned()));
        }
        if let Some(active_id) = self.active_provider
            && let Some(provider) = self.providers.iter().find(|p| p.id == active_id)
        {
            if let Some(active_model) = self.active_model.as_deref()
                && provider.is_model_enabled(active_model)
            {
                return Some((provider, active_model.trim().to_owned()));
            }
            if let Some(primary) = provider.primary_model() {
                return Some((provider, primary));
            }
        }
        self.providers
            .iter()
            .find_map(|provider| provider.primary_model().map(|model| (provider, model)))
    }

    pub fn has_enabled_model(&self) -> bool {
        self.resolve_selection(None).is_some()
    }

    pub fn sync_active_selection(&mut self) {
        if let Some((id, model)) = self.resolve_selection(None).map(|(p, m)| (p.id, m)) {
            self.active_provider = Some(id);
            self.active_model = Some(model);
        } else {
            self.active_provider = None;
            self.active_model = None;
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportMode {
    StreamableHttp,
    #[default]
    HttpAndStdio,
    StdioOnly,
}

impl McpTransportMode {
    pub const fn http_enabled(self) -> bool {
        matches!(self, Self::StreamableHttp | Self::HttpAndStdio)
    }

    pub const fn stdio_enabled(self) -> bool {
        matches!(self, Self::HttpAndStdio | Self::StdioOnly)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTokenMode {
    #[default]
    RotateOnStart,
    FixedVault,
}

/// Simplified 4-level MCP access policy:
/// - `ReadOnly`: observe/query only; blocks all writes & executions.
/// - `AskEveryTime`: human approves every mutating/exec call in the right-rail queue.
/// - `AiApprove`: configured AI model reviews mutating calls (auto-approves safe ops, escalates high-risk/critical or fallback to human queue).
/// - `AllowAll`: auto-allows within authorized scope (Critical commands remain guarded unless explicitly disabled).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAccessLevel {
    #[serde(alias = "observe")]
    ReadOnly,
    #[default]
    #[serde(alias = "confirm")]
    AskEveryTime,
    #[serde(alias = "smart")]
    AiApprove,
    #[serde(alias = "full_access")]
    AllowAll,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpHeadlessMode {
    #[default]
    #[serde(alias = "observe")]
    ReadOnly,
    #[serde(alias = "commands")]
    LowRiskCommands,
    AllowAll,
}

impl McpHeadlessMode {
    pub fn clamp(self, ceiling: Self) -> Self {
        std::cmp::min(self, ceiling)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpHeadlessSettings {
    pub enabled: bool,
    pub max_mode: McpHeadlessMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuthorizationScope {
    /// Allow all saved hosts and all connected terminal sessions.
    AllHosts,
    /// Allow all currently connected hosts and terminal sessions.
    AllConnectedHosts,
    /// Allow only explicitly selected hosts (unchecked hosts are denied).
    #[default]
    SelectedHosts,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpClientExport {
    #[default]
    ClaudeCode,
    Codex,
    Cursor,
    VsCode,
    Windsurf,
    OpenCode,
    CherryStudio,
    GenericHttp,
}

impl McpClientExport {
    /// Primary MCP clients shown in Preferences.
    pub const PRIMARY: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::Cursor, Self::VsCode];

    pub const ALL: [Self; 8] = [
        Self::Codex,
        Self::ClaudeCode,
        Self::Cursor,
        Self::VsCode,
        Self::Windsurf,
        Self::OpenCode,
        Self::CherryStudio,
        Self::GenericHttp,
    ];

    /// Map any legacy or secondary client variant to a supported primary client.
    pub const fn normalize_primary(self) -> Self {
        match self {
            Self::ClaudeCode => Self::ClaudeCode,
            Self::Codex => Self::Codex,
            Self::Cursor => Self::Cursor,
            Self::VsCode => Self::VsCode,
            Self::Windsurf | Self::OpenCode | Self::CherryStudio | Self::GenericHttp => {
                Self::Cursor
            }
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::Cursor => "Cursor",
            Self::VsCode => "VS Code",
            Self::Windsurf => "Windsurf",
            Self::OpenCode => "OpenCode",
            Self::CherryStudio => "Cherry Studio",
            Self::GenericHttp => "Generic HTTP",
        }
    }

    pub const fn format_badge(self, transport: McpExportTransport) -> &'static str {
        match (self, transport) {
            (Self::ClaudeCode, McpExportTransport::Http) => "CLI",
            (Self::Codex, _) => "TOML",
            (Self::GenericHttp, McpExportTransport::Http) => "HTTP",
            _ => "JSON",
        }
    }

    pub const fn config_file_hint(self, transport: McpExportTransport) -> &'static str {
        match (self, transport) {
            (Self::ClaudeCode, McpExportTransport::Http) => "Terminal CLI",
            (Self::ClaudeCode, _) => "~/.claude.json",
            (Self::Codex, _) => "~/.codex/config.toml",
            (Self::Cursor, _) => "~/.cursor/mcp.json",
            (Self::VsCode, _) => ".vscode/mcp.json",
            (Self::Windsurf, _) => "~/.codeium/windsurf/mcp_config.json",
            (Self::OpenCode, _) => "opencode.json",
            (Self::CherryStudio, _) => "Cherry Studio MCP JSON",
            (Self::GenericHttp, _) => "Streamable HTTP",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExportTransport {
    #[default]
    Http,
    Stdio,
    Headless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTarget {
    Session { session_id: SessionId },
    Host { host_id: Uuid },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExecutionMode {
    #[default]
    Auto,
    InlinePty,
    SshExec,
}

fn default_mcp_port() -> u16 {
    DEFAULT_MCP_HTTP_PORT
}

fn default_approval_timeout_secs() -> u64 {
    DEFAULT_MCP_APPROVAL_TIMEOUT_SECS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSettings {
    pub enabled: bool,
    pub auth_scope: Option<McpAuthorizationScope>,
    pub all_connected: bool,
    pub allowed_sessions: BTreeSet<Uuid>,
    pub transport_mode: McpTransportMode,
    #[serde(default = "default_mcp_port")]
    pub port: u16,
    pub token_mode: McpTokenMode,
    pub allowed_origins: Vec<String>,
    #[serde(alias = "permission_mode")]
    pub access_level: McpAccessLevel,
    #[serde(default = "default_approval_timeout_secs")]
    pub approval_timeout_secs: u64,
    pub allowed_hosts: BTreeSet<Uuid>,
    pub allowed_host_groups: BTreeSet<Uuid>,
    pub headless: McpHeadlessSettings,
    pub export_client: McpClientExport,
    pub export_transport: McpExportTransport,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auth_scope: None,
            all_connected: false,
            allowed_sessions: BTreeSet::new(),
            transport_mode: McpTransportMode::HttpAndStdio,
            port: DEFAULT_MCP_HTTP_PORT,
            token_mode: McpTokenMode::RotateOnStart,
            allowed_origins: Vec::new(),
            access_level: McpAccessLevel::AskEveryTime,
            approval_timeout_secs: DEFAULT_MCP_APPROVAL_TIMEOUT_SECS,
            allowed_hosts: BTreeSet::new(),
            allowed_host_groups: BTreeSet::new(),
            headless: McpHeadlessSettings::default(),
            export_client: McpClientExport::ClaudeCode,
            export_transport: McpExportTransport::Http,
        }
    }
}

impl McpSettings {
    pub fn clamped_port(&self) -> u16 {
        self.port.max(1024)
    }

    pub fn clamped_approval_timeout_secs(&self) -> u64 {
        self.approval_timeout_secs.clamp(30, 180)
    }

    pub fn authorization_scope(&self) -> McpAuthorizationScope {
        self.auth_scope.unwrap_or(if self.all_connected {
            McpAuthorizationScope::AllConnectedHosts
        } else {
            McpAuthorizationScope::SelectedHosts
        })
    }

    pub fn set_authorization_scope(&mut self, scope: McpAuthorizationScope) {
        self.auth_scope = Some(scope);
        self.all_connected = matches!(
            scope,
            McpAuthorizationScope::AllHosts | McpAuthorizationScope::AllConnectedHosts
        );
    }

    pub fn is_host_allowed(&self, host_id: Uuid, group_id: Option<Uuid>) -> bool {
        match self.authorization_scope() {
            McpAuthorizationScope::AllHosts => true,
            McpAuthorizationScope::AllConnectedHosts => false,
            McpAuthorizationScope::SelectedHosts => {
                self.allowed_hosts.contains(&host_id)
                    || group_id.is_some_and(|gid| self.allowed_host_groups.contains(&gid))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_mcp_settings_deserialize_with_safe_defaults() {
        let legacy = r#"{"enabled":true,"all_connected":false,"allowed_sessions":[]}"#;
        let parsed: McpSettings = serde_json::from_str(legacy).unwrap();
        assert!(parsed.enabled);
        assert_eq!(parsed.port, DEFAULT_MCP_HTTP_PORT);
        assert_eq!(parsed.transport_mode, McpTransportMode::HttpAndStdio);
        assert_eq!(parsed.token_mode, McpTokenMode::RotateOnStart);
        assert_eq!(parsed.access_level, McpAccessLevel::AskEveryTime);
        assert_eq!(
            parsed.approval_timeout_secs,
            DEFAULT_MCP_APPROVAL_TIMEOUT_SECS
        );
        assert!(!parsed.headless.enabled);
        assert_eq!(parsed.headless.max_mode, McpHeadlessMode::ReadOnly);
    }

    #[test]
    fn headless_mode_clamp_never_escalates() {
        assert_eq!(
            McpHeadlessMode::AllowAll.clamp(McpHeadlessMode::ReadOnly),
            McpHeadlessMode::ReadOnly
        );
        assert_eq!(
            McpHeadlessMode::LowRiskCommands.clamp(McpHeadlessMode::AllowAll),
            McpHeadlessMode::LowRiskCommands
        );
    }

    #[test]
    fn authorization_scope_handles_defaults_and_legacy_all_connected() {
        let mut settings = McpSettings::default();
        assert_eq!(
            settings.authorization_scope(),
            McpAuthorizationScope::SelectedHosts
        );
        let host_id = Uuid::new_v4();
        assert!(!settings.is_host_allowed(host_id, None));
        settings.allowed_hosts.insert(host_id);
        assert!(settings.is_host_allowed(host_id, None));

        settings.set_authorization_scope(McpAuthorizationScope::AllHosts);
        assert!(settings.is_host_allowed(Uuid::new_v4(), None));

        let legacy_all: McpSettings =
            serde_json::from_str(r#"{"enabled":true,"all_connected":true}"#).unwrap();
        assert_eq!(
            legacy_all.authorization_scope(),
            McpAuthorizationScope::AllConnectedHosts
        );

        assert_eq!(McpClientExport::PRIMARY.len(), 4);
        assert_eq!(
            McpClientExport::Windsurf.normalize_primary(),
            McpClientExport::Cursor
        );
    }

    #[test]
    fn legacy_provider_deserializes_with_enabled_models_fallback() {
        let legacy = serde_json::json!({
            "id": Uuid::new_v4(),
            "name": "Legacy OpenAI",
            "protocol": "OpenAiChat",
            "endpoint": "https://api.openai.com/v1",
            "model": "gpt-4o",
            "models": ["gpt-4o", "gpt-4o-mini"],
            "proxy": "System",
            "timeout_secs": 90,
            "requires_credentials": true
        });
        let provider: AiProvider = serde_json::from_value(legacy).unwrap();
        assert!(provider.enabled_models.is_empty());
        assert_eq!(provider.effective_enabled_models(), vec!["gpt-4o"]);
        assert!(provider.is_model_enabled("gpt-4o"));
        assert!(!provider.is_model_enabled("gpt-4o-mini"));
        assert_eq!(provider.all_known_models(), vec!["gpt-4o", "gpt-4o-mini"]);
        assert_eq!(provider.primary_model().as_deref(), Some("gpt-4o"));
    }

    #[test]
    fn enable_disable_models_keeps_model_field_consistent_even_when_emptied() {
        let mut provider = AiProvider::new(AiProtocol::OpenAiChat);
        provider.model = "gpt-4o".into();
        provider.models = vec!["gpt-4o".into(), "gpt-4.1".into()];

        // Enabling another model preserves legacy model too
        provider.set_model_enabled("gpt-4.1", true);
        assert_eq!(
            provider.effective_enabled_models(),
            vec!["gpt-4o", "gpt-4.1"]
        );
        assert_eq!(provider.model, "gpt-4o");

        // Disabling the primary model shifts primary to remaining enabled model
        provider.set_model_enabled("gpt-4o", false);
        assert_eq!(provider.effective_enabled_models(), vec!["gpt-4.1"]);
        assert_eq!(provider.model, "gpt-4.1");
        assert_eq!(provider.primary_model().as_deref(), Some("gpt-4.1"));

        // Disabling the last model MUST clear `self.model` so fallback doesn't revive it
        provider.set_model_enabled("gpt-4.1", false);
        assert!(provider.enabled_models.is_empty());
        assert!(provider.model.is_empty());
        assert!(provider.effective_enabled_models().is_empty());
        assert_eq!(provider.primary_model(), None);

        // set_enabled_models trims, dedups, and adds missing entries to self.models
        provider.set_enabled_models(vec!["  o3-mini ".into(), "o3-mini".into(), "".into()]);
        assert_eq!(provider.enabled_models, vec!["o3-mini"]);
        assert!(provider.models.contains(&"o3-mini".into()));
        assert_eq!(provider.model, "o3-mini");
    }

    #[test]
    fn merge_discovered_models_does_not_overwrite_enabled_or_auto_select_first() {
        let mut provider = AiProvider::new(AiProtocol::OpenAiChat);
        provider.set_enabled_models(vec!["gpt-4o".into()]);
        provider.merge_discovered_models(vec![
            "babbage-002".into(),
            "gpt-4o-mini".into(),
            "babbage-002".into(),
            "  ".into(),
        ]);
        assert_eq!(
            provider.models,
            vec!["babbage-002", "gpt-4o", "gpt-4o-mini"]
        );
        assert_eq!(provider.effective_enabled_models(), vec!["gpt-4o"]);

        let mut empty = AiProvider::new(AiProtocol::OpenAiChat);
        empty.merge_discovered_models(vec!["babbage-002".into(), "gpt-4o".into()]);
        assert_eq!(empty.models, vec!["babbage-002", "gpt-4o"]);
        assert!(empty.effective_enabled_models().is_empty());
        assert!(empty.model.is_empty());
    }

    #[test]
    fn resolve_and_sync_active_selection_handle_multi_provider_and_fallbacks() {
        let mut p1 = AiProvider::new(AiProtocol::OpenAiChat);
        p1.set_enabled_models(vec!["gpt-4o".into(), "gpt-4o-mini".into()]);
        let mut p2 = AiProvider::new(AiProtocol::Anthropic);
        p2.set_enabled_models(vec!["claude-sonnet-4".into()]);
        let mut p3 = AiProvider::new(AiProtocol::Ollama);
        p3.models = vec!["qwen2.5".into()]; // discovered but not enabled

        let p1_id = p1.id;
        let p2_id = p2.id;
        let mut settings = AiSettings {
            providers: vec![p1, p2, p3],
            ..Default::default()
        };
        assert_eq!(settings.enabled_model_options().len(), 2);
        assert!(settings.has_enabled_model());

        // sync picks first enabled provider & its primary model
        settings.sync_active_selection();
        assert_eq!(settings.active_provider, Some(p1_id));
        assert_eq!(settings.active_model.as_deref(), Some("gpt-4o"));

        // Explicit valid selection wins
        let req = AiModelSelection {
            provider_id: p2_id,
            model: "claude-sonnet-4".into(),
        };
        let (chosen, model) = settings.resolve_selection(Some(&req)).unwrap();
        assert_eq!(chosen.id, p2_id);
        assert_eq!(model, "claude-sonnet-4");

        // Disabled/unknown requested model falls back to active_provider/active_model
        let stale = AiModelSelection {
            provider_id: p2_id,
            model: "removed-model".into(),
        };
        let (chosen, model) = settings.resolve_selection(Some(&stale)).unwrap();
        assert_eq!(chosen.id, p1_id);
        assert_eq!(model, "gpt-4o");

        // Removing active model falls back cleanly
        settings.providers[0].set_model_enabled("gpt-4o", false);
        settings.sync_active_selection();
        assert_eq!(settings.active_provider, Some(p1_id));
        assert_eq!(settings.active_model.as_deref(), Some("gpt-4o-mini"));

        // Removing all enabled models clears active selection
        settings.providers[0].set_enabled_models(Vec::new());
        settings.providers[1].set_enabled_models(Vec::new());
        settings.sync_active_selection();
        assert_eq!(settings.active_provider, None);
        assert_eq!(settings.active_model, None);
        assert!(!settings.has_enabled_model());
    }

    #[test]
    fn ai_approval_mode_supports_four_tiers_and_aliases() {
        assert_eq!(
            AiApprovalMode::ALL,
            [
                AiApprovalMode::SuggestOnly,
                AiApprovalMode::Confirm,
                AiApprovalMode::Smart,
                AiApprovalMode::FullAccess,
            ]
        );
        assert!(!AiApprovalMode::SuggestOnly.allows_tools());
        assert!(AiApprovalMode::Confirm.allows_tools());
        assert!(AiApprovalMode::Smart.allows_tools());
        assert!(AiApprovalMode::FullAccess.allows_tools());

        for (json, expected) in [
            (r#""SuggestOnly""#, AiApprovalMode::SuggestOnly),
            (r#""chat_only""#, AiApprovalMode::SuggestOnly),
            (r#""Confirm""#, AiApprovalMode::Confirm),
            (r#""ask_every_time""#, AiApprovalMode::Confirm),
            (r#""Smart""#, AiApprovalMode::Smart),
            (r#""ai_approve""#, AiApprovalMode::Smart),
            (r#""FullAccess""#, AiApprovalMode::FullAccess),
            (r#""full_access""#, AiApprovalMode::FullAccess),
        ] {
            let parsed: AiApprovalMode = serde_json::from_str(json).unwrap();
            assert_eq!(parsed, expected, "json={json}");
        }
        assert_eq!(AiSettings::default().approval, AiApprovalMode::Confirm);
    }
}
