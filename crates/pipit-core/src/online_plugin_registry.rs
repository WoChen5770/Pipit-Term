//! Platform-agnostic online plugin registry model, parser, mirror URL rewriter,
//! and progress/error types for external tool adapters.
//!
//! No network client or UI framework types are permitted in this module.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use semver::Version;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::external_plugin_service::{PluginError, PluginInfo, PluginStatus};
use crate::external_tools::{ToolId, ToolProtocol};
use crate::settings::ResolvedLanguage;

/// Official rolling release URL hosting the static plugin registry index.
pub const OFFICIAL_PLUGIN_REGISTRY_URL: &str =
    "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/registry/registry.json";

/// Supported `registry.json` schema version.
pub const REGISTRY_SCHEMA_VERSION: u32 = 1;

/// Plugin `kind` supported by the current external tool adapter pipeline.
pub const REGISTRY_KIND_TOOL_ADAPTER: &str = "tool-adapter";

/// Maximum accepted `registry.json` response payload size (512 KiB).
pub const MAX_REGISTRY_BYTES: usize = 512 * 1024;

/// Maximum accepted online `.pipit-plugin` download size (64 MiB).
pub const MAX_ONLINE_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Localized display text shipped inside `registry.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LocalizedText {
    #[serde(default)]
    pub en: String,
    #[serde(default)]
    pub zh: String,
}

impl LocalizedText {
    pub fn pick(&self, lang: ResolvedLanguage) -> &str {
        match lang {
            ResolvedLanguage::ZhCn => {
                if !self.zh.trim().is_empty() {
                    self.zh.as_str()
                } else {
                    self.en.as_str()
                }
            }
            ResolvedLanguage::En => {
                if !self.en.trim().is_empty() {
                    self.en.as_str()
                } else {
                    self.zh.as_str()
                }
            }
        }
    }
}

/// Downloadable asset metadata for a specific `<os>-<arch>` platform target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnlinePluginTarget {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// A parsed `tool-adapter` entry in `registry.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnlinePluginEntry {
    pub id: ToolId,
    pub kind: String,
    pub purpose: ToolProtocol,
    #[serde(default)]
    pub name: LocalizedText,
    #[serde(default)]
    pub summary: LocalizedText,
    pub version: String,
    #[serde(default)]
    pub release_tag: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, OnlinePluginTarget>,
}

impl OnlinePluginEntry {
    pub fn target_for(&self, platform: &str) -> Option<&OnlinePluginTarget> {
        self.targets.get(platform)
    }

    pub fn current_target(&self) -> Option<&OnlinePluginTarget> {
        let platform = current_platform_target();
        self.target_for(&platform)
    }

    pub fn parsed_version(&self) -> Option<Version> {
        Version::parse(&self.version).ok()
    }
}

/// Parsed online plugin registry catalog containing only supported tool adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlinePluginCatalog {
    pub schema_version: u32,
    pub generated_at: Option<String>,
    pub plugins: Vec<OnlinePluginEntry>,
}

#[derive(Deserialize)]
struct RawRegistry {
    schema_version: u32,
    #[serde(default)]
    generated_at: Option<String>,
    #[serde(default)]
    plugins: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawEntryProbe {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

impl OnlinePluginCatalog {
    /// Parse a bounded `registry.json` byte slice into a validated catalog.
    ///
    /// Unknown `kind` values and unknown plugin `id`s are silently ignored so
    /// future registry additions remain backward compatible.
    pub fn parse_json(bytes: &[u8]) -> Result<Self, OnlinePluginError> {
        if bytes.len() > MAX_REGISTRY_BYTES {
            return Err(OnlinePluginError::InvalidRegistry(format!(
                "registry exceeds {MAX_REGISTRY_BYTES} bytes"
            )));
        }
        let raw: RawRegistry = serde_json::from_slice(bytes)
            .map_err(|err| OnlinePluginError::InvalidRegistry(err.to_string()))?;
        if raw.schema_version != REGISTRY_SCHEMA_VERSION {
            return Err(OnlinePluginError::InvalidRegistry(format!(
                "unsupported schema_version: {}",
                raw.schema_version
            )));
        }

        let mut by_tool: HashMap<ToolId, OnlinePluginEntry> = HashMap::new();
        for value in raw.plugins {
            let probe: RawEntryProbe = match serde_json::from_value(value.clone()) {
                Ok(probe) => probe,
                Err(_) => continue,
            };
            if probe.kind.as_deref() != Some(REGISTRY_KIND_TOOL_ADAPTER) {
                continue;
            }
            let Some(tool_id) = probe.id.as_deref().and_then(ToolId::parse) else {
                continue;
            };

            let mut entry: OnlinePluginEntry = serde_json::from_value(value)
                .map_err(|err| OnlinePluginError::InvalidRegistry(err.to_string()))?;
            if entry.id != tool_id || entry.purpose != tool_id.protocol() {
                return Err(OnlinePluginError::InvalidRegistry(format!(
                    "mismatched metadata for tool {}",
                    tool_id.as_str()
                )));
            }
            let entry_version = Version::parse(&entry.version).map_err(|_| {
                OnlinePluginError::InvalidRegistry(format!(
                    "invalid version for tool {}",
                    tool_id.as_str()
                ))
            })?;

            // Keep only structurally valid targets with 64-char hex SHA-256 and bounded size.
            entry.targets.retain(|_, target| {
                let normalized_sha = target.sha256.trim();
                !target.url.trim().is_empty()
                    && (1..=MAX_ONLINE_PACKAGE_BYTES).contains(&target.size)
                    && is_valid_sha256_hex(normalized_sha)
            });
            for target in entry.targets.values_mut() {
                target.url = target.url.trim().to_owned();
                target.sha256 = target.sha256.trim().to_ascii_lowercase();
            }

            let replace = match by_tool.get(&tool_id) {
                None => true,
                Some(existing) => existing
                    .parsed_version()
                    .is_none_or(|prev| entry_version > prev),
            };
            if replace {
                by_tool.insert(tool_id, entry);
            }
        }

        let plugins = ToolId::ALL
            .into_iter()
            .filter_map(|tool| by_tool.remove(&tool))
            .collect();

        Ok(Self {
            schema_version: raw.schema_version,
            generated_at: raw.generated_at,
            plugins,
        })
    }

    pub fn entry(&self, tool: ToolId) -> Option<&OnlinePluginEntry> {
        self.plugins.iter().find(|entry| entry.id == tool)
    }

    /// Compare an online entry against local installation status for `platform`.
    pub fn status_for(
        &self,
        tool: ToolId,
        local: Option<&PluginInfo>,
        platform: &str,
    ) -> OnlineUpdateStatus {
        let Some(entry) = self.entry(tool) else {
            return OnlineUpdateStatus::NotPublished;
        };
        if entry.target_for(platform).is_none() {
            return OnlineUpdateStatus::UnsupportedPlatform;
        }
        let local_status = local
            .map(|info| info.status)
            .unwrap_or(PluginStatus::NotInstalled);
        match local_status {
            PluginStatus::NotInstalled => OnlineUpdateStatus::NotInstalled,
            PluginStatus::Missing => OnlineUpdateStatus::MissingNeedsReinstall {
                version: entry.version.clone(),
            },
            PluginStatus::Enabled | PluginStatus::Disabled | PluginStatus::InUse => {
                let online_ver = entry.parsed_version();
                let local_ver = local
                    .and_then(|info| info.version.as_deref())
                    .and_then(|v| Version::parse(v).ok());
                match (online_ver, local_ver) {
                    (Some(online), Some(installed)) if online > installed => {
                        OnlineUpdateStatus::UpdateAvailable {
                            version: entry.version.clone(),
                        }
                    }
                    (Some(_), None) => OnlineUpdateStatus::UpdateAvailable {
                        version: entry.version.clone(),
                    },
                    _ => OnlineUpdateStatus::UpToDate,
                }
            }
        }
    }
}

/// Relationship between local plugin state and the online catalog for the current platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineUpdateStatus {
    NotInstalled,
    UpdateAvailable { version: String },
    UpToDate,
    MissingNeedsReinstall { version: String },
    NotPublished,
    UnsupportedPlatform,
}

/// Returns the canonical `<os>-<arch>` platform target used in `registry.json`.
pub fn current_platform_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Check whether a string is a 64-character hexadecimal SHA-256 digest.
pub fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Format a byte count into a human-readable size string (e.g. `464 KB`, `1.2 MB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        let kb = bytes as f64 / KB;
        if kb >= 100.0 {
            format!("{kb:.0} KB")
        } else {
            format!("{kb:.1} KB")
        }
    } else {
        format!("{:.1} MB", bytes as f64 / MB)
    }
}

/// Execution phase of an online plugin download and installation task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineInstallPhase {
    Downloading,
    Verifying,
    Installing,
}

/// Progress snapshot emitted while downloading and installing an online plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnlineInstallProgress {
    pub phase: OnlineInstallPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
}

/// Compute a clamped download percentage in `0..=100` when total byte length is known.
pub fn compute_download_percent(downloaded: u64, total: Option<u64>) -> Option<u8> {
    total
        .filter(|total| *total > 0)
        .map(|total| (downloaded.saturating_mul(100) / total).min(100) as u8)
}

/// Request payload to download, verify, and install a single tool adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineInstallRequest {
    pub tool: ToolId,
    pub expected_version: String,
    pub target: OnlinePluginTarget,
    pub mirror: Option<String>,
}

/// Error returned by online registry fetching, URL validation, download, or verification.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OnlinePluginError {
    #[error("Invalid mirror URL: {0}")]
    InvalidMirror(String),
    #[error("Failed to reach the plugin registry or download server: {0}")]
    Network(String),
    #[error("The online plugin registry is unavailable (HTTP {0}).")]
    HttpStatus(u16),
    #[error("The online plugin registry is invalid: {0}")]
    InvalidRegistry(String),
    #[error("The plugin package exceeds the maximum supported size.")]
    SizeLimit,
    #[error("The downloaded plugin failed integrity verification (size or SHA-256 mismatch).")]
    IntegrityMismatch,
    #[error("The downloaded plugin does not match the requested tool.")]
    ToolMismatch,
    #[error("No package is available for the current platform.")]
    UnsupportedPlatform,
    #[error("Download cancelled.")]
    Cancelled,
    #[error("{0}")]
    Install(#[from] PluginError),
}

/// Normalized mirror configuration derived from `AppSettings.plugin_github_mirror`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedMirror {
    Official,
    /// Prefix mode normalized with a trailing `/`, e.g. `https://gh-proxy.com/`.
    Prefix(Url),
    /// Full custom `.json` registry URL mode.
    CustomRegistry(Url),
}

/// Validate a mirror input string from user settings and return normalized `Option<String>`.
///
/// Empty/whitespace-only inputs map to `Ok(None)` (official GitHub direct).
/// Only valid `https://` URLs with a host and no embedded credentials are accepted.
pub fn normalize_mirror_input(input: &str) -> Result<Option<String>, OnlinePluginError> {
    match parse_mirror_config_with_options(Some(input), false)? {
        ResolvedMirror::Official => Ok(None),
        ResolvedMirror::Prefix(url) | ResolvedMirror::CustomRegistry(url) => {
            Ok(Some(url.to_string()))
        }
    }
}

/// Parse and validate an optional mirror/source string using strict production HTTPS rules.
pub fn parse_mirror_config(input: Option<&str>) -> Result<ResolvedMirror, OnlinePluginError> {
    parse_mirror_config_with_options(input, false)
}

/// Parse and validate a mirror/source string, optionally allowing loopback `http://` in tests.
pub fn parse_mirror_config_with_options(
    input: Option<&str>,
    allow_http_loopback: bool,
) -> Result<ResolvedMirror, OnlinePluginError> {
    let Some(trimmed) = input.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(ResolvedMirror::Official);
    };
    let mut url = Url::parse(trimmed)
        .map_err(|_| OnlinePluginError::InvalidMirror("must be a valid HTTPS URL".into()))?;
    validate_url(&url, allow_http_loopback)
        .map_err(|reason| OnlinePluginError::InvalidMirror(reason.into()))?;

    if url.path().to_ascii_lowercase().ends_with(".json") {
        return Ok(ResolvedMirror::CustomRegistry(url));
    }

    // Prefix mode: ensure path ends with `/`, and disallow query/fragment that would break concatenation.
    if url.query().is_some() || url.fragment().is_some() {
        return Err(OnlinePluginError::InvalidMirror(
            "prefix mirror URL must not contain query or fragment".into(),
        ));
    }
    if !url.path().ends_with('/') {
        let mut path = url.path().to_owned();
        path.push('/');
        url.set_path(&path);
    }
    Ok(ResolvedMirror::Prefix(url))
}

/// Resolve the `registry.json` URL under strict production HTTPS rules.
pub fn resolve_registry_url(mirror: Option<&str>) -> Result<Url, OnlinePluginError> {
    resolve_registry_url_with_base(mirror, OFFICIAL_PLUGIN_REGISTRY_URL, false)
}

/// Resolve a plugin target URL under strict production HTTPS rules.
pub fn resolve_package_url(
    mirror: Option<&str>,
    target_url: &str,
) -> Result<Url, OnlinePluginError> {
    resolve_package_url_with_base(mirror, target_url, OFFICIAL_PLUGIN_REGISTRY_URL, false)
}

/// Resolve the `registry.json` URL with an injectable base URL (for tests).
pub fn resolve_registry_url_with_base(
    mirror: Option<&str>,
    official_url: &str,
    allow_http_loopback: bool,
) -> Result<Url, OnlinePluginError> {
    match parse_mirror_config_with_options(mirror, allow_http_loopback)? {
        ResolvedMirror::Official => {
            let url = Url::parse(official_url).map_err(|_| {
                OnlinePluginError::InvalidMirror("invalid base registry URL".into())
            })?;
            validate_url(&url, allow_http_loopback)
                .map_err(|reason| OnlinePluginError::InvalidMirror(reason.into()))?;
            Ok(url)
        }
        ResolvedMirror::Prefix(prefix) => {
            let base = Url::parse(official_url).map_err(|_| {
                OnlinePluginError::InvalidMirror("invalid base registry URL".into())
            })?;
            validate_url(&base, allow_http_loopback)
                .map_err(|reason| OnlinePluginError::InvalidMirror(reason.into()))?;
            let rewritten = format!("{}{}", prefix.as_str(), base.as_str());
            let url = Url::parse(&rewritten).map_err(|_| {
                OnlinePluginError::InvalidMirror("failed to rewrite registry URL".into())
            })?;
            validate_url(&url, allow_http_loopback)
                .map_err(|reason| OnlinePluginError::InvalidMirror(reason.into()))?;
            Ok(url)
        }
        ResolvedMirror::CustomRegistry(url) => Ok(url),
    }
}

/// Resolve a target package URL according to the mirror configuration.
pub fn resolve_package_url_with_base(
    mirror: Option<&str>,
    target_url: &str,
    official_url: &str,
    allow_http_loopback: bool,
) -> Result<Url, OnlinePluginError> {
    let trimmed = target_url.trim();
    if trimmed.is_empty() {
        return Err(OnlinePluginError::InvalidRegistry(
            "empty package URL".into(),
        ));
    }
    let resolved_mirror = parse_mirror_config_with_options(mirror, allow_http_loopback)?;
    let _ = official_url;

    match resolved_mirror {
        ResolvedMirror::Official => {
            let url = Url::parse(trimmed).map_err(|_| {
                OnlinePluginError::InvalidRegistry("package URL must be absolute".into())
            })?;
            validate_url(&url, allow_http_loopback)
                .map_err(|reason| OnlinePluginError::InvalidRegistry(reason.into()))?;
            Ok(url)
        }
        ResolvedMirror::Prefix(prefix) => {
            let url = Url::parse(trimmed).map_err(|_| {
                OnlinePluginError::InvalidRegistry("package URL must be absolute".into())
            })?;
            validate_url(&url, allow_http_loopback)
                .map_err(|reason| OnlinePluginError::InvalidRegistry(reason.into()))?;
            if is_github_download_host(&url) {
                let rewritten = format!("{}{}", prefix.as_str(), url.as_str());
                let rewritten_url = Url::parse(&rewritten).map_err(|_| {
                    OnlinePluginError::InvalidMirror("failed to rewrite package URL".into())
                })?;
                validate_url(&rewritten_url, allow_http_loopback)
                    .map_err(|reason| OnlinePluginError::InvalidMirror(reason.into()))?;
                Ok(rewritten_url)
            } else {
                Ok(url)
            }
        }
        ResolvedMirror::CustomRegistry(registry_url) => {
            let url = match Url::parse(trimmed) {
                Ok(absolute) => absolute,
                Err(_) => registry_url.join(trimmed).map_err(|_| {
                    OnlinePluginError::InvalidRegistry("invalid relative package URL".into())
                })?,
            };
            validate_url(&url, allow_http_loopback)
                .map_err(|reason| OnlinePluginError::InvalidRegistry(reason.into()))?;
            Ok(url)
        }
    }
}

fn is_github_download_host(url: &Url) -> bool {
    matches!(
        url.host_str()
            .map(|host| host.to_ascii_lowercase())
            .as_deref(),
        Some("github.com" | "objects.githubusercontent.com")
    )
}

fn validate_url(url: &Url, allow_http_loopback: bool) -> Result<(), &'static str> {
    if !url.has_host() {
        return Err("URL must include a host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not contain embedded credentials");
    }
    let loopback_http = allow_http_loopback
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if url.scheme() != "https" && !loopback_http {
        return Err("only HTTPS URLs are allowed");
    }
    Ok(())
}

/// Callback invoked with throttled progress updates during an online install.
pub type OnlineProgressCallback = Arc<dyn Fn(OnlineInstallProgress) + Send + Sync>;

/// Boxed `Send` future returned by [`OnlinePluginService`] methods.
pub type OnlineServiceFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// UI-agnostic service for fetching the online plugin registry and performing
/// concurrent verified streaming installations.
pub trait OnlinePluginService: Send + Sync {
    fn fetch_registry(
        &self,
        mirror: Option<String>,
    ) -> OnlineServiceFuture<'_, Result<OnlinePluginCatalog, OnlinePluginError>>;

    fn install_online(
        &self,
        request: OnlineInstallRequest,
        on_progress: OnlineProgressCallback,
        cancel: CancellationToken,
    ) -> OnlineServiceFuture<'_, Result<(), OnlinePluginError>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_sha(fill: char) -> String {
        std::iter::repeat_n(fill, 64).collect()
    }

    fn local_info(tool: ToolId, status: PluginStatus, version: Option<&str>) -> PluginInfo {
        PluginInfo {
            tool,
            version: version.map(str::to_owned),
            status,
            executable: PathBuf::from(format!(
                "/plugins/{}/{}",
                tool.as_str(),
                tool.executable_name()
            )),
        }
    }

    fn sample_registry_json() -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-21T11:00:00Z",
            "plugins": [
                {
                    "id": "putty",
                    "kind": "tool-adapter",
                    "purpose": "ssh",
                    "name": { "en": "PuTTY", "zh": "PuTTY 中文" },
                    "summary": { "en": "SSH launcher", "zh": "SSH 启动器" },
                    "version": "1.2.0",
                    "release_tag": "plugin-putty-v1.2.0",
                    "published_at": "2026-12-21T10:00:00Z",
                    "targets": {
                        "macos-aarch64": {
                            "url": "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/plugin-putty-v1.2.0/pipit-putty-1.2.0-macos-arm64.pipit-plugin",
                            "sha256": sample_sha('A'),
                            "size": 475249
                        },
                        "windows-x86_64": {
                            "url": "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/plugin-putty-v1.2.0/pipit-putty-1.2.0-windows-x86_64.pipit-plugin",
                            "sha256": sample_sha('b'),
                            "size": 480000
                        }
                    }
                },
                {
                    "id": "xshell",
                    "kind": "tool-adapter",
                    "purpose": "ssh",
                    "name": { "en": "Xshell", "zh": "Xshell" },
                    "summary": { "en": "Xshell adapter", "zh": "Xshell 适配器" },
                    "version": "2.0.0",
                    "release_tag": "plugin-xshell-v2.0.0",
                    "targets": {
                        "windows-x86_64": {
                            "url": "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/plugin-xshell-v2.0.0/pipit-xshell-2.0.0-windows-x86_64.pipit-plugin",
                            "sha256": sample_sha('c'),
                            "size": 500000
                        }
                    }
                },
                {
                    "id": "dark-theme",
                    "kind": "theme",
                    "version": "1.0.0"
                },
                {
                    "id": "future-tool",
                    "kind": "tool-adapter",
                    "purpose": "ssh",
                    "version": "1.0.0"
                }
            ]
        })
    }

    #[test]
    fn parse_registry_filters_unknown_entries_and_normalizes_sha256() {
        let raw = serde_json::to_vec(&sample_registry_json()).unwrap();
        let catalog = OnlinePluginCatalog::parse_json(&raw).unwrap();
        assert_eq!(catalog.schema_version, 1);
        assert_eq!(catalog.plugins.len(), 2);

        let putty = catalog.entry(ToolId::Putty).unwrap();
        assert_eq!(putty.version, "1.2.0");
        assert_eq!(putty.name.pick(ResolvedLanguage::ZhCn), "PuTTY 中文");
        assert_eq!(putty.name.pick(ResolvedLanguage::En), "PuTTY");
        assert_eq!(
            putty.target_for("macos-aarch64").unwrap().sha256,
            sample_sha('a')
        );
        assert!(catalog.entry(ToolId::Winscp).is_none());
    }

    #[test]
    fn parse_registry_rejects_bad_schema_or_oversized_payload() {
        let mut value = sample_registry_json();
        value["schema_version"] = 2.into();
        let err =
            OnlinePluginCatalog::parse_json(&serde_json::to_vec(&value).unwrap()).unwrap_err();
        assert!(matches!(err, OnlinePluginError::InvalidRegistry(_)));

        let huge = vec![b' '; MAX_REGISTRY_BYTES + 1];
        let err = OnlinePluginCatalog::parse_json(&huge).unwrap_err();
        assert!(matches!(err, OnlinePluginError::InvalidRegistry(_)));
    }

    #[test]
    fn parse_registry_drops_invalid_targets_without_failing_catalog() {
        let mut value = sample_registry_json();
        value["plugins"][0]["targets"]["linux-x86_64"] = serde_json::json!({
            "url": "https://example.com/bad.pipit-plugin",
            "sha256": "short",
            "size": 100
        });
        value["plugins"][0]["targets"]["freebsd-x86_64"] = serde_json::json!({
            "url": "https://example.com/huge.pipit-plugin",
            "sha256": sample_sha('f'),
            "size": MAX_ONLINE_PACKAGE_BYTES + 1
        });
        let catalog =
            OnlinePluginCatalog::parse_json(&serde_json::to_vec(&value).unwrap()).unwrap();
        let putty = catalog.entry(ToolId::Putty).unwrap();
        assert!(putty.target_for("linux-x86_64").is_none());
        assert!(putty.target_for("freebsd-x86_64").is_none());
        assert!(putty.target_for("macos-aarch64").is_some());
    }

    #[test]
    fn parse_registry_deduplicates_keeping_highest_semver() {
        let json = serde_json::json!({
            "schema_version": 1,
            "plugins": [
                {
                    "id": "putty",
                    "kind": "tool-adapter",
                    "purpose": "ssh",
                    "version": "1.2.0",
                    "targets": {}
                },
                {
                    "id": "putty",
                    "kind": "tool-adapter",
                    "purpose": "ssh",
                    "version": "1.10.0",
                    "targets": {}
                }
            ]
        });
        let catalog = OnlinePluginCatalog::parse_json(&serde_json::to_vec(&json).unwrap()).unwrap();
        assert_eq!(catalog.plugins.len(), 1);
        assert_eq!(catalog.entry(ToolId::Putty).unwrap().version, "1.10.0");
    }

    #[test]
    fn status_for_distinguishes_all_five_states() {
        let catalog =
            OnlinePluginCatalog::parse_json(&serde_json::to_vec(&sample_registry_json()).unwrap())
                .unwrap();

        assert_eq!(
            catalog.status_for(ToolId::Putty, None, "macos-aarch64"),
            OnlineUpdateStatus::NotInstalled
        );
        assert_eq!(
            catalog.status_for(
                ToolId::Putty,
                Some(&local_info(
                    ToolId::Putty,
                    PluginStatus::Enabled,
                    Some("1.0.0")
                )),
                "macos-aarch64"
            ),
            OnlineUpdateStatus::UpdateAvailable {
                version: "1.2.0".into()
            }
        );
        assert_eq!(
            catalog.status_for(
                ToolId::Putty,
                Some(&local_info(
                    ToolId::Putty,
                    PluginStatus::Disabled,
                    Some("1.2.0")
                )),
                "macos-aarch64"
            ),
            OnlineUpdateStatus::UpToDate
        );
        assert_eq!(
            catalog.status_for(
                ToolId::Putty,
                Some(&local_info(
                    ToolId::Putty,
                    PluginStatus::Enabled,
                    Some("2.0.0")
                )),
                "macos-aarch64"
            ),
            OnlineUpdateStatus::UpToDate
        );
        assert_eq!(
            catalog.status_for(
                ToolId::Putty,
                Some(&local_info(
                    ToolId::Putty,
                    PluginStatus::Missing,
                    Some("1.0.0")
                )),
                "macos-aarch64"
            ),
            OnlineUpdateStatus::MissingNeedsReinstall {
                version: "1.2.0".into()
            }
        );
        assert_eq!(
            catalog.status_for(ToolId::Xshell, None, "macos-aarch64"),
            OnlineUpdateStatus::UnsupportedPlatform
        );
        assert_eq!(
            catalog.status_for(ToolId::Xshell, None, "windows-x86_64"),
            OnlineUpdateStatus::NotInstalled
        );
        assert_eq!(
            catalog.status_for(ToolId::Winscp, None, "macos-aarch64"),
            OnlineUpdateStatus::NotPublished
        );
    }

    #[test]
    fn mirror_url_validation_and_rewriting_cover_all_modes() {
        // Empty / whitespace => Official
        assert_eq!(parse_mirror_config(None).unwrap(), ResolvedMirror::Official);
        assert_eq!(
            parse_mirror_config(Some("   ")).unwrap(),
            ResolvedMirror::Official
        );
        assert_eq!(normalize_mirror_input("  ").unwrap(), None);
        assert_eq!(
            resolve_registry_url(None).unwrap().as_str(),
            OFFICIAL_PLUGIN_REGISTRY_URL
        );

        let gh_pkg = "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/plugin-putty-v1.0.0/pipit-putty-1.0.0-macos-arm64.pipit-plugin";
        let gh_obj = "https://objects.githubusercontent.com/github-production-release-asset/foo.pipit-plugin";
        let other_host = "https://cdn.example.com/pkg.pipit-plugin";

        // Prefix mode normalizes trailing slash and rewrites GitHub hosts only.
        assert_eq!(
            normalize_mirror_input("https://gh-proxy.com")
                .unwrap()
                .as_deref(),
            Some("https://gh-proxy.com/")
        );
        assert_eq!(
            resolve_registry_url(Some("https://gh-proxy.com"))
                .unwrap()
                .as_str(),
            format!("https://gh-proxy.com/{OFFICIAL_PLUGIN_REGISTRY_URL}")
        );
        assert_eq!(
            resolve_package_url(Some("https://gh-proxy.com/"), gh_pkg)
                .unwrap()
                .as_str(),
            format!("https://gh-proxy.com/{gh_pkg}")
        );
        assert_eq!(
            resolve_package_url(Some("https://gh-proxy.com"), gh_obj)
                .unwrap()
                .as_str(),
            format!("https://gh-proxy.com/{gh_obj}")
        );
        assert_eq!(
            resolve_package_url(Some("https://gh-proxy.com"), other_host)
                .unwrap()
                .as_str(),
            other_host
        );

        // Full custom .json registry URL mode resolves relative paths and preserves absolute HTTPS.
        let custom = Some("https://mirror.corp.example/pipit/registry.json");
        assert_eq!(
            resolve_registry_url(custom).unwrap().as_str(),
            "https://mirror.corp.example/pipit/registry.json"
        );
        assert_eq!(
            resolve_package_url(custom, "packages/pipit-putty.pipit-plugin")
                .unwrap()
                .as_str(),
            "https://mirror.corp.example/pipit/packages/pipit-putty.pipit-plugin"
        );
        assert_eq!(
            resolve_package_url(custom, gh_pkg).unwrap().as_str(),
            gh_pkg
        );

        // Reject insecure schemes, credentials, and malformed URLs.
        for invalid in [
            "http://gh-proxy.com/",
            "http://127.0.0.1:8080/registry.json",
            "file:///tmp/registry.json",
            "https://user:pass@gh-proxy.com/",
            "https://user@gh-proxy.com/registry.json",
            "not-a-url",
            "https://gh-proxy.com/?token=1",
        ] {
            assert!(
                parse_mirror_config(Some(invalid)).is_err(),
                "expected invalid mirror URL: {invalid}"
            );
        }
    }

    #[test]
    fn compute_percent_and_format_bytes_helpers_behave_cleanly() {
        assert_eq!(compute_download_percent(0, Some(100)), Some(0));
        assert_eq!(compute_download_percent(50, Some(100)), Some(50));
        assert_eq!(compute_download_percent(120, Some(100)), Some(100));
        assert_eq!(compute_download_percent(50, Some(0)), None);
        assert_eq!(compute_download_percent(50, None), None);

        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(475_249), "464 KB");
        assert_eq!(format_bytes(12_800), "12.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
    }
}
