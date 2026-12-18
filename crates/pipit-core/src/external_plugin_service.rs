//! Platform-independent interface for opt-in external tool installations.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::external_tools::{PluginManifest, ToolId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginStatus {
    NotInstalled,
    Ready,
    Missing,
    Invalid,
    Incompatible,
    Busy,
    BindingChanged,
    Unconfigured,
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub tool: ToolId,
    pub version: Option<String>,
    pub status: PluginStatus,
    pub executable: PathBuf,
    pub bound_app: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct PluginPreview {
    pub manifest: PluginManifest,
    pub source: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginError {
    Unconfigured,
    InvalidPackage,
    InvalidSignature,
    Integrity,
    Incompatible,
    UnsafePath,
    SizeLimit,
    Busy,
    NotInstalled,
    BindingChanged,
    Io,
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unconfigured => "This build has no configured plugin signing key.",
            Self::InvalidPackage => "The plugin package format is invalid.",
            Self::InvalidSignature => {
                "The plugin signature is invalid. Download the official package again."
            }
            Self::Integrity => "The plugin executable does not match its signed manifest.",
            Self::Incompatible => {
                "The plugin does not support this platform, architecture, or application version."
            }
            Self::UnsafePath => {
                "The plugin contains an unsafe path or its installation directory is redirected."
            }
            Self::SizeLimit => "The plugin package exceeds the supported size.",
            Self::Busy => "The plugin is in use. Close its sessions and retry.",
            Self::NotInstalled => "The plugin is not installed. Import its official package first.",
            Self::BindingChanged => {
                "The bound application has moved or changed. Confirm a new binding in Settings."
            }
            Self::Io => "The plugin files could not be read or replaced. Check access and retry.",
        })
    }
}

impl std::error::Error for PluginError {}

/// Implemented by the application; presentation code never installs packages itself.
/// Operations may access disk and must run outside the UI executor.
pub trait ExternalPluginService: Send + Sync {
    fn list(&self) -> Vec<PluginInfo>;
    fn preview_package(&self, path: &Path) -> Result<PluginPreview, PluginError>;
    /// Reverify the source and compare it to the preview before installing.
    fn install(&self, preview: &PluginPreview) -> Result<(), PluginError>;
    fn remove(&self, tool: ToolId) -> Result<(), PluginError>;
    fn rebind(&self, tool: ToolId) -> Result<(), PluginError>;
    fn usable_path(&self, tool: ToolId) -> Result<PathBuf, PluginError>;
}
