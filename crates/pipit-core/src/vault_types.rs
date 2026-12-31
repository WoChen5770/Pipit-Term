use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

/// Current UTC Unix timestamp in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Secret string wrapper backed by `Zeroizing<String>` that redacts itself in `Debug` output
/// and wipes its heap memory on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretText(Zeroizing<String>);

impl SecretText {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Default for SecretText {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl Zeroize for SecretText {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Serialize for SecretText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for SecretText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::new(s))
    }
}

/// Record category stored in `pipit-vault` (also used as AEAD associated data and sync key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VaultRecordKind {
    Group,
    Host,
    Credential,
    KnownHost,
    Tunnel,
    Snippet,
    SnippetFolder,
    Note,
    NoteFolder,
}

impl VaultRecordKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Host => "host",
            Self::Credential => "credential",
            Self::KnownHost => "known_host",
            Self::Tunnel => "tunnel",
            Self::Snippet => "snippet",
            Self::SnippetFolder => "snippet_folder",
            Self::Note => "note",
            Self::NoteFolder => "note_folder",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "group" => Some(Self::Group),
            "host" => Some(Self::Host),
            "credential" => Some(Self::Credential),
            "known_host" => Some(Self::KnownHost),
            "tunnel" => Some(Self::Tunnel),
            "snippet" => Some(Self::Snippet),
            "snippet_folder" => Some(Self::SnippetFolder),
            "note" => Some(Self::Note),
            "note_folder" => Some(Self::NoteFolder),
            _ => None,
        }
    }
}

/// Sync-ready metadata carried by every mutable Vault entity (engineered for Wave 3 WebDAV merge).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRecordMeta {
    pub id: Uuid,
    pub revision: u64,
    pub updated_at_ms: i64,
    pub device_id: Uuid,
    pub deleted_at_ms: Option<i64>,
}

impl VaultRecordMeta {
    pub fn new(device_id: Uuid) -> Self {
        Self {
            id: Uuid::new_v4(),
            revision: 1,
            updated_at_ms: now_ms(),
            device_id,
            deleted_at_ms: None,
        }
    }

    pub fn bump(&mut self, device_id: Uuid) {
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = now_ms();
        self.device_id = device_id;
    }

    pub fn mark_deleted(&mut self, device_id: Uuid) {
        self.bump(device_id);
        self.deleted_at_ms = Some(self.updated_at_ms);
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted_at_ms.is_some()
    }
}

/// Collapsible folder/group in the Motty Host tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostGroup {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub parent_id: Option<Uuid>,
    pub sort_order: i32,
}

/// SSH authentication configuration for a Host or reusable Credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMethod {
    /// Authenticate with a stored password.
    Password { password: SecretText },
    /// Authenticate with an inline PEM/OpenSSH private key stored in the Vault.
    PrivateKey {
        private_key_pem: SecretText,
        passphrase: Option<SecretText>,
    },
    /// Authenticate with a local private key file on disk (optional Vault passphrase).
    PrivateKeyFile {
        path: String,
        passphrase: Option<SecretText>,
    },
    /// Authenticate via local SSH Agent (`SSH_AUTH_SOCK`).
    Agent,
    /// Reference a reusable `CredentialRecord` by UUID.
    CredentialRef { credential_id: Uuid },
    /// Prompt interactively on connect.
    Prompt,
}

impl Zeroize for AuthMethod {
    fn zeroize(&mut self) {
        match self {
            Self::Password { password } => password.zeroize(),
            Self::PrivateKey {
                private_key_pem,
                passphrase,
            } => {
                private_key_pem.zeroize();
                if let Some(p) = passphrase {
                    p.zeroize();
                }
            }
            Self::PrivateKeyFile { passphrase, .. } => {
                if let Some(p) = passphrase {
                    p.zeroize();
                }
            }
            Self::Agent | Self::CredentialRef { .. } | Self::Prompt => {}
        }
    }
}

/// Preferred remote file transfer protocol for an SSH host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SshFileTransferProtocol {
    Sftp,
    Scp,
}

impl SshFileTransferProtocol {
    pub const ALL: [Self; 2] = [Self::Sftp, Self::Scp];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::Scp => "SCP",
        }
    }
}

/// SSH2 connection parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshHostConfig {
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
    /// Explicit per-host opt-in for older SSH algorithms without weakening global defaults.
    #[serde(default)]
    pub legacy_algorithms: bool,
    #[serde(default)]
    pub algorithms: SshAlgorithms,
    /// Optional HTTP CONNECT / SOCKS5 proxy for dialing this host.
    #[serde(default)]
    pub proxy: Option<crate::wave3_types::SshProxyConfig>,
    /// Optional multi-hop ProxyJump chain (ordered from outermost bastion to inner bastion).
    #[serde(default)]
    pub proxy_jump: Vec<crate::wave3_types::ProxyJumpSpec>,
    /// Optional Vault-stored TOTP secret for 2FA keyboard-interactive authentication.
    #[serde(default)]
    pub totp: Option<crate::wave3_types::TotpConfig>,
    /// Per-host opt-in SSH Agent Forwarding (disabled by default for security).
    #[serde(default)]
    pub forward_agent: bool,
    #[serde(default)]
    pub forward_x11: bool,
    /// SSH keepalive probe interval in seconds (default 30s).
    #[serde(default = "default_keepalive_secs")]
    pub keepalive_secs: u64,
    /// Automatically reconnect with exponential backoff on unexpected disconnect.
    #[serde(default)]
    pub auto_reconnect: bool,
    /// Remembered or explicitly chosen file transfer protocol (`None` probes SFTP then SCP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_transfer_protocol: Option<SshFileTransferProtocol>,
}

fn default_keepalive_secs() -> u64 {
    30
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshAlgorithms {
    pub kex: Vec<String>,
    pub cipher: Vec<String>,
    pub mac: Vec<String>,
    pub host_key: Vec<String>,
}

impl SshHostConfig {
    pub fn new(hostname: impl Into<String>, port: u16, username: impl Into<String>) -> Self {
        Self {
            hostname: hostname.into(),
            port,
            username: username.into(),
            auth: AuthMethod::Agent,
            legacy_algorithms: false,
            algorithms: SshAlgorithms::default(),
            proxy: None,
            proxy_jump: Vec::new(),
            totp: None,
            forward_agent: false,
            forward_x11: false,
            keepalive_secs: 30,
            auto_reconnect: false,
            file_transfer_protocol: None,
        }
    }
}

impl Zeroize for SshHostConfig {
    fn zeroize(&mut self) {
        self.auth.zeroize();
        if let Some(p) = self.proxy.as_mut() {
            p.zeroize();
        }
        if let Some(t) = self.totp.as_mut() {
            t.zeroize();
        }
    }
}

/// Protocol-specific configuration for a saved Host across all v1.0 remote protocols.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtocolConfig {
    Ssh(SshHostConfig),
    Adb(crate::AdbConfig),
    Serial(crate::wave5_types::SerialConfig),
    Telnet(crate::wave5_types::TelnetConfig),
    Mosh(crate::wave5_types::MoshConfig),
    Rdp(crate::wave5_types::RdpConfig),
    Vnc(crate::wave5_types::VncConfig),
}

impl ProtocolConfig {
    pub fn protocol_label(&self) -> &'static str {
        match self {
            Self::Ssh(_) => "SSH",
            Self::Adb(_) => "ADB",
            Self::Serial(_) => "Serial",
            Self::Telnet(_) => "Telnet",
            Self::Mosh(_) => "Mosh",
            Self::Rdp(_) => "RDP",
            Self::Vnc(_) => "VNC",
        }
    }

    pub fn is_desktop(&self) -> bool {
        matches!(self, Self::Rdp(_) | Self::Vnc(_))
    }
}

impl Zeroize for ProtocolConfig {
    fn zeroize(&mut self) {
        match self {
            Self::Ssh(cfg) => cfg.zeroize(),
            Self::Mosh(cfg) => cfg.zeroize(),
            Self::Rdp(cfg) => cfg.zeroize(),
            Self::Vnc(cfg) => cfg.zeroize(),
            Self::Serial(_) | Self::Telnet(_) | Self::Adb(_) => {}
        }
    }
}

/// Saved remote Host entry in the Vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostProfile {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub group_id: Option<Uuid>,
    pub tags: Vec<String>,
    pub protocol: ProtocolConfig,
    pub notes: Option<String>,
    #[serde(default)]
    pub appearance: HostAppearance,
}

/// Host highlight color preference for host lists, cards, and session tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HostColor {
    /// No color highlight (default).
    #[default]
    None,
    /// Follow the active theme accent color.
    Theme,
    /// Fixed custom RGB color.
    Custom(crate::RgbColor),
}

impl HostColor {
    pub const fn is_none(self) -> bool {
        matches!(self, Self::None)
    }

    pub const fn is_theme(self) -> bool {
        matches!(self, Self::Theme)
    }

    pub const fn custom_rgb(self) -> Option<crate::RgbColor> {
        match self {
            Self::Custom(rgb) => Some(rgb),
            Self::None | Self::Theme => None,
        }
    }
}

impl Serialize for HostColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::None => serializer.serialize_none(),
            Self::Theme => serializer.serialize_str("theme"),
            Self::Custom(rgb) => rgb.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for HostColor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Keyword(String),
            Rgb(crate::RgbColor),
        }

        match Option::<Repr>::deserialize(deserializer)? {
            None => Ok(Self::None),
            Some(Repr::Keyword(keyword)) if keyword.eq_ignore_ascii_case("theme") => {
                Ok(Self::Theme)
            }
            Some(Repr::Keyword(keyword)) if keyword.eq_ignore_ascii_case("none") => Ok(Self::None),
            Some(Repr::Keyword(other)) => Err(serde::de::Error::custom(format!(
                "unsupported host color keyword: {other}"
            ))),
            Some(Repr::Rgb(rgb)) => Ok(Self::Custom(rgb)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostAppearance {
    pub color: HostColor,
    pub icon: Option<HostOs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostOs {
    Server,
    Linux,
    Ubuntu,
    Debian,
    Alpine,
    CentOs,
    MacOs,
    Windows,
    Fedora,
    Arch,
    Rocky,
    Alma,
    OpenSuse,
    FnOs,
    Synology,
    TrueNas,
    Unraid,
    OpenMediaVault,
    OpenWrt,
    ImmortalWrt,
    Proxmox,
    FreeBsd,
}

impl HostOs {
    pub const ALL: [Self; 22] = [
        Self::Server,
        Self::Windows,
        Self::MacOs,
        Self::Linux,
        Self::Ubuntu,
        Self::Debian,
        Self::Alpine,
        Self::CentOs,
        Self::Fedora,
        Self::Arch,
        Self::Rocky,
        Self::Alma,
        Self::OpenSuse,
        Self::FnOs,
        Self::Synology,
        Self::TrueNas,
        Self::Unraid,
        Self::OpenMediaVault,
        Self::OpenWrt,
        Self::ImmortalWrt,
        Self::Proxmox,
        Self::FreeBsd,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Server => "Server",
            Self::Linux => "Linux",
            Self::Ubuntu => "Ubuntu",
            Self::Debian => "Debian",
            Self::Alpine => "Alpine",
            Self::CentOs => "CentOS",
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
            Self::Fedora => "Fedora",
            Self::Arch => "Arch Linux",
            Self::Rocky => "Rocky Linux",
            Self::Alma => "AlmaLinux",
            Self::OpenSuse => "openSUSE",
            Self::FnOs => "fnOS",
            Self::Synology => "Synology DSM",
            Self::TrueNas => "TrueNAS",
            Self::Unraid => "Unraid",
            Self::OpenMediaVault => "OpenMediaVault",
            Self::OpenWrt => "OpenWrt",
            Self::ImmortalWrt => "ImmortalWrt",
            Self::Proxmox => "Proxmox VE",
            Self::FreeBsd => "FreeBSD",
        }
    }

    pub fn from_ssh_probe(stdout: &str) -> Option<Self> {
        let field = |key: &str| {
            stdout.lines().find_map(|line| {
                line.trim()
                    .strip_prefix(key)
                    .map(|value| value.trim().trim_matches(['\'', '"']).to_ascii_lowercase())
            })
        };
        if let Some(product) = field("PIPIT_SYSTEM=")
            && let Some(system) = Self::from_system_id(&product)
        {
            return Some(system);
        }
        if let Some(system) = field("ID=").and_then(|id| Self::from_system_id(&id)) {
            return Some(system);
        }
        let system = field("PIPIT_KERNEL=").or_else(|| {
            stdout
                .lines()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .find(|line| {
                    matches!(line.as_str(), "linux" | "darwin" | "freebsd")
                        || line.starts_with("mingw")
                        || line.starts_with("cygwin")
                        || line.starts_with("microsoft windows")
                })
        })?;
        match system.as_str() {
            "linux" => Some(Self::Linux),
            "darwin" => Some(Self::MacOs),
            "freebsd" => Some(Self::FreeBsd),
            system
                if system.starts_with("mingw")
                    || system.starts_with("cygwin")
                    || system.starts_with("microsoft windows") =>
            {
                Some(Self::Windows)
            }
            _ => None,
        }
    }

    fn from_system_id(id: &str) -> Option<Self> {
        Some(match id {
            "ubuntu" => Self::Ubuntu,
            "debian" => Self::Debian,
            "alpine" => Self::Alpine,
            "centos" => Self::CentOs,
            "fedora" => Self::Fedora,
            "arch" | "archlinux" => Self::Arch,
            "rocky" => Self::Rocky,
            "almalinux" => Self::Alma,
            "opensuse" | "opensuse-leap" | "opensuse-tumbleweed" => Self::OpenSuse,
            "fnos" | "fn" => Self::FnOs,
            "synology" | "dsm" => Self::Synology,
            "truenas" | "truenas-scale" | "freenas" => Self::TrueNas,
            "unraid" => Self::Unraid,
            "openmediavault" => Self::OpenMediaVault,
            "openwrt" => Self::OpenWrt,
            "immortalwrt" => Self::ImmortalWrt,
            "proxmox" | "pve" => Self::Proxmox,
            "freebsd" => Self::FreeBsd,
            _ => return None,
        })
    }
}

impl HostProfile {
    pub fn connection_identity(&self) -> String {
        match &self.protocol {
            ProtocolConfig::Adb(config) => config.target.identity(),
            _ => self.connection_address(),
        }
    }
    pub fn connection_address(&self) -> String {
        use crate::connection_address;

        match &self.protocol {
            ProtocolConfig::Ssh(c) => connection_address(&c.username, &c.hostname, c.port),
            ProtocolConfig::Adb(config) => config.target.address(),
            ProtocolConfig::Mosh(c) => {
                connection_address(&c.ssh.username, &c.ssh.hostname, c.ssh.port)
            }
            ProtocolConfig::Serial(c) => format!("{} @ {} bps", c.port_name, c.baud_rate),
            ProtocolConfig::Telnet(c) => connection_address("", &c.hostname, c.port),
            ProtocolConfig::Rdp(c) => connection_address(&c.username, &c.hostname, c.port),
            ProtocolConfig::Vnc(c) => connection_address("", &c.hostname, c.port),
        }
    }

    pub fn ssh_config(&self) -> &SshHostConfig {
        match &self.protocol {
            ProtocolConfig::Ssh(cfg) => cfg,
            ProtocolConfig::Mosh(cfg) => &cfg.ssh,
            _ => panic!("ssh_config() called on non-SSH HostProfile"),
        }
    }

    pub fn try_ssh_config(&self) -> Option<&SshHostConfig> {
        match &self.protocol {
            ProtocolConfig::Ssh(cfg) => Some(cfg),
            ProtocolConfig::Mosh(cfg) => Some(&cfg.ssh),
            _ => None,
        }
    }

    pub fn try_ssh_config_mut(&mut self) -> Option<&mut SshHostConfig> {
        match &mut self.protocol {
            ProtocolConfig::Ssh(cfg) => Some(cfg),
            ProtocolConfig::Mosh(cfg) => Some(&mut cfg.ssh),
            _ => None,
        }
    }

    pub fn subtitle(&self) -> String {
        match &self.protocol {
            ProtocolConfig::Ssh(c) => format!("{}@{}", c.username, c.hostname),
            ProtocolConfig::Adb(config) => format!(
                "ADB {} {}",
                config.target.mode_label(),
                config.target.address()
            ),
            ProtocolConfig::Mosh(c) => format!("MOSH {}@{}", c.ssh.username, c.ssh.hostname),
            ProtocolConfig::Serial(c) => format!("{} @ {}bps", c.port_name, c.baud_rate),
            ProtocolConfig::Telnet(c) => format!("TELNET {}:{}", c.hostname, c.port),
            ProtocolConfig::Rdp(c) => format!("RDP {}@{}", c.username, c.hostname),
            ProtocolConfig::Vnc(c) => format!("VNC {}:{}", c.hostname, c.port),
        }
    }
}

impl Zeroize for HostProfile {
    fn zeroize(&mut self) {
        self.protocol.zeroize();
    }
}

/// Reusable credential entry (password or SSH private key) shareable across multiple hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub username: Option<String>,
    pub auth: AuthMethod,
}

impl Zeroize for CredentialRecord {
    fn zeroize(&mut self) {
        self.auth.zeroize();
    }
}

/// Stored SSH server host key record for strict pre-authentication verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownHostRecord {
    pub meta: VaultRecordMeta,
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub public_key_base64: String,
    pub fingerprint_sha256: String,
}

// ---------------------------------------------------------------------------
// Interactive SSH Handshake & Vault Lifecycle Contracts
// ---------------------------------------------------------------------------

/// Challenge emitted by `SshTransport` during key exchange BEFORE any credentials are sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyChallenge {
    /// First time connecting to `(host, port)` — Trust On First Use (TOFU).
    Unknown {
        host: String,
        port: u16,
        key_type: String,
        fingerprint_sha256: String,
        public_key_base64: String,
    },
    /// Server key does not match the recorded key — potential MITM warning.
    Mismatch {
        host: String,
        port: u16,
        key_type: String,
        expected_vault_pin: bool,
        expected_fingerprint: String,
        received_fingerprint: String,
        public_key_base64: String,
    },
}

/// User decision in response to a `HostKeyChallenge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    /// Trust this key and persist/update it in `known_hosts`.
    TrustAndSave,
    /// Trust for this connection only without persisting.
    TrustOnce,
    /// Abort the SSH connection immediately before authentication.
    Reject,
}

/// Kind of interactive credential requested during SSH authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPromptKind {
    Password,
    KeyPassphrase,
    KeyboardInteractive,
}

/// Interactive credential prompt emitted when a password or private key passphrase is needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPromptRequest {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub kind: AuthPromptKind,
    pub message: Option<String>,
}

/// Response returned by UI for an `AuthPromptRequest`.
#[derive(Debug, Clone)]
pub struct AuthPromptResponse {
    pub secret: SecretText,
    pub save_to_vault: bool,
}

/// Current Vault lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultStatus {
    Uninitialized,
    Locked,
    Unlocked,
}

/// Broadcast events emitted by `VaultService` for UI subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultEvent {
    Unlocked,
    Locked,
    RecordsChanged,
    PasswordChanged,
}

#[cfg(test)]
mod tests {
    use super::{SshFileTransferProtocol, SshHostConfig};

    #[test]
    fn ssh_host_config_file_transfer_protocol_round_trips_and_defaults_to_none() {
        let mut config = SshHostConfig::new("example.invalid", 22, "ops");
        assert_eq!(config.file_transfer_protocol, None);

        let serialized_default = serde_json::to_value(&config).unwrap();
        assert!(
            serialized_default.get("file_transfer_protocol").is_none(),
            "unset file_transfer_protocol should be omitted for backward compatibility"
        );
        let decoded_legacy: SshHostConfig = serde_json::from_value(serialized_default).unwrap();
        assert_eq!(decoded_legacy.file_transfer_protocol, None);

        for (protocol, expected_wire, expected_label) in [
            (SshFileTransferProtocol::Sftp, "sftp", "SFTP"),
            (SshFileTransferProtocol::Scp, "scp", "SCP"),
        ] {
            assert_eq!(protocol.label(), expected_label);
            config.file_transfer_protocol = Some(protocol);
            let value = serde_json::to_value(&config).unwrap();
            assert_eq!(value["file_transfer_protocol"], expected_wire);
            let decoded: SshHostConfig = serde_json::from_value(value).unwrap();
            assert_eq!(decoded.file_transfer_protocol, Some(protocol));
        }
    }
}
