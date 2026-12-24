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
    use super::{CloudDestination, CloudProvider, CloudSyncMode, CloudSyncScope};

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

    #[test]
    fn older_destination_json_defaults_multi_sync_fields() {
        let id = uuid::Uuid::new_v4();
        let raw = serde_json::json!({
            "id": id,
            "provider": "WebDav",
            "endpoint": "https://dav.example.com/pipit",
            "filename": "vault.pipit",
            "username": "alice",
            "branch": "",
            "region": "us-east-1",
            "bucket": ""
        });
        let dest: CloudDestination = serde_json::from_value(raw).unwrap();
        assert_eq!(dest.id, id);
        assert!(dest.enabled);
        assert_eq!(dest.mode, CloudSyncMode::Bidirectional);
        assert!(dest.name.is_empty());
        assert_eq!(dest.display_name(), CloudProvider::WebDav.label());
        assert!(!dest.auto_sync.enabled);
        assert_eq!(dest.auto_sync.interval_secs, 300);
        assert!(dest.sync_scope.is_none());

        let mut renamed = dest.clone();
        renamed.name = "Work NAS".into();
        renamed.mode = CloudSyncMode::MirrorPush;
        renamed.enabled = false;
        assert!(dest.same_location(&renamed));
        assert_eq!(renamed.display_name(), "Work NAS");

        let custom_scope = CloudSyncScope {
            credentials: false,
            ..Default::default()
        };
        renamed.sync_scope = Some(custom_scope);
        assert_eq!(
            renamed.effective_scope(CloudSyncScope::default()),
            custom_scope
        );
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloudSyncMode {
    /// Two-way three-way merge synchronization (pulls, merges, detects conflicts, pushes).
    #[default]
    Bidirectional,
    /// Push-only mirror backup (never pulls remote changes or raises conflicts automatically).
    MirrorPush,
}

impl CloudSyncMode {
    pub const ALL: [Self; 2] = [Self::Bidirectional, Self::MirrorPush];

    pub fn is_push_only(self) -> bool {
        matches!(self, Self::MirrorPush)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bidirectional => "Two-Way Sync",
            Self::MirrorPush => "Push-Only Backup",
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDestination {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    pub provider: CloudProvider,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: CloudSyncMode,
    #[serde(default)]
    pub auto_sync: CloudAutoSyncSettings,
    #[serde(default)]
    pub sync_scope: Option<CloudSyncScope>,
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
            name: String::new(),
            provider,
            enabled: true,
            mode: CloudSyncMode::Bidirectional,
            auto_sync: CloudAutoSyncSettings::default(),
            sync_scope: None,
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

    pub fn display_name(&self) -> &str {
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            self.provider.label()
        } else {
            trimmed
        }
    }

    pub fn effective_scope(&self, default_scope: CloudSyncScope) -> CloudSyncScope {
        self.sync_scope.unwrap_or(default_scope)
    }

    pub fn same_location(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.endpoint == other.endpoint
            && self.filename == other.filename
            && self.username == other.username
            && self.branch == other.branch
            && self.region == other.region
            && self.bucket == other.bucket
    }
}
