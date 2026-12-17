use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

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
