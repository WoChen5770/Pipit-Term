//! Platform-independent interface for opt-in external tool installations.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::external_tools::{PluginManifest, ToolId};
pub use crate::online_plugin_registry::{
    OnlineInstallPhase, OnlineInstallProgress, OnlineInstallRequest, OnlinePluginCatalog,
    OnlinePluginEntry, OnlinePluginError, OnlinePluginService, OnlinePluginTarget,
    OnlineProgressCallback, OnlineServiceFuture, OnlineUpdateStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginStatus {
    NotInstalled,
    Enabled,
    Disabled,
    Missing,
    InUse,
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub tool: ToolId,
    pub version: Option<String>,
    pub status: PluginStatus,
    pub executable: PathBuf,
}

#[derive(Debug, Clone)]
pub struct PluginPreview {
    pub manifest: PluginManifest,
    pub source: PathBuf,
    pub destination: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginError {
    InvalidPackage,
    SizeLimit,
    UnsafePath,
    PermissionDenied,
    Disabled,
    Busy,
    Missing,
    Recovery,
    Io,
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPackage => "The plugin package format is invalid or damaged.",
            Self::SizeLimit => "The plugin package exceeds the supported size.",
            Self::UnsafePath => {
                "The plugin contains an unsafe path or file type, or the destination directory contains other files."
            }
            Self::PermissionDenied => "The plugin directory is not writable.",
            Self::Disabled => "The tool plugin is disabled. Enable it in Plugin Management.",
            Self::Busy => "The plugin is in use. Close its sessions and retry.",
            Self::Missing => "The plugin files or state are missing. Import it again.",
            Self::Recovery => {
                "The previous plugin update could not be recovered. Keep the existing files and retry."
            }
            Self::Io => {
                "The plugin files could not be read or replaced. Check access and retry."
            }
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
    fn set_enabled(&self, tool: ToolId, enabled: bool) -> Result<(), PluginError>;
    fn remove(&self, tool: ToolId) -> Result<(), PluginError>;
    fn usable_path(&self, tool: ToolId) -> Result<PathBuf, PluginError>;
}
