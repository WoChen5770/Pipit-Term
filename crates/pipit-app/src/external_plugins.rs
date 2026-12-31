//! Local installation and lifecycle management for external tool plugins.
//!
//! Packages are simple containers: structure and decompression safety checks
//! apply, but publisher identity, signatures, digests and version compatibility
//! are not part of the admission decision.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pipit_core::external_tools::{PluginManifest, ToolId};
#[cfg(windows)]
use pipit_plugin_ipc::plugin_root;
use pipit_plugin_ipc::{
    MAX_STATE_BYTES, PLUGIN_STATE_SCHEMA_VERSION, PluginState, STATE_FILE_NAME, tool_directory,
    tool_executable_path,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_PACKAGE: u64 = 64 * 1024 * 1024;
const MAX_EXECUTABLE: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_SIGNATURE: u64 = 1024;
const KNOWN_FILES: [&str; 4] = [
    "manifest.json",
    "state.json",
    "manifest.sig",
    "binding.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PluginError {
    #[error("The plugin package structure is invalid or damaged. Re-download it and retry.")]
    InvalidPackage,
    #[error("The plugin package exceeds the supported size limit.")]
    SizeLimit,
    #[error(
        "The plugin contains an unsafe path or file type, or the destination directory contains other files. Import was rejected."
    )]
    UnsafePath,
    #[error(
        "The plugin directory is not writable. Check permissions or choose a writable location."
    )]
    PermissionDenied,
    #[error("This plugin is disabled. Enable it in Plugin Management.")]
    Disabled,
    #[error("The plugin is in use. Close its sessions and retry.")]
    Busy,
    #[error("The plugin files or state are missing. Import it again.")]
    Missing,
    #[error(
        "The previous plugin update did not complete. Existing files were kept — close any program using them and retry."
    )]
    Recovery,
    #[error(
        "The plugin files could not be read or replaced. Check file access permissions and retry."
    )]
    Io,
}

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
    pub status: PluginStatus,
    pub version: Option<String>,
    pub executable: PathBuf,
}

pub struct PackagePlugin {
    pub manifest: PluginManifest,
    executable: Vec<u8>,
}

impl std::fmt::Debug for PackagePlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackagePlugin")
            .field("manifest", &self.manifest)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub executable_path: PathBuf,
    pub state: PluginState,
}

#[derive(Clone)]
pub struct PluginManager {
    inner: Arc<ManagerInner>,
}

struct ManagerInner {
    root: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transaction {
    schema_version: u32,
    tool: ToolId,
    stage: String,
    backup: String,
}

/// An OS-held lease. Dropping it (including process termination) releases use.
pub struct PluginUseGuard {
    _lease: File,
}

struct MutationGuard {
    _lease: File,
}

impl PluginManager {
    pub fn configured() -> Result<Self, PluginError> {
        Self::new(Self::configured_root()?)
    }

    fn configured_root() -> Result<PathBuf, PluginError> {
        #[cfg(windows)]
        {
            let app = std::env::current_exe().map_err(|_| PluginError::Io)?;
            plugin_root(&app).map_err(|_| PluginError::UnsafePath)
        }
        #[cfg(not(windows))]
        {
            dirs::data_local_dir()
                .map(|directory| {
                    directory
                        .join("PipitTerm")
                        .join(pipit_plugin_ipc::PLUGINS_DIR_NAME)
                })
                .ok_or(PluginError::UnsafePath)
        }
    }

    /// Creating a manager never downloads, creates or installs any plugin.
    /// The root is created lazily on import so a read-only installation can
    /// still launch and report a clear permission error on mutation.
    pub fn new(root: PathBuf) -> Result<Self, PluginError> {
        let (root, exists) = normalize_root(&root)?;
        let manager = Self {
            inner: Arc::new(ManagerInner { root }),
        };
        if exists {
            for tool in ToolId::ALL {
                if manager.transaction_path(tool).exists() {
                    let _ = manager.recover(tool);
                }
            }
        }
        Ok(manager)
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    pub fn executable_path(&self, tool: ToolId) -> PathBuf {
        tool_executable_path(&self.inner.root, tool)
    }

    pub fn preview_package(&self, path: &Path) -> Result<PackagePlugin, PluginError> {
        let file = File::open(path).map_err(map_io_error)?;
        package_preflight(&file)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|_| PluginError::InvalidPackage)?;
        let mut names = HashSet::new();
        let mut manifest_bytes = None;
        let mut executable = None;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|_| PluginError::InvalidPackage)?;
            let name = entry.name().to_owned();
            let lower = name.to_ascii_lowercase();
            let known_executable = ToolId::ALL
                .into_iter()
                .find(|tool| tool.executable_name() == name);
            if !names.insert(lower)
                || entry.is_dir()
                || !matches!(
                    entry.compression(),
                    zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                )
                || entry.unix_mode().is_some_and(|mode| {
                    let kind = mode & 0o170000;
                    kind != 0 && kind != 0o100000
                })
                || !matches!(name.as_str(), "manifest.json" | "manifest.sig")
                    && known_executable.is_none()
            {
                return Err(PluginError::InvalidPackage);
            }
            let limit = if name == "manifest.json" {
                MAX_MANIFEST
            } else if name == "manifest.sig" {
                MAX_SIGNATURE
            } else {
                MAX_EXECUTABLE
            };
            if entry.size() > limit {
                return Err(PluginError::SizeLimit);
            }
            let mut bytes = Vec::new();
            (&mut entry)
                .take(limit + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| PluginError::InvalidPackage)?;
            if bytes.len() as u64 > limit {
                return Err(PluginError::SizeLimit);
            }
            if bytes.len() as u64 != entry.size() {
                return Err(PluginError::InvalidPackage);
            }
            match name.as_str() {
                "manifest.json" => manifest_bytes = Some(bytes),
                "manifest.sig" => {}
                _ => {
                    if executable.is_some() {
                        return Err(PluginError::InvalidPackage);
                    }
                    executable = Some((name, bytes));
                }
            }
        }
        let manifest_bytes = manifest_bytes.ok_or(PluginError::InvalidPackage)?;
        let manifest: PluginManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|_| PluginError::InvalidPackage)?;
        manifest
            .validate()
            .map_err(|_| PluginError::InvalidPackage)?;
        let (name, executable) = executable.ok_or(PluginError::InvalidPackage)?;
        if name != manifest.executable || executable.is_empty() {
            return Err(PluginError::InvalidPackage);
        }
        Ok(PackagePlugin {
            manifest,
            executable,
        })
    }

    /// Called only after the UI has shown the package metadata and obtained
    /// installation/upgrade consent. The old version survives failed changes.
    pub fn install(&self, plugin: PackagePlugin) -> Result<(), PluginError> {
        plugin
            .manifest
            .validate()
            .map_err(|_| PluginError::InvalidPackage)?;
        if plugin.executable.is_empty() || plugin.executable.len() as u64 > MAX_EXECUTABLE {
            return Err(PluginError::SizeLimit);
        }
        let tool = plugin.manifest.tool_id;
        self.ensure_root_exists()?;
        let _mutation = self.mutation_lock(tool)?;
        let _state = self.state_lock(tool)?;
        self.recover_locked(tool)?;
        let destination = self.tool_dir(tool);
        if destination.exists() {
            ensure_no_links(&destination)?;
            if !destination.is_dir() {
                return Err(PluginError::UnsafePath);
            }
            ensure_known_entries_only(&destination, tool)?;
        }
        let existing_enabled = self
            .read_state_at(&destination)
            .map(|state| state.enabled)
            .unwrap_or(true);
        let nonce = Uuid::new_v4();
        let transaction = Transaction {
            schema_version: 1,
            tool,
            stage: format!(".stage-{}-{nonce}", tool.as_str()),
            backup: format!(".backup-{}-{nonce}", tool.as_str()),
        };
        let stage = self.transaction_dir(&transaction.stage, tool, "stage")?;
        let backup = self.transaction_dir(&transaction.backup, tool, "backup")?;
        fs::create_dir(&stage).map_err(map_io_error)?;
        let prepared = (|| {
            write_new(
                &stage.join("manifest.json"),
                &serde_json::to_vec(&plugin.manifest).map_err(|_| PluginError::InvalidPackage)?,
            )?;
            write_executable_new(&stage.join(tool.executable_name()), &plugin.executable)?;
            write_json_new(
                &stage.join(STATE_FILE_NAME),
                &PluginState {
                    schema_version: PLUGIN_STATE_SCHEMA_VERSION,
                    enabled: existing_enabled,
                },
            )?;
            self.read_installed_at(tool, &stage)?;
            atomic_json(&self.transaction_path(tool), &transaction)
        })();
        if let Err(error) = prepared {
            let _ = remove_known_dir(&stage, tool);
            return Err(error);
        }
        if destination.exists() && fs::rename(&destination, &backup).is_err() {
            let _ = remove_known_dir(&stage, tool);
            let _ = fs::remove_file(self.transaction_path(tool));
            return Err(PluginError::Busy);
        }
        if fs::rename(&stage, &destination).is_err() {
            let restored = !backup.exists() || fs::rename(&backup, &destination).is_ok();
            let _ = remove_known_dir(&stage, tool);
            if !restored {
                return Err(PluginError::Recovery);
            }
            let _ = fs::remove_file(self.transaction_path(tool));
            return Err(PluginError::Io);
        }
        if self.read_installed_at(tool, &destination).is_err() {
            let _ = remove_known_dir(&destination, tool);
            if backup.exists() && fs::rename(&backup, &destination).is_err() {
                return Err(PluginError::Recovery);
            }
            let _ = fs::remove_file(self.transaction_path(tool));
            return Err(PluginError::Recovery);
        }
        if backup.exists() {
            remove_known_dir(&backup, tool)?;
        }
        fs::remove_file(self.transaction_path(tool)).map_err(map_io_error)?;
        Ok(())
    }

    pub fn verify_installed(&self, tool: ToolId) -> Result<InstalledPlugin, PluginError> {
        self.read_installed_at(tool, &self.tool_dir(tool))
    }

    /// Installed and readable regardless of the enabled flag; UI actions that
    /// require an enabled plugin use `begin_use`.
    pub fn usable_path(&self, tool: ToolId) -> Result<PathBuf, PluginError> {
        Ok(self.verify_installed(tool)?.executable_path)
    }

    pub fn begin_use(&self, tool: ToolId) -> Result<PluginUseGuard, PluginError> {
        let lease = self.use_lock(tool)?;
        let installed = self.verify_installed(tool)?;
        if !installed.state.enabled {
            return Err(PluginError::Disabled);
        }
        Ok(PluginUseGuard { _lease: lease })
    }

    pub fn set_enabled(&self, tool: ToolId, enabled: bool) -> Result<(), PluginError> {
        if self.transaction_path(tool).exists() {
            self.recover(tool)?;
        }
        self.verify_installed(tool)?;
        let _state = self.state_lock(tool)?;
        let installed = self.verify_installed(tool)?;
        if installed.state.enabled == enabled {
            return Ok(());
        }
        atomic_json_in(
            &self.inner.root,
            &self.tool_dir(tool).join(STATE_FILE_NAME),
            &PluginState {
                schema_version: PLUGIN_STATE_SCHEMA_VERSION,
                enabled,
            },
        )
    }

    pub fn remove(&self, tool: ToolId) -> Result<(), PluginError> {
        let directory = self.tool_dir(tool);
        if !directory.exists() && !self.transaction_path(tool).exists() {
            return Ok(());
        }
        let _mutation = self.mutation_lock(tool)?;
        let _state = self.state_lock(tool)?;
        self.recover_locked(tool)?;
        let directory = self.tool_dir(tool);
        if !directory.exists() {
            return Ok(());
        }
        ensure_no_links(&directory)?;
        if !directory.is_dir() {
            return Err(PluginError::UnsafePath);
        }
        remove_known_dir(&directory, tool)
    }

    pub fn recover(&self, tool: ToolId) -> Result<(), PluginError> {
        if !self.transaction_path(tool).exists() {
            return Ok(());
        }
        let _mutation = self.mutation_lock(tool)?;
        let _state = self.state_lock(tool)?;
        self.recover_locked(tool)
    }

    pub fn list(&self) -> Vec<PluginInfo> {
        ToolId::ALL
            .into_iter()
            .map(|tool| self.info_for(tool))
            .collect()
    }

    fn info_for(&self, tool: ToolId) -> PluginInfo {
        let directory = self.tool_dir(tool);
        let executable = self.executable_path(tool);
        let not_installed = PluginInfo {
            tool,
            status: PluginStatus::NotInstalled,
            version: None,
            executable: executable.clone(),
        };
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return not_installed,
            Err(_) => {
                return PluginInfo {
                    tool,
                    status: PluginStatus::Missing,
                    version: None,
                    executable,
                };
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return PluginInfo {
                tool,
                status: PluginStatus::Missing,
                version: None,
                executable,
            };
        }
        let manifest = self.read_manifest_at(tool, &directory).ok();
        let state = self.read_state_at(&directory).ok();
        let executable_ok = self.check_executable_at(&executable).is_ok();
        if manifest.is_none() && state.is_none() && !executable_ok {
            return not_installed;
        }
        let version = manifest.as_ref().map(|manifest| manifest.version.clone());
        if manifest.is_none()
            || state.is_none()
            || !executable_ok
            || self.transaction_path(tool).exists()
        {
            return PluginInfo {
                tool,
                status: PluginStatus::Missing,
                version,
                executable,
            };
        }
        let state = state.expect("checked above");
        let status = if !state.enabled {
            PluginStatus::Disabled
        } else if self.in_use(tool) {
            PluginStatus::InUse
        } else {
            PluginStatus::Enabled
        };
        PluginInfo {
            tool,
            status,
            version,
            executable,
        }
    }

    fn in_use(&self, tool: ToolId) -> bool {
        match open_lease(&self.lease_path(tool), true) {
            Ok(_guard) => false,
            Err(PluginError::Busy) => true,
            Err(_) => false,
        }
    }

    fn ensure_root_exists(&self) -> Result<(), PluginError> {
        if !self.inner.root.exists() {
            fs::create_dir_all(&self.inner.root).map_err(map_io_error)?;
        }
        ensure_no_links(&self.inner.root)?;
        if !self.inner.root.is_dir() {
            return Err(PluginError::UnsafePath);
        }
        Ok(())
    }

    fn tool_dir(&self, tool: ToolId) -> PathBuf {
        tool_directory(&self.inner.root, tool)
    }

    fn transaction_path(&self, tool: ToolId) -> PathBuf {
        self.inner
            .root
            .join(format!(".transaction-{}.json", tool.as_str()))
    }

    fn transaction_dir(
        &self,
        name: &str,
        tool: ToolId,
        kind: &str,
    ) -> Result<PathBuf, PluginError> {
        let prefix = format!(".{kind}-{}-", tool.as_str());
        let nonce = name.strip_prefix(&prefix).ok_or(PluginError::UnsafePath)?;
        Uuid::parse_str(nonce).map_err(|_| PluginError::UnsafePath)?;
        let path = self.inner.root.join(name);
        ensure_no_links(&path)?;
        Ok(path)
    }

    fn read_installed_at(
        &self,
        tool: ToolId,
        directory: &Path,
    ) -> Result<InstalledPlugin, PluginError> {
        ensure_no_links(directory)?;
        if !directory.is_dir() {
            return Err(PluginError::Missing);
        }
        let manifest = self.read_manifest_at(tool, directory)?;
        let executable_path = directory.join(&manifest.executable);
        self.check_executable_at(&executable_path)?;
        let state = self.read_state_at(directory)?;
        Ok(InstalledPlugin {
            manifest,
            executable_path,
            state,
        })
    }

    fn read_manifest_at(
        &self,
        tool: ToolId,
        directory: &Path,
    ) -> Result<PluginManifest, PluginError> {
        let bytes = read_limited(&directory.join("manifest.json"), MAX_MANIFEST)?;
        let manifest: PluginManifest =
            serde_json::from_slice(&bytes).map_err(|_| PluginError::Missing)?;
        manifest.validate().map_err(|_| PluginError::Missing)?;
        if manifest.tool_id != tool || manifest.executable != tool.executable_name() {
            return Err(PluginError::Missing);
        }
        Ok(manifest)
    }

    fn read_state_at(&self, directory: &Path) -> Result<PluginState, PluginError> {
        let bytes = match read_limited(&directory.join(STATE_FILE_NAME), MAX_STATE_BYTES) {
            Ok(bytes) => bytes,
            Err(PluginError::PermissionDenied) => return Err(PluginError::PermissionDenied),
            Err(PluginError::Busy) => return Err(PluginError::Busy),
            Err(_) => return Err(PluginError::Missing),
        };
        let state: PluginState =
            serde_json::from_slice(&bytes).map_err(|_| PluginError::Missing)?;
        if state.schema_version != PLUGIN_STATE_SCHEMA_VERSION {
            return Err(PluginError::Missing);
        }
        Ok(state)
    }

    fn check_executable_at(&self, executable: &Path) -> Result<(), PluginError> {
        ensure_no_links(executable)?;
        let metadata = fs::symlink_metadata(executable).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                PluginError::Missing
            } else {
                map_io_error(error)
            }
        })?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(PluginError::Missing);
        }
        if metadata.len() > MAX_EXECUTABLE {
            return Err(PluginError::SizeLimit);
        }
        Ok(())
    }

    fn recover_locked(&self, tool: ToolId) -> Result<(), PluginError> {
        let transaction_path = self.transaction_path(tool);
        if !transaction_path.exists() {
            return Ok(());
        }
        let transaction: Transaction = read_json(&transaction_path, MAX_MANIFEST)?;
        if transaction.schema_version != 1 || transaction.tool != tool {
            return Err(PluginError::Recovery);
        }
        let stage = self.transaction_dir(&transaction.stage, tool, "stage")?;
        let backup = self.transaction_dir(&transaction.backup, tool, "backup")?;
        let destination = self.tool_dir(tool);
        ensure_no_links(&destination)?;
        if self.read_installed_at(tool, &destination).is_ok() {
            if backup.exists() {
                remove_known_dir(&backup, tool)?;
            }
            if stage.exists() {
                remove_known_dir(&stage, tool)?;
            }
        } else if self.read_installed_at(tool, &backup).is_ok() {
            if destination.exists() {
                remove_known_dir(&destination, tool)?;
            }
            fs::rename(&backup, &destination).map_err(|_| PluginError::Recovery)?;
            if stage.exists() {
                remove_known_dir(&stage, tool)?;
            }
        } else if self.read_installed_at(tool, &stage).is_ok() {
            if destination.exists() {
                remove_known_dir(&destination, tool)?;
            }
            fs::rename(&stage, &destination).map_err(|_| PluginError::Recovery)?;
            if backup.exists() {
                remove_known_dir(&backup, tool)?;
            }
        } else if destination.exists() || backup.exists() || stage.exists() {
            return Err(PluginError::Recovery);
        }
        fs::remove_file(transaction_path).map_err(map_io_error)?;
        Ok(())
    }

    fn lease_path(&self, tool: ToolId) -> PathBuf {
        self.inner.root.join(format!(".use-{}.lock", tool.as_str()))
    }

    fn state_lock_path(&self, tool: ToolId) -> PathBuf {
        self.inner
            .root
            .join(format!(".state-{}.lock", tool.as_str()))
    }

    fn use_lock(&self, tool: ToolId) -> Result<File, PluginError> {
        open_lease(&self.lease_path(tool), false)
    }

    fn mutation_lock(&self, tool: ToolId) -> Result<MutationGuard, PluginError> {
        Ok(MutationGuard {
            _lease: open_lease(&self.lease_path(tool), true)?,
        })
    }

    fn state_lock(&self, tool: ToolId) -> Result<File, PluginError> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match open_lease(&self.state_lock_path(tool), true) {
                Ok(file) => return Ok(file),
                Err(PluginError::Busy) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn normalize_root(root: &Path) -> Result<(PathBuf, bool), PluginError> {
    if !root.is_absolute() {
        return Err(PluginError::UnsafePath);
    }
    if root
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(PluginError::UnsafePath);
    }
    let mut missing = Vec::new();
    let mut cursor = root;
    let existing = loop {
        match fs::symlink_metadata(cursor) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(PluginError::UnsafePath);
                }
                let canonical = fs::canonicalize(cursor).map_err(map_io_error)?;
                ensure_no_links(&canonical)?;
                break canonical;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = cursor.file_name().ok_or(PluginError::UnsafePath)?;
                #[cfg(windows)]
                if name.to_string_lossy().contains(':') {
                    return Err(PluginError::UnsafePath);
                }
                missing.push(name.to_os_string());
                cursor = cursor.parent().ok_or(PluginError::UnsafePath)?;
            }
            Err(error) => return Err(map_io_error(error)),
        }
    };
    let existed = missing.is_empty();
    let mut normalized = existing;
    for part in missing.into_iter().rev() {
        normalized.push(part);
    }
    Ok((normalized, existed))
}

fn open_lease(path: &Path, exclusive: bool) -> Result<File, PluginError> {
    ensure_no_links(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    apply_lease_sharing(&mut options, exclusive);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            // An administrator may install plugins in a read-only directory.
            // Existing lock files stay readable so other users can hold leases.
            let mut fallback = OpenOptions::new();
            fallback.read(true);
            apply_lease_sharing(&mut fallback, exclusive);
            fallback.open(path).map_err(|error| {
                if is_file_busy(&error) {
                    PluginError::Busy
                } else if error.kind() == std::io::ErrorKind::NotFound {
                    PluginError::PermissionDenied
                } else {
                    map_io_error(error)
                }
            })?
        }
        Err(error) if is_file_busy(&error) => return Err(PluginError::Busy),
        Err(error) => return Err(map_io_error(error)),
    };
    #[cfg(not(windows))]
    {
        let result = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        result.map_err(|_| PluginError::Busy)?;
    }
    Ok(file)
}

#[cfg(windows)]
fn apply_lease_sharing(options: &mut OpenOptions, exclusive: bool) {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(if exclusive {
        0
    } else {
        0x00000001 | 0x00000002
    });
}

#[cfg(not(windows))]
fn apply_lease_sharing(_options: &mut OpenOptions, _exclusive: bool) {}

// Reject oversized or unusually complex central directories before ZipArchive
// allocates metadata. New packages have two raw entries; legacy packages may
// also contain manifest.sig, which is ignored.
fn package_preflight(file: &File) -> Result<(), PluginError> {
    let len = file.metadata().map_err(map_io_error)?.len();
    if !(22..=MAX_PACKAGE).contains(&len) {
        return Err(if len > MAX_PACKAGE {
            PluginError::SizeLimit
        } else {
            PluginError::InvalidPackage
        });
    }
    let mut file = file.try_clone().map_err(map_io_error)?;
    file.seek(SeekFrom::End(-22))
        .map_err(|_| PluginError::InvalidPackage)?;
    let mut end = [0u8; 22];
    file.read_exact(&mut end)
        .map_err(|_| PluginError::InvalidPackage)?;
    let u16_at = |at| u16::from_le_bytes([end[at], end[at + 1]]);
    let u32_at = |at| u32::from_le_bytes([end[at], end[at + 1], end[at + 2], end[at + 3]]);
    let entries = u16_at(10) as usize;
    if &end[..4] != b"PK\x05\x06"
        || u16_at(4) != 0
        || u16_at(6) != 0
        || u16_at(8) as usize != entries
        || !(2..=3).contains(&entries)
        || u16_at(20) != 0
    {
        return Err(PluginError::InvalidPackage);
    }
    let central_len = u32_at(12) as u64;
    let central_at = u32_at(16) as u64;
    if central_len > 4096 || central_at.checked_add(central_len) != Some(len - 22) {
        return Err(PluginError::InvalidPackage);
    }
    file.seek(SeekFrom::Start(central_at))
        .map_err(|_| PluginError::InvalidPackage)?;
    let mut central = vec![0; central_len as usize];
    file.read_exact(&mut central)
        .map_err(|_| PluginError::InvalidPackage)?;
    let mut at = 0;
    let mut raw_names = HashSet::new();
    for _ in 0..entries {
        if at + 46 > central.len() || &central[at..at + 4] != b"PK\x01\x02" {
            return Err(PluginError::InvalidPackage);
        }
        let read_u16 =
            |offset| u16::from_le_bytes([central[at + offset], central[at + offset + 1]]) as usize;
        let read_u32 = |offset| {
            u32::from_le_bytes([
                central[at + offset],
                central[at + offset + 1],
                central[at + offset + 2],
                central[at + offset + 3],
            ])
        };
        if read_u16(8) & 1 != 0 {
            return Err(PluginError::InvalidPackage);
        }
        if read_u32(38) & (0x10 | 0x400) != 0 {
            return Err(PluginError::InvalidPackage);
        }
        let next = at + 46 + read_u16(28) + read_u16(30) + read_u16(32);
        if next > central.len() {
            return Err(PluginError::InvalidPackage);
        }
        let central_name = &central[at + 46..at + 46 + read_u16(28)];
        let lower = central_name.to_ascii_lowercase();
        if !raw_names.insert(lower)
            || (central_name != b"manifest.json"
                && central_name != b"manifest.sig"
                && !ToolId::ALL
                    .into_iter()
                    .any(|tool| central_name == tool.executable_name().as_bytes()))
        {
            return Err(PluginError::InvalidPackage);
        }
        let local_at = read_u32(42) as u64;
        if local_at.checked_add(30).is_none_or(|end| end > central_at) {
            return Err(PluginError::InvalidPackage);
        }
        file.seek(SeekFrom::Start(local_at))
            .map_err(|_| PluginError::InvalidPackage)?;
        let mut local = [0u8; 30];
        file.read_exact(&mut local)
            .map_err(|_| PluginError::InvalidPackage)?;
        let local_name_len = u16::from_le_bytes([local[26], local[27]]) as usize;
        let local_extra_len = u16::from_le_bytes([local[28], local[29]]) as u64;
        if &local[..4] != b"PK\x03\x04"
            || local_name_len != central_name.len()
            || u16::from_le_bytes([local[6], local[7]]) as usize != read_u16(8)
            || u16::from_le_bytes([local[8], local[9]]) as usize != read_u16(10)
            || local_at
                .checked_add(30 + local_name_len as u64 + local_extra_len)
                .and_then(|data_at| data_at.checked_add(read_u32(20) as u64))
                .is_none_or(|end| end > central_at)
        {
            return Err(PluginError::InvalidPackage);
        }
        let mut local_name = vec![0; local_name_len];
        file.read_exact(&mut local_name)
            .map_err(|_| PluginError::InvalidPackage)?;
        if local_name != central_name {
            return Err(PluginError::InvalidPackage);
        }
        at = next;
    }
    if at != central.len() {
        return Err(PluginError::InvalidPackage);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| PluginError::InvalidPackage)?;
    Ok(())
}

fn ensure_no_links(path: &Path) -> Result<(), PluginError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(PluginError::UnsafePath);
    }
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part.as_os_str());
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        #[cfg(windows)]
        if let Component::Normal(name) = part
            && name.to_string_lossy().contains(':')
        {
            return Err(PluginError::UnsafePath);
        }
        let metadata = match fs::symlink_metadata(&prefix) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if is_file_busy(&error) => return Err(PluginError::Busy),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(PluginError::PermissionDenied);
            }
            Err(_) => return Err(PluginError::Io),
        };
        if metadata.file_type().is_symlink() {
            return Err(PluginError::UnsafePath);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x00000400 != 0 {
                return Err(PluginError::UnsafePath);
            }
        }
    }
    Ok(())
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, PluginError> {
    ensure_no_links(path)?;
    let file = File::open(path).map_err(|error| {
        if is_file_busy(&error) {
            PluginError::Busy
        } else {
            match error.kind() {
                std::io::ErrorKind::NotFound => PluginError::Missing,
                std::io::ErrorKind::PermissionDenied => PluginError::PermissionDenied,
                _ => PluginError::Io,
            }
        }
    })?;
    let metadata = file.metadata().map_err(map_io_error)?;
    if metadata.len() > limit {
        return Err(PluginError::SizeLimit);
    }
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(PluginError::Missing);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(map_io_error)?;
    if bytes.len() as u64 > limit {
        return Err(PluginError::SizeLimit);
    }
    Ok(bytes)
}

fn map_io_error(error: std::io::Error) -> PluginError {
    if is_file_busy(&error) {
        return PluginError::Busy;
    }
    match error.kind() {
        std::io::ErrorKind::NotFound => PluginError::Missing,
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
            PluginError::PermissionDenied
        }
        _ => PluginError::Io,
    }
}

fn is_file_busy(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(32 | 33)) {
        return true;
    }
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::ResourceBusy
    )
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, limit: u64) -> Result<T, PluginError> {
    serde_json::from_slice(&read_limited(path, limit)?).map_err(|_| PluginError::InvalidPackage)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), PluginError> {
    ensure_no_links(path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(map_io_error)?;
    file.write_all(bytes).map_err(map_io_error)?;
    file.sync_all().map_err(map_io_error)
}

fn write_executable_new(path: &Path, bytes: &[u8]) -> Result<(), PluginError> {
    write_new(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(map_io_error)?;
    }
    Ok(())
}

fn write_json_new<T: Serialize>(path: &Path, value: &T) -> Result<(), PluginError> {
    write_new(
        path,
        &serde_json::to_vec(value).map_err(|_| PluginError::Io)?,
    )
}

fn atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<(), PluginError> {
    let temporary_dir = path.parent().ok_or(PluginError::UnsafePath)?;
    atomic_json_in(temporary_dir, path, value)
}

fn atomic_json_in<T: Serialize>(
    temporary_dir: &Path,
    path: &Path,
    value: &T,
) -> Result<(), PluginError> {
    ensure_no_links(path)?;
    ensure_no_links(temporary_dir)?;
    let temporary = temporary_dir.join(format!(".json-{}.tmp", Uuid::new_v4()));
    if let Err(error) = write_json_new(&temporary, value) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if fs::rename(&temporary, path).is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(PluginError::Io);
    }
    Ok(())
}

fn remove_known_dir(directory: &Path, tool: ToolId) -> Result<(), PluginError> {
    if !directory.exists() {
        return Ok(());
    }
    ensure_no_links(directory)?;
    if !directory.is_dir() {
        return Err(PluginError::UnsafePath);
    }
    for name in std::iter::once(tool.executable_name()).chain(KNOWN_FILES) {
        let path = directory.join(name);
        ensure_no_links(&path)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io_error(error)),
        }
    }
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(error)),
    }
}

fn ensure_known_entries_only(directory: &Path, tool: ToolId) -> Result<(), PluginError> {
    for entry in fs::read_dir(directory).map_err(map_io_error)? {
        let entry = entry.map_err(map_io_error)?;
        let name = entry.file_name();
        if !KNOWN_FILES
            .into_iter()
            .chain(std::iter::once(tool.executable_name()))
            .any(|allowed| name == std::ffi::OsStr::new(allowed))
        {
            return Err(PluginError::UnsafePath);
        }
        ensure_no_links(&entry.path())?;
        if !entry.file_type().map_err(map_io_error)?.is_file() {
            return Err(PluginError::UnsafePath);
        }
    }
    Ok(())
}

impl pipit_core::external_plugin_service::ExternalPluginService for PluginManager {
    fn list(&self) -> Vec<pipit_core::external_plugin_service::PluginInfo> {
        use pipit_core::external_plugin_service::PluginStatus as Status;
        PluginManager::list(self)
            .into_iter()
            .map(|info| pipit_core::external_plugin_service::PluginInfo {
                tool: info.tool,
                version: info.version,
                executable: info.executable,
                status: match info.status {
                    PluginStatus::NotInstalled => Status::NotInstalled,
                    PluginStatus::Enabled => Status::Enabled,
                    PluginStatus::Disabled => Status::Disabled,
                    PluginStatus::Missing => Status::Missing,
                    PluginStatus::InUse => Status::InUse,
                },
            })
            .collect()
    }

    fn preview_package(
        &self,
        source: &Path,
    ) -> Result<
        pipit_core::external_plugin_service::PluginPreview,
        pipit_core::external_plugin_service::PluginError,
    > {
        let package = PluginManager::preview_package(self, source).map_err(service_error)?;
        let destination = self.executable_path(package.manifest.tool_id);
        Ok(pipit_core::external_plugin_service::PluginPreview {
            manifest: package.manifest,
            source: source.to_owned(),
            destination,
        })
    }

    fn install(
        &self,
        preview: &pipit_core::external_plugin_service::PluginPreview,
    ) -> Result<(), pipit_core::external_plugin_service::PluginError> {
        use pipit_core::external_plugin_service::PluginError as Error;
        let package =
            PluginManager::preview_package(self, &preview.source).map_err(service_error)?;
        if package.manifest != preview.manifest
            || package.manifest.tool_id.executable_name() != preview.manifest.executable
        {
            return Err(Error::InvalidPackage);
        }
        PluginManager::install(self, package).map_err(service_error)
    }

    fn set_enabled(
        &self,
        tool: ToolId,
        enabled: bool,
    ) -> Result<(), pipit_core::external_plugin_service::PluginError> {
        PluginManager::set_enabled(self, tool, enabled).map_err(service_error)
    }

    fn remove(&self, tool: ToolId) -> Result<(), pipit_core::external_plugin_service::PluginError> {
        PluginManager::remove(self, tool).map_err(service_error)
    }

    fn usable_path(
        &self,
        tool: ToolId,
    ) -> Result<PathBuf, pipit_core::external_plugin_service::PluginError> {
        PluginManager::usable_path(self, tool).map_err(service_error)
    }
}

pub(crate) fn service_error(
    error: PluginError,
) -> pipit_core::external_plugin_service::PluginError {
    use pipit_core::external_plugin_service::PluginError as Error;
    match error {
        PluginError::InvalidPackage => Error::InvalidPackage,
        PluginError::SizeLimit => Error::SizeLimit,
        PluginError::UnsafePath => Error::UnsafePath,
        PluginError::PermissionDenied => Error::PermissionDenied,
        PluginError::Disabled => Error::Disabled,
        PluginError::Busy => Error::Busy,
        PluginError::Missing => Error::Missing,
        PluginError::Recovery => Error::Recovery,
        PluginError::Io => Error::Io,
    }
}

#[cfg(test)]
mod tests;
