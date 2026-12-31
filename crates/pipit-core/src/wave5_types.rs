use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::settings::RdpDefaultsSettings;
use crate::vault_types::{SecretText, SshHostConfig};

/// Serial port parity setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SerialParity {
    #[default]
    None,
    Odd,
    Even,
}

/// Serial port flow control setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SerialFlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

/// Serial console connection parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialConfig {
    pub port_name: String,
    pub baud_rate: u32,
    pub data_bits: u8,
    pub parity: SerialParity,
    pub stop_bits: u8,
    pub flow_control: SerialFlowControl,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port_name: String::new(),
            baud_rate: 115_200,
            data_bits: 8,
            parity: SerialParity::None,
            stop_bits: 1,
            flow_control: SerialFlowControl::None,
        }
    }
}

/// Telnet (RFC 854) connection parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelnetConfig {
    pub hostname: String,
    pub port: u16,
    pub terminal_type: String,
}

impl TelnetConfig {
    pub fn new(hostname: impl Into<String>, port: u16) -> Self {
        Self {
            hostname: hostname.into(),
            port,
            terminal_type: "xterm-256color".to_string(),
        }
    }
}

/// Mosh local echo prediction policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MoshPredictionPolicy {
    Always,
    #[default]
    Adaptive,
    Never,
    Experimental,
}

/// Mosh (UDP SSP/OCB3 with SSH bootstrap) connection parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoshConfig {
    pub ssh: SshHostConfig,
    pub server_binary: String,
    pub prediction_policy: MoshPredictionPolicy,
    pub enable_auxiliary_ssh: bool,
}

impl Zeroize for MoshConfig {
    fn zeroize(&mut self) {
        self.ssh.zeroize();
    }
}

/// Remote Desktop (RDP/VNC) viewport scaling behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DesktopScalingMode {
    #[default]
    FitToPane,
    Actual1to1,
    DynamicResize,
}

impl DesktopScalingMode {
    pub fn cycle_next(self) -> Self {
        match self {
            Self::FitToPane => Self::Actual1to1,
            Self::Actual1to1 => Self::DynamicResize,
            Self::DynamicResize => Self::FitToPane,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FitToPane => "Fit",
            Self::Actual1to1 => "1:1",
            Self::DynamicResize => "Dynamic",
        }
    }
}

/// RDP clipboard synchronization policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RdpClipboardMode {
    /// Disable clipboard synchronization completely (omits CLIPRDR channel on connect).
    Disabled,
    /// Allow local clipboard copies to be pasted into the remote desktop only.
    LocalToRemoteOnly,
    /// Allow bidirectional clipboard synchronization between local OS and remote desktop.
    #[default]
    Bidirectional,
}

impl RdpClipboardMode {
    pub const ALL: [Self; 3] = [Self::Disabled, Self::LocalToRemoteOnly, Self::Bidirectional];

    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::LocalToRemoteOnly => "Local → Remote",
            Self::Bidirectional => "Bidirectional",
        }
    }

    pub fn allows_local_to_remote(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub fn allows_remote_to_local(self) -> bool {
        matches!(self, Self::Bidirectional)
    }
}

/// RDP clipboard file/folder copy-paste (`FileGroupDescriptorW` / `FileContents`) policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RdpClipboardFileMode {
    /// Disable clipboard-based file and folder transfers.
    #[default]
    Disabled,
    /// Allow local files/folders to be pasted into the remote desktop only.
    LocalToRemoteOnly,
    /// Allow bidirectional clipboard file/folder copy and paste.
    Bidirectional,
}

impl RdpClipboardFileMode {
    pub const ALL: [Self; 3] = [Self::Disabled, Self::LocalToRemoteOnly, Self::Bidirectional];

    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::LocalToRemoteOnly => "Local → Remote",
            Self::Bidirectional => "Bidirectional",
        }
    }

    /// Enforce direction monotonicity against the effective overall clipboard mode.
    pub fn clamped_for_mode(self, mode: RdpClipboardMode) -> Self {
        match (mode, self) {
            (RdpClipboardMode::Disabled, _) => Self::Disabled,
            (RdpClipboardMode::LocalToRemoteOnly, Self::Bidirectional) => Self::LocalToRemoteOnly,
            (_, other) => other,
        }
    }

    pub fn allows_local_to_remote(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub fn allows_remote_to_local(self) -> bool {
        matches!(self, Self::Bidirectional)
    }
}

/// Effective RDP clipboard policy and clamped safety limits resolved from host overrides and
/// global `RdpDefaultsSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRdpClipboardPolicy {
    pub clipboard_mode: RdpClipboardMode,
    pub clipboard_file_transfer: RdpClipboardFileMode,
    pub map_cmd_clipboard_shortcuts: bool,
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
    pub max_file_count: usize,
    pub max_file_total_bytes: u64,
    pub max_type_clipboard_chars: usize,
}

impl ResolvedRdpClipboardPolicy {
    /// Return a copy with updated runtime clipboard and file transfer modes, enforcing
    /// direction monotonicity while keeping the configured safety limits intact.
    pub fn with_modes(
        self,
        clipboard_mode: RdpClipboardMode,
        clipboard_file_transfer: RdpClipboardFileMode,
    ) -> Self {
        Self {
            clipboard_mode,
            clipboard_file_transfer: clipboard_file_transfer.clamped_for_mode(clipboard_mode),
            ..self
        }
    }
}

impl Default for ResolvedRdpClipboardPolicy {
    fn default() -> Self {
        let defaults = RdpDefaultsSettings::default();
        let clipboard_mode = defaults.default_clipboard_mode;
        let clipboard_file_transfer = defaults
            .default_clipboard_file_transfer
            .clamped_for_mode(clipboard_mode);
        Self {
            clipboard_mode,
            clipboard_file_transfer,
            map_cmd_clipboard_shortcuts: defaults.default_map_cmd_clipboard_shortcuts,
            max_text_bytes: defaults.max_text_bytes(),
            max_image_bytes: defaults.max_image_bytes(),
            max_file_count: defaults.clamped_max_file_count() as usize,
            max_file_total_bytes: defaults.max_file_total_bytes(),
            max_type_clipboard_chars: defaults.clamped_max_type_clipboard_chars() as usize,
        }
    }
}

/// Remote Desktop Protocol (RDP) connection parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpConfig {
    pub hostname: String,
    pub port: u16,
    pub domain: Option<String>,
    pub username: String,
    pub password: Option<SecretText>,
    pub enable_nla: bool,
    pub scaling_mode: DesktopScalingMode,
    pub via_ssh_jump: Option<Uuid>,
    /// Optional per-host override for clipboard synchronization (`None` follows global default).
    #[serde(default)]
    pub clipboard_mode: Option<RdpClipboardMode>,
    /// Optional per-host override for clipboard file transfer (`None` follows global default).
    #[serde(default)]
    pub clipboard_file_transfer: Option<RdpClipboardFileMode>,
    /// Optional per-host override for mapping macOS `Cmd+C/X/V` to remote `Ctrl+C/X/V`.
    #[serde(default)]
    pub map_cmd_clipboard_shortcuts: Option<bool>,
}

impl RdpConfig {
    /// Merge per-host overrides with global defaults and enforce direction monotonicity and
    /// clamped safety limits.
    pub fn resolve_clipboard_policy(
        &self,
        defaults: &RdpDefaultsSettings,
    ) -> ResolvedRdpClipboardPolicy {
        let clipboard_mode = self
            .clipboard_mode
            .unwrap_or(defaults.default_clipboard_mode);
        let raw_file_mode = self
            .clipboard_file_transfer
            .unwrap_or(defaults.default_clipboard_file_transfer);
        let clipboard_file_transfer = raw_file_mode.clamped_for_mode(clipboard_mode);
        let map_cmd_clipboard_shortcuts = self
            .map_cmd_clipboard_shortcuts
            .unwrap_or(defaults.default_map_cmd_clipboard_shortcuts);
        ResolvedRdpClipboardPolicy {
            clipboard_mode,
            clipboard_file_transfer,
            map_cmd_clipboard_shortcuts,
            max_text_bytes: defaults.max_text_bytes(),
            max_image_bytes: defaults.max_image_bytes(),
            max_file_count: defaults.clamped_max_file_count() as usize,
            max_file_total_bytes: defaults.max_file_total_bytes(),
            max_type_clipboard_chars: defaults.clamped_max_type_clipboard_chars() as usize,
        }
    }
}

impl Zeroize for RdpConfig {
    fn zeroize(&mut self) {
        if let Some(p) = self.password.as_mut() {
            p.zeroize();
        }
    }
}

/// VNC (RFB 3.8) connection parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VncConfig {
    pub hostname: String,
    pub port: u16,
    pub password: Option<SecretText>,
    pub scaling_mode: DesktopScalingMode,
    pub via_ssh_jump: Option<Uuid>,
}

impl Zeroize for VncConfig {
    fn zeroize(&mut self) {
        if let Some(p) = self.password.as_mut() {
            p.zeroize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostAppearance, HostProfile, PortableBundle, ProtocolConfig, VaultRecordMeta};

    #[test]
    fn legacy_rdp_config_deserializes_none_and_inherits_global_defaults() {
        let legacy_json = r#"{
            "hostname": "win.example.invalid",
            "port": 3389,
            "domain": "CORP",
            "username": "ops",
            "password": null,
            "enable_nla": true,
            "scaling_mode": "FitToPane",
            "via_ssh_jump": null
        }"#;
        let cfg: RdpConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(cfg.clipboard_mode, None);
        assert_eq!(cfg.clipboard_file_transfer, None);
        assert_eq!(cfg.map_cmd_clipboard_shortcuts, None);

        let factory = RdpDefaultsSettings::default();
        let resolved = cfg.resolve_clipboard_policy(&factory);
        assert_eq!(resolved.clipboard_mode, RdpClipboardMode::Bidirectional);
        assert_eq!(
            resolved.clipboard_file_transfer,
            RdpClipboardFileMode::Disabled
        );
        assert!(!resolved.map_cmd_clipboard_shortcuts);
        assert_eq!(resolved.max_text_bytes, 2 * 1024 * 1024);
        assert_eq!(resolved.max_image_bytes, 16 * 1024 * 1024);
        assert_eq!(resolved.max_file_count, 500);
        assert_eq!(resolved.max_file_total_bytes, 256 * 1024 * 1024);
        assert_eq!(resolved.max_type_clipboard_chars, 4096);

        let custom = RdpDefaultsSettings {
            default_clipboard_mode: RdpClipboardMode::LocalToRemoteOnly,
            default_clipboard_file_transfer: RdpClipboardFileMode::LocalToRemoteOnly,
            default_map_cmd_clipboard_shortcuts: true,
            max_text_kib: 4096,
            max_image_mib: 32,
            max_file_count: 1000,
            max_file_total_mib: 512,
            max_type_clipboard_chars: 8192,
        };
        let resolved_custom = cfg.resolve_clipboard_policy(&custom);
        assert_eq!(
            resolved_custom.clipboard_mode,
            RdpClipboardMode::LocalToRemoteOnly
        );
        assert_eq!(
            resolved_custom.clipboard_file_transfer,
            RdpClipboardFileMode::LocalToRemoteOnly
        );
        assert!(resolved_custom.map_cmd_clipboard_shortcuts);
        assert_eq!(resolved_custom.max_text_bytes, 4 * 1024 * 1024);
        assert_eq!(resolved_custom.max_image_bytes, 32 * 1024 * 1024);
        assert_eq!(resolved_custom.max_file_count, 1000);
        assert_eq!(resolved_custom.max_file_total_bytes, 512 * 1024 * 1024);
        assert_eq!(resolved_custom.max_type_clipboard_chars, 8192);
    }

    #[test]
    fn host_override_precedence_and_direction_monotonicity() {
        let global = RdpDefaultsSettings {
            default_clipboard_mode: RdpClipboardMode::Bidirectional,
            default_clipboard_file_transfer: RdpClipboardFileMode::Bidirectional,
            default_map_cmd_clipboard_shortcuts: false,
            ..RdpDefaultsSettings::default()
        };

        let mut cfg = RdpConfig {
            hostname: "prod.example.invalid".into(),
            port: 3389,
            domain: None,
            username: "admin".into(),
            password: None,
            enable_nla: true,
            scaling_mode: DesktopScalingMode::FitToPane,
            via_ssh_jump: None,
            clipboard_mode: Some(RdpClipboardMode::LocalToRemoteOnly),
            clipboard_file_transfer: None,
            map_cmd_clipboard_shortcuts: Some(true),
        };
        let resolved = cfg.resolve_clipboard_policy(&global);
        assert_eq!(resolved.clipboard_mode, RdpClipboardMode::LocalToRemoteOnly);
        assert_eq!(
            resolved.clipboard_file_transfer,
            RdpClipboardFileMode::LocalToRemoteOnly
        );
        assert!(resolved.map_cmd_clipboard_shortcuts);

        // Host disables clipboard while global allows bidirectional files -> file mode forced Disabled.
        cfg.clipboard_mode = Some(RdpClipboardMode::Disabled);
        cfg.clipboard_file_transfer = None;
        let disabled = cfg.resolve_clipboard_policy(&global);
        assert_eq!(disabled.clipboard_mode, RdpClipboardMode::Disabled);
        assert_eq!(
            disabled.clipboard_file_transfer,
            RdpClipboardFileMode::Disabled
        );

        // Host explicitly asks for Bidirectional files while clipboard is LocalToRemoteOnly -> clamped.
        cfg.clipboard_mode = Some(RdpClipboardMode::LocalToRemoteOnly);
        cfg.clipboard_file_transfer = Some(RdpClipboardFileMode::Bidirectional);
        let clamped = cfg.resolve_clipboard_policy(&global);
        assert_eq!(clamped.clipboard_mode, RdpClipboardMode::LocalToRemoteOnly);
        assert_eq!(
            clamped.clipboard_file_transfer,
            RdpClipboardFileMode::LocalToRemoteOnly
        );

        // Runtime downgrade via with_modes preserves limits and monotonicity.
        let downgraded = resolved.with_modes(
            RdpClipboardMode::Disabled,
            RdpClipboardFileMode::Bidirectional,
        );
        assert_eq!(downgraded.clipboard_mode, RdpClipboardMode::Disabled);
        assert_eq!(
            downgraded.clipboard_file_transfer,
            RdpClipboardFileMode::Disabled
        );
        assert_eq!(downgraded.max_text_bytes, resolved.max_text_bytes);
    }

    #[test]
    fn portable_bundle_preserves_rdp_clipboard_overrides_without_password() {
        let device = Uuid::new_v4();
        let make_host = |name: &str,
                         mode: Option<RdpClipboardMode>,
                         file_mode: Option<RdpClipboardFileMode>,
                         map_cmd: Option<bool>| {
            HostProfile {
                meta: VaultRecordMeta::new(device),
                name: name.into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Rdp(RdpConfig {
                    hostname: "rdp.example.invalid".into(),
                    port: 3389,
                    domain: None,
                    username: "ops".into(),
                    password: Some(SecretText::new("secret")),
                    enable_nla: true,
                    scaling_mode: DesktopScalingMode::FitToPane,
                    via_ssh_jump: None,
                    clipboard_mode: mode,
                    clipboard_file_transfer: file_mode,
                    map_cmd_clipboard_shortcuts: map_cmd,
                }),
                notes: None,
                appearance: HostAppearance::default(),
            }
        };

        let bundle = PortableBundle::new(
            Vec::new(),
            vec![
                make_host("inherit", None, None, None),
                make_host(
                    "override",
                    Some(RdpClipboardMode::LocalToRemoteOnly),
                    Some(RdpClipboardFileMode::LocalToRemoteOnly),
                    Some(true),
                ),
            ],
            Vec::new(),
        );
        let decoded = PortableBundle::decode(&serde_json::to_vec(&bundle).unwrap()).unwrap();
        assert_eq!(decoded, bundle);

        match &decoded.hosts[0].profile.protocol {
            ProtocolConfig::Rdp(rdp) => {
                assert!(rdp.password.is_none());
                assert_eq!(rdp.clipboard_mode, None);
                assert_eq!(rdp.clipboard_file_transfer, None);
                assert_eq!(rdp.map_cmd_clipboard_shortcuts, None);
            }
            _ => panic!("expected RDP protocol"),
        }
        match &decoded.hosts[1].profile.protocol {
            ProtocolConfig::Rdp(rdp) => {
                assert!(rdp.password.is_none());
                assert_eq!(
                    rdp.clipboard_mode,
                    Some(RdpClipboardMode::LocalToRemoteOnly)
                );
                assert_eq!(
                    rdp.clipboard_file_transfer,
                    Some(RdpClipboardFileMode::LocalToRemoteOnly)
                );
                assert_eq!(rdp.map_cmd_clipboard_shortcuts, Some(true));
            }
            _ => panic!("expected RDP protocol"),
        }
    }
}
