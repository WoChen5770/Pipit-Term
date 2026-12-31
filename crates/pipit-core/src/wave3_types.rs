use crate::RgbColor;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::settings::TerminalPalette;
use crate::vault_types::{SecretText, VaultRecordMeta};

/// Outbound network proxy configuration for SSH connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SshProxyConfig {
    HttpConnect {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<SecretText>,
    },
    Socks5 {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<SecretText>,
    },
}

impl Zeroize for SshProxyConfig {
    fn zeroize(&mut self) {
        match self {
            Self::HttpConnect { password, .. } | Self::Socks5 { password, .. } => {
                if let Some(p) = password {
                    p.zeroize();
                }
            }
        }
    }
}

/// Multi-hop ProxyJump specification referencing either a Vault Host UUID or an inline `user@host:port`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyJumpSpec {
    HostId(Uuid),
    /// Legacy reference retained for deserializing saved jump routes.
    OpenSshAlias {
        alias: String,
        username: Option<String>,
        port: Option<u16>,
    },
    Inline {
        hostname: String,
        port: u16,
        username: String,
    },
}

/// Optional TOTP (RFC 6238) 2FA secret stored in Vault for a Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TotpConfig {
    /// Base32-encoded TOTP secret or `otpauth://` URI.
    pub secret: SecretText,
    pub digits: usize,
    pub step_secs: u64,
}

impl Zeroize for TotpConfig {
    fn zeroize(&mut self) {
        self.secret.zeroize();
    }
}

/// SSH Port Forwarding direction (`-L`, `-R`, `-D`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TunnelDirection {
    /// Local port forward (`-L bind_host:bind_port -> remote_host:remote_port`).
    Local {
        bind_host: String,
        bind_port: u16,
        remote_host: String,
        remote_port: u16,
    },
    /// Remote port forward (`-R bind_host:bind_port -> local_host:local_port`).
    Remote {
        bind_host: String,
        bind_port: u16,
        local_host: String,
        local_port: u16,
    },
    /// Dynamic SOCKS5 forward (`-D bind_host:bind_port`).
    Dynamic { bind_host: String, bind_port: u16 },
}

/// Persisted SSH tunnel rule stored in `pipit-vault`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelRule {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub host_id: Uuid,
    pub direction: TunnelDirection,
    pub auto_start: bool,
}

/// How a snippet is delivered to the focused terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SnippetExecutionMode {
    /// Write text into terminal without trailing newline (user reviews before pressing Enter).
    #[default]
    Insert,
    /// Write text followed by `\r` to execute immediately.
    Execute,
}

/// Vault-synced reusable command snippet supporting `{{variable}}` placeholders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetRecord {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub group: Option<String>,
    pub tags: Vec<String>,
    pub body: String,
    pub mode: SnippetExecutionMode,
    #[serde(default)]
    pub folder_id: Option<Uuid>,
    #[serde(default)]
    pub favorite: bool,
    /// Historical compatibility data. Never restricts listing or expansion.
    #[serde(default)]
    pub applicable_host_ids: Vec<Uuid>,
    #[serde(default)]
    pub trigger: Option<String>,
    #[serde(default)]
    pub send_line_by_line: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub usage_notes: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetFolder {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub parent_id: Option<Uuid>,
}

impl SnippetRecord {
    pub fn new(name: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: name.into(),
            group: None,
            tags: Vec::new(),
            body: body.into(),
            mode: SnippetExecutionMode::Insert,
            folder_id: None,
            favorite: false,
            applicable_host_ids: Vec::new(),
            trigger: None,
            send_line_by_line: false,
            description: None,
            usage_notes: None,
            language: None,
        }
    }

    /// Extract unique placeholder names in order of appearance.
    pub fn placeholders(&self) -> Vec<String> {
        self.parameters()
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    pub fn parameters(&self) -> Vec<(String, Option<String>)> {
        let mut parameters = Vec::new();
        visit_snippet_tokens(&self.body, |_, parameter| {
            if let Some((name, default)) = parameter
                && !parameters.iter().any(|(existing, _)| existing == name)
            {
                parameters.push((name.to_owned(), default.map(str::to_owned)));
            }
        });
        parameters
    }

    /// Expand placeholders in a single pass so values can contain literal braces.
    pub fn render(&self, values: &[(String, String)]) -> String {
        let mut out = String::with_capacity(self.body.len());
        visit_snippet_tokens(&self.body, |source, parameter| {
            let value = parameter.and_then(|(name, default)| {
                values
                    .iter()
                    .find_map(|(key, value)| (key == name).then_some(value.as_str()))
                    .or(default)
            });
            out.push_str(value.unwrap_or(source));
        });
        out
    }
}

impl Zeroize for SnippetRecord {
    fn zeroize(&mut self) {
        self.name.zeroize();
        self.group.zeroize();
        self.tags.zeroize();
        self.body.zeroize();
        self.trigger.zeroize();
        self.description.zeroize();
        self.usage_notes.zeroize();
        self.language.zeroize();
        self.applicable_host_ids.clear();
    }
}

pub(crate) fn parse_snippet_placeholder(inner: &str) -> Option<(&str, Option<&str>)> {
    let (name, default) = inner
        .split_once(':')
        .map_or((inner, None), |(name, default)| (name, Some(default)));
    let name = name.trim();
    (!name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')))
    .then_some((name, default))
}

pub(crate) fn for_each_snippet_placeholder<'a>(
    text: &'a str,
    mut visit: impl FnMut(std::ops::Range<usize>, &'a str, Option<&'a str>),
) {
    let mut cursor = 0;
    while let Some(rel_start) = text[cursor..].find("{{") {
        let start = cursor + rel_start;
        let inner_start = start + 2;
        let Some(rel_end) = text[inner_start..].find("}}") else {
            break;
        };
        let inner_end = inner_start + rel_end;
        let end = inner_end + 2;
        if let Some((name, default)) = parse_snippet_placeholder(&text[inner_start..inner_end]) {
            visit(start..end, name, default);
        }
        cursor = end;
    }
}

fn visit_snippet_tokens(mut text: &str, mut visit: impl FnMut(&str, Option<(&str, Option<&str>)>)) {
    while let Some(start) = text.find("{{") {
        let offset = start + 2;
        let Some(end) = text[offset..].find("}}").map(|end| offset + end) else {
            break;
        };
        visit(&text[..start], None);
        let parameter = parse_snippet_placeholder(&text[offset..end]);
        visit(&text[start..end + 2], parameter);
        text = &text[end + 2..];
    }
    visit(text, None);
}

/// Unified UI + Terminal theme definition (built-in or imported from JSON / `.itermcolors`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiThemeColors {
    pub background: RgbColor,
    pub panel: RgbColor,
    pub border: RgbColor,
    pub accent: RgbColor,
    pub text: RgbColor,
    pub danger: RgbColor,
    pub warning: RgbColor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSpec {
    pub id: String,
    pub name: String,
    pub is_dark: bool,
    pub palette: TerminalPalette,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiThemeColors>,
}

/// Local-only WebDAV sync configuration (credentials never pushed into remote vault container).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncConfig {
    pub enabled: bool,
    pub endpoint_url: String,
    pub remote_filename: String,
    pub username: String,
    pub password: SecretText,
    pub auto_sync_interval_secs: u64,
}

impl Default for WebDavSyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint_url: String::new(),
            remote_filename: "vault.pipit".to_string(),
            username: String::new(),
            password: SecretText::default(),
            auto_sync_interval_secs: 300,
        }
    }
}

/// Live WebDAV sync status displayed in the Status Bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SyncStatus {
    #[default]
    Disabled,
    Synced,
    Syncing,
    Offline(String),
    Conflict(usize),
}

impl SyncStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Disabled => "Sync Off",
            Self::Synced => "Synced",
            Self::Syncing => "Syncing...",
            Self::Offline(_) => "Offline",
            Self::Conflict(_) => "Sync Conflict",
        }
    }
}
