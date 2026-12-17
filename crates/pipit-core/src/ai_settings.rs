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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProvider {
    pub id: Uuid,
    pub name: String,
    pub protocol: AiProtocol,
    pub endpoint: String,
    pub model: String,
    pub models: Vec<String>,
    pub proxy: AiProxy,
    pub timeout_secs: u64,
    pub requires_credentials: bool,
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
            proxy: AiProxy::System,
            timeout_secs: 90,
            requires_credentials: protocol != AiProtocol::Ollama,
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
    SuggestOnly,
    #[default]
    Confirm,
    Smart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub providers: Vec<AiProvider>,
    pub active_provider: Option<Uuid>,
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
            redact_context: true,
            context_lines: 200,
            approval: AiApprovalMode::Confirm,
            smart_auto_read_only: true,
            audit_retention_days: 30,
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
    pub transfer_roots: Vec<String>,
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
    pub transfer_roots: Vec<String>,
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
            transfer_roots: Vec::new(),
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
}
