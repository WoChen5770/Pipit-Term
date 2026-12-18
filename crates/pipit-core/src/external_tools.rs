//! Versioned, UI-independent contracts for the separately distributed tool adapters.
//!
//! Connection requests deliberately have no public serde implementation. Only the
//! explicit, bounded wire methods may encode a request, including its one-use
//! credential, for the authenticated local handoff. Never persist wire bytes.

use std::fmt;
use std::net::Ipv6Addr;

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::SecretText;

pub const PLUGIN_FORMAT_VERSION: u32 = 1;
pub const TOOL_COMMUNICATION_VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_REQUEST_TTL_MS: i64 = 120_000;
pub const MAX_TEMPORARY_CREDENTIAL_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolId {
    Xshell,
    Putty,
    Winscp,
    Filezilla,
    Xftp,
}

impl ToolId {
    pub const ALL: [Self; 5] = [
        Self::Xshell,
        Self::Putty,
        Self::Winscp,
        Self::Filezilla,
        Self::Xftp,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xshell => "xshell",
            Self::Putty => "putty",
            Self::Winscp => "winscp",
            Self::Filezilla => "filezilla",
            Self::Xftp => "xftp",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Xshell => "Xshell",
            Self::Putty => "PuTTY",
            Self::Winscp => "WinSCP",
            Self::Filezilla => "FileZilla",
            Self::Xftp => "Xftp",
        }
    }

    pub const fn protocol(self) -> ToolProtocol {
        match self {
            Self::Xshell | Self::Putty => ToolProtocol::Ssh,
            Self::Winscp | Self::Filezilla | Self::Xftp => ToolProtocol::Sftp,
        }
    }

    pub const fn executable_name(self) -> &'static str {
        match self {
            Self::Xshell => "pipit-xshell.exe",
            Self::Putty => "pipit-putty.exe",
            Self::Winscp => "pipit-winscp.exe",
            Self::Filezilla => "pipit-filezilla.exe",
            Self::Xftp => "pipit-xftp.exe",
        }
    }

    pub const fn unix_executable_name(self) -> &'static str {
        match self {
            Self::Xshell => "pipit-xshell",
            Self::Putty => "pipit-putty",
            Self::Winscp => "pipit-winscp",
            Self::Filezilla => "pipit-filezilla",
            Self::Xftp => "pipit-xftp",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.as_str() == value)
    }
}

impl fmt::Display for ToolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolProtocol {
    Ssh,
    Sftp,
}

impl ToolProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Sftp => "sftp",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Sftp => "SFTP",
        }
    }
}

/// Signed package metadata. The signature covers the original manifest bytes,
/// rather than a reserialization of this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub format_version: u32,
    pub tool_id: ToolId,
    pub version: String,
    pub purpose: ToolProtocol,
    pub platform: String,
    pub architecture: String,
    pub app_version_range: String,
    pub communication_version: u32,
    pub executable: String,
    pub sha256: String,
}

impl PluginManifest {
    pub fn validate(&self) -> Result<(), ExternalToolValidationError> {
        if self.format_version != PLUGIN_FORMAT_VERSION {
            return Err(ExternalToolValidationError::UnsupportedFormat);
        }
        if self.communication_version != TOOL_COMMUNICATION_VERSION {
            return Err(ExternalToolValidationError::UnsupportedCommunicationVersion);
        }
        if self.purpose != self.tool_id.protocol() {
            return Err(ExternalToolValidationError::ProtocolMismatch);
        }
        if self.version.len() > 64
            || self.version.trim() != self.version
            || Version::parse(&self.version).is_err()
            || self.app_version_range.len() > 128
            || self.app_version_range.trim() != self.app_version_range
            || VersionReq::parse(&self.app_version_range).is_err()
        {
            return Err(ExternalToolValidationError::InvalidVersion);
        }
        let expected_executable = match self.platform.as_str() {
            "windows" => self.tool_id.executable_name(),
            "macos" => self.tool_id.unix_executable_name(),
            _ => return Err(ExternalToolValidationError::UnsupportedPlatform),
        };
        if !matches!(self.architecture.as_str(), "x86_64" | "aarch64") {
            return Err(ExternalToolValidationError::UnsupportedArchitecture);
        }
        if self.executable != expected_executable {
            return Err(ExternalToolValidationError::InvalidExecutable);
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ExternalToolValidationError::InvalidDigest);
        }
        Ok(())
    }

    pub fn validate_for(
        &self,
        platform: &str,
        architecture: &str,
        app_version: &str,
        communication_version: u32,
    ) -> Result<(), ExternalToolValidationError> {
        self.validate()?;
        if self.platform != platform {
            return Err(ExternalToolValidationError::UnsupportedPlatform);
        }
        if self.architecture != architecture {
            return Err(ExternalToolValidationError::UnsupportedArchitecture);
        }
        if self.communication_version != communication_version {
            return Err(ExternalToolValidationError::UnsupportedCommunicationVersion);
        }
        if !self.is_compatible(app_version) {
            return Err(ExternalToolValidationError::IncompatibleAppVersion);
        }
        Ok(())
    }

    pub fn is_compatible(&self, app_version: &str) -> bool {
        self.validate().is_ok()
            && Version::parse(app_version)
                .ok()
                .zip(VersionReq::parse(&self.app_version_range).ok())
                .is_some_and(|(version, requirement)| requirement.matches(&version))
    }
}

/// Ownership of a one-use value is retained in memory and wiped on drop.
#[derive(Clone, PartialEq, Eq)]
pub enum TemporaryCredential {
    Password(SecretText),
}

impl TemporaryCredential {
    pub fn password(value: impl Into<String>) -> Self {
        Self::Password(SecretText::new(value))
    }

    pub fn expose(&self) -> &str {
        match self {
            Self::Password(value) => value.expose(),
        }
    }

    fn validate(&self) -> Result<(), ExternalToolValidationError> {
        let value = self.expose();
        if value.is_empty()
            || value.len() > MAX_TEMPORARY_CREDENTIAL_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(ExternalToolValidationError::InvalidCredential);
        }
        Ok(())
    }
}

impl Zeroize for TemporaryCredential {
    fn zeroize(&mut self) {
        match self {
            Self::Password(value) => value.zeroize(),
        }
    }
}

impl fmt::Debug for TemporaryCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TemporaryCredential([REDACTED])")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ExternalToolRequest {
    pub communication_version: u32,
    pub request_id: Uuid,
    pub tool_id: ToolId,
    pub protocol: ToolProtocol,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub display_name: String,
    pub credential: Option<TemporaryCredential>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

impl ExternalToolRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tool_id: ToolId,
        hostname: String,
        port: u16,
        username: String,
        display_name: String,
        credential: Option<TemporaryCredential>,
        now_ms: i64,
    ) -> Result<Self, ExternalToolValidationError> {
        let request = Self {
            communication_version: TOOL_COMMUNICATION_VERSION,
            request_id: Uuid::new_v4(),
            tool_id,
            protocol: tool_id.protocol(),
            hostname,
            port,
            username,
            display_name,
            credential,
            created_at_ms: now_ms,
            expires_at_ms: now_ms
                .checked_add(MAX_REQUEST_TTL_MS)
                .ok_or(ExternalToolValidationError::InvalidLifetime)?,
        };
        request.validate(now_ms)?;
        Ok(request)
    }

    pub fn validate(&self, now_ms: i64) -> Result<(), ExternalToolValidationError> {
        if self.communication_version != TOOL_COMMUNICATION_VERSION {
            return Err(ExternalToolValidationError::UnsupportedCommunicationVersion);
        }
        if self.request_id.is_nil() {
            return Err(ExternalToolValidationError::InvalidRequestId);
        }
        if self.protocol != self.tool_id.protocol() {
            return Err(ExternalToolValidationError::ProtocolMismatch);
        }
        if !valid_hostname(&self.hostname) || self.port == 0 {
            return Err(ExternalToolValidationError::InvalidEndpoint);
        }
        if self.username.len() > 256
            || self.username.trim() != self.username
            || self.username.chars().any(char::is_control)
        {
            return Err(ExternalToolValidationError::InvalidUsername);
        }
        if self.display_name.is_empty()
            || self.display_name.len() > 256
            || self.display_name.trim() != self.display_name
            || self.display_name.chars().any(char::is_control)
        {
            return Err(ExternalToolValidationError::InvalidDisplayName);
        }
        if let Some(credential) = &self.credential {
            credential.validate()?;
        }
        let lifetime = self
            .expires_at_ms
            .checked_sub(self.created_at_ms)
            .ok_or(ExternalToolValidationError::InvalidLifetime)?;
        if self.created_at_ms < 0
            || self.created_at_ms > now_ms
            || !(1..=MAX_REQUEST_TTL_MS).contains(&lifetime)
        {
            return Err(ExternalToolValidationError::InvalidLifetime);
        }
        if now_ms >= self.expires_at_ms {
            return Err(ExternalToolValidationError::Expired);
        }
        Ok(())
    }

    /// Explicitly encode a sensitive message only for the authenticated pipe.
    /// The returned buffer is wiped on drop, including failed exchanges.
    pub fn encode_wire(&self) -> Result<Zeroizing<Vec<u8>>, ExternalToolValidationError> {
        self.validate(self.created_at_ms)?;
        let credential = self.credential.as_ref().map(|value| CredentialWireRef {
            kind: CredentialKind::Password,
            value: match value {
                TemporaryCredential::Password(value) => value,
            },
        });
        let wire = RequestWireRef {
            communication_version: self.communication_version,
            request_id: self.request_id,
            tool_id: self.tool_id,
            protocol: self.protocol,
            hostname: &self.hostname,
            port: self.port,
            username: &self.username,
            display_name: &self.display_name,
            credential,
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        };
        let mut bytes = Zeroizing::new(Vec::new());
        serde_json::to_writer(&mut *bytes, &wire)
            .map_err(|_| ExternalToolValidationError::InvalidMessage)?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(ExternalToolValidationError::MessageTooLarge);
        }
        Ok(bytes)
    }

    pub fn decode_wire(bytes: &[u8], now_ms: i64) -> Result<Self, ExternalToolValidationError> {
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(ExternalToolValidationError::MessageTooLarge);
        }
        let wire: RequestWire = serde_json::from_slice(bytes)
            .map_err(|_| ExternalToolValidationError::InvalidMessage)?;
        let request = Self {
            communication_version: wire.communication_version,
            request_id: wire.request_id,
            tool_id: wire.tool_id,
            protocol: wire.protocol,
            hostname: wire.hostname,
            port: wire.port,
            username: wire.username,
            display_name: wire.display_name,
            credential: wire.credential.map(|value| match value.kind {
                CredentialKind::Password => TemporaryCredential::Password(value.value),
            }),
            created_at_ms: wire.created_at_ms,
            expires_at_ms: wire.expires_at_ms,
        };
        request.validate(now_ms)?;
        Ok(request)
    }

    pub fn clear_credential(&mut self) {
        self.credential.take();
    }
}

impl fmt::Debug for ExternalToolRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalToolRequest")
            .field("communication_version", &self.communication_version)
            .field("request_id", &self.request_id)
            .field("tool_id", &self.tool_id)
            .field("protocol", &self.protocol)
            .field("connection", &"[REDACTED]")
            .field("credential", &"[REDACTED]")
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CredentialKind {
    Password,
}

#[derive(Serialize)]
struct CredentialWireRef<'a> {
    kind: CredentialKind,
    value: &'a SecretText,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialWire {
    kind: CredentialKind,
    value: SecretText,
}

#[derive(Serialize)]
struct RequestWireRef<'a> {
    communication_version: u32,
    request_id: Uuid,
    tool_id: ToolId,
    protocol: ToolProtocol,
    hostname: &'a str,
    port: u16,
    username: &'a str,
    display_name: &'a str,
    credential: Option<CredentialWireRef<'a>>,
    created_at_ms: i64,
    expires_at_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestWire {
    communication_version: u32,
    request_id: Uuid,
    tool_id: ToolId,
    protocol: ToolProtocol,
    hostname: String,
    port: u16,
    username: String,
    display_name: String,
    credential: Option<CredentialWire>,
    created_at_ms: i64,
    expires_at_ms: i64,
}

fn valid_hostname(hostname: &str) -> bool {
    if hostname.is_empty() || hostname.len() > 254 {
        return false;
    }
    if hostname.contains(':') {
        return hostname.parse::<Ipv6Addr>().is_ok();
    }
    hostname
        .strip_suffix('.')
        .unwrap_or(hostname)
        .split('.')
        .all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultCode {
    Completed,
    Cancelled,
    Rejected,
    InvalidRequest,
    DeliveryFailed,
    Expired,
    QueueFull,
    AuthenticationFailed,
    ConnectionFailed,
    CallerDisconnected,
    WorkspaceExited,
    ProtocolMismatch,
}

impl ToolResultCode {
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Completed => 0,
            _ => 1,
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::Completed => "The tool session ended normally",
            Self::Cancelled => "The tool request was cancelled",
            Self::Rejected => "The tool request was rejected",
            Self::InvalidRequest => "The tool request is invalid",
            Self::DeliveryFailed => "The tool request could not be delivered securely",
            Self::Expired => "The tool request expired",
            Self::QueueFull => "The workspace request queue is full",
            Self::AuthenticationFailed => "Tool session authentication failed",
            Self::ConnectionFailed => "The tool session connection failed",
            Self::CallerDisconnected => "The tool caller disconnected",
            Self::WorkspaceExited => "The workspace exited before the tool session completed",
            Self::ProtocolMismatch => "The tool communication version is not supported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResult {
    pub communication_version: u32,
    pub request_id: Uuid,
    pub code: ToolResultCode,
    pub session_id: Option<Uuid>,
}

impl ToolResult {
    pub fn new(request_id: Uuid, code: ToolResultCode) -> Self {
        Self {
            communication_version: TOOL_COMMUNICATION_VERSION,
            request_id,
            code,
            session_id: None,
        }
    }

    pub fn validate(&self) -> Result<(), ExternalToolValidationError> {
        if self.communication_version != TOOL_COMMUNICATION_VERSION {
            return Err(ExternalToolValidationError::UnsupportedCommunicationVersion);
        }
        if self.request_id.is_nil() || self.session_id.is_some_and(|id| id.is_nil()) {
            return Err(ExternalToolValidationError::InvalidRequestId);
        }
        Ok(())
    }
}

/// Fixed reasons: caller-supplied fields and parser errors are never interpolated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExternalToolValidationError {
    #[error("Unsupported plugin format version")]
    UnsupportedFormat,
    #[error("Unsupported tool communication version")]
    UnsupportedCommunicationVersion,
    #[error("Tool purpose does not match its declared protocol")]
    ProtocolMismatch,
    #[error("Invalid plugin version or application version range")]
    InvalidVersion,
    #[error("The plugin does not support this application version")]
    IncompatibleAppVersion,
    #[error("The plugin platform is not supported")]
    UnsupportedPlatform,
    #[error("The plugin architecture is not supported")]
    UnsupportedArchitecture,
    #[error("Invalid plugin executable name")]
    InvalidExecutable,
    #[error("Invalid plugin executable digest")]
    InvalidDigest,
    #[error("Invalid tool request identifier")]
    InvalidRequestId,
    #[error("Invalid tool connection endpoint")]
    InvalidEndpoint,
    #[error("Invalid tool connection username")]
    InvalidUsername,
    #[error("Invalid tool display name")]
    InvalidDisplayName,
    #[error("Invalid temporary tool credential")]
    InvalidCredential,
    #[error("Invalid tool request lifetime")]
    InvalidLifetime,
    #[error("The tool request expired")]
    Expired,
    #[error("Invalid tool wire message")]
    InvalidMessage,
    #[error("The tool wire message is too large")]
    MessageTooLarge,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(tool_id: ToolId) -> PluginManifest {
        PluginManifest {
            format_version: PLUGIN_FORMAT_VERSION,
            tool_id,
            version: "1.2.3".into(),
            purpose: tool_id.protocol(),
            platform: "windows".into(),
            architecture: "x86_64".into(),
            app_version_range: ">=0.1.0, <0.2.0".into(),
            communication_version: TOOL_COMMUNICATION_VERSION,
            executable: tool_id.executable_name().into(),
            sha256: "ab".repeat(32),
        }
    }

    fn request() -> ExternalToolRequest {
        ExternalToolRequest::new(
            ToolId::Putty,
            "gw.example".into(),
            2222,
            "temporary-login".into(),
            "temporary-display".into(),
            Some(TemporaryCredential::password("mock-temporary-secret")),
            1_000_000,
        )
        .unwrap()
    }

    #[test]
    fn tool_ids_have_fixed_purposes_and_package_entry_names() {
        for tool in ToolId::ALL {
            assert_eq!(ToolId::parse(tool.as_str()), Some(tool));
            assert_eq!(
                serde_json::from_str::<ToolId>(&serde_json::to_string(&tool).unwrap()).unwrap(),
                tool
            );
            assert_eq!(
                tool.executable_name(),
                format!("pipit-{}.exe", tool.as_str())
            );
            assert!(manifest(tool).validate().is_ok());
        }
        assert!(ToolId::parse("putty.exe").is_none());
        assert!(serde_json::from_str::<ToolId>("\"Putty\"").is_err());
        assert_eq!(ToolId::Xshell.protocol(), ToolProtocol::Ssh);
        assert_eq!(ToolId::Xftp.protocol(), ToolProtocol::Sftp);
    }

    #[test]
    fn manifest_checks_semver_ranges_and_full_environment() {
        let manifest = manifest(ToolId::Winscp);
        assert!(
            manifest
                .validate_for("windows", "x86_64", "0.1.9", 1)
                .is_ok()
        );
        assert!(!manifest.is_compatible("0.2.0"));
        assert!(!manifest.is_compatible("0.1.9-beta.1"));
        assert!(!manifest.is_compatible("not-a-version"));
        assert_eq!(
            manifest.validate_for("macos", "x86_64", "0.1.0", 1),
            Err(ExternalToolValidationError::UnsupportedPlatform)
        );
        assert_eq!(
            manifest.validate_for("windows", "aarch64", "0.1.0", 1),
            Err(ExternalToolValidationError::UnsupportedArchitecture)
        );
        assert_eq!(
            manifest.validate_for("windows", "x86_64", "0.1.0", 2),
            Err(ExternalToolValidationError::UnsupportedCommunicationVersion)
        );
    }

    #[test]
    fn manifest_rejects_cross_tool_names_unsafe_paths_and_invalid_fields() {
        let original = manifest(ToolId::Xshell);
        for executable in [
            "../pipit-xshell.exe",
            "C:\\pipit-xshell.exe",
            "pipit-putty.exe",
            "pipit-xshell.exe:extra",
        ] {
            let mut changed = original.clone();
            changed.executable = executable.into();
            assert_eq!(
                changed.validate(),
                Err(ExternalToolValidationError::InvalidExecutable)
            );
        }
        let mut changed = original.clone();
        changed.purpose = ToolProtocol::Sftp;
        assert_eq!(
            changed.validate(),
            Err(ExternalToolValidationError::ProtocolMismatch)
        );
        changed = original.clone();
        changed.sha256 = "gg".repeat(32);
        assert_eq!(
            changed.validate(),
            Err(ExternalToolValidationError::InvalidDigest)
        );
        changed = original.clone();
        changed.format_version += 1;
        assert_eq!(
            changed.validate(),
            Err(ExternalToolValidationError::UnsupportedFormat)
        );
        changed = original.clone();
        changed.version = " 1.2.3".into();
        assert_eq!(
            changed.validate(),
            Err(ExternalToolValidationError::InvalidVersion)
        );
        let mut json = serde_json::to_value(original).unwrap();
        json["install_script"] = "run.cmd".into();
        assert!(serde_json::from_value::<PluginManifest>(json).is_err());
    }

    #[test]
    fn manifest_preserves_cross_platform_contract_without_windows_paths() {
        let mut manifest = manifest(ToolId::Xftp);
        manifest.platform = "macos".into();
        manifest.architecture = "aarch64".into();
        manifest.executable = ToolId::Xftp.unix_executable_name().into();
        assert!(
            manifest
                .validate_for("macos", "aarch64", "0.1.0", 1)
                .is_ok()
        );
    }

    #[test]
    fn request_debug_redacts_all_temporary_connection_data() {
        let request = request();
        let debug = format!("{request:?}");
        for sensitive in [
            "gw.example",
            "temporary-login",
            "temporary-display",
            "mock-temporary-secret",
        ] {
            assert!(!debug.contains(sensitive));
        }
        assert!(!format!("{:?}", request.credential).contains("mock-temporary-secret"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn request_checks_field_limits_and_normalized_endpoints() {
        let original = request();
        for hostname in [
            "",
            "-option",
            "host/path",
            "host%25",
            "[2001:db8::7]",
            "host:22",
            "host\n",
        ] {
            let mut changed = original.clone();
            changed.hostname = hostname.into();
            assert_eq!(
                changed.validate(original.created_at_ms),
                Err(ExternalToolValidationError::InvalidEndpoint)
            );
        }
        let mut changed = original.clone();
        changed.hostname = "2001:db8::7".into();
        assert!(changed.validate(original.created_at_ms).is_ok());
        changed.port = 0;
        assert_eq!(
            changed.validate(original.created_at_ms),
            Err(ExternalToolValidationError::InvalidEndpoint)
        );
        changed = original.clone();
        changed.username = "u".repeat(257);
        assert_eq!(
            changed.validate(original.created_at_ms),
            Err(ExternalToolValidationError::InvalidUsername)
        );
        changed = original.clone();
        changed.display_name = "label\nsecret".into();
        assert_eq!(
            changed.validate(original.created_at_ms),
            Err(ExternalToolValidationError::InvalidDisplayName)
        );
        changed = original;
        changed.credential = Some(TemporaryCredential::password(
            "x".repeat(MAX_TEMPORARY_CREDENTIAL_BYTES + 1),
        ));
        assert_eq!(
            changed.validate(changed.created_at_ms),
            Err(ExternalToolValidationError::InvalidCredential)
        );
    }

    #[test]
    fn request_has_a_bounded_lifetime_and_rejects_future_or_expired_messages() {
        let original = request();
        assert!(original.validate(original.expires_at_ms - 1).is_ok());
        assert_eq!(
            original.validate(original.expires_at_ms),
            Err(ExternalToolValidationError::Expired)
        );
        assert_eq!(
            original.validate(original.created_at_ms - 1),
            Err(ExternalToolValidationError::InvalidLifetime)
        );
        let mut changed = original.clone();
        changed.expires_at_ms += 1;
        assert_eq!(
            changed.validate(changed.created_at_ms),
            Err(ExternalToolValidationError::InvalidLifetime)
        );
        changed.expires_at_ms = changed.created_at_ms;
        assert_eq!(
            changed.validate(changed.created_at_ms),
            Err(ExternalToolValidationError::InvalidLifetime)
        );
        changed = original;
        changed.request_id = Uuid::nil();
        assert_eq!(
            changed.validate(changed.created_at_ms),
            Err(ExternalToolValidationError::InvalidRequestId)
        );
    }

    #[test]
    fn explicit_wire_encoding_roundtrips_secrets_only_for_the_pipe() {
        let request = request();
        let bytes = request.encode_wire().unwrap();
        let decoded = ExternalToolRequest::decode_wire(&bytes, request.created_at_ms + 1).unwrap();
        assert_eq!(decoded, request);
        assert_eq!(
            decoded.credential.unwrap().expose(),
            "mock-temporary-secret"
        );
        assert_eq!(
            ExternalToolRequest::decode_wire(&bytes, request.expires_at_ms),
            Err(ExternalToolValidationError::Expired)
        );
    }

    #[test]
    fn wire_decoder_rejects_unknown_duplicate_and_oversized_messages() {
        let request = request();
        let bytes = request.encode_wire().unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        json["command"] = "hidden-command".into();
        assert_eq!(
            ExternalToolRequest::decode_wire(
                &serde_json::to_vec(&json).unwrap(),
                request.created_at_ms
            ),
            Err(ExternalToolValidationError::InvalidMessage)
        );
        let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        json["credential"]["kind"] = "private_key".into();
        assert_eq!(
            ExternalToolRequest::decode_wire(
                &serde_json::to_vec(&json).unwrap(),
                request.created_at_ms
            ),
            Err(ExternalToolValidationError::InvalidMessage)
        );
        let duplicate =
            String::from_utf8(bytes.to_vec())
                .unwrap()
                .replacen('{', "{\"port\":22,", 1);
        assert_eq!(
            ExternalToolRequest::decode_wire(duplicate.as_bytes(), request.created_at_ms),
            Err(ExternalToolValidationError::InvalidMessage)
        );
        assert_eq!(
            ExternalToolRequest::decode_wire(
                &vec![b' '; MAX_REQUEST_BYTES + 1],
                request.created_at_ms
            ),
            Err(ExternalToolValidationError::MessageTooLarge)
        );
    }

    #[test]
    fn credentials_can_be_released_and_explicitly_zeroized() {
        let mut credential = TemporaryCredential::password("mock-temporary-secret");
        credential.zeroize();
        assert!(credential.expose().is_empty());
        let mut request = request();
        request.clear_credential();
        assert!(request.credential.is_none());
    }

    #[test]
    fn result_codes_are_fixed_safe_reasons_with_nonzero_failures() {
        let request_id = Uuid::new_v4();
        for code in [
            ToolResultCode::Completed,
            ToolResultCode::Cancelled,
            ToolResultCode::Rejected,
            ToolResultCode::AuthenticationFailed,
            ToolResultCode::WorkspaceExited,
        ] {
            let result = ToolResult::new(request_id, code);
            result.validate().unwrap();
            assert_eq!(code.exit_code() == 0, code == ToolResultCode::Completed);
            assert_eq!(
                serde_json::from_str::<ToolResult>(&serde_json::to_string(&result).unwrap())
                    .unwrap(),
                result
            );
        }
        assert_eq!(
            ToolResult::new(Uuid::nil(), ToolResultCode::Completed).validate(),
            Err(ExternalToolValidationError::InvalidRequestId)
        );
    }
}
