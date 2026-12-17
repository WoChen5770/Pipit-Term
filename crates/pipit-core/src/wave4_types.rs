use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::settings::RgbColor;
use crate::vault_types::VaultRecordMeta;

/// Single regex-based terminal output highlight rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightRule {
    pub id: Uuid,
    pub name: String,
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
    /// Built-in default `"Logs & Ops"` preset highlighting errors, warnings, successes, and IPv4s.
    pub fn default_logs_and_ops() -> Self {
        Self {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Logs & Ops".to_string(),
            rules: vec![
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Error / Fatal".to_string(),
                    pattern: r"\b(ERROR|FATAL|CRITICAL|PANIC|EXCEPTION)\b".to_string(),
                    fg: Some(RgbColor::from_hex(0xFCA5A5)),
                    bg: Some(RgbColor::from_hex(0x450A0A)),
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Warning".to_string(),
                    pattern: r"\b(WARN|WARNING|DEPRECATED)\b".to_string(),
                    fg: Some(RgbColor::from_hex(0xFDE047)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "Success / OK".to_string(),
                    pattern: r"\b(SUCCESS|PASSED|READY|ACTIVE)\b".to_string(),
                    fg: Some(RgbColor::from_hex(0x4ADE80)),
                    bg: None,
                    bold: true,
                    underline: false,
                    enabled: true,
                },
                HighlightRule {
                    id: Uuid::new_v4(),
                    name: "IPv4 Address".to_string(),
                    pattern: r"\b(?:\d{1,3}\.){3}\d{1,3}\b".to_string(),
                    fg: Some(RgbColor::from_hex(0x38BDF8)),
                    bg: None,
                    bold: false,
                    underline: true,
                    enabled: true,
                },
            ],
        }
    }
}
