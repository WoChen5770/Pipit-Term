//! Offline, fail-closed installation of independently signed tool launchers.
//! Package bytes are verified before writing anything to an installation.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use pipit_core::external_tools::{PluginManifest, TOOL_COMMUNICATION_VERSION, ToolId};
use pipit_plugin_ipc::{BINDING_SCHEMA_VERSION, PluginBinding};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const PLUGIN_SIGNING_CONTEXT: &[u8] = b"Pipit Term plugin manifest v1\0";
pub const OFFICIAL_PLUGIN_DOWNLOADS: &str =
    "https://github.com/WoChen5770/Pipit-TTY/releases?q=plugin-&expanded=true";
const MAX_PACKAGE: u64 = 64 * 1024 * 1024;
const MAX_EXECUTABLE: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_SIGNATURE: u64 = 1024;
const REGISTERED_FILES: [&str; 3] = ["manifest.json", "manifest.sig", "binding.json"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PluginError {
    #[error("This build has no configured plugin signing key.")]
    Unconfigured,
    #[error("The plugin package format or file list is invalid.")]
    InvalidPackage,
    #[error("The plugin package exceeds the supported size.")]
    SizeLimit,
    #[error("The plugin signature is invalid. Download the official package again.")]
    Signature,
    #[error("The plugin executable does not match its signed SHA-256.")]
    Integrity,
    #[error("The plugin does not support this platform, architecture or application version.")]
    Incompatible,
    #[error("The plugin path contains a link, reparse point or an unsafe component.")]
    UnsafePath,
    #[error("The plugin is in use. Close its sessions and retry.")]
    Busy,
    #[error("The plugin executable or registration is missing. Import it again.")]
    Missing,
    #[error("The plugin is bound to another application path. Confirm a new binding.")]
    NeedsRebind,
    #[error("The plugin transaction could not be recovered. Keep the existing files and retry.")]
    Recovery,
    #[error("The plugin files could not be read or replaced. Check permissions and retry.")]
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginStatus {
    NotInstalled,
    Available,
    Busy,
    Missing,
    Untrusted,
    Incompatible,
    NeedsRebind,
    RecoveryRequired,
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub tool: ToolId,
    pub status: PluginStatus,
    pub version: Option<String>,
    pub executable: PathBuf,
    pub bound_app: Option<PathBuf>,
}

pub struct VerifiedPlugin {
    pub manifest: PluginManifest,
    manifest_bytes: Vec<u8>,
    signature: Vec<u8>,
    executable: Vec<u8>,
}

impl std::fmt::Debug for VerifiedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedPlugin")
            .field("manifest", &self.manifest)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub executable_path: PathBuf,
    pub binding: PluginBinding,
}

#[derive(Clone)]
pub struct PluginManager {
    inner: Arc<ManagerInner>,
}

struct ManagerInner {
    root: PathBuf,
    app_path: PathBuf,
    app_version: String,
    architecture: String,
    public_key: Option<String>,
    installation_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Registrations {
    applications: Vec<PluginBinding>,
    #[serde(default)]
    plugins: Vec<ToolId>,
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
        let local = std::env::var_os("LOCALAPPDATA").ok_or(PluginError::UnsafePath)?;
        Self::new(
            PathBuf::from(local).join("Pipit Term").join("plugins"),
            std::env::current_exe().map_err(|_| PluginError::Io)?,
            pipit_updater::build_version().into(),
            std::env::consts::ARCH.into(),
            option_env!("PIPIT_PLUGIN_ED25519_KEY")
                .filter(|key| !key.trim().is_empty())
                .map(str::to_owned),
        )
    }

    /// Explicit trust injection supports test packages without trusting them in
    /// shipped builds. Creating a manager never downloads or installs a tool.
    pub fn new(
        root: PathBuf,
        app_path: PathBuf,
        app_version: String,
        architecture: String,
        public_key: Option<String>,
    ) -> Result<Self, PluginError> {
        ensure_no_links(&root)?;
        fs::create_dir_all(&root).map_err(|_| PluginError::Io)?;
        make_private_directory(&root)?;
        let root = checked_canonical(&root)?;
        let app_path = checked_canonical(&app_path)?;
        if !app_path.is_file() {
            return Err(PluginError::NeedsRebind);
        }
        let _registration_lock = registration_lock(&root.join(".registration.lock"))?;
        let registration_path = root.join("registration.json");
        let mut registrations: Registrations = if registration_path.exists() {
            read_json(&registration_path, MAX_MANIFEST)?
        } else {
            Registrations::default()
        };
        let installation_id = if let Some(binding) = registrations
            .applications
            .iter()
            .find(|binding| binding.app_path == app_path)
        {
            binding.installation_id
        } else {
            let id = Uuid::new_v4();
            registrations.applications.push(PluginBinding {
                schema_version: BINDING_SCHEMA_VERSION,
                app_path: app_path.clone(),
                installation_id: id,
                app_version: app_version.clone(),
            });
            atomic_json(&registration_path, &registrations)?;
            id
        };
        let manager = Self {
            inner: Arc::new(ManagerInner {
                root,
                app_path,
                app_version,
                architecture,
                public_key,
                installation_id,
            }),
        };
        drop(_registration_lock);
        for tool in ToolId::ALL {
            if manager.transaction_path(tool).exists() {
                // One busy or damaged plugin does not block the other tools.
                // Failed recovery remains visible in that plugin's status.
                let _ = manager.recover(tool);
            }
        }
        Ok(manager)
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    pub fn app_path(&self) -> &Path {
        &self.inner.app_path
    }

    pub fn installation_id(&self) -> Uuid {
        self.inner.installation_id
    }

    pub fn executable_path(&self, tool: ToolId) -> PathBuf {
        self.tool_dir(tool).join(tool.executable_name())
    }

    pub fn preview_package(&self, path: &Path) -> Result<VerifiedPlugin, PluginError> {
        let key = self
            .inner
            .public_key
            .as_deref()
            .ok_or(PluginError::Unconfigured)?;
        let file = File::open(path).map_err(|_| PluginError::Io)?;
        package_preflight(&file)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|_| PluginError::InvalidPackage)?;
        let mut names = HashSet::new();
        let mut manifest_bytes = None;
        let mut signature = None;
        let mut executable = None;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|_| PluginError::InvalidPackage)?;
            let name = entry.name().to_owned();
            let lower = name.to_ascii_lowercase();
            let executable_tool = ToolId::ALL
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
                || (name != "manifest.json" && name != "manifest.sig" && executable_tool.is_none())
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
                "manifest.sig" => signature = Some(bytes),
                _ => executable = Some((name, bytes)),
            }
        }
        let manifest_bytes = manifest_bytes.ok_or(PluginError::InvalidPackage)?;
        let signature = signature.ok_or(PluginError::InvalidPackage)?;
        verify_manifest(key, &manifest_bytes, &signature)?;
        let manifest: PluginManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|_| PluginError::InvalidPackage)?;
        manifest
            .validate_for(
                "windows",
                &self.inner.architecture,
                &self.inner.app_version,
                TOOL_COMMUNICATION_VERSION,
            )
            .map_err(|_| PluginError::Incompatible)?;
        let (name, executable) = executable.ok_or(PluginError::InvalidPackage)?;
        if name != manifest.executable {
            return Err(PluginError::InvalidPackage);
        }
        verify_digest(&manifest, &executable)?;
        Ok(VerifiedPlugin {
            manifest,
            manifest_bytes,
            signature,
            executable,
        })
    }

    /// Called only after the UI has shown this verified manifest and obtained
    /// installation/upgrade consent. The old version survives failed changes.
    pub fn install(&self, plugin: VerifiedPlugin) -> Result<(), PluginError> {
        let tool = plugin.manifest.tool_id;
        let _mutation = self.mutation_lock(tool)?;
        self.recover_locked(tool)?;
        plugin
            .manifest
            .validate_for(
                "windows",
                &self.inner.architecture,
                &self.inner.app_version,
                TOOL_COMMUNICATION_VERSION,
            )
            .map_err(|_| PluginError::Incompatible)?;
        let key = self
            .inner
            .public_key
            .as_deref()
            .ok_or(PluginError::Unconfigured)?;
        verify_manifest(key, &plugin.manifest_bytes, &plugin.signature)?;
        let signed_manifest: PluginManifest = serde_json::from_slice(&plugin.manifest_bytes)
            .map_err(|_| PluginError::InvalidPackage)?;
        if serde_json::to_vec(&signed_manifest).map_err(|_| PluginError::InvalidPackage)?
            != serde_json::to_vec(&plugin.manifest).map_err(|_| PluginError::InvalidPackage)?
        {
            return Err(PluginError::InvalidPackage);
        }
        verify_digest(&plugin.manifest, &plugin.executable)?;
        let destination = self.tool_dir(tool);
        ensure_no_links(&destination)?;
        if destination.exists() {
            if !self.tool_registered(tool)? {
                return Err(PluginError::Missing);
            }
            ensure_registered_entries_only(&destination, tool)?;
            // Reimport repairs a missing/corrupt executable, but never changes
            // the signed tool identity or an existing application binding.
            self.read_manifest_at(tool, &destination)?;
            // Do not silently change a binding when upgrading a plugin.
            let existing: PluginBinding =
                read_json(&destination.join("binding.json"), MAX_MANIFEST)?;
            if existing.app_path != self.inner.app_path
                || existing.installation_id != self.inner.installation_id
            {
                return Err(PluginError::NeedsRebind);
            }
        }
        let nonce = Uuid::new_v4();
        let transaction = Transaction {
            schema_version: 1,
            tool,
            stage: format!(".stage-{}-{nonce}", tool.as_str()),
            backup: format!(".backup-{}-{nonce}", tool.as_str()),
        };
        let stage = self.transaction_dir(&transaction.stage, tool, "stage")?;
        let backup = self.transaction_dir(&transaction.backup, tool, "backup")?;
        fs::create_dir(&stage).map_err(|_| PluginError::Io)?;
        make_private_directory(&stage)?;
        let prepared = (|| {
            write_new(&stage.join("manifest.json"), &plugin.manifest_bytes)?;
            write_new(&stage.join("manifest.sig"), &plugin.signature)?;
            write_new(&stage.join(tool.executable_name()), &plugin.executable)?;
            write_json_new(&stage.join("binding.json"), &self.current_binding())?;
            self.read_installed_at(tool, &stage, true)?;
            atomic_json(&self.transaction_path(tool), &transaction)
        })();
        if let Err(error) = prepared {
            let _ = remove_registered_dir(&stage, tool);
            return Err(error);
        }
        if destination.exists() && fs::rename(&destination, &backup).is_err() {
            let _ = remove_registered_dir(&stage, tool);
            let _ = fs::remove_file(self.transaction_path(tool));
            return Err(PluginError::Busy);
        }
        if fs::rename(&stage, &destination).is_err() {
            if backup.exists() {
                let _ = fs::rename(&backup, &destination);
            }
            let _ = remove_registered_dir(&stage, tool);
            let _ = fs::remove_file(self.transaction_path(tool));
            return Err(PluginError::Io);
        }
        if self.read_installed_at(tool, &destination, true).is_err() {
            let _ = remove_registered_dir(&destination, tool);
            if backup.exists() {
                let _ = fs::rename(&backup, &destination);
            }
            return Err(PluginError::Integrity);
        }
        self.register_tool(tool, true)?;
        if backup.exists() {
            remove_registered_dir(&backup, tool)?;
        }
        fs::remove_file(self.transaction_path(tool)).map_err(|_| PluginError::Io)?;
        Ok(())
    }

    pub fn verify_installed(&self, tool: ToolId) -> Result<InstalledPlugin, PluginError> {
        if !self.tool_registered(tool)? {
            return Err(PluginError::Missing);
        }
        self.read_installed_at(tool, &self.tool_dir(tool), true)
    }

    pub fn usable_path(&self, tool: ToolId) -> Result<PathBuf, PluginError> {
        Ok(self.verify_installed(tool)?.executable_path)
    }

    pub fn begin_use(&self, tool: ToolId) -> Result<PluginUseGuard, PluginError> {
        let lease = self.use_lock(tool)?;
        self.verify_installed(tool)?;
        Ok(PluginUseGuard { _lease: lease })
    }

    pub fn acquire_usage(&self, tool: ToolId) -> Result<PluginUseGuard, PluginError> {
        self.begin_use(tool)
    }

    pub fn remove(&self, tool: ToolId) -> Result<(), PluginError> {
        let _mutation = self.mutation_lock(tool)?;
        self.recover_locked(tool)?;
        let directory = self.tool_dir(tool);
        if !directory.exists() {
            self.register_tool(tool, false)?;
            return Ok(());
        }
        if !self.tool_registered(tool)? {
            return Err(PluginError::Missing);
        }
        remove_registered_dir(&directory, tool)?;
        self.register_tool(tool, false)
    }

    /// Explicit rebind for a moved portable installation. Never done by list,
    /// launch, import preview or an automatic upgrade.
    pub fn rebind(&self, tool: ToolId) -> Result<(), PluginError> {
        let _mutation = self.mutation_lock(tool)?;
        self.recover_locked(tool)?;
        if !self.tool_registered(tool)? {
            return Err(PluginError::Missing);
        }
        self.read_installed_at(tool, &self.tool_dir(tool), false)?
            .manifest
            .validate_for(
                "windows",
                &self.inner.architecture,
                &self.inner.app_version,
                TOOL_COMMUNICATION_VERSION,
            )
            .map_err(|_| PluginError::Incompatible)?;
        atomic_json(
            &self.tool_dir(tool).join("binding.json"),
            &self.current_binding(),
        )
    }

    pub fn recover(&self, tool: ToolId) -> Result<(), PluginError> {
        let _mutation = self.mutation_lock(tool)?;
        self.recover_locked(tool)
    }

    pub fn list(&self) -> Vec<PluginInfo> {
        ToolId::ALL
            .into_iter()
            .map(|tool| {
                let directory = self.tool_dir(tool);
                let binding: Option<PluginBinding> =
                    read_json(&directory.join("binding.json"), MAX_MANIFEST).ok();
                let installed = self.verify_installed(tool);
                let version = self
                    .read_installed_at(tool, &directory, false)
                    .ok()
                    .map(|installed| installed.manifest.version);
                let status = if self.transaction_path(tool).exists() {
                    PluginStatus::RecoveryRequired
                } else if self
                    .tool_registered(tool)
                    .is_ok_and(|registered| !registered)
                {
                    PluginStatus::NotInstalled
                } else {
                    match installed {
                        Ok(_) => {
                            if self.mutation_lock(tool).is_err() {
                                PluginStatus::Busy
                            } else {
                                PluginStatus::Available
                            }
                        }
                        Err(PluginError::Missing) if !directory.exists() => {
                            PluginStatus::NotInstalled
                        }
                        Err(PluginError::Missing) => PluginStatus::Missing,
                        Err(PluginError::Incompatible) => PluginStatus::Incompatible,
                        Err(PluginError::NeedsRebind) => PluginStatus::NeedsRebind,
                        Err(PluginError::Busy) => PluginStatus::Busy,
                        Err(_) => PluginStatus::Untrusted,
                    }
                };
                PluginInfo {
                    tool,
                    status,
                    version,
                    executable: self.executable_path(tool),
                    bound_app: binding.map(|b| b.app_path),
                }
            })
            .collect()
    }

    fn current_binding(&self) -> PluginBinding {
        PluginBinding {
            schema_version: BINDING_SCHEMA_VERSION,
            app_path: self.inner.app_path.clone(),
            installation_id: self.inner.installation_id,
            app_version: self.inner.app_version.clone(),
        }
    }

    fn tool_registered(&self, tool: ToolId) -> Result<bool, PluginError> {
        let registrations: Registrations =
            read_json(&self.inner.root.join("registration.json"), MAX_MANIFEST)?;
        Ok(registrations.plugins.contains(&tool))
    }

    fn register_tool(&self, tool: ToolId, installed: bool) -> Result<(), PluginError> {
        let _lock = registration_lock(&self.inner.root.join(".registration.lock"))?;
        let path = self.inner.root.join("registration.json");
        let mut registrations: Registrations = read_json(&path, MAX_MANIFEST)?;
        if installed && !registrations.plugins.contains(&tool) {
            registrations.plugins.push(tool);
        }
        if !installed {
            registrations
                .plugins
                .retain(|registered| *registered != tool);
        }
        atomic_json(&path, &registrations)
    }

    fn tool_dir(&self, tool: ToolId) -> PathBuf {
        self.inner.root.join(tool.as_str())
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
        require_current: bool,
    ) -> Result<InstalledPlugin, PluginError> {
        ensure_no_links(directory)?;
        if !directory.is_dir() {
            return Err(PluginError::Missing);
        }
        let manifest = self.read_manifest_at(tool, directory)?;
        let executable_path = directory.join(&manifest.executable);
        let bytes = read_limited(&executable_path, MAX_EXECUTABLE)?;
        verify_digest(&manifest, &bytes)?;
        let binding: PluginBinding = read_json(&directory.join("binding.json"), MAX_MANIFEST)?;
        if binding.schema_version != BINDING_SCHEMA_VERSION
            || binding.installation_id.is_nil()
            || !binding.app_path.is_absolute()
        {
            return Err(PluginError::InvalidPackage);
        }
        if require_current {
            manifest
                .validate_for(
                    "windows",
                    &self.inner.architecture,
                    &self.inner.app_version,
                    TOOL_COMMUNICATION_VERSION,
                )
                .map_err(|_| PluginError::Incompatible)?;
            if binding.app_path != self.inner.app_path
                || binding.installation_id != self.inner.installation_id
            {
                return Err(PluginError::NeedsRebind);
            }
            checked_canonical(&binding.app_path).map_err(|_| PluginError::NeedsRebind)?;
        }
        Ok(InstalledPlugin {
            manifest,
            executable_path,
            binding,
        })
    }

    fn read_manifest_at(
        &self,
        tool: ToolId,
        directory: &Path,
    ) -> Result<PluginManifest, PluginError> {
        let key = self
            .inner
            .public_key
            .as_deref()
            .ok_or(PluginError::Unconfigured)?;
        let manifest_bytes = read_limited(&directory.join("manifest.json"), MAX_MANIFEST)?;
        let signature = read_limited(&directory.join("manifest.sig"), MAX_SIGNATURE)?;
        verify_manifest(key, &manifest_bytes, &signature)?;
        let manifest: PluginManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|_| PluginError::InvalidPackage)?;
        manifest
            .validate()
            .map_err(|_| PluginError::InvalidPackage)?;
        if manifest.tool_id != tool || manifest.executable != tool.executable_name() {
            return Err(PluginError::InvalidPackage);
        }
        Ok(manifest)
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
        // Prefer a complete signed current version; otherwise restore only a
        // complete signed backup. An interrupted first install is discarded.
        if self.read_installed_at(tool, &destination, false).is_ok() {
            self.register_tool(tool, true)?;
            if backup.exists() {
                remove_registered_dir(&backup, tool)?;
            }
        } else if self.read_installed_at(tool, &backup, false).is_ok() {
            if destination.exists() {
                remove_registered_dir(&destination, tool)?;
            }
            fs::rename(&backup, &destination).map_err(|_| PluginError::Recovery)?;
            self.register_tool(tool, true)?;
        } else if self.read_installed_at(tool, &stage, false).is_ok() {
            // A repair may have had no complete old executable. Its confirmed,
            // fully verified staged replacement is then the recoverable version.
            if destination.exists() {
                remove_registered_dir(&destination, tool)?;
            }
            fs::rename(&stage, &destination).map_err(|_| PluginError::Recovery)?;
            self.register_tool(tool, true)?;
            if backup.exists() {
                remove_registered_dir(&backup, tool)?;
            }
        } else if destination.exists() || backup.exists() {
            return Err(PluginError::Recovery);
        }
        if stage.exists() {
            remove_registered_dir(&stage, tool)?;
        }
        fs::remove_file(transaction_path).map_err(|_| PluginError::Recovery)?;
        Ok(())
    }

    fn lease_path(&self, tool: ToolId) -> PathBuf {
        self.inner.root.join(format!(".use-{}.lock", tool.as_str()))
    }
    fn use_lock(&self, tool: ToolId) -> Result<File, PluginError> {
        open_lease(&self.lease_path(tool), false)
    }
    fn mutation_lock(&self, tool: ToolId) -> Result<MutationGuard, PluginError> {
        Ok(MutationGuard {
            _lease: open_lease(&self.lease_path(tool), true)?,
        })
    }
}

fn open_lease(path: &Path, exclusive: bool) -> Result<File, PluginError> {
    ensure_no_links(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Shared usage leases coexist; an exclusive mutation conflicts with
        // every usage lease. The kernel releases all leases after a crash.
        options.share_mode(if exclusive {
            0
        } else {
            0x00000001 | 0x00000002
        });
    }
    let file = options.open(path).map_err(|_| PluginError::Busy)?;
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

fn registration_lock(path: &Path) -> Result<File, PluginError> {
    // Startup and different plugins may briefly share the registration file.
    // Wait for that internal transaction without changing plugin busy semantics.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match open_lease(path, true) {
            Ok(file) => return Ok(file),
            Err(PluginError::Busy) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

fn verify_manifest(key: &str, bytes: &[u8], signature: &[u8]) -> Result<(), PluginError> {
    let signature = std::str::from_utf8(signature).map_err(|_| PluginError::Signature)?;
    let mut signed = PLUGIN_SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(bytes);
    pipit_updater::verify_detached_ed25519(key, signature, &signed)
        .map_err(|_| PluginError::Signature)
}

fn verify_digest(manifest: &PluginManifest, bytes: &[u8]) -> Result<(), PluginError> {
    let actual = format!("{:x}", Sha256::digest(bytes));
    if actual != manifest.sha256.to_ascii_lowercase() || bytes.is_empty() {
        return Err(PluginError::Integrity);
    }
    if bytes.len() < 64 || &bytes[..2] != b"MZ" {
        return Err(PluginError::InvalidPackage);
    }
    let pe_at = u32::from_le_bytes(
        bytes[60..64]
            .try_into()
            .map_err(|_| PluginError::InvalidPackage)?,
    ) as usize;
    let pe = bytes
        .get(pe_at..pe_at.checked_add(6).ok_or(PluginError::InvalidPackage)?)
        .ok_or(PluginError::InvalidPackage)?;
    if &pe[..4] != b"PE\0\0" {
        return Err(PluginError::InvalidPackage);
    }
    let machine = u16::from_le_bytes([pe[4], pe[5]]);
    if !matches!(
        (manifest.architecture.as_str(), machine),
        ("x86_64", 0x8664) | ("aarch64", 0xaa64)
    ) {
        return Err(PluginError::Incompatible);
    }
    Ok(())
}

// Reject oversized or unusually complex central directories before ZipArchive
// allocates metadata. Official packages have three flat entries and no comment.
fn package_preflight(file: &File) -> Result<(), PluginError> {
    let len = file.metadata().map_err(|_| PluginError::Io)?.len();
    if !(22..=MAX_PACKAGE).contains(&len) {
        return Err(if len > MAX_PACKAGE {
            PluginError::SizeLimit
        } else {
            PluginError::InvalidPackage
        });
    }
    let mut file = file.try_clone().map_err(|_| PluginError::Io)?;
    file.seek(SeekFrom::End(-22))
        .map_err(|_| PluginError::InvalidPackage)?;
    let mut end = [0u8; 22];
    file.read_exact(&mut end)
        .map_err(|_| PluginError::InvalidPackage)?;
    let u16_at = |at| u16::from_le_bytes([end[at], end[at + 1]]);
    let u32_at = |at| u32::from_le_bytes([end[at], end[at + 1], end[at + 2], end[at + 3]]);
    if &end[..4] != b"PK\x05\x06"
        || u16_at(4) != 0
        || u16_at(6) != 0
        || u16_at(8) != 3
        || u16_at(10) != 3
        || u16_at(20) != 0
    {
        return Err(PluginError::InvalidPackage);
    }
    let central_len = u32_at(12) as u64;
    let central_at = u32_at(16) as u64;
    if central_len > 2048 || central_at.checked_add(central_len) != Some(len - 22) {
        return Err(PluginError::InvalidPackage);
    }
    file.seek(SeekFrom::Start(central_at))
        .map_err(|_| PluginError::InvalidPackage)?;
    let mut central = vec![0; central_len as usize];
    file.read_exact(&mut central)
        .map_err(|_| PluginError::InvalidPackage)?;
    let mut at = 0;
    let mut raw_names = HashSet::new();
    for _ in 0..3 {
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
        // DOS directory and Windows reparse attributes cannot describe a
        // registered ordinary executable, manifest or detached signature.
        if read_u32(38) & (0x10 | 0x400) != 0 {
            return Err(PluginError::InvalidPackage);
        }
        let next = at + 46 + read_u16(28) + read_u16(30) + read_u16(32);
        if next > central.len() {
            return Err(PluginError::InvalidPackage);
        }
        let central_name = &central[at + 46..at + 46 + read_u16(28)];
        if !raw_names.insert(central_name.to_vec())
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
        // A drive/device prefix alone (notably \\?\C:) is not an openable
        // path. Inspect it after its RootDir has been appended.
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

fn make_private_directory(path: &Path) -> Result<(), PluginError> {
    #[cfg(windows)]
    pipit_plugin_ipc::windows::apply_private_directory_acl(path).map_err(|_| PluginError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| PluginError::Io)?;
    }
    Ok(())
}

fn checked_canonical(path: &Path) -> Result<PathBuf, PluginError> {
    ensure_no_links(path)?;
    fs::canonicalize(path).map_err(|_| PluginError::Missing)
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, PluginError> {
    ensure_no_links(path)?;
    let file = File::open(path).map_err(|error| {
        if is_file_busy(&error) {
            PluginError::Busy
        } else {
            match error.kind() {
                std::io::ErrorKind::NotFound => PluginError::Missing,
                std::io::ErrorKind::PermissionDenied => PluginError::Busy,
                _ => PluginError::Io,
            }
        }
    })?;
    let metadata = file.metadata().map_err(|_| PluginError::Io)?;
    if metadata.len() > limit {
        return Err(PluginError::SizeLimit);
    }
    if !metadata.is_file() {
        return Err(PluginError::InvalidPackage);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PluginError::Io)?;
    if bytes.len() as u64 > limit {
        return Err(PluginError::SizeLimit);
    }
    Ok(bytes)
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
        .map_err(|_| PluginError::Io)?;
    file.write_all(bytes).map_err(|_| PluginError::Io)?;
    file.sync_all().map_err(|_| PluginError::Io)
}

fn write_json_new<T: Serialize>(path: &Path, value: &T) -> Result<(), PluginError> {
    write_new(
        path,
        &serde_json::to_vec(value).map_err(|_| PluginError::Io)?,
    )
}

fn atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<(), PluginError> {
    ensure_no_links(path)?;
    let temporary = path.with_file_name(format!(".json-{}.tmp", Uuid::new_v4()));
    write_json_new(&temporary, value)?;
    // Windows std::fs::rename replaces an existing file atomically.
    if let Err(_error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(PluginError::Io);
    }
    Ok(())
}

fn remove_registered_dir(directory: &Path, tool: ToolId) -> Result<(), PluginError> {
    ensure_no_links(directory)?;
    // A locked executable is checked before deleting its registration.
    for name in std::iter::once(tool.executable_name()).chain(REGISTERED_FILES) {
        let path = directory.join(name);
        ensure_no_links(&path)?;
        if path.exists() {
            fs::remove_file(path).map_err(|_| PluginError::Busy)?;
        }
    }
    // Unknown files remain untouched; never recursively delete a plugin path.
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(_) => Err(PluginError::Io),
    }
}

fn ensure_registered_entries_only(directory: &Path, tool: ToolId) -> Result<(), PluginError> {
    for entry in fs::read_dir(directory).map_err(|_| PluginError::Io)? {
        let entry = entry.map_err(|_| PluginError::Io)?;
        let name = entry.file_name();
        if !REGISTERED_FILES
            .into_iter()
            .chain(std::iter::once(tool.executable_name()))
            .any(|allowed| name == std::ffi::OsStr::new(allowed))
        {
            return Err(PluginError::UnsafePath);
        }
        ensure_no_links(&entry.path())?;
        if !entry.file_type().map_err(|_| PluginError::Io)?.is_file() {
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
                bound_app: info.bound_app,
                status: match info.status {
                    PluginStatus::NotInstalled => Status::NotInstalled,
                    PluginStatus::Available => Status::Ready,
                    PluginStatus::Busy => Status::Busy,
                    PluginStatus::Missing => Status::Missing,
                    PluginStatus::Untrusted => {
                        if self.inner.public_key.is_none() {
                            Status::Unconfigured
                        } else {
                            Status::Invalid
                        }
                    }
                    PluginStatus::Incompatible => Status::Incompatible,
                    PluginStatus::NeedsRebind => Status::BindingChanged,
                    PluginStatus::RecoveryRequired => Status::Invalid,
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
        let verified = PluginManager::preview_package(self, source).map_err(service_error)?;
        Ok(pipit_core::external_plugin_service::PluginPreview {
            manifest: verified.manifest,
            source: source.to_owned(),
        })
    }

    fn install(
        &self,
        preview: &pipit_core::external_plugin_service::PluginPreview,
    ) -> Result<(), pipit_core::external_plugin_service::PluginError> {
        use pipit_core::external_plugin_service::PluginError as Error;
        let verified =
            PluginManager::preview_package(self, &preview.source).map_err(service_error)?;
        if serde_json::to_vec(&verified.manifest).map_err(|_| Error::InvalidPackage)?
            != serde_json::to_vec(&preview.manifest).map_err(|_| Error::InvalidPackage)?
        {
            return Err(Error::InvalidPackage);
        }
        PluginManager::install(self, verified).map_err(service_error)
    }

    fn remove(&self, tool: ToolId) -> Result<(), pipit_core::external_plugin_service::PluginError> {
        PluginManager::remove(self, tool).map_err(service_error)
    }
    fn rebind(&self, tool: ToolId) -> Result<(), pipit_core::external_plugin_service::PluginError> {
        PluginManager::rebind(self, tool).map_err(service_error)
    }
    fn usable_path(
        &self,
        tool: ToolId,
    ) -> Result<PathBuf, pipit_core::external_plugin_service::PluginError> {
        PluginManager::usable_path(self, tool).map_err(service_error)
    }
}

fn service_error(error: PluginError) -> pipit_core::external_plugin_service::PluginError {
    use pipit_core::external_plugin_service::PluginError as Error;
    match error {
        PluginError::Unconfigured => Error::Unconfigured,
        PluginError::InvalidPackage => Error::InvalidPackage,
        PluginError::SizeLimit => Error::SizeLimit,
        PluginError::Signature => Error::InvalidSignature,
        PluginError::Integrity => Error::Integrity,
        PluginError::Incompatible => Error::Incompatible,
        PluginError::UnsafePath => Error::UnsafePath,
        PluginError::Busy => Error::Busy,
        PluginError::Missing => Error::NotInstalled,
        PluginError::NeedsRebind => Error::BindingChanged,
        PluginError::Recovery | PluginError::Io => Error::Io,
    }
}

#[cfg(test)]
mod tests;
