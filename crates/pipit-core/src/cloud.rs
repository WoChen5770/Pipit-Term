use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloudProvider {
    #[default]
    WebDav,
    Gist,
    GitLab,
    Gitea,
    S3,
    Drive,
}

impl CloudProvider {
    pub const ALL: [Self; 6] = [
        Self::WebDav,
        Self::Gist,
        Self::GitLab,
        Self::Gitea,
        Self::S3,
        Self::Drive,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::WebDav => "WebDAV",
            Self::Gist => "GitHub Gist",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea / Forgejo / Gogs",
            Self::S3 => "S3 / R2 / MinIO",
            Self::Drive => "Google Drive",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::WebDav => "WebDAV",
            Self::Gist => "Gist",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea",
            Self::S3 => "S3 / R2",
            Self::Drive => "Drive",
        }
    }

    pub fn is_git(self) -> bool {
        matches!(self, Self::Gist | Self::GitLab | Self::Gitea)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudSyncScope {
    /// Host profiles, groups, and port-forwarding tunnels.
    pub hosts: bool,
    /// Saved passwords, SSH keys, and host credentials.
    pub credentials: bool,
    /// Trusted SSH known-host fingerprints.
    pub known_hosts: bool,
    /// Command snippets and snippet folders.
    pub snippets: bool,
    /// Markdown notes and note folders.
    pub notes: bool,
    /// AI model provider definitions and their API keys / custom headers.
    pub ai_keys: bool,
    /// Fixed MCP HTTP bearer token.
    pub mcp_token: bool,
}

impl Default for CloudSyncScope {
    fn default() -> Self {
        Self {
            hosts: true,
            credentials: true,
            known_hosts: true,
            snippets: true,
            notes: true,
            ai_keys: true,
            mcp_token: true,
        }
    }
}

impl CloudSyncScope {
    pub fn any_enabled(self) -> bool {
        self.hosts
            || self.credentials
            || self.known_hosts
            || self.snippets
            || self.notes
            || self.ai_keys
            || self.mcp_token
    }

    pub fn enabled_count(self) -> usize {
        [
            self.hosts,
            self.credentials,
            self.known_hosts,
            self.snippets,
            self.notes,
            self.ai_keys,
            self.mcp_token,
        ]
        .into_iter()
        .filter(|flag| *flag)
        .count()
    }
}

#[cfg(test)]
mod tests {
    use super::CloudSyncScope;

    #[test]
    fn older_scope_json_defaults_new_categories_to_enabled() {
        let parsed: CloudSyncScope = serde_json::from_str(
            r#"{"hosts":true,"credentials":false,"known_hosts":true,"snippets":true,"notes":false}"#,
        )
        .unwrap();
        assert!(parsed.hosts);
        assert!(!parsed.credentials);
        assert!(parsed.ai_keys);
        assert!(parsed.mcp_token);
        assert_eq!(parsed.enabled_count(), 5);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudAutoSyncSettings {
    pub enabled: bool,
    pub interval_secs: u64,
}

impl Default for CloudAutoSyncSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDestination {
    pub id: Uuid,
    pub provider: CloudProvider,
    pub endpoint: String,
    pub filename: String,
    pub username: String,
    pub branch: String,
    pub region: String,
    pub bucket: String,
}

impl CloudDestination {
    pub fn for_provider(provider: CloudProvider) -> Self {
        Self {
            id: Uuid::new_v4(),
            provider,
            endpoint: if provider == CloudProvider::Drive {
                "https://www.googleapis.com".into()
            } else {
                String::new()
            },
            filename: "vault.pipit".into(),
            username: String::new(),
            branch: String::new(),
            region: "us-east-1".into(),
            bucket: String::new(),
        }
    }
}
