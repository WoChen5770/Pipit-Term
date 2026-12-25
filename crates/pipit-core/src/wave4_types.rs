use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::settings::RgbColor;
use crate::vault_types::VaultRecordMeta;

pub(crate) const LEGACY_NETWORK_ADDRESS_PATTERN: &str = r#"(?i:\bhttps?://[a-z0-9.-]+(?::[0-9]{1,5})?(?:[/?#][^\s<>"']*)?|\b(?:\d{1,3}\.){3}\d{1,3}\b|\b(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}\b|\b(?:[0-9a-f]{1,4}:){1,7}:(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,5})?\b|::(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6})?\b|\b(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}\b)"#;
pub(crate) const NETWORK_ADDRESS_PATTERN: &str = r#"(?i:(?:^|[^\w./\\-])(?P<highlight>https?://[a-z0-9.-]+(?::[0-9]{1,5})?(?:[/?#][^\s<>"']*)?|(?:\d{1,3}\.){3}\d{1,3}\b|(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}\b|(?:[0-9a-f]{1,4}:){1,7}:(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,5})?\b|::(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6})?\b|(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}\b))"#;

/// Single regex-based terminal output highlight rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightRule {
    pub id: Uuid,
    pub name: String,
    /// If present, the named `highlight` capture selects the styled span.
    pub pattern: String,
    pub fg: Option<RgbColor>,
    pub bg: Option<RgbColor>,
    pub bold: bool,
    pub underline: bool,
    pub enabled: bool,
}

/// Named collection of highlight rules (e.g., `"Logs & Ops"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightRuleSet {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub rules: Vec<HighlightRule>,
}

impl HighlightRuleSet {
    /// Built-in default `"Logs & Ops"` preset for common operational terminal output.
    pub fn default_logs_and_ops() -> Self {
        Self {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Logs & Ops".to_string(),
            rules: vec![
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Error / Fatal".to_string(),
                    pattern: r"(?i:\b(ERROR|FATAL|CRITICAL|PANIC|EXCEPTION)\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0xC00057)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Warning".to_string(),
                    pattern: r"(?i:\b(WARN|WARNING|DEPRECATED)\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0xD97706)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Success / OK".to_string(),
                    pattern: r"(?i:\b(SUCCESS|PASSED|READY|ACTIVE)\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0x008A5B)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Log Level".to_string(),
                    pattern: r"(?i:\b(?:TRACE|DEBUG|INFO)\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0x91B800)),
                    bg: None,
                    bold: false,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Network Failure".to_string(),
                    pattern: r"(?i:\b(?:TIMEOUT|TIMED\s+OUT|CONNECTION\s+REFUSED|CONNECTION\s+RESET|RESET\s+BY\s+PEER|CONNECTION\s+LOST|DISCONNECTED|RECONNECT(?:ING|ED)?|RETRY(?:ING)?|ECONNREFUSED|ECONNRESET|ENETUNREACH|EHOSTUNREACH|ETIMEDOUT)\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0x1D66D5)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Authentication / Permission".to_string(),
                    pattern: r"(?i:\b(?:AUTH(?:ENTICATION)?[_ ]+FAILED|LOGIN[_ ]+FAILED|UNAUTHORIZED|FORBIDDEN|ACCESS\s+DENIED|PERMISSION\s+DENIED|INVALID\s+TOKEN|TOKEN\s+(?:EXPIRED|REJECTED))\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0x8C45C8)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "HTTP Error Status".to_string(),
                    pattern: r"(?i:\b(?:HTTP(?:/[0-9]+(?:\.[0-9]+)?)?\s+|status[=: ]+)[45][0-9]{2}\b)".to_string(),
                    fg: Some(RgbColor::from_hex(0xE6472E)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Network Address / URL".to_string(),
                    pattern: NETWORK_ADDRESS_PATTERN.to_string(),
                    fg: Some(RgbColor::from_hex(0x007C91)),
                    bg: None,
                    bold: false,
                    underline: true,
                    enabled: true,
                },
            ],
        }
    }
}
