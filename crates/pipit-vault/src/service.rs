use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pipit_core::ai_settings::AiProvider;
use pipit_core::{
    AuthMethod, CredentialRecord, DuplicatePolicy, HostGroup, HostProfile, ImportAction,
    ImportPlan, ImportReport, ImportTarget, KnownHostRecord, NoteFolder, NoteRecord,
    PortableBundle, ProtocolConfig, ProxyJumpSpec, SnippetFolder, SnippetRecord, TunnelRule,
    VaultEvent, VaultRecordKind, VaultRecordMeta, VaultStatus, strip_host_password,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::biometric::{BiometricStore, SystemBiometricStore};
use crate::crypto::{KEY_LEN, KdfParams, SALT_LEN, VAULT_HEADER_VERSION, VaultCrypto, VaultHeader};
use crate::device_unlock::{DeviceUnlockStore, SystemDeviceUnlockStore};
use crate::error::{VaultError, VaultResult};
use crate::store::{LocalSyncState, StoredRecordRow, VaultStore};

mod library_order;
pub use library_order::{LibraryEntry, LibraryOrder, LibraryPlacement};

const WEBDAV_PASSWORD: &str = "webdav_password";
const BIOMETRIC_BINDING: &str = "biometric_binding_v2";
const BIOMETRIC_TOKEN_MAGIC: &[u8] = b"PipitBio1";
const DEVICE_AUTO_UNLOCK_MAGIC: &[u8] = b"PipitAuto1";
const MCP_FIXED_TOKEN_SECRET: &str = "mcp_fixed_token";
const AI_PROVIDER_SECRET_PREFIX: &str = "ai_provider:";
pub const MIN_MASTER_PASSWORD_CHARS: usize = 6;

/// Request parameters for atomically committing a parsed `ImportReport` into the Vault.
#[derive(Debug, Clone)]
pub struct VaultImportRequest {
    pub report: ImportReport,
    pub duplicate_policy: DuplicatePolicy,
    pub save_passwords: bool,
    pub wrap_in_root_group: Option<String>,
}

/// Summary returned after committing imported hosts and groups into the Vault.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultImportSummary {
    pub hosts_added: usize,
    pub hosts_overwritten: usize,
    pub hosts_skipped: usize,
    pub groups_created: usize,
    pub passwords_saved: usize,
}

/// Identifies one authentication request. Locking or canceling invalidates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultUnlockAttempt {
    service_id: Uuid,
    generation: u64,
}

/// Verified key material waiting for the caller to accept the result.
/// Dropping it wipes the key and decrypted records without unlocking the Vault.
pub struct PreparedVaultUnlock {
    attempt: VaultUnlockAttempt,
    state: UnlockedState,
    initialize: bool,
}

/// Complete syncable snapshot of Vault records (including soft-delete tombstones)
/// used by `pipit-sync` WebDAV Scheme B+ container encoding and 3-way merge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSyncSnapshot {
    pub groups: HashMap<Uuid, HostGroup>,
    pub hosts: HashMap<Uuid, HostProfile>,
    /// Manual drag order for the host list, owned by the Settings store and
    /// synchronized together with hosts.
    #[serde(default)]
    pub host_manual_order: Vec<Uuid>,
    pub credentials: HashMap<Uuid, CredentialRecord>,
    pub known_hosts: HashMap<Uuid, KnownHostRecord>,
    pub tunnels: HashMap<Uuid, TunnelRule>,
    pub snippets: HashMap<Uuid, SnippetRecord>,
    #[serde(default)]
    pub snippet_folders: HashMap<Uuid, SnippetFolder>,
    #[serde(default)]
    pub notes: HashMap<Uuid, NoteRecord>,
    #[serde(default)]
    pub note_folders: HashMap<Uuid, NoteFolder>,
    #[serde(default)]
    pub ai_providers: BTreeMap<Uuid, AiProvider>,
    #[serde(default)]
    pub ai_active_provider: Option<Uuid>,
    #[serde(default)]
    pub ai_secrets: BTreeMap<Uuid, SyncedSecret>,
    #[serde(default)]
    pub mcp_fixed_token: Option<SyncedSecret>,
}

/// Secret bytes that may travel inside the encrypted sync snapshot.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedSecret(Vec<u8>);

impl SyncedSecret {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SyncedSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

impl Drop for SyncedSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Default vault path (`PipitTerm/vault.db` under `dirs::data_local_dir()`).
pub fn default_vault_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PipitTerm")
        .join("vault.db")
}

struct UnlockedState {
    dek: Zeroizing<[u8; KEY_LEN]>,
    header: VaultHeader,
    groups: HashMap<Uuid, HostGroup>,
    hosts: HashMap<Uuid, HostProfile>,
    credentials: HashMap<Uuid, CredentialRecord>,
    known_hosts: HashMap<Uuid, KnownHostRecord>,
    tunnels: HashMap<Uuid, TunnelRule>,
    snippets: HashMap<Uuid, SnippetRecord>,
    snippet_folders: HashMap<Uuid, SnippetFolder>,
    notes: HashMap<Uuid, NoteRecord>,
    note_folders: HashMap<Uuid, NoteFolder>,
    library_orders: library_order::Orders,
    last_activity: Instant,
}

fn validate_group_parent(
    state: &UnlockedState,
    id: Uuid,
    parent_id: Option<Uuid>,
) -> VaultResult<()> {
    let Some(parent) = parent_id else {
        return Ok(());
    };
    if parent == id {
        return Err(VaultError::InvalidGroupHierarchy);
    }
    if !state
        .groups
        .get(&parent)
        .is_some_and(|group| !group.meta.is_deleted())
    {
        return Err(VaultError::NotFound(parent.to_string()));
    }
    let mut cursor = Some(parent);
    let mut visited = 0usize;
    while let Some(current) = cursor {
        if current == id {
            return Err(VaultError::InvalidGroupHierarchy);
        }
        visited += 1;
        if visited > state.groups.len() {
            break;
        }
        cursor = state
            .groups
            .get(&current)
            .filter(|group| !group.meta.is_deleted())
            .and_then(|group| group.parent_id);
    }
    Ok(())
}

fn sort_group_siblings(groups: &mut [HostGroup]) {
    groups.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.meta.id.cmp(&b.meta.id))
    });
}

fn remap_import_jumps(host: &mut HostProfile, ids: &HashMap<Uuid, Uuid>) -> VaultResult<()> {
    let remap = |id: &mut Uuid| -> VaultResult<()> {
        *id = ids
            .get(id)
            .copied()
            .filter(|dest| *dest != host.meta.id)
            .ok_or_else(|| VaultError::InvalidImportJump(host.name.clone()))?;
        Ok(())
    };
    let jumps = match &mut host.protocol {
        ProtocolConfig::Ssh(ssh) => &mut ssh.proxy_jump,
        ProtocolConfig::Mosh(mosh) => &mut mosh.ssh.proxy_jump,
        ProtocolConfig::Rdp(rdp) => return rdp.via_ssh_jump.as_mut().map_or(Ok(()), remap),
        ProtocolConfig::Vnc(vnc) => return vnc.via_ssh_jump.as_mut().map_or(Ok(()), remap),
        _ => return Ok(()),
    };
    for jump in jumps {
        if let ProxyJumpSpec::HostId(id) = jump {
            remap(id)?;
        }
    }
    Ok(())
}

impl UnlockedState {
    fn plan_host_import(
        &self,
        report: &ImportReport,
        policy: DuplicatePolicy,
        choices: &HashMap<usize, ImportTarget>,
    ) -> ImportPlan {
        let active = self.hosts.values().filter(|host| !host.meta.is_deleted());
        ImportPlan::build(&report.hosts, active, policy, choices)
    }

    fn zeroize_all(&mut self) {
        self.dek.zeroize();
        for host in self.hosts.values_mut() {
            host.zeroize();
        }
        for cred in self.credentials.values_mut() {
            cred.zeroize();
        }
        for snippet in self.snippets.values_mut() {
            snippet.zeroize();
        }
        self.groups.clear();
        self.hosts.clear();
        self.credentials.clear();
        self.known_hosts.clear();
        self.tunnels.clear();
        self.snippets.clear();
        for folder in self.snippet_folders.values_mut() {
            folder.name.zeroize();
        }
        self.snippet_folders.clear();
        for note in self.notes.values_mut() {
            note.title.zeroize();
            note.tags.zeroize();
            note.body_markdown.zeroize();
        }
        for folder in self.note_folders.values_mut() {
            folder.name.zeroize();
        }
        self.notes.clear();
        self.note_folders.clear();
    }
}

impl Drop for UnlockedState {
    fn drop(&mut self) {
        self.zeroize_all();
    }
}

/// Thread-safe zero-knowledge encrypted Vault service.
pub struct VaultService {
    store: Mutex<VaultStore>,
    kdf_params: KdfParams,
    idle_lock_timeout: Mutex<Option<Duration>>,
    unlocked: Mutex<Option<UnlockedState>>,
    service_id: Uuid,
    unlock_generation: AtomicU64,
    read_epoch: Arc<AtomicU64>,
    history_stores: Mutex<Vec<std::sync::Weak<crate::LocalHistoryStore>>>,
    biometric_store: Arc<dyn BiometricStore>,
    biometric_operations: Mutex<()>,
    biometric_revoked: AtomicBool,
    device_unlock_store: Arc<dyn DeviceUnlockStore>,
    events_tx: broadcast::Sender<VaultEvent>,
}

impl Drop for VaultService {
    fn drop(&mut self) {
        self.advance_read_epoch(false);
        self.revoke_history_stores();
    }
}

impl VaultService {
    /// Open a persistent Vault at `path`.
    pub fn open(path: &Path) -> VaultResult<Self> {
        Self::open_with_options(
            VaultStore::open(path)?,
            KdfParams::default(),
            Some(Duration::from_secs(15 * 60)),
        )
    }

    /// Construct a VaultService with a custom store and KDF parameters.
    pub fn open_with_options(
        store: VaultStore,
        kdf_params: KdfParams,
        idle_lock_timeout: Option<Duration>,
    ) -> VaultResult<Self> {
        Self::open_with_biometric_store(
            store,
            kdf_params,
            idle_lock_timeout,
            Arc::new(SystemBiometricStore),
        )
    }

    pub fn open_with_biometric_store(
        store: VaultStore,
        kdf_params: KdfParams,
        idle_lock_timeout: Option<Duration>,
        biometric_store: Arc<dyn BiometricStore>,
    ) -> VaultResult<Self> {
        Self::open_with_unlock_stores(
            store,
            kdf_params,
            idle_lock_timeout,
            biometric_store,
            Arc::new(SystemDeviceUnlockStore),
        )
    }

    pub fn open_with_unlock_stores(
        store: VaultStore,
        kdf_params: KdfParams,
        idle_lock_timeout: Option<Duration>,
        biometric_store: Arc<dyn BiometricStore>,
        device_unlock_store: Arc<dyn DeviceUnlockStore>,
    ) -> VaultResult<Self> {
        let (events_tx, _) = broadcast::channel(64);
        Ok(Self {
            store: Mutex::new(store),
            kdf_params,
            idle_lock_timeout: Mutex::new(idle_lock_timeout),
            unlocked: Mutex::new(None),
            service_id: Uuid::new_v4(),
            unlock_generation: AtomicU64::new(0),
            read_epoch: Arc::new(AtomicU64::new(0)),
            history_stores: Mutex::new(Vec::new()),
            biometric_store,
            biometric_operations: Mutex::new(()),
            biometric_revoked: AtomicBool::new(false),
            device_unlock_store,
            events_tx,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<VaultEvent> {
        self.events_tx.subscribe()
    }

    /// Odd epochs are readable. Lock/unlock and snippet changes invalidate old
    /// snapshots immediately, without requiring the GPUI event bridge to run.
    pub fn read_epoch(&self) -> Arc<AtomicU64> {
        self.read_epoch.clone()
    }

    pub(crate) fn register_history_store(&self, store: std::sync::Weak<crate::LocalHistoryStore>) {
        self.history_stores.lock().push(store);
    }

    fn revoke_history_stores(&self) {
        self.history_stores.lock().retain(|store| {
            if let Some(store) = store.upgrade() {
                store.revoke();
                true
            } else {
                false
            }
        });
    }

    pub fn local_history_vault_id(&self) -> VaultResult<Uuid> {
        self.unlocked
            .lock()
            .as_ref()
            .map(|state| state.header.vault_id)
            .ok_or(VaultError::Locked)
    }

    pub(crate) fn wrap_history_key(&self, name: &str, key: &[u8]) -> VaultResult<Vec<u8>> {
        let guard = self.unlocked.lock();
        VaultCrypto::encrypt_local_secret(&guard.as_ref().ok_or(VaultError::Locked)?.dek, name, key)
    }

    pub(crate) fn unwrap_history_key(
        &self,
        name: &str,
        ciphertext: &[u8],
    ) -> VaultResult<Zeroizing<Vec<u8>>> {
        let guard = self.unlocked.lock();
        VaultCrypto::decrypt_local_secret(
            &guard.as_ref().ok_or(VaultError::Locked)?.dek,
            name,
            ciphertext,
        )
    }

    fn advance_read_epoch(&self, unlocked: bool) {
        let _ = self
            .read_epoch
            .try_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                let next = epoch.wrapping_add(2);
                Some(if (next & 1 == 1) == unlocked {
                    next
                } else {
                    next.wrapping_add(1)
                })
            });
    }

    pub fn status(&self) -> VaultStatus {
        if self.unlocked.lock().is_some() {
            return VaultStatus::Unlocked;
        }
        match self.store.lock().load_header() {
            Ok(Some(_)) => VaultStatus::Locked,
            _ => VaultStatus::Uninitialized,
        }
    }

    /// Initialize a brand-new encrypted vault with a Master Password.
    pub fn initialize(&self, master_password: &str) -> VaultResult<()> {
        let attempt = self.begin_unlock_attempt();
        let prepared = self.prepare_initialize(attempt, master_password)?;
        self.complete_unlock(prepared)
    }

    /// Start an authentication request, superseding any older request.
    pub fn begin_unlock_attempt(&self) -> VaultUnlockAttempt {
        let _guard = self.unlocked.lock();
        VaultUnlockAttempt {
            service_id: self.service_id,
            generation: self.unlock_generation.fetch_add(1, Ordering::SeqCst) + 1,
        }
    }

    /// Cancel pending authentication without disturbing an authenticated session.
    pub fn invalidate_unlock_attempts(&self) {
        let _guard = self.unlocked.lock();
        self.unlock_generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn cancel_unlock_attempt(&self, attempt: VaultUnlockAttempt) {
        let _guard = self.unlocked.lock();
        if self.check_unlock_attempt(attempt).is_ok() {
            self.unlock_generation.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn biometric_binding(header: &VaultHeader) -> VaultResult<[u8; 32]> {
        Ok(Sha256::digest(header.vault_id.as_bytes()).into())
    }

    /// Non-secret local enrollment marker for the OS-protected device token.
    pub fn has_biometric_unlock(&self) -> bool {
        if self.biometric_revoked.load(Ordering::SeqCst) {
            return false;
        }
        let store = self.store.lock();
        let Ok(Some(header)) = store.load_header() else {
            return false;
        };
        let Ok(binding) = Self::biometric_binding(&header) else {
            return false;
        };
        store
            .get_local_secret(BIOMETRIC_BINDING)
            .ok()
            .flatten()
            .is_some_and(|value| value == binding)
    }

    /// Explicit enrollment confirms the current master password, then hands the
    /// device-bound Vault data key (DEK) to the OS. The DEK is independent of
    /// the master-password wrapper, so rotating the master password does not
    /// invalidate biometric quick unlock. Run on a worker because OS verification
    /// can prompt.
    pub fn enable_biometric_unlock(
        &self,
        attempt: VaultUnlockAttempt,
        password: &str,
    ) -> VaultResult<()> {
        let _operation = self.biometric_operations.lock();
        self.check_unlock_attempt(attempt)?;
        let header = self
            .unlocked
            .lock()
            .as_ref()
            .ok_or(VaultError::Locked)?
            .header
            .clone();
        let kek = VaultCrypto::derive_kek(password, &header.salt, header.kdf)?;
        let dek = VaultCrypto::unwrap_dek(
            &kek,
            &header.dek_nonce,
            &header.wrapped_dek,
            header.vault_id,
            header.version,
        )?;
        let binding = Self::biometric_binding(&header)?;
        let mut token = Zeroizing::new(Vec::with_capacity(BIOMETRIC_TOKEN_MAGIC.len() + 64));
        token.extend_from_slice(BIOMETRIC_TOKEN_MAGIC);
        token.extend_from_slice(&binding);
        token.extend_from_slice(dek.as_ref());
        self.check_unlock_attempt(attempt)?;
        let result = (|| {
            self.biometric_store.save(header.vault_id, &token)?;
            let guard = self.unlocked.lock();
            self.check_unlock_attempt(attempt)?;
            if guard.as_ref().is_none_or(|state| state.header != header) {
                return Err(VaultError::Canceled);
            }
            self.store
                .lock()
                .put_local_secret(BIOMETRIC_BINDING, &binding)?;
            self.biometric_revoked.store(false, Ordering::SeqCst);
            Ok(())
        })();
        if result.is_err() {
            self.biometric_revoked.store(true, Ordering::SeqCst);
            let _ = self.store.lock().delete_local_secret(BIOMETRIC_BINDING);
            let _ = self.biometric_store.revoke(header.vault_id);
        }
        result
    }

    /// Delete the authorization marker first so a failed OS deletion never
    /// permits this process to use a revoked shortcut.
    pub fn revoke_biometric_unlock(&self) -> VaultResult<()> {
        self.biometric_revoked.store(true, Ordering::SeqCst);
        let vault_id = {
            let store = self.store.lock();
            let enrolled = store.get_local_secret(BIOMETRIC_BINDING)?.is_some();
            store.delete_local_secret(BIOMETRIC_BINDING)?;
            if !enrolled {
                return Ok(());
            }
            store.load_header()?.map(|header| header.vault_id)
        };
        if let Some(vault_id) = vault_id {
            let _operation = self.biometric_operations.lock();
            self.biometric_store.revoke(vault_id)?;
        }
        Ok(())
    }

    fn encode_device_token(vault_id: Uuid, dek: &[u8; KEY_LEN]) -> Zeroizing<Vec<u8>> {
        let mut token = Zeroizing::new(Vec::with_capacity(
            DEVICE_AUTO_UNLOCK_MAGIC.len() + 16 + KEY_LEN,
        ));
        token.extend_from_slice(DEVICE_AUTO_UNLOCK_MAGIC);
        token.extend_from_slice(vault_id.as_bytes());
        token.extend_from_slice(dek);
        token
    }

    fn decode_device_token(token: &[u8], vault_id: Uuid) -> Option<Zeroizing<[u8; KEY_LEN]>> {
        let magic_len = DEVICE_AUTO_UNLOCK_MAGIC.len();
        if token.len() != magic_len + 16 + KEY_LEN
            || !token.starts_with(DEVICE_AUTO_UNLOCK_MAGIC)
            || &token[magic_len..magic_len + 16] != vault_id.as_bytes()
        {
            return None;
        }
        token[magic_len + 16..].try_into().ok().map(Zeroizing::new)
    }

    /// Enroll the current device key in the OS credential store so a later
    /// launch can unlock the Vault silently while workspace locking is off.
    pub fn enable_device_auto_unlock(&self) -> VaultResult<()> {
        let (vault_id, dek) = {
            let guard = self.unlocked.lock();
            let state = guard.as_ref().ok_or(VaultError::Locked)?;
            (state.header.vault_id, state.dek.clone())
        };
        let token = Self::encode_device_token(vault_id, &dek);
        self.device_unlock_store.save(vault_id, &token)?;
        let stored = self.device_unlock_store.load(vault_id)?;
        if stored.as_deref().map(|bytes| bytes.as_slice()) != Some(token.as_slice()) {
            let _ = self.device_unlock_store.revoke(vault_id);
            return Err(VaultError::Storage(
                "device auto-unlock token verification failed".into(),
            ));
        }
        Ok(())
    }

    pub fn has_device_auto_unlock(&self) -> bool {
        let Ok(Some(header)) = self.store.lock().load_header() else {
            return false;
        };
        self.device_unlock_store
            .load(header.vault_id)
            .ok()
            .flatten()
            .is_some_and(|token| Self::decode_device_token(&token, header.vault_id).is_some())
    }

    pub fn revoke_device_auto_unlock(&self) -> VaultResult<()> {
        if let Some(header) = self.store.lock().load_header()? {
            self.device_unlock_store.revoke(header.vault_id)?;
        }
        Ok(())
    }

    /// Attempt a silent unlock from the OS credential store. Returns `true`
    /// when the Vault is unlocked afterwards. Missing or stale tokens are
    /// removed and reported as `Ok(false)` so the UI can fall back to the
    /// master-password gate.
    pub fn try_device_auto_unlock(&self) -> VaultResult<bool> {
        let header = match self.store.lock().load_header()? {
            Some(header) => header,
            None => return Ok(false),
        };
        let token = match self.device_unlock_store.load(header.vault_id) {
            Ok(Some(token)) => token,
            Ok(None) => return Ok(false),
            Err(_) => return Ok(false),
        };
        let Some(dek) = Self::decode_device_token(&token, header.vault_id) else {
            let _ = self.device_unlock_store.revoke(header.vault_id);
            return Ok(false);
        };
        let state = match self.load_unlocked_state(header.clone(), dek) {
            Ok(state) => state,
            Err(_) => {
                let _ = self.device_unlock_store.revoke(header.vault_id);
                return Ok(false);
            }
        };
        let mut guard = self.unlocked.lock();
        if guard.is_some() {
            return Ok(true);
        }
        let current = self
            .store
            .lock()
            .load_header()?
            .ok_or(VaultError::Uninitialized)?;
        if current != header {
            return Ok(false);
        }
        let mut state = state;
        state.last_activity = Instant::now();
        *guard = Some(state);
        self.advance_read_epoch(true);
        self.unlock_generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.events_tx.send(VaultEvent::Unlocked);
        Ok(true)
    }

    pub fn prepare_unlock_with_biometric(
        &self,
        attempt: VaultUnlockAttempt,
    ) -> VaultResult<PreparedVaultUnlock> {
        let result = (|| {
            let _operation = self.biometric_operations.lock();
            self.check_unlock_attempt(attempt)?;
            if !self.has_biometric_unlock() {
                return Err(VaultError::BiometricUnavailable);
            }
            let header = self
                .store
                .lock()
                .load_header()?
                .ok_or(VaultError::Uninitialized)?;
            let token = self.biometric_store.load(header.vault_id)?;
            self.check_unlock_attempt(attempt)?;
            let magic_len = BIOMETRIC_TOKEN_MAGIC.len();
            if token.len() != magic_len + 64
                || !token.starts_with(BIOMETRIC_TOKEN_MAGIC)
                || token[magic_len..magic_len + 32] != Self::biometric_binding(&header)?
            {
                return Err(VaultError::BiometricUnavailable);
            }
            let dek = Zeroizing::new(
                <[u8; KEY_LEN]>::try_from(&token[magic_len + 32..])
                    .map_err(|_| VaultError::BiometricUnavailable)?,
            );
            let state = self.load_unlocked_state(header, dek)?;
            self.check_unlock_attempt(attempt)?;
            Ok(PreparedVaultUnlock {
                attempt,
                state,
                initialize: false,
            })
        })();
        if result.is_err() && self.check_unlock_attempt(attempt).is_ok() {
            let _ = self.revoke_biometric_unlock();
        }
        result
    }

    fn check_unlock_attempt(&self, attempt: VaultUnlockAttempt) -> VaultResult<()> {
        if attempt.service_id != self.service_id
            || attempt.generation != self.unlock_generation.load(Ordering::SeqCst)
        {
            return Err(VaultError::Canceled);
        }
        Ok(())
    }

    /// Verify the Master Password of an already unlocked Vault without touching
    /// its in-memory state. Used by the UI-only lock, which keeps the key
    /// material loaded while hiding the workspace behind a password prompt.
    pub fn verify_master_password(
        &self,
        attempt: VaultUnlockAttempt,
        master_password: &str,
    ) -> VaultResult<()> {
        self.check_unlock_attempt(attempt)?;
        if master_password.is_empty() {
            return Err(VaultError::InvalidPassword);
        }
        let header = {
            let guard = self.unlocked.lock();
            guard.as_ref().ok_or(VaultError::Locked)?.header.clone()
        };
        let kek = VaultCrypto::derive_kek(master_password, &header.salt, header.kdf)?;
        let verified = VaultCrypto::unwrap_dek(
            &kek,
            &header.dek_nonce,
            &header.wrapped_dek,
            header.vault_id,
            header.version,
        );
        if self
            .unlocked
            .lock()
            .as_ref()
            .is_none_or(|state| state.header != header)
        {
            return Err(VaultError::Canceled);
        }
        self.check_unlock_attempt(attempt)?;
        verified.map(|_| ())
    }

    /// Verify an enrolled OS biometric shortcut against an already unlocked
    /// Vault without reloading any record. Mirrors `verify_master_password`.
    pub fn verify_biometric_unlock(&self, attempt: VaultUnlockAttempt) -> VaultResult<()> {
        let _operation = self.biometric_operations.lock();
        self.check_unlock_attempt(attempt)?;
        if !self.has_biometric_unlock() {
            return Err(VaultError::BiometricUnavailable);
        }
        let header = {
            let guard = self.unlocked.lock();
            guard.as_ref().ok_or(VaultError::Locked)?.header.clone()
        };
        let token = self.biometric_store.load(header.vault_id)?;
        self.check_unlock_attempt(attempt)?;
        let magic_len = BIOMETRIC_TOKEN_MAGIC.len();
        if token.len() != magic_len + 64
            || !token.starts_with(BIOMETRIC_TOKEN_MAGIC)
            || token[magic_len..magic_len + 32] != Self::biometric_binding(&header)?
        {
            return Err(VaultError::BiometricUnavailable);
        }
        let stored_dek = Zeroizing::new(
            <[u8; KEY_LEN]>::try_from(&token[magic_len + 32..])
                .map_err(|_| VaultError::BiometricUnavailable)?,
        );
        let verified = self
            .unlocked
            .lock()
            .as_ref()
            .filter(|state| state.header == header)
            .map(|state| state.dek.as_ref() == stored_dek.as_ref())
            .ok_or(VaultError::Canceled)?;
        if !verified {
            return Err(VaultError::BiometricUnavailable);
        }
        self.check_unlock_attempt(attempt)?;
        Ok(())
    }

    /// Derive a new Vault on a worker thread. No data is written until accepted.
    pub fn prepare_initialize(
        &self,
        attempt: VaultUnlockAttempt,
        master_password: &str,
    ) -> VaultResult<PreparedVaultUnlock> {
        self.check_unlock_attempt(attempt)?;
        if master_password.chars().count() < MIN_MASTER_PASSWORD_CHARS {
            return Err(VaultError::InvalidPassword);
        }
        if self.store.lock().load_header()?.is_some() {
            return Err(VaultError::AlreadyInitialized);
        }

        let vault_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();
        let salt = VaultCrypto::random_bytes::<SALT_LEN>();
        let dek = VaultCrypto::generate_dek();
        let kek = VaultCrypto::derive_kek(master_password, &salt, self.kdf_params)?;
        let (dek_nonce, wrapped_dek) =
            VaultCrypto::wrap_dek(&kek, &dek, vault_id, VAULT_HEADER_VERSION)?;

        let header = VaultHeader {
            version: VAULT_HEADER_VERSION,
            vault_id,
            device_id,
            kdf: self.kdf_params,
            salt,
            dek_nonce,
            wrapped_dek,
        };
        let state = UnlockedState {
            dek,
            header,
            groups: HashMap::new(),
            hosts: HashMap::new(),
            credentials: HashMap::new(),
            known_hosts: HashMap::new(),
            tunnels: HashMap::new(),
            snippets: HashMap::new(),
            snippet_folders: HashMap::new(),
            notes: HashMap::new(),
            note_folders: HashMap::new(),
            library_orders: HashMap::new(),
            last_activity: Instant::now(),
        };
        self.check_unlock_attempt(attempt)?;
        Ok(PreparedVaultUnlock {
            attempt,
            state,
            initialize: true,
        })
    }

    /// Unlock an existing vault with the Master Password.
    pub fn unlock_with_password(&self, master_password: &str) -> VaultResult<()> {
        let attempt = self.begin_unlock_attempt();
        let prepared = self.prepare_unlock_with_password(attempt, master_password)?;
        self.complete_unlock(prepared)
    }

    /// Verify and decrypt on a worker thread, without changing the locked state.
    pub fn prepare_unlock_with_password(
        &self,
        attempt: VaultUnlockAttempt,
        master_password: &str,
    ) -> VaultResult<PreparedVaultUnlock> {
        self.check_unlock_attempt(attempt)?;
        if master_password.is_empty() {
            return Err(VaultError::InvalidPassword);
        }
        let header = self
            .store
            .lock()
            .load_header()?
            .ok_or(VaultError::Uninitialized)?;
        let kek = VaultCrypto::derive_kek(master_password, &header.salt, header.kdf)?;
        let dek = VaultCrypto::unwrap_dek(
            &kek,
            &header.dek_nonce,
            &header.wrapped_dek,
            header.vault_id,
            header.version,
        )?;
        let state = self.load_unlocked_state(header, dek)?;
        self.check_unlock_attempt(attempt)?;
        Ok(PreparedVaultUnlock {
            attempt,
            state,
            initialize: false,
        })
    }

    /// Accept a verified result only if it still belongs to the active request.
    pub fn complete_unlock(&self, mut prepared: PreparedVaultUnlock) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        self.check_unlock_attempt(prepared.attempt)?;
        let store = self.store.lock();
        if prepared.initialize {
            if store.load_header()?.is_some() {
                return Err(VaultError::AlreadyInitialized);
            }
            store.save_header(&prepared.state.header)?;
        } else {
            let header = store.load_header()?.ok_or(VaultError::Uninitialized)?;
            // A password rotation by another service must invalidate this key too.
            if header != prepared.state.header {
                return Err(VaultError::Canceled);
            }
        }
        drop(store);
        prepared.state.last_activity = Instant::now();
        *guard = Some(prepared.state);
        self.advance_read_epoch(true);
        self.unlock_generation.fetch_add(1, Ordering::SeqCst);
        let _ = self.events_tx.send(VaultEvent::Unlocked);
        Ok(())
    }

    /// Update the idle auto-lock timeout at runtime (`None` disables automatic idle lock).
    pub fn set_idle_lock_timeout(&self, timeout: Option<Duration>) {
        *self.idle_lock_timeout.lock() = timeout;
    }

    /// Store the WebDAV app password encrypted in the local Vault. An empty password deletes it.
    pub fn store_webdav_password(&self, password: &str) -> VaultResult<()> {
        self.store_local_secret(WEBDAV_PASSWORD, password.as_bytes())
    }

    /// Store provider credentials encrypted in the Vault.
    pub fn store_ai_provider_secret(&self, provider: Uuid, data: &[u8]) -> VaultResult<()> {
        self.store_local_secret(&format!("ai_provider:{provider}"), data)
    }

    pub fn load_ai_provider_secret(
        &self,
        provider: Uuid,
    ) -> VaultResult<Option<Zeroizing<Vec<u8>>>> {
        self.load_local_secret(&format!("ai_provider:{provider}"))
    }

    /// Store a fixed MCP HTTP bearer token encrypted in the local Vault.
    /// An empty token deletes any previously stored fixed token.
    pub fn store_mcp_fixed_token(&self, token: &str) -> VaultResult<()> {
        self.store_local_secret("mcp_fixed_token", token.as_bytes())
    }

    /// Load the fixed MCP HTTP bearer token while the Vault is unlocked.
    pub fn load_mcp_fixed_token(&self) -> VaultResult<Option<Zeroizing<String>>> {
        let Some(raw) = self.load_local_secret("mcp_fixed_token")? else {
            return Ok(None);
        };
        let text = String::from_utf8(raw.to_vec())
            .map_err(|_| VaultError::Serialization("Invalid UTF-8 in stored MCP token".into()))?;
        Ok(Some(Zeroizing::new(text)))
    }

    /// Delete any stored fixed MCP HTTP bearer token from the local Vault.
    pub fn clear_mcp_fixed_token(&self) -> VaultResult<()> {
        self.store_local_secret("mcp_fixed_token", &[])
    }

    pub fn store_cloud_secret(&self, scope: Uuid, data: &[u8]) -> VaultResult<()> {
        self.store_local_secret(&format!("cloud_credential:{scope}"), data)
    }

    pub fn load_cloud_secret(&self, scope: Uuid) -> VaultResult<Option<Zeroizing<Vec<u8>>>> {
        self.load_local_secret(&format!("cloud_credential:{scope}"))
    }

    pub fn store_cloud_passphrase(&self, scope: Uuid, data: &[u8]) -> VaultResult<()> {
        self.store_local_secret(&format!("cloud_passphrase:{scope}"), data)
    }

    pub fn load_cloud_passphrase(&self, scope: Uuid) -> VaultResult<Option<Zeroizing<Vec<u8>>>> {
        self.load_local_secret(&format!("cloud_passphrase:{scope}"))
    }

    pub fn load_cloud_checkpoint(
        &self,
        scope: Uuid,
    ) -> VaultResult<(Option<String>, VaultSyncSnapshot)> {
        match self.load_local_secret(&format!("cloud_checkpoint:{scope}"))? {
            Some(data) => decode_json(&data),
            None => Ok((None, VaultSyncSnapshot::default())),
        }
    }

    pub fn save_cloud_checkpoint(
        &self,
        scope: Uuid,
        etag: Option<String>,
        snapshot: &VaultSyncSnapshot,
    ) -> VaultResult<()> {
        let data = Zeroizing::new(
            serde_json::to_vec(&(etag, snapshot))
                .map_err(|error| VaultError::Serialization(error.to_string()))?,
        );
        self.store_local_secret(&format!("cloud_checkpoint:{scope}"), &data)
    }

    /// Remove all locally cached credentials, passphrase, and checkpoint for a cloud destination.
    pub fn delete_cloud_destination_data(&self, scope: Uuid) -> VaultResult<()> {
        self.store_local_secret(&format!("cloud_credential:{scope}"), &[])?;
        self.store_local_secret(&format!("cloud_passphrase:{scope}"), &[])?;
        self.store_local_secret(&format!("cloud_checkpoint:{scope}"), &[])
    }

    fn store_local_secret(&self, kind: &str, secret: &[u8]) -> VaultResult<()> {
        let state = self.unlocked.lock();
        let unlocked = state.as_ref().ok_or(VaultError::Locked)?;
        if secret.is_empty() {
            return self.store.lock().delete_local_secret(kind);
        }
        let ciphertext = VaultCrypto::encrypt_local_secret(&unlocked.dek, kind, secret)?;
        self.store.lock().put_local_secret(kind, &ciphertext)
    }

    /// Load the local WebDAV app password while the Vault is unlocked.
    pub fn load_webdav_password(&self) -> VaultResult<Option<String>> {
        self.load_local_secret(WEBDAV_PASSWORD)?
            .map(|mut secret| {
                String::from_utf8(std::mem::take(&mut *secret)).map_err(|error| {
                    let mut invalid = error.into_bytes();
                    invalid.zeroize();
                    VaultError::Serialization("invalid WebDAV password encoding".to_string())
                })
            })
            .transpose()
    }

    fn load_local_secret(&self, kind: &str) -> VaultResult<Option<Zeroizing<Vec<u8>>>> {
        let state = self.unlocked.lock();
        let unlocked = state.as_ref().ok_or(VaultError::Locked)?;
        let Some(ciphertext) = self.store.lock().get_local_secret(kind)? else {
            return Ok(None);
        };
        let secret = VaultCrypto::decrypt_local_secret(&unlocked.dek, kind, &ciphertext)?;
        Ok(Some(secret))
    }

    /// Rotate the Master Password by re-wrapping only the DEK inside `VaultHeader`.
    /// Existing encrypted records and sync revisions remain untouched.
    pub fn change_master_password(
        &self,
        current_password: &str,
        new_password: &str,
    ) -> VaultResult<()> {
        if new_password.chars().count() < MIN_MASTER_PASSWORD_CHARS {
            return Err(VaultError::InvalidPassword);
        }
        let (original_header, dek) = {
            let guard = self.unlocked.lock();
            let state = guard.as_ref().ok_or(VaultError::Locked)?;
            (state.header.clone(), state.dek.clone())
        };

        // Run both Argon2id derivations outside the `unlocked` mutex so UI
        // reads, activity updates, and lock requests are never stalled.
        let current_kek =
            VaultCrypto::derive_kek(current_password, &original_header.salt, original_header.kdf)?;
        let _verified_dek = VaultCrypto::unwrap_dek(
            &current_kek,
            &original_header.dek_nonce,
            &original_header.wrapped_dek,
            original_header.vault_id,
            original_header.version,
        )?;

        let new_salt = VaultCrypto::random_bytes::<SALT_LEN>();
        let new_kek = VaultCrypto::derive_kek(new_password, &new_salt, self.kdf_params)?;
        let (new_nonce, new_wrapped) = VaultCrypto::wrap_dek(
            &new_kek,
            &dek,
            original_header.vault_id,
            original_header.version,
        )?;

        let next_header = VaultHeader {
            salt: new_salt,
            kdf: self.kdf_params,
            dek_nonce: new_nonce,
            wrapped_dek: new_wrapped,
            ..original_header.clone()
        };

        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if state.header != original_header {
            return Err(VaultError::Canceled);
        }
        self.store.lock().save_header(&next_header)?;
        state.header = next_header;
        state.last_activity = Instant::now();
        self.unlock_generation.fetch_add(1, Ordering::SeqCst);
        drop(guard);
        let _ = self.events_tx.send(VaultEvent::PasswordChanged);
        Ok(())
    }

    /// Lock the vault immediately, zeroizing all in-memory key material and decrypted secrets.
    pub fn lock(&self) {
        self.lock_for_inactivity();
        let _ = self.revoke_biometric_unlock();
    }

    /// Idle and system-sleep locks retain an explicitly enrolled OS shortcut.
    pub fn lock_for_inactivity(&self) {
        self.advance_read_epoch(false);
        let mut guard = self.unlocked.lock();
        self.advance_read_epoch(false);
        self.unlock_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(mut state) = guard.take() {
            state.zeroize_all();
            drop(state);
        }
        drop(guard);
        self.revoke_history_stores();
        // Also clear UI input and cancel requests when the Vault was already locked.
        let _ = self.events_tx.send(VaultEvent::Locked);
    }

    /// Record user activity to reset the idle-lock timer.
    pub fn touch_activity(&self) {
        if let Some(state) = self.unlocked.lock().as_mut() {
            state.last_activity = Instant::now();
        }
    }

    /// Lock the vault if the idle timeout has elapsed. Returns `true` if locked.
    pub fn check_idle_lock(&self) -> bool {
        let timeout = *self.idle_lock_timeout.lock();
        let mut guard = self.unlocked.lock();
        let should_lock = match (guard.as_ref(), timeout) {
            (Some(state), Some(timeout)) => state.last_activity.elapsed() >= timeout,
            _ => false,
        };
        if should_lock {
            self.advance_read_epoch(false);
            self.unlock_generation.fetch_add(1, Ordering::SeqCst);
            *guard = None;
            drop(guard);
            self.revoke_history_stores();
            let _ = self.events_tx.send(VaultEvent::Locked);
        }
        should_lock
    }

    /// Report whether the idle timeout has elapsed without locking anything.
    /// The workspace uses this to hide the UI while background work keeps running.
    pub fn idle_lock_due(&self) -> bool {
        let timeout = *self.idle_lock_timeout.lock();
        let guard = self.unlocked.lock();
        match (guard.as_ref(), timeout) {
            (Some(state), Some(timeout)) => state.last_activity.elapsed() >= timeout,
            _ => false,
        }
    }

    fn load_unlocked_state(
        &self,
        header: VaultHeader,
        dek: Zeroizing<[u8; KEY_LEN]>,
    ) -> VaultResult<UnlockedState> {
        let rows = self.store.lock().load_all_records()?;
        let mut groups = HashMap::new();
        let mut hosts = HashMap::new();
        let mut credentials = HashMap::new();
        let mut known_hosts = HashMap::new();
        let mut tunnels = HashMap::new();
        let mut snippets = HashMap::new();
        let mut snippet_folders = HashMap::new();
        let mut notes = HashMap::new();
        let mut note_folders = HashMap::new();

        for row in rows {
            let plain = VaultCrypto::decrypt_record(&dek, row.id, row.kind, &row.ciphertext)?;
            match row.kind {
                VaultRecordKind::Group => {
                    let g: HostGroup = decode_json(&plain)?;
                    groups.insert(g.meta.id, g);
                }
                VaultRecordKind::Host => {
                    let h: HostProfile = decode_json(&plain)?;
                    hosts.insert(h.meta.id, h);
                }
                VaultRecordKind::Credential => {
                    let c: CredentialRecord = decode_json(&plain)?;
                    credentials.insert(c.meta.id, c);
                }
                VaultRecordKind::KnownHost => {
                    let k: KnownHostRecord = decode_json(&plain)?;
                    known_hosts.insert(k.meta.id, k);
                }
                VaultRecordKind::Tunnel => {
                    let t: TunnelRule = decode_json(&plain)?;
                    tunnels.insert(t.meta.id, t);
                }
                VaultRecordKind::Snippet => {
                    let s: SnippetRecord = decode_json(&plain)?;
                    snippets.insert(s.meta.id, s);
                }
                VaultRecordKind::SnippetFolder => {
                    let folder: SnippetFolder = decode_json(&plain)?;
                    snippet_folders.insert(folder.meta.id, folder);
                }
                VaultRecordKind::Note => {
                    let note: NoteRecord = decode_json(&plain)?;
                    notes.insert(note.meta.id, note);
                }
                VaultRecordKind::NoteFolder => {
                    let folder: NoteFolder = decode_json(&plain)?;
                    note_folders.insert(folder.meta.id, folder);
                }
            }
        }

        Ok(UnlockedState {
            library_orders: library_order::load(&self.store.lock(), &dek)?,
            dek,
            header,
            groups,
            hosts,
            credentials,
            known_hosts,
            tunnels,
            snippets,
            snippet_folders,
            notes,
            note_folders,
            last_activity: Instant::now(),
        })
    }

    fn persist_entity<T: Serialize>(
        &self,
        dek: &[u8; KEY_LEN],
        meta: &VaultRecordMeta,
        kind: VaultRecordKind,
        entity: &T,
    ) -> VaultResult<()> {
        let row = Self::encode_entity(dek, meta, kind, entity)?;
        self.store.lock().put_record(&row)
    }

    fn encode_entity<T: Serialize>(
        dek: &[u8; KEY_LEN],
        meta: &VaultRecordMeta,
        kind: VaultRecordKind,
        entity: &T,
    ) -> VaultResult<StoredRecordRow> {
        let plain = Zeroizing::new(
            serde_json::to_vec(entity)
                .map_err(|e| VaultError::Serialization(format!("encode record failed: {e}")))?,
        );
        let ciphertext = VaultCrypto::encrypt_record(dek, meta.id, kind, &plain)?;
        Ok(StoredRecordRow {
            id: meta.id,
            kind,
            revision: meta.revision,
            updated_at_ms: meta.updated_at_ms,
            deleted_at_ms: meta.deleted_at_ms,
            ciphertext,
        })
    }

    // -----------------------------------------------------------------------
    // Groups CRUD
    // -----------------------------------------------------------------------

    pub fn list_groups(&self) -> VaultResult<Vec<HostGroup>> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut list: Vec<_> = state
            .groups
            .values()
            .filter(|g| !g.meta.is_deleted())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then(a.name.cmp(&b.name)));
        Ok(list)
    }

    pub fn upsert_group(
        &self,
        name: impl Into<String>,
        existing_id: Option<Uuid>,
    ) -> VaultResult<HostGroup> {
        self.upsert_group_record(name.into(), existing_id, None)
    }

    pub fn create_group_in(
        &self,
        name: impl Into<String>,
        parent_id: Option<Uuid>,
    ) -> VaultResult<HostGroup> {
        self.upsert_group_record(name.into(), None, parent_id)
    }

    fn upsert_group_record(
        &self,
        name: String,
        existing_id: Option<Uuid>,
        parent_id: Option<Uuid>,
    ) -> VaultResult<HostGroup> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;

        let group = if let Some(id) = existing_id {
            let prev = state
                .groups
                .get(&id)
                .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
            if prev.meta.is_deleted() {
                return Err(VaultError::RecordChanged);
            }
            let mut next = prev.clone();
            next.name = name;
            next.meta.bump(device_id);
            next
        } else {
            if let Some(parent) = parent_id
                && !state
                    .groups
                    .get(&parent)
                    .is_some_and(|group| !group.meta.is_deleted())
            {
                return Err(VaultError::NotFound(parent.to_string()));
            }
            HostGroup {
                meta: VaultRecordMeta::new(device_id),
                name,
                parent_id,
                sort_order: state
                    .groups
                    .values()
                    .filter(|group| {
                        !group.meta.is_deleted() && group.parent_id == parent_id
                    })
                    .map(|group| group.sort_order)
                    .max()
                    .map_or(0, |order| order.saturating_add(1)),
            }
        };

        self.persist_entity(&state.dek, &group.meta, VaultRecordKind::Group, &group)?;
        state.groups.insert(group.meta.id, group.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(group)
    }

    pub fn move_group(&self, id: Uuid, parent_id: Option<Uuid>) -> VaultResult<HostGroup> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let group = state
            .groups
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if group.meta.is_deleted() {
            return Err(VaultError::RecordChanged);
        }
        validate_group_parent(state, id, parent_id)?;
        if group.parent_id == parent_id {
            return Ok(group);
        }
        self.reorder_group_locked(state, device_id, id, parent_id, usize::MAX)
    }

    /// Moves a group to `parent_id` and inserts it at `index` among its siblings.
    pub fn reorder_group(
        &self,
        id: Uuid,
        parent_id: Option<Uuid>,
        index: usize,
    ) -> VaultResult<HostGroup> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        self.reorder_group_locked(state, device_id, id, parent_id, index)
    }

    fn reorder_group_locked(
        &self,
        state: &mut UnlockedState,
        device_id: Uuid,
        id: Uuid,
        parent_id: Option<Uuid>,
        index: usize,
    ) -> VaultResult<HostGroup> {
        let original = state
            .groups
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if original.meta.is_deleted() {
            return Err(VaultError::RecordChanged);
        }
        validate_group_parent(state, id, parent_id)?;

        let mut siblings: Vec<_> = state
            .groups
            .values()
            .filter(|group| {
                !group.meta.is_deleted() && group.meta.id != id && group.parent_id == parent_id
            })
            .cloned()
            .collect();
        sort_group_siblings(&mut siblings);
        let mut moved = original.clone();
        moved.parent_id = parent_id;
        siblings.insert(index.min(siblings.len()), moved);

        let mut changed = Vec::new();
        for (position, mut group) in siblings.into_iter().enumerate() {
            let sort_order = position as i32;
            let moved_record = group.meta.id == id;
            let parent_changed = moved_record && original.parent_id != parent_id;
            let order_changed = group.sort_order != sort_order;
            if !parent_changed && !order_changed {
                continue;
            }
            if moved_record {
                group.parent_id = parent_id;
            }
            group.sort_order = sort_order;
            group.meta.bump(device_id);
            changed.push(group);
        }
        if changed.is_empty() {
            return Ok(original);
        }
        let rows = changed
            .iter()
            .map(|group| {
                Self::encode_entity(
                    &state.dek,
                    &group.meta,
                    VaultRecordKind::Group,
                    group,
                )
            })
            .collect::<VaultResult<Vec<_>>>()?;
        self.store.lock().put_records(&rows)?;
        for group in changed {
            state.groups.insert(group.meta.id, group);
        }
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(state.groups[&id].clone())
    }

    pub fn delete_group(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let mut group = state
            .groups
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if group.meta.is_deleted() {
            return Err(VaultError::RecordChanged);
        }
        let parent_id = group.parent_id.filter(|parent| {
            *parent != id
                && state
                    .groups
                    .get(parent)
                    .is_some_and(|group| !group.meta.is_deleted())
        });
        let mut child_groups: Vec<_> = state
            .groups
            .values()
            .filter(|child| !child.meta.is_deleted() && child.parent_id == Some(id))
            .cloned()
            .collect();
        let mut hosts: Vec<_> = state
            .hosts
            .values()
            .filter(|host| !host.meta.is_deleted() && host.group_id == Some(id))
            .cloned()
            .collect();
        sort_group_siblings(&mut child_groups);
        let mut next_sort_order = state
            .groups
            .values()
            .filter(|group| {
                !group.meta.is_deleted() && group.meta.id != id && group.parent_id == parent_id
            })
            .map(|group| group.sort_order)
            .max()
            .map_or(0, |order| order.saturating_add(1));
        for child in &mut child_groups {
            child.parent_id = parent_id;
            child.sort_order = next_sort_order;
            next_sort_order = next_sort_order.saturating_add(1);
            child.meta.bump(device_id);
        }
        for host in &mut hosts {
            host.group_id = parent_id;
            host.meta.bump(device_id);
        }
        group.meta.mark_deleted(device_id);
        let mut rows = vec![Self::encode_entity(
            &state.dek,
            &group.meta,
            VaultRecordKind::Group,
            &group,
        )?];
        for child in &child_groups {
            rows.push(Self::encode_entity(
                &state.dek,
                &child.meta,
                VaultRecordKind::Group,
                child,
            )?);
        }
        for host in &hosts {
            rows.push(Self::encode_entity(
                &state.dek,
                &host.meta,
                VaultRecordKind::Host,
                host,
            )?);
        }
        self.store.lock().put_records(&rows)?;
        state.groups.insert(id, group);
        for child in child_groups {
            state.groups.insert(child.meta.id, child);
        }
        for host in hosts {
            state.hosts.insert(host.meta.id, host);
        }
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Hosts CRUD
    // -----------------------------------------------------------------------

    pub fn list_hosts(&self) -> VaultResult<Vec<HostProfile>> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut list: Vec<_> = state
            .hosts
            .values()
            .filter(|h| !h.meta.is_deleted())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    pub fn get_host(&self, id: Uuid) -> VaultResult<HostProfile> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        state
            .hosts
            .get(&id)
            .filter(|h| !h.meta.is_deleted())
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))
    }

    /// Hold the unlocked boundary through a confirmed, one-shot credential use.
    pub fn with_host<R>(
        &self,
        id: Uuid,
        use_host: impl FnOnce(&HostProfile) -> R,
    ) -> VaultResult<R> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let host = state
            .hosts
            .get(&id)
            .filter(|host| !host.meta.is_deleted())
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        Ok(use_host(host))
    }

    pub fn with_credential<R>(
        &self,
        id: Uuid,
        use_credential: impl FnOnce(&CredentialRecord) -> R,
    ) -> VaultResult<R> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let credential = state
            .credentials
            .get(&id)
            .filter(|credential| !credential.meta.is_deleted())
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        Ok(use_credential(credential))
    }

    pub fn save_host(&self, host: HostProfile) -> VaultResult<HostProfile> {
        self.save_host_if_current(host, None)
    }

    pub fn save_host_if_current(
        &self,
        mut host: HostProfile,
        expected_revision: Option<u64>,
    ) -> VaultResult<HostProfile> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if let Some(expected) = expected_revision
            && !state.hosts.get(&host.meta.id).is_some_and(|current| {
                !current.meta.is_deleted() && current.meta.revision == expected
            })
        {
            return Err(VaultError::RecordChanged);
        }
        let device_id = state.header.device_id;

        if let Some(prev) = state.hosts.get(&host.meta.id) {
            if prev.meta.is_deleted() {
                return Err(VaultError::RecordChanged);
            }
            host.meta = prev.meta.clone();
            host.meta.bump(device_id);
        } else {
            host.meta = VaultRecordMeta::new(device_id);
        }

        self.persist_entity(&state.dek, &host.meta, VaultRecordKind::Host, &host)?;
        state.hosts.insert(host.meta.id, host.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(host)
    }

    pub fn delete_host(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let mut host = state
            .hosts
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        host.meta.mark_deleted(device_id);
        host.zeroize();
        host.notes = None;
        self.persist_entity(&state.dek, &host.meta, VaultRecordKind::Host, &host)?;
        state.hosts.insert(id, host);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    pub fn preview_host_import(
        &self,
        report: &ImportReport,
        policy: DuplicatePolicy,
        choices: &HashMap<usize, ImportTarget>,
    ) -> VaultResult<ImportPlan> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        Ok(state.plan_host_import(report, policy, choices))
    }

    pub fn commit_host_import(
        &self,
        request: VaultImportRequest,
    ) -> VaultResult<VaultImportSummary> {
        self.commit_reviewed_host_import(&request, None)
    }

    /// Recheck the reviewed destinations under the same lock used for the atomic write.
    pub fn commit_reviewed_host_import(
        &self,
        request: &VaultImportRequest,
        reviewed: Option<&ImportPlan>,
    ) -> VaultResult<VaultImportSummary> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;

        let wrapper_root = request
            .wrap_in_root_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let choices = reviewed.map(|plan| &plan.choices);
        let plan = state.plan_host_import(
            &request.report,
            request.duplicate_policy,
            choices.unwrap_or(&HashMap::new()),
        );
        if reviewed.is_some_and(|preview| *preview != plan) {
            return Err(VaultError::RecordChanged);
        }
        if plan.conflict.is_some() {
            return Err(VaultError::ImportConflict);
        }

        // Allocate the final identities before resolving any routes, including forward references.
        let mut destinations = HashMap::new();
        let mut id_map = HashMap::new();
        for (host, target) in request.report.hosts.iter().zip(&plan.targets) {
            let Some(target) = *target else { continue };
            let meta = destinations.entry(target).or_insert_with(|| match target {
                ImportTarget::New(_) => VaultRecordMeta::new(device_id),
                ImportTarget::Existing(id) => state.hosts[&id].meta.clone(),
            });
            id_map.insert(host.meta.id, meta.id);
        }

        // Track `(parent_id, name) -> group_id` across both existing active groups and newly created ones.
        let mut group_lookup: HashMap<(Option<Uuid>, String), Uuid> = state
            .groups
            .values()
            .filter(|g| !g.meta.is_deleted())
            .map(|g| ((g.parent_id, g.name.clone()), g.meta.id))
            .collect();
        let mut next_sort_order = state.groups.len() as i32;
        let mut new_groups: Vec<HostGroup> = Vec::new();
        let mut accepted_hosts: Vec<HostProfile> = Vec::new();
        let mut summary = VaultImportSummary {
            hosts_added: plan.added,
            hosts_overwritten: plan.overwritten,
            hosts_skipped: plan.actions.len() - plan.added - plan.overwritten,
            passwords_saved: if request.save_passwords {
                plan.passwords
            } else {
                0
            },
            ..Default::default()
        };

        let mut ensure_group_chain = |segments: &[String]| {
            let mut parent_id = None;
            for name in segments.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                let key = (parent_id, name.to_owned());
                let id = group_lookup.entry(key).or_insert_with(|| {
                    let group = HostGroup {
                        meta: VaultRecordMeta::new(device_id),
                        name: name.to_owned(),
                        parent_id,
                        sort_order: next_sort_order,
                    };
                    next_sort_order += 1;
                    let id = group.meta.id;
                    new_groups.push(group);
                    id
                });
                parent_id = Some(*id);
            }
            parent_id
        };

        let mut group_paths = HashMap::new();
        for (row, action) in plan.actions.iter().enumerate() {
            if matches!(action, ImportAction::Skip) {
                continue;
            }
            let target = plan.targets[row].ok_or(VaultError::ImportConflict)?;
            let source = &request.report.hosts[row];
            if let Some(path) = source
                .group_id
                .and_then(|id| request.report.group_paths.get(&id))
            {
                group_paths.insert(target, path);
            }
            if !action.writes_host() {
                continue;
            }
            let mut host = source.clone();
            host.meta = destinations
                .remove(&target)
                .ok_or(VaultError::ImportConflict)?;
            let previous_group = match target {
                ImportTarget::Existing(id) => {
                    host.meta.bump(device_id);
                    state.hosts[&id].group_id
                }
                ImportTarget::New(_) => None,
            };
            if let ImportAction::Rename(name) = action {
                host.name.clone_from(name);
            }
            let mut segments: Vec<_> = wrapper_root.iter().cloned().collect();
            if let Some(path) = group_paths.get(&target) {
                segments.extend_from_slice(path);
            }
            host.group_id = ensure_group_chain(&segments).or(previous_group);
            if !request.save_passwords {
                strip_host_password(&mut host.protocol);
            }
            remap_import_jumps(&mut host, &id_map)?;
            accepted_hosts.push(host);
        }
        summary.groups_created = new_groups.len();
        let mut rows = Vec::with_capacity(new_groups.len() + accepted_hosts.len());
        for group in &new_groups {
            rows.push(Self::encode_entity(
                &state.dek,
                &group.meta,
                VaultRecordKind::Group,
                group,
            )?);
        }
        for host in &accepted_hosts {
            rows.push(Self::encode_entity(
                &state.dek,
                &host.meta,
                VaultRecordKind::Host,
                host,
            )?);
        }

        if !rows.is_empty() {
            self.store.lock().put_records(&rows)?;
            for group in new_groups {
                state.groups.insert(group.meta.id, group);
            }
            for host in accepted_hosts {
                state.hosts.insert(host.meta.id, host);
            }
            let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        }

        Ok(summary)
    }

    /// Export the host wizard's credential-free snapshot of active hosts and groups.
    pub fn export_portable_bundle(&self) -> VaultResult<PortableBundle> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let mut groups: Vec<_> = state
            .groups
            .values()
            .filter(|g| !g.meta.is_deleted())
            .cloned()
            .collect();
        groups.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then(a.name.cmp(&b.name)));
        let mut hosts: Vec<_> = state
            .hosts
            .values()
            .filter(|h| !h.meta.is_deleted())
            .cloned()
            .collect();
        hosts.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(PortableBundle::new(groups, hosts, Vec::new()))
    }

    /// Inspect all host records including soft-deleted tombstones (used by Wave 3 sync & tests).
    pub fn list_hosts_including_tombstones(&self) -> VaultResult<Vec<HostProfile>> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        Ok(state.hosts.values().cloned().collect())
    }

    // -----------------------------------------------------------------------
    // Reusable Credentials CRUD
    // -----------------------------------------------------------------------

    pub fn list_credentials(&self) -> VaultResult<Vec<CredentialRecord>> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut list: Vec<_> = state
            .credentials
            .values()
            .filter(|c| !c.meta.is_deleted())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    pub fn save_credential(&self, mut cred: CredentialRecord) -> VaultResult<CredentialRecord> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;

        if let Some(prev) = state.credentials.get(&cred.meta.id) {
            if prev.meta.is_deleted() {
                return Err(VaultError::RecordChanged);
            }
            cred.meta = prev.meta.clone();
            cred.meta.bump(device_id);
        } else {
            cred.meta = VaultRecordMeta::new(device_id);
        }

        self.persist_entity(&state.dek, &cred.meta, VaultRecordKind::Credential, &cred)?;
        state.credentials.insert(cred.meta.id, cred.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(cred)
    }

    pub fn delete_credential(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let mut cred = state
            .credentials
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        cred.meta.mark_deleted(device_id);
        cred.zeroize();
        self.persist_entity(&state.dek, &cred.meta, VaultRecordKind::Credential, &cred)?;
        state.credentials.insert(id, cred);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    /// Resolve a Host's `AuthMethod`, dereferencing `CredentialRef` if present.
    pub fn resolve_auth(&self, auth: &AuthMethod) -> VaultResult<(Option<String>, AuthMethod)> {
        match auth {
            AuthMethod::CredentialRef { credential_id } => {
                let guard = self.unlocked.lock();
                let state = guard.as_ref().ok_or(VaultError::Locked)?;
                let cred = state
                    .credentials
                    .get(credential_id)
                    .filter(|c| !c.meta.is_deleted())
                    .ok_or_else(|| VaultError::NotFound(credential_id.to_string()))?;
                Ok((cred.username.clone(), cred.auth.clone()))
            }
            other => Ok((None, other.clone())),
        }
    }

    // -----------------------------------------------------------------------
    // Known Hosts CRUD
    // -----------------------------------------------------------------------

    pub fn list_known_hosts(&self) -> VaultResult<Vec<KnownHostRecord>> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut list: Vec<_> = state
            .known_hosts
            .values()
            .filter(|k| !k.meta.is_deleted())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.host.cmp(&b.host).then(a.port.cmp(&b.port)));
        Ok(list)
    }

    pub fn delete_known_host(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let mut rec = state
            .known_hosts
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        rec.meta.mark_deleted(device_id);
        self.persist_entity(&state.dek, &rec.meta, VaultRecordKind::KnownHost, &rec)?;
        state.known_hosts.insert(id, rec);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    pub fn find_known_host(&self, host: &str, port: u16) -> VaultResult<Option<KnownHostRecord>> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        Ok(state
            .known_hosts
            .values()
            .find(|k| !k.meta.is_deleted() && k.host == host && k.port == port)
            .cloned())
    }

    pub fn upsert_known_host(
        &self,
        host: impl Into<String>,
        port: u16,
        key_type: impl Into<String>,
        public_key_base64: impl Into<String>,
        fingerprint_sha256: impl Into<String>,
    ) -> VaultResult<KnownHostRecord> {
        self.replace_known_host(
            host,
            port,
            key_type,
            public_key_base64,
            fingerprint_sha256,
            None,
        )
    }

    pub fn replace_known_host(
        &self,
        host: impl Into<String>,
        port: u16,
        key_type: impl Into<String>,
        public_key_base64: impl Into<String>,
        fingerprint_sha256: impl Into<String>,
        expected_vault_fingerprint: Option<&str>,
    ) -> VaultResult<KnownHostRecord> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let host_s = host.into();

        let existing = state
            .known_hosts
            .values()
            .find(|k| !k.meta.is_deleted() && k.host == host_s && k.port == port)
            .cloned();

        let public_key_base64 = public_key_base64.into();
        if expected_vault_fingerprint.is_none()
            && let Some(previous) = &existing
            && previous.public_key_base64 == public_key_base64
        {
            return Ok(previous.clone());
        }
        if existing
            .as_ref()
            .map(|record| record.fingerprint_sha256.as_str())
            != expected_vault_fingerprint
        {
            return Err(VaultError::KnownHostChanged);
        }
        let record = if let Some(mut prev) = existing {
            prev.key_type = key_type.into();
            prev.public_key_base64 = public_key_base64;
            prev.fingerprint_sha256 = fingerprint_sha256.into();
            prev.meta.bump(device_id);
            prev
        } else {
            KnownHostRecord {
                meta: VaultRecordMeta::new(device_id),
                host: host_s,
                port,
                key_type: key_type.into(),
                public_key_base64,
                fingerprint_sha256: fingerprint_sha256.into(),
            }
        };

        self.persist_entity(
            &state.dek,
            &record.meta,
            VaultRecordKind::KnownHost,
            &record,
        )?;
        state.known_hosts.insert(record.meta.id, record.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(record)
    }

    // -----------------------------------------------------------------------
    // Tunnel Rules CRUD (Wave 3)
    // -----------------------------------------------------------------------

    pub fn list_tunnels(&self) -> VaultResult<Vec<TunnelRule>> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut list: Vec<_> = state
            .tunnels
            .values()
            .filter(|t| !t.meta.is_deleted())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    pub fn save_tunnel(&self, mut rule: TunnelRule) -> VaultResult<TunnelRule> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        if let Some(prev) = state.tunnels.get(&rule.meta.id) {
            if prev.meta.is_deleted() {
                return Err(VaultError::RecordChanged);
            }
            rule.meta = prev.meta.clone();
            rule.meta.bump(device_id);
        } else {
            rule.meta = VaultRecordMeta::new(device_id);
        }
        self.persist_entity(&state.dek, &rule.meta, VaultRecordKind::Tunnel, &rule)?;
        state.tunnels.insert(rule.meta.id, rule.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(rule)
    }

    pub fn delete_tunnel(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let mut rule = state
            .tunnels
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        rule.meta.mark_deleted(device_id);
        self.persist_entity(&state.dek, &rule.meta, VaultRecordKind::Tunnel, &rule)?;
        state.tunnels.insert(id, rule);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Snippets CRUD (Wave 3)
    // -----------------------------------------------------------------------

    pub fn list_snippets(&self) -> VaultResult<Vec<SnippetRecord>> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut list: Vec<_> = state
            .snippets
            .values()
            .filter(|s| !s.meta.is_deleted())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    pub fn save_snippet(&self, snippet: SnippetRecord) -> VaultResult<SnippetRecord> {
        self.save_snippet_if_current(snippet, None)
    }

    pub fn save_snippet_if_current(
        &self,
        mut snippet: SnippetRecord,
        expected_revision: Option<u64>,
    ) -> VaultResult<SnippetRecord> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if let Some(expected) = expected_revision
            && !state.snippets.get(&snippet.meta.id).is_some_and(|current| {
                !current.meta.is_deleted() && current.meta.revision == expected
            })
        {
            return Err(VaultError::RecordChanged);
        }
        snippet.trigger =
            pipit_core::normalize_snippet_trigger(snippet.trigger.as_deref().unwrap_or(""))
                .map_err(|_| VaultError::InvalidSnippetTrigger)?;
        if let Some(trigger) = &snippet.trigger
            && state.snippets.values().any(|current| {
                current.meta.id != snippet.meta.id
                    && !current.meta.is_deleted()
                    && pipit_core::normalize_snippet_trigger(
                        current.trigger.as_deref().unwrap_or(""),
                    )
                    .ok()
                    .flatten()
                    .as_ref()
                        == Some(trigger)
            })
        {
            return Err(VaultError::DuplicateSnippetTrigger);
        }
        if !pipit_core::is_multiline(&snippet.body) {
            snippet.send_line_by_line = false;
        }
        if let Some(folder_id) = snippet.folder_id
            && !state
                .snippet_folders
                .get(&folder_id)
                .is_some_and(|folder| !folder.meta.is_deleted())
        {
            return Err(VaultError::InvalidSnippet(
                "the selected folder no longer exists",
            ));
        }
        snippet.applicable_host_ids.sort();
        snippet.applicable_host_ids.dedup();
        let device_id = state.header.device_id;
        if let Some(prev) = state.snippets.get(&snippet.meta.id) {
            if prev.meta.is_deleted() {
                return Err(VaultError::RecordChanged);
            }
            // The new library has no host editor; legacy data survives every edit.
            snippet.applicable_host_ids = prev.applicable_host_ids.clone();
            snippet.meta = prev.meta.clone();
            snippet.meta.bump(device_id);
        } else {
            snippet.meta = VaultRecordMeta::new(device_id);
        }
        self.persist_entity(
            &state.dek,
            &snippet.meta,
            VaultRecordKind::Snippet,
            &snippet,
        )?;
        state.snippets.insert(snippet.meta.id, snippet.clone());
        self.read_epoch.fetch_add(2, Ordering::AcqRel);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(snippet)
    }

    pub fn delete_snippet(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let device_id = state.header.device_id;
        let mut snippet = state
            .snippets
            .get(&id)
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        snippet.meta.mark_deleted(device_id);
        snippet.zeroize();
        self.persist_entity(
            &state.dek,
            &snippet.meta,
            VaultRecordKind::Snippet,
            &snippet,
        )?;
        state.snippets.insert(id, snippet);
        self.read_epoch.fetch_add(2, Ordering::AcqRel);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    pub fn list_snippet_folders(&self) -> VaultResult<Vec<SnippetFolder>> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let mut folders: Vec<_> = state
            .snippet_folders
            .values()
            .filter(|folder| !folder.meta.is_deleted())
            .cloned()
            .collect();
        folders.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.meta.id.cmp(&b.meta.id)));
        Ok(folders)
    }

    /// Move the old single-level group labels into the new folder tree.
    pub fn migrate_snippet_groups(&self) -> VaultResult<()> {
        let mut folders = self.list_snippet_folders()?;
        for mut snippet in self.list_snippets()? {
            let Some(name) = snippet
                .group
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty() && name.len() <= 160)
            else {
                continue;
            };
            if snippet.folder_id.is_some() {
                continue;
            }
            let folder_id = if let Some(folder) = folders
                .iter()
                .find(|folder| folder.parent_id.is_none() && folder.name == name)
            {
                folder.meta.id
            } else {
                let folder = self.save_snippet_folder(name, None)?;
                let id = folder.meta.id;
                folders.push(folder);
                id
            };
            let revision = snippet.meta.revision;
            snippet.group = None;
            snippet.folder_id = Some(folder_id);
            self.save_snippet_if_current(snippet, Some(revision))?;
        }
        Ok(())
    }

    pub fn save_snippet_folder(
        &self,
        name: &str,
        parent_id: Option<Uuid>,
    ) -> VaultResult<SnippetFolder> {
        let name = name.trim();
        if name.is_empty() || name.len() > 160 {
            return Err(VaultError::InvalidSnippet(
                "enter a folder name (up to 160 bytes)",
            ));
        }
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if let Some(parent) = parent_id
            && !state
                .snippet_folders
                .get(&parent)
                .is_some_and(|folder| !folder.meta.is_deleted())
        {
            return Err(VaultError::InvalidSnippet(
                "the parent folder no longer exists",
            ));
        }
        if state.snippet_folders.values().any(|folder| {
            !folder.meta.is_deleted() && folder.parent_id == parent_id && folder.name == name
        }) {
            return Err(VaultError::InvalidSnippet(
                "a folder with this name already exists",
            ));
        }
        let folder = SnippetFolder {
            meta: VaultRecordMeta::new(state.header.device_id),
            name: name.to_owned(),
            parent_id,
        };
        self.persist_entity(
            &state.dek,
            &folder.meta,
            VaultRecordKind::SnippetFolder,
            &folder,
        )?;
        state.snippet_folders.insert(folder.meta.id, folder.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(folder)
    }

    pub fn rename_snippet_folder(&self, id: Uuid, name: &str) -> VaultResult<SnippetFolder> {
        let name = name.trim();
        if name.is_empty() || name.len() > 160 {
            return Err(VaultError::InvalidSnippet(
                "enter a folder name (up to 160 bytes)",
            ));
        }
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut folder = state
            .snippet_folders
            .get(&id)
            .filter(|f| !f.meta.is_deleted())
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if state.snippet_folders.values().any(|f| {
            !f.meta.is_deleted()
                && f.meta.id != id
                && f.parent_id == folder.parent_id
                && f.name == name
        }) {
            return Err(VaultError::InvalidSnippet(
                "a folder with this name already exists",
            ));
        }
        if folder.name == name {
            return Ok(folder);
        }
        folder.name = name.to_owned();
        folder.meta.bump(state.header.device_id);
        self.persist_entity(
            &state.dek,
            &folder.meta,
            VaultRecordKind::SnippetFolder,
            &folder,
        )?;
        state.snippet_folders.insert(id, folder.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(folder)
    }

    pub fn delete_snippet_folder(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut folder = state
            .snippet_folders
            .get(&id)
            .filter(|folder| !folder.meta.is_deleted())
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if state
            .snippet_folders
            .values()
            .any(|child| !child.meta.is_deleted() && child.parent_id == Some(id))
            || state
                .snippets
                .values()
                .any(|snippet| !snippet.meta.is_deleted() && snippet.folder_id == Some(id))
        {
            return Err(VaultError::InvalidSnippet(
                "folder must be empty before it can be deleted",
            ));
        }
        folder.meta.mark_deleted(state.header.device_id);
        self.persist_entity(
            &state.dek,
            &folder.meta,
            VaultRecordKind::SnippetFolder,
            &folder,
        )?;
        state.snippet_folders.insert(id, folder);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    pub fn list_notes(&self) -> VaultResult<Vec<NoteRecord>> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let mut notes: Vec<_> = state
            .notes
            .values()
            .filter(|note| !note.meta.is_deleted())
            .cloned()
            .collect();
        notes.sort_by(|a, b| {
            b.meta
                .updated_at_ms
                .cmp(&a.meta.updated_at_ms)
                .then_with(|| a.title.cmp(&b.title))
        });
        Ok(notes)
    }

    pub fn list_note_folders(&self) -> VaultResult<Vec<NoteFolder>> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let mut folders: Vec<_> = state
            .note_folders
            .values()
            .filter(|folder| !folder.meta.is_deleted())
            .cloned()
            .collect();
        folders.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.meta.id.cmp(&b.meta.id)));
        Ok(folders)
    }

    pub fn save_note_folder(&self, name: &str, parent_id: Option<Uuid>) -> VaultResult<NoteFolder> {
        let name = name.trim();
        if name.is_empty() || name.len() > 160 {
            return Err(VaultError::InvalidNote("enter a directory name"));
        }
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if let Some(parent) = parent_id
            && !state
                .note_folders
                .get(&parent)
                .is_some_and(|folder| !folder.meta.is_deleted())
        {
            return Err(VaultError::InvalidNote(
                "the parent directory no longer exists",
            ));
        }
        if state.note_folders.values().any(|folder| {
            !folder.meta.is_deleted() && folder.parent_id == parent_id && folder.name == name
        }) {
            return Err(VaultError::InvalidNote(
                "a folder with this name already exists",
            ));
        }
        let folder = NoteFolder {
            meta: VaultRecordMeta::new(state.header.device_id),
            name: name.to_owned(),
            parent_id,
        };
        self.persist_entity(
            &state.dek,
            &folder.meta,
            VaultRecordKind::NoteFolder,
            &folder,
        )?;
        state.note_folders.insert(folder.meta.id, folder.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(folder)
    }

    pub fn rename_note_folder(&self, id: Uuid, name: &str) -> VaultResult<NoteFolder> {
        let name = name.trim();
        if name.is_empty() || name.len() > 160 {
            return Err(VaultError::InvalidNote("enter a directory name"));
        }
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut folder = state
            .note_folders
            .get(&id)
            .filter(|f| !f.meta.is_deleted())
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if state.note_folders.values().any(|f| {
            !f.meta.is_deleted()
                && f.meta.id != id
                && f.parent_id == folder.parent_id
                && f.name == name
        }) {
            return Err(VaultError::InvalidNote(
                "a folder with this name already exists",
            ));
        }
        if folder.name == name {
            return Ok(folder);
        }
        folder.name = name.to_owned();
        folder.meta.bump(state.header.device_id);
        self.persist_entity(
            &state.dek,
            &folder.meta,
            VaultRecordKind::NoteFolder,
            &folder,
        )?;
        state.note_folders.insert(id, folder.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(folder)
    }

    pub fn delete_note_folder(&self, id: Uuid) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut folder = state
            .note_folders
            .get(&id)
            .filter(|folder| !folder.meta.is_deleted())
            .cloned()
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        if state
            .note_folders
            .values()
            .any(|child| !child.meta.is_deleted() && child.parent_id == Some(id))
            || state
                .notes
                .values()
                .any(|note| !note.meta.is_deleted() && note.folder_id == Some(id))
        {
            return Err(VaultError::InvalidNote(
                "folder must be empty before it can be deleted",
            ));
        }
        folder.meta.mark_deleted(state.header.device_id);
        self.persist_entity(
            &state.dek,
            &folder.meta,
            VaultRecordKind::NoteFolder,
            &folder,
        )?;
        state.note_folders.insert(id, folder);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    pub fn save_note(
        &self,
        mut note: NoteRecord,
        expected_revision: Option<u64>,
    ) -> VaultResult<NoteRecord> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        note.title = note.title.trim().to_owned();
        if note.title.is_empty()
            || note.title.len() > 200
            || note.body_markdown.expose().len() > 512 * 1024
        {
            return Err(VaultError::InvalidNote(
                "title is required and Markdown is limited to 512 KiB",
            ));
        }
        if let Some(folder) = note.folder_id
            && !state
                .note_folders
                .get(&folder)
                .is_some_and(|folder| !folder.meta.is_deleted())
        {
            return Err(VaultError::InvalidNote(
                "the selected directory no longer exists",
            ));
        }
        note.tags.retain(|tag| !tag.is_empty() && tag.len() <= 64);
        note.tags.sort();
        note.tags.dedup();
        note.tags.truncate(64);
        note.linked_host_ids.sort();
        note.linked_host_ids.dedup();
        note.linked_host_ids.truncate(256);
        let device = state.header.device_id;
        match (expected_revision, state.notes.get(&note.meta.id)) {
            (None, None) => note.meta = VaultRecordMeta::new(device),
            (Some(revision), Some(current))
                if !current.meta.is_deleted() && current.meta.revision == revision =>
            {
                note.meta = current.meta.clone();
                note.meta.bump(device);
            }
            _ => return Err(VaultError::RecordChanged),
        }
        self.persist_entity(&state.dek, &note.meta, VaultRecordKind::Note, &note)?;
        state.notes.insert(note.meta.id, note.clone());
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(note)
    }

    pub fn delete_note(&self, id: Uuid, revision: u64) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        let mut note = state
            .notes
            .get(&id)
            .filter(|note| !note.meta.is_deleted() && note.meta.revision == revision)
            .cloned()
            .ok_or(VaultError::RecordChanged)?;
        note.meta.mark_deleted(state.header.device_id);
        note.body_markdown = Default::default();
        self.persist_entity(&state.dek, &note.meta, VaultRecordKind::Note, &note)?;
        state.notes.insert(id, note);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // WebDAV Scheme B+ Sync Bridge (Wave 3)
    // -----------------------------------------------------------------------

    pub fn sync_crypto_material(&self) -> VaultResult<(VaultHeader, Zeroizing<[u8; KEY_LEN]>)> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        Ok((state.header.clone(), state.dek.clone()))
    }

    pub fn export_sync_snapshot(&self) -> VaultResult<VaultSyncSnapshot> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        self.snapshot(state)
    }

    fn synced_secrets_from_store(
        &self,
        state: &UnlockedState,
    ) -> VaultResult<(BTreeMap<Uuid, SyncedSecret>, Option<SyncedSecret>)> {
        let mut ai_secrets = BTreeMap::new();
        let mut mcp_fixed_token = None;
        for (name, ciphertext) in self.store.lock().list_local_secrets()? {
            if name == MCP_FIXED_TOKEN_SECRET {
                let plain = VaultCrypto::decrypt_local_secret(&state.dek, &name, &ciphertext)?;
                if !plain.is_empty() {
                    mcp_fixed_token = Some(SyncedSecret::new(plain.to_vec()));
                }
            } else if let Some(provider_id) = name
                .strip_prefix(AI_PROVIDER_SECRET_PREFIX)
                .and_then(|value| Uuid::parse_str(value).ok())
            {
                let plain = VaultCrypto::decrypt_local_secret(&state.dek, &name, &ciphertext)?;
                if !plain.is_empty() {
                    ai_secrets.insert(provider_id, SyncedSecret::new(plain.to_vec()));
                }
            }
        }
        Ok((ai_secrets, mcp_fixed_token))
    }

    fn snapshot(&self, state: &UnlockedState) -> VaultResult<VaultSyncSnapshot> {
        let (ai_secrets, mcp_fixed_token) = self.synced_secrets_from_store(state)?;
        Ok(VaultSyncSnapshot {
            groups: state.groups.clone(),
            hosts: state.hosts.clone(),
            host_manual_order: Vec::new(),
            credentials: state.credentials.clone(),
            known_hosts: state.known_hosts.clone(),
            tunnels: state.tunnels.clone(),
            snippets: state.snippets.clone(),
            snippet_folders: state.snippet_folders.clone(),
            notes: state.notes.clone(),
            note_folders: state.note_folders.clone(),
            ai_providers: BTreeMap::new(),
            ai_active_provider: None,
            ai_secrets,
            mcp_fixed_token,
        })
    }

    pub fn apply_sync_snapshot(&self, snapshot: VaultSyncSnapshot) -> VaultResult<()> {
        self.commit_sync_snapshot(None, snapshot)
    }

    pub fn apply_sync_snapshot_if_current(
        &self,
        expected: &VaultSyncSnapshot,
        snapshot: VaultSyncSnapshot,
    ) -> VaultResult<()> {
        self.commit_sync_snapshot(Some(expected), snapshot)
    }

    fn commit_sync_snapshot(
        &self,
        expected: Option<&VaultSyncSnapshot>,
        snapshot: VaultSyncSnapshot,
    ) -> VaultResult<()> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if let Some(expected) = expected {
            // Provider metadata lives in SettingsStore and is applied by the
            // sync engine; compare only the Vault-owned portion here.
            let mut vault_expected = expected.clone();
            vault_expected.ai_providers.clear();
            vault_expected.ai_active_provider = None;
            vault_expected.host_manual_order.clear();
            if self.snapshot(state)? != vault_expected {
                return Err(VaultError::RecordChanged);
            }
        }
        let mut rows = Vec::new();
        macro_rules! encode {
            ($field:ident,$kind:ident) => {
                for record in snapshot.$field.values() {
                    rows.push(Self::encode_entity(
                        &state.dek,
                        &record.meta,
                        VaultRecordKind::$kind,
                        record,
                    )?);
                }
            };
        }
        encode!(groups, Group);
        encode!(hosts, Host);
        encode!(credentials, Credential);
        encode!(known_hosts, KnownHost);
        encode!(tunnels, Tunnel);
        encode!(snippets, Snippet);
        encode!(snippet_folders, SnippetFolder);
        encode!(notes, Note);
        encode!(note_folders, NoteFolder);
        let mut secret_upserts = Vec::new();
        for (provider_id, secret) in &snapshot.ai_secrets {
            let name = format!("{AI_PROVIDER_SECRET_PREFIX}{provider_id}");
            let ciphertext = VaultCrypto::encrypt_local_secret(&state.dek, &name, secret.expose())?;
            secret_upserts.push((name, ciphertext));
        }
        let mut secret_deletes = Vec::new();
        if let Some(token) = &snapshot.mcp_fixed_token {
            let ciphertext = VaultCrypto::encrypt_local_secret(
                &state.dek,
                MCP_FIXED_TOKEN_SECRET,
                token.expose(),
            )?;
            secret_upserts.push((MCP_FIXED_TOKEN_SECRET.to_string(), ciphertext));
        } else {
            secret_deletes.push(MCP_FIXED_TOKEN_SECRET.to_string());
        }
        let desired_ai_names: std::collections::BTreeSet<String> = snapshot
            .ai_secrets
            .keys()
            .map(|id| format!("{AI_PROVIDER_SECRET_PREFIX}{id}"))
            .collect();
        let store = self.store.lock();
        for (name, _) in store.list_local_secrets()? {
            if name.starts_with(AI_PROVIDER_SECRET_PREFIX) && !desired_ai_names.contains(&name) {
                secret_deletes.push(name);
            }
        }
        store.replace_records_and_local_secrets(&rows, &secret_upserts, &secret_deletes)?;
        drop(store);

        state.groups = snapshot.groups;
        state.hosts = snapshot.hosts;
        state.credentials = snapshot.credentials;
        state.known_hosts = snapshot.known_hosts;
        state.tunnels = snapshot.tunnels;
        state.snippets = snapshot.snippets;
        state.snippet_folders = snapshot.snippet_folders;
        state.notes = snapshot.notes;
        state.note_folders = snapshot.note_folders;
        self.read_epoch.fetch_add(2, Ordering::AcqRel);
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok(())
    }

    pub fn load_local_sync_state(&self) -> VaultResult<(Option<String>, VaultSyncSnapshot)> {
        const SYNC_BASE_AAD: &str = "webdav_sync_base_snapshot";
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let raw = self.store.lock().load_sync_state()?;
        let base = match raw.base_snapshot_ciphertext {
            Some(blob) => {
                let plain = VaultCrypto::decrypt_local_secret(&state.dek, SYNC_BASE_AAD, &blob)
                    .or_else(|_| {
                        VaultCrypto::decrypt_record(
                            &state.dek,
                            state.header.vault_id,
                            VaultRecordKind::Group,
                            &blob,
                        )
                    })?;
                decode_json(&plain)?
            }
            None => VaultSyncSnapshot::default(),
        };
        Ok((raw.last_synced_etag, base))
    }

    pub fn save_local_sync_state(
        &self,
        etag: Option<String>,
        base: &VaultSyncSnapshot,
    ) -> VaultResult<()> {
        const SYNC_BASE_AAD: &str = "webdav_sync_base_snapshot";
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        let plain = Zeroizing::new(
            serde_json::to_vec(base)
                .map_err(|e| VaultError::Serialization(format!("encode base snapshot: {e}")))?,
        );
        let ciphertext = VaultCrypto::encrypt_local_secret(&state.dek, SYNC_BASE_AAD, &plain)?;
        self.store.lock().save_sync_state(&LocalSyncState {
            last_synced_etag: etag,
            base_snapshot_ciphertext: Some(ciphertext),
        })
    }
}

fn decode_json<T: DeserializeOwned>(bytes: &[u8]) -> VaultResult<T> {
    serde_json::from_slice(bytes)
        .map_err(|e| VaultError::Serialization(format!("decode record failed: {e}")))
}

#[cfg(test)]
mod tests {
    use pipit_core::{SecretText, SshHostConfig};
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn host_protocol_memory_rejects_stale_missing_and_deleted_profiles() {
        let directory = tempdir().unwrap();
        let vault = make_test_vault(&directory.path().join("host-revisions.db"));
        vault.initialize("fixture password").unwrap();
        let original = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Fixture host".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("old.example.invalid", 22, "ops")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let mut edited = original.clone();
        edited.name = "Edited host".into();
        edited.try_ssh_config_mut().unwrap().hostname = "new.example.invalid".into();
        let edited = vault.save_host(edited).unwrap();
        let mut stale = original.clone();
        stale.try_ssh_config_mut().unwrap().file_transfer_protocol =
            Some(pipit_core::SshFileTransferProtocol::Scp);
        assert!(matches!(
            vault.save_host_if_current(stale, Some(original.meta.revision)),
            Err(VaultError::RecordChanged)
        ));
        assert_eq!(vault.get_host(edited.meta.id).unwrap(), edited);

        let mut remembered = edited.clone();
        remembered
            .try_ssh_config_mut()
            .unwrap()
            .file_transfer_protocol = Some(pipit_core::SshFileTransferProtocol::Scp);
        let saved = vault
            .save_host_if_current(remembered, Some(edited.meta.revision))
            .unwrap();
        assert_eq!(saved.name, edited.name);
        assert_eq!(
            saved.try_ssh_config().unwrap().hostname,
            "new.example.invalid"
        );
        assert_eq!(saved.meta.revision, edited.meta.revision + 1);
        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(vault.get_host(saved.meta.id).unwrap(), saved);

        let mut missing = saved.clone();
        missing.meta.id = Uuid::new_v4();
        assert!(matches!(
            vault.save_host_if_current(missing, Some(saved.meta.revision)),
            Err(VaultError::RecordChanged)
        ));
        vault.delete_host(saved.meta.id).unwrap();
        assert!(matches!(
            vault.save_host_if_current(saved.clone(), Some(saved.meta.revision)),
            Err(VaultError::RecordChanged)
        ));
        vault.lock();
        assert!(matches!(
            vault.save_host_if_current(saved.clone(), Some(saved.meta.revision)),
            Err(VaultError::Locked)
        ));
    }

    #[test]
    fn deleting_host_groups_promotes_children_and_hosts_and_persists_them() {
        let dir = tempdir().unwrap();
        let vault = make_test_vault(&dir.path().join("groups.db"));
        vault.initialize("fixture password").unwrap();
        let root = vault.create_group_in("Root", None).unwrap();
        let middle = vault.create_group_in("Middle", Some(root.meta.id)).unwrap();
        let child = vault
            .create_group_in("Child", Some(middle.meta.id))
            .unwrap();
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Server".into(),
                group_id: Some(middle.meta.id),
                tags: Vec::new(),
                protocol: pipit_core::ProtocolConfig::Ssh(pipit_core::SshHostConfig::new(
                    "192.0.2.1",
                    22,
                    "root",
                )),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();

        let renamed = vault.upsert_group("Renamed", Some(child.meta.id)).unwrap();
        assert_eq!(renamed.parent_id, Some(middle.meta.id));
        assert!(matches!(
            vault.upsert_group("Missing", Some(Uuid::new_v4())),
            Err(VaultError::NotFound(_))
        ));
        vault.delete_group(middle.meta.id).unwrap();
        let promoted = vault
            .list_groups()
            .unwrap()
            .into_iter()
            .find(|group| group.meta.id == child.meta.id)
            .unwrap();
        assert_eq!(promoted.parent_id, Some(root.meta.id));
        assert!(promoted.meta.revision > renamed.meta.revision);
        let moved = vault.get_host(host.meta.id).unwrap();
        assert_eq!(moved.group_id, Some(root.meta.id));
        assert!(moved.meta.revision > host.meta.revision);

        vault.delete_group(root.meta.id).unwrap();
        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(vault.get_host(host.meta.id).unwrap().group_id, None);
        let groups = vault.list_groups().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].parent_id, None);
        assert_eq!(groups[0].name, "Renamed");
        let snapshot = vault.export_sync_snapshot().unwrap();
        assert!(snapshot.groups[&root.meta.id].meta.is_deleted());
        assert!(snapshot.groups[&middle.meta.id].meta.is_deleted());
    }

    #[test]
    fn move_group_reparents_roots_and_rejects_cycles_without_mutating() {
        let dir = tempdir().unwrap();
        let vault = make_test_vault(&dir.path().join("move-group.db"));
        vault.initialize("fixture password").unwrap();
        let root = vault.create_group_in("Root", None).unwrap();
        let middle = vault.create_group_in("Middle", Some(root.meta.id)).unwrap();
        let child = vault.create_group_in("Child", Some(middle.meta.id)).unwrap();
        let other = vault.create_group_in("Other", None).unwrap();

        assert!(matches!(
            vault.move_group(root.meta.id, Some(root.meta.id)),
            Err(VaultError::InvalidGroupHierarchy)
        ));
        assert!(matches!(
            vault.move_group(root.meta.id, Some(child.meta.id)),
            Err(VaultError::InvalidGroupHierarchy)
        ));
        assert!(matches!(
            vault.move_group(root.meta.id, Some(Uuid::new_v4())),
            Err(VaultError::NotFound(_))
        ));

        let unchanged = vault.move_group(middle.meta.id, Some(root.meta.id)).unwrap();
        assert_eq!(unchanged.parent_id, Some(root.meta.id));
        assert_eq!(unchanged.meta.revision, middle.meta.revision);

        let moved = vault.move_group(child.meta.id, Some(other.meta.id)).unwrap();
        assert_eq!(moved.parent_id, Some(other.meta.id));
        assert!(moved.meta.revision > child.meta.revision);

        let promoted = vault.move_group(middle.meta.id, None).unwrap();
        assert_eq!(promoted.parent_id, None);
        assert!(promoted.meta.revision > middle.meta.revision);

        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        let groups = vault.list_groups().unwrap();
        let parent = |id| {
            groups
                .iter()
                .find(|group| group.meta.id == id)
                .unwrap()
                .parent_id
        };
        assert_eq!(parent(root.meta.id), None);
        assert_eq!(parent(middle.meta.id), None);
        assert_eq!(parent(child.meta.id), Some(other.meta.id));
    }

    #[test]
    fn reorder_group_orders_siblings_across_parents_and_persists() {
        let dir = tempdir().unwrap();
        let vault = make_test_vault(&dir.path().join("reorder-group.db"));
        vault.initialize("fixture password").unwrap();
        let root_a = vault.create_group_in("Root A", None).unwrap();
        let root_b = vault.create_group_in("Root B", None).unwrap();
        let root_c = vault.create_group_in("Root C", None).unwrap();
        let child_a1 = vault
            .create_group_in("Child A1", Some(root_a.meta.id))
            .unwrap();
        let child_a2 = vault
            .create_group_in("Child A2", Some(root_a.meta.id))
            .unwrap();
        let child_a3 = vault
            .create_group_in("Child A3", Some(root_a.meta.id))
            .unwrap();
        let sibling_order = |parent_id| {
            let mut groups: Vec<_> = vault
                .list_groups()
                .unwrap()
                .into_iter()
                .filter(|group| group.parent_id == parent_id)
                .collect();
            groups.sort_by(|a, b| {
                a.sort_order
                    .cmp(&b.sort_order)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.meta.id.cmp(&b.meta.id))
            });
            groups
                .into_iter()
                .map(|group| group.meta.id)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            sibling_order(None),
            vec![root_a.meta.id, root_b.meta.id, root_c.meta.id]
        );
        assert_eq!(
            sibling_order(Some(root_a.meta.id)),
            vec![child_a1.meta.id, child_a2.meta.id, child_a3.meta.id]
        );

        vault
            .reorder_group(root_c.meta.id, None, 0)
            .unwrap();
        assert_eq!(
            sibling_order(None),
            vec![root_c.meta.id, root_a.meta.id, root_b.meta.id]
        );

        vault
            .reorder_group(child_a2.meta.id, None, 1)
            .unwrap();
        assert_eq!(
            sibling_order(None),
            vec![
                root_c.meta.id,
                child_a2.meta.id,
                root_a.meta.id,
                root_b.meta.id
            ]
        );
        vault
            .reorder_group(child_a3.meta.id, Some(root_a.meta.id), 0)
            .unwrap();
        assert_eq!(
            sibling_order(Some(root_a.meta.id)),
            vec![child_a3.meta.id, child_a1.meta.id]
        );
        assert!(matches!(
            vault.reorder_group(root_a.meta.id, Some(child_a1.meta.id), 0),
            Err(VaultError::InvalidGroupHierarchy)
        ));

        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(
            sibling_order(None),
            vec![
                root_c.meta.id,
                child_a2.meta.id,
                root_a.meta.id,
                root_b.meta.id
            ]
        );
        assert_eq!(
            sibling_order(Some(root_a.meta.id)),
            vec![child_a3.meta.id, child_a1.meta.id]
        );
        let root_d = vault.create_group_in("Root D", None).unwrap();
        assert_eq!(
            sibling_order(None).last().copied(),
            Some(root_d.meta.id),
            "a new group must append after the existing manual order"
        );
    }

    #[test]
    fn snippet_triggers_are_unique_revision_safe_and_encrypted() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("triggers.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture password").unwrap();
        let host = Uuid::new_v4();
        let mut snippet =
            SnippetRecord::new("Java output", "System.out.println()\n  echo {{value:ok}}");
        snippet.trigger = Some(" sout ".into());
        snippet.send_line_by_line = true;
        snippet.description = Some("Private description".into());
        snippet.usage_notes = Some("Review before sending".into());
        snippet.language = Some("java".into());
        snippet.applicable_host_ids = vec![host];
        let saved = vault.save_snippet(snippet).unwrap();
        let initial_records = vault.list_snippets().unwrap();
        let index = pipit_core::SnippetTriggerIndex::build(1, &initial_records)
            .with_read_epoch(vault.read_epoch());
        assert!(index.get("sout").is_some());
        assert_eq!(saved.trigger.as_deref(), Some("sout"));

        let mut duplicate = SnippetRecord::new("Other", "Keep this draft");
        duplicate.trigger = Some("sout".into());
        assert!(matches!(
            vault.save_snippet(duplicate.clone()),
            Err(VaultError::DuplicateSnippetTrigger)
        ));
        duplicate.trigger = Some("bad trigger".into());
        assert!(matches!(
            vault.save_snippet(duplicate.clone()),
            Err(VaultError::InvalidSnippetTrigger)
        ));
        duplicate.trigger = Some("Sout".into());
        assert!(vault.save_snippet(duplicate).is_ok());

        let mut edited = saved.clone();
        edited.name = "Renamed".into();
        edited.applicable_host_ids.clear();
        let edited = vault
            .save_snippet_if_current(edited, Some(saved.meta.revision))
            .unwrap();
        assert!(index.get("sout").is_none());
        assert_eq!(edited.applicable_host_ids, [host]);
        assert!(matches!(
            vault.save_snippet_if_current(saved, Some(0)),
            Err(VaultError::RecordChanged)
        ));
        vault.lock();
        assert!(matches!(vault.list_snippets(), Err(VaultError::Locked)));
        for file in [&path, &directory.path().join("triggers.db-wal")] {
            if let Ok(bytes) = std::fs::read(file) {
                let text = String::from_utf8_lossy(&bytes);
                assert!(!text.contains("System.out.println()"));
                assert!(!text.contains("Private description"));
            }
        }
        vault.unlock_with_password("fixture password").unwrap();
        assert!(index.get("sout").is_none());
        assert_eq!(
            vault
                .list_snippets()
                .unwrap()
                .into_iter()
                .find(|s| s.meta.id == edited.meta.id)
                .unwrap(),
            edited
        );
        let mut single = edited.clone();
        single.body = "one line".into();
        assert!(
            !vault
                .save_snippet_if_current(single, Some(edited.meta.revision))
                .unwrap()
                .send_line_by_line
        );
        vault.delete_snippet(edited.meta.id).unwrap();
        let mut replacement = SnippetRecord::new("Replacement", "new body");
        replacement.trigger = Some("sout".into());
        assert!(vault.save_snippet(replacement).is_ok());
    }

    #[test]
    fn old_encrypted_vault_records_load_with_new_defaults() {
        let directory = tempdir().unwrap();
        let vault = make_test_vault(&directory.path().join("old.db"));
        vault.initialize("fixture password").unwrap();
        let mut legacy = SnippetRecord::new("Legacy", "  echo {{environment:staging}}\n");
        legacy.favorite = true;
        legacy.tags = vec!["ops".into()];
        legacy.applicable_host_ids = vec![Uuid::new_v4()];
        let saved = vault.save_snippet(legacy).unwrap();
        let mut json = serde_json::to_value(&saved).unwrap();
        for field in [
            "trigger",
            "send_line_by_line",
            "description",
            "usage_notes",
            "language",
        ] {
            json.as_object_mut().unwrap().remove(field);
        }
        {
            let guard = vault.unlocked.lock();
            vault
                .persist_entity(
                    &guard.as_ref().unwrap().dek,
                    &saved.meta,
                    VaultRecordKind::Snippet,
                    &json,
                )
                .unwrap();
        }
        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(vault.list_snippets().unwrap(), [saved]);
    }

    #[test]
    fn snippet_folders_are_persisted_and_require_empty_contents_to_delete() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("snippets.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture password").unwrap();
        let parent = vault.save_snippet_folder("Operations", None).unwrap();
        let child = vault
            .save_snippet_folder("Logs", Some(parent.meta.id))
            .unwrap();
        let host = Uuid::new_v4();
        let snippet = vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Inspect".into(),
                group: None,
                tags: vec!["readonly".into()],
                body: "journalctl -u {{service:ssh}}".into(),
                mode: pipit_core::SnippetExecutionMode::Insert,
                folder_id: Some(child.meta.id),
                favorite: true,
                applicable_host_ids: vec![host, host],
                trigger: None,
                send_line_by_line: false,
                description: None,
                usage_notes: None,
                language: None,
            })
            .unwrap();
        assert_eq!(snippet.applicable_host_ids, [host]);
        let mut edited = snippet.clone();
        edited.name = "Updated".into();
        let edited = vault
            .save_snippet_if_current(edited, Some(snippet.meta.revision))
            .unwrap();
        assert!(matches!(
            vault.save_snippet_if_current(snippet.clone(), Some(snippet.meta.revision)),
            Err(VaultError::RecordChanged)
        ));
        assert!(matches!(
            vault.delete_snippet_folder(parent.meta.id),
            Err(VaultError::InvalidSnippet(_))
        ));
        assert!(matches!(
            vault.delete_snippet_folder(child.meta.id),
            Err(VaultError::InvalidSnippet(_))
        ));

        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(vault.list_snippet_folders().unwrap().len(), 2);
        assert_eq!(vault.list_snippets().unwrap(), [edited.clone()]);
        vault.delete_snippet(edited.meta.id).unwrap();
        vault.delete_snippet_folder(child.meta.id).unwrap();
        let mut orphan = edited;
        orphan.meta = VaultRecordMeta::new(Uuid::nil());
        assert!(matches!(
            vault.save_snippet(orphan),
            Err(VaultError::InvalidSnippet(_))
        ));
        vault.delete_snippet_folder(parent.meta.id).unwrap();
        let snapshot = vault.export_sync_snapshot().unwrap();
        assert!(snapshot.snippet_folders[&parent.meta.id].meta.is_deleted());
        assert!(snapshot.snippet_folders[&child.meta.id].meta.is_deleted());
    }

    #[test]
    fn legacy_snippet_groups_become_persistent_root_folders() {
        let dir = tempdir().unwrap();
        let vault = make_test_vault(&dir.path().join("legacy.db"));
        vault.initialize("fixture password").unwrap();
        let snippet = vault
            .save_snippet(SnippetRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "legacy".into(),
                group: Some("Docker".into()),
                tags: Vec::new(),
                body: "docker ps".into(),
                mode: pipit_core::SnippetExecutionMode::Insert,
                folder_id: None,
                favorite: false,
                applicable_host_ids: Vec::new(),
                trigger: None,
                send_line_by_line: false,
                description: None,
                usage_notes: None,
                language: None,
            })
            .unwrap();
        vault.migrate_snippet_groups().unwrap();
        vault.migrate_snippet_groups().unwrap();
        let folders = vault.list_snippet_folders().unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "Docker");
        let migrated = vault.list_snippets().unwrap().pop().unwrap();
        assert_eq!(migrated.meta.id, snippet.meta.id);
        assert_eq!(migrated.folder_id, Some(folders[0].meta.id));
        assert!(migrated.group.is_none());
    }

    #[test]
    fn legacy_snippet_and_sync_snapshots_decode_with_new_fields() {
        let legacy = SnippetRecord {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "legacy".into(),
            group: Some("ops".into()),
            tags: Vec::new(),
            body: "echo ok".into(),
            mode: pipit_core::SnippetExecutionMode::Insert,
            folder_id: None,
            favorite: false,
            applicable_host_ids: Vec::new(),
            trigger: None,
            send_line_by_line: false,
            description: None,
            usage_notes: None,
            language: None,
        };
        let mut json = serde_json::to_value(&legacy).unwrap();
        let fields = json.as_object_mut().unwrap();
        fields.remove("folder_id");
        fields.remove("favorite");
        fields.remove("applicable_host_ids");
        assert_eq!(
            serde_json::from_value::<SnippetRecord>(json).unwrap(),
            legacy
        );
        let mut json = serde_json::to_value(VaultSyncSnapshot::default()).unwrap();
        json.as_object_mut().unwrap().remove("snippet_folders");
        assert!(
            serde_json::from_value::<VaultSyncSnapshot>(json)
                .unwrap()
                .snippet_folders
                .is_empty()
        );
    }

    #[test]
    fn notes_are_encrypted_versioned_and_hidden_while_locked() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("notes.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture master password").unwrap();
        let folder = vault.save_note_folder("Operations", None).unwrap();
        let child = vault
            .save_note_folder("Deployments", Some(folder.meta.id))
            .unwrap();
        let host = Uuid::new_v4();
        let starting = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "fixture note".into(),
                    folder_id: Some(child.meta.id),
                    tags: vec!["qa".into(), "qa".into()],
                    linked_host_ids: vec![host],
                    body_markdown: SecretText::new("fixture private markdown body"),
                },
                None,
            )
            .unwrap();
        assert_eq!(starting.tags, ["qa"]);
        let mut edited = starting.clone();
        edited.tags = vec!["new".into()];
        let saved = vault
            .save_note(edited, Some(starting.meta.revision))
            .unwrap();
        assert!(matches!(
            vault.save_note(starting.clone(), Some(starting.meta.revision)),
            Err(VaultError::RecordChanged)
        ));
        vault.lock();
        assert!(matches!(vault.list_notes(), Err(VaultError::Locked)));
        for file in [path.clone(), directory.path().join("notes.db-wal")] {
            if let Ok(bytes) = std::fs::read(file) {
                assert!(!String::from_utf8_lossy(&bytes).contains("fixture private markdown body"));
            }
        }
        vault
            .unlock_with_password("fixture master password")
            .unwrap();
        assert_eq!(vault.list_notes().unwrap(), [saved.clone()]);
        vault
            .delete_note(saved.meta.id, saved.meta.revision)
            .unwrap();
        assert!(vault.list_notes().unwrap().is_empty());
        assert!(
            vault.export_sync_snapshot().unwrap().notes[&saved.meta.id]
                .meta
                .is_deleted()
        );
    }

    #[test]
    fn note_associations_and_body_share_one_revision_and_failed_storage_does_not_advance_it() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("note-revisions.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture password").unwrap();
        let base = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "General".into(),
                    folder_id: None,
                    tags: vec!["ops".into()],
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new("old body"),
                },
                None,
            )
            .unwrap();
        let mut body = base.clone();
        body.body_markdown = SecretText::new("latest body");
        let mut association = base.clone();
        association.linked_host_ids = vec![Uuid::new_v4(), Uuid::new_v4()];
        let saved = vault
            .save_note(association, Some(base.meta.revision))
            .unwrap();
        assert!(matches!(
            vault.save_note(body, Some(base.meta.revision)),
            Err(VaultError::RecordChanged)
        ));
        let mut combined = saved.clone();
        combined.body_markdown = SecretText::new("latest body");
        let database = rusqlite::Connection::open(&path).unwrap();
        database.execute_batch("CREATE TRIGGER fail_note_write BEFORE INSERT ON vault_records BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;").unwrap();
        assert!(matches!(
            vault.save_note(combined.clone(), Some(saved.meta.revision)),
            Err(VaultError::Storage(_))
        ));
        assert_eq!(vault.list_notes().unwrap(), [saved.clone()]);
        database
            .execute_batch("DROP TRIGGER fail_note_write;")
            .unwrap();
        let combined = vault
            .save_note(combined, Some(saved.meta.revision))
            .unwrap();
        assert_eq!(combined.body_markdown.expose(), "latest body");
        assert_eq!(combined.linked_host_ids, saved.linked_host_ids);
        let mut general = combined.clone();
        general.linked_host_ids.clear();
        let general = vault
            .save_note(general, Some(combined.meta.revision))
            .unwrap();
        assert!(general.linked_host_ids.is_empty());
        vault.lock();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(vault.list_notes().unwrap(), [general]);
    }

    #[test]
    fn note_folders_must_be_empty_and_deletions_are_persisted_for_sync() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("note-folders.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture master password").unwrap();
        let parent = vault.save_note_folder("Parent", None).unwrap();
        let child = vault
            .save_note_folder("Child", Some(parent.meta.id))
            .unwrap();
        assert!(matches!(
            vault.save_note_folder("Child", Some(parent.meta.id)),
            Err(VaultError::InvalidNote(_))
        ));
        let note = vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "Nested note".into(),
                    folder_id: Some(child.meta.id),
                    tags: vec![],
                    linked_host_ids: vec![],
                    body_markdown: SecretText::new("# Nested"),
                },
                None,
            )
            .unwrap();

        assert!(matches!(
            vault.delete_note_folder(parent.meta.id),
            Err(VaultError::InvalidNote(_))
        ));
        assert!(matches!(
            vault.delete_note_folder(child.meta.id),
            Err(VaultError::InvalidNote(_))
        ));
        assert_eq!(vault.list_notes().unwrap().len(), 1);
        assert_eq!(vault.list_note_folders().unwrap().len(), 2);

        vault.delete_note(note.meta.id, note.meta.revision).unwrap();
        vault.delete_note_folder(child.meta.id).unwrap();
        assert!(matches!(
            vault.save_note_folder("Missing parent", Some(child.meta.id)),
            Err(VaultError::InvalidNote(_))
        ));
        vault.delete_note_folder(parent.meta.id).unwrap();
        assert!(vault.list_note_folders().unwrap().is_empty());
        vault.lock();
        assert!(matches!(
            vault.delete_note_folder(parent.meta.id),
            Err(VaultError::Locked)
        ));
        vault
            .unlock_with_password("fixture master password")
            .unwrap();
        assert!(vault.list_note_folders().unwrap().is_empty());
        let snapshot = vault.export_sync_snapshot().unwrap();
        assert!(snapshot.note_folders[&parent.meta.id].meta.is_deleted());
        assert!(snapshot.note_folders[&child.meta.id].meta.is_deleted());
    }

    #[test]
    fn rename_snippet_folder_updates_revision_persists_and_validates() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("rename-snippet-folders.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture master password").unwrap();

        let root_a = vault.save_snippet_folder("Alpha", None).unwrap();
        let root_b = vault.save_snippet_folder("Beta", None).unwrap();
        let child_a = vault
            .save_snippet_folder("Shared", Some(root_a.meta.id))
            .unwrap();
        let child_b = vault
            .save_snippet_folder("Other", Some(root_b.meta.id))
            .unwrap();

        // Renaming to the same name (with surrounding whitespace) is a no-op
        let same = vault
            .rename_snippet_folder(root_a.meta.id, "  Alpha  ")
            .unwrap();
        assert_eq!(same.name, "Alpha");
        assert_eq!(same.meta.revision, root_a.meta.revision);

        // Normal rename bumps revision and persists across reopen
        let renamed = vault
            .rename_snippet_folder(root_a.meta.id, "  Gamma  ")
            .unwrap();
        assert_eq!(renamed.name, "Gamma");
        assert_eq!(renamed.meta.revision, root_a.meta.revision + 1);

        // Different parent allows same name
        let cross_parent = vault
            .rename_snippet_folder(child_b.meta.id, "Shared")
            .unwrap();
        assert_eq!(cross_parent.name, "Shared");
        assert_eq!(cross_parent.meta.revision, child_b.meta.revision + 1);

        // Empty, whitespace-only, oversized, and sibling duplicate names are rejected
        assert!(matches!(
            vault.rename_snippet_folder(root_b.meta.id, ""),
            Err(VaultError::InvalidSnippet(_))
        ));
        assert!(matches!(
            vault.rename_snippet_folder(root_b.meta.id, "   "),
            Err(VaultError::InvalidSnippet(_))
        ));
        assert!(matches!(
            vault.rename_snippet_folder(root_b.meta.id, &"x".repeat(161)),
            Err(VaultError::InvalidSnippet(_))
        ));
        assert!(matches!(
            vault.rename_snippet_folder(root_b.meta.id, "Gamma"),
            Err(VaultError::InvalidSnippet(_))
        ));

        // Missing or deleted folder returns NotFound
        assert!(matches!(
            vault.rename_snippet_folder(Uuid::new_v4(), "Missing"),
            Err(VaultError::NotFound(_))
        ));
        vault.delete_snippet_folder(child_a.meta.id).unwrap();
        assert!(matches!(
            vault.rename_snippet_folder(child_a.meta.id, "Revived"),
            Err(VaultError::NotFound(_))
        ));

        // Persisted across lock/unlock
        vault.lock();
        assert!(matches!(
            vault.rename_snippet_folder(root_b.meta.id, "Locked"),
            Err(VaultError::Locked)
        ));
        vault
            .unlock_with_password("fixture master password")
            .unwrap();
        let folders = vault.list_snippet_folders().unwrap();
        assert!(folders.iter().any(|f| f.meta.id == root_a.meta.id
            && f.name == "Gamma"
            && f.meta.revision == renamed.meta.revision));
        assert!(
            folders
                .iter()
                .any(|f| f.meta.id == child_b.meta.id && f.name == "Shared")
        );
    }

    #[test]
    fn rename_note_folder_updates_revision_persists_and_validates() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("rename-note-folders.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture master password").unwrap();

        let root_a = vault.save_note_folder("Alpha", None).unwrap();
        let root_b = vault.save_note_folder("Beta", None).unwrap();
        let child_a = vault
            .save_note_folder("Shared", Some(root_a.meta.id))
            .unwrap();
        let child_b = vault
            .save_note_folder("Other", Some(root_b.meta.id))
            .unwrap();

        // Renaming to the same name (with surrounding whitespace) is a no-op
        let same = vault
            .rename_note_folder(root_a.meta.id, "  Alpha  ")
            .unwrap();
        assert_eq!(same.name, "Alpha");
        assert_eq!(same.meta.revision, root_a.meta.revision);

        // Normal rename bumps revision and persists across reopen
        let renamed = vault
            .rename_note_folder(root_a.meta.id, "  Gamma  ")
            .unwrap();
        assert_eq!(renamed.name, "Gamma");
        assert_eq!(renamed.meta.revision, root_a.meta.revision + 1);

        // Different parent allows same name
        let cross_parent = vault.rename_note_folder(child_b.meta.id, "Shared").unwrap();
        assert_eq!(cross_parent.name, "Shared");
        assert_eq!(cross_parent.meta.revision, child_b.meta.revision + 1);

        // Empty, whitespace-only, oversized, and sibling duplicate names are rejected
        assert!(matches!(
            vault.rename_note_folder(root_b.meta.id, ""),
            Err(VaultError::InvalidNote(_))
        ));
        assert!(matches!(
            vault.rename_note_folder(root_b.meta.id, "   "),
            Err(VaultError::InvalidNote(_))
        ));
        assert!(matches!(
            vault.rename_note_folder(root_b.meta.id, &"x".repeat(161)),
            Err(VaultError::InvalidNote(_))
        ));
        assert!(matches!(
            vault.rename_note_folder(root_b.meta.id, "Gamma"),
            Err(VaultError::InvalidNote(_))
        ));

        // Missing or deleted folder returns NotFound
        assert!(matches!(
            vault.rename_note_folder(Uuid::new_v4(), "Missing"),
            Err(VaultError::NotFound(_))
        ));
        vault.delete_note_folder(child_a.meta.id).unwrap();
        assert!(matches!(
            vault.rename_note_folder(child_a.meta.id, "Revived"),
            Err(VaultError::NotFound(_))
        ));

        // Persisted across lock/unlock
        vault.lock();
        assert!(matches!(
            vault.rename_note_folder(root_b.meta.id, "Locked"),
            Err(VaultError::Locked)
        ));
        vault
            .unlock_with_password("fixture master password")
            .unwrap();
        let folders = vault.list_note_folders().unwrap();
        assert!(folders.iter().any(|f| f.meta.id == root_a.meta.id
            && f.name == "Gamma"
            && f.meta.revision == renamed.meta.revision));
        assert!(
            folders
                .iter()
                .any(|f| f.meta.id == child_b.meta.id && f.name == "Shared")
        );
    }

    fn make_test_vault(path: &Path) -> VaultService {
        let store = VaultStore::open(path).expect("open sqlite store");
        VaultService::open_with_options(store, KdfParams::fast_for_test(), None)
            .expect("open vault service")
    }

    #[test]
    fn adb_profiles_round_trip_through_encrypted_records_and_sync_snapshots() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("vault.db");
        let vault = make_test_vault(&path);
        vault.initialize("fixture password").unwrap();
        let profile = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "ADB phone".into(),
                group_id: None,
                tags: vec!["android".into()],
                notes: Some("wireless phone".into()),
                appearance: Default::default(),
                protocol: ProtocolConfig::Adb(
                    pipit_core::AdbConfig::parse("adb tcp:192.0.2.1:37123").unwrap(),
                ),
            })
            .unwrap();
        let snapshot = vault.export_sync_snapshot().unwrap();
        let encoded = serde_json::to_vec(&snapshot).unwrap();
        let decoded: VaultSyncSnapshot = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.hosts[&profile.meta.id], profile);
        vault.apply_sync_snapshot(decoded).unwrap();
        vault.lock();
        drop(vault);
        let reopened = make_test_vault(&path);
        let attempt = reopened.begin_unlock_attempt();
        let prepared = reopened.prepare_unlock_with_password(attempt, "fixture password").unwrap();
        reopened.complete_unlock(prepared).unwrap();
        assert_eq!(reopened.get_host(profile.meta.id).unwrap(), profile);
    }

    #[test]
    fn master_password_minimum_is_six_characters() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        assert!(matches!(
            svc.initialize("12345"),
            Err(VaultError::InvalidPassword)
        ));
        assert_eq!(svc.status(), VaultStatus::Uninitialized);
        svc.initialize("123456").unwrap();
        assert!(matches!(
            svc.change_master_password("123456", "12345"),
            Err(VaultError::InvalidPassword)
        ));
    }

    #[test]
    fn init_zero_plaintext_on_disk_and_wrong_password_rejected() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("vault.db");
        let svc = make_test_vault(&db_path);

        assert_eq!(svc.status(), VaultStatus::Uninitialized);
        svc.initialize("SuperSecretMaster!123").unwrap();
        assert_eq!(svc.status(), VaultStatus::Unlocked);

        let mut ssh = SshHostConfig::new("prod-api-secret-host.internal", 2222, "deploy");
        ssh.auth = AuthMethod::Password {
            password: SecretText::new("ultra-secret-ssh-pass-999"),
        };
        let host = HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Production API 01".to_string(),
            group_id: None,
            tags: vec!["prod".to_string()],
            protocol: ProtocolConfig::Ssh(ssh),
            appearance: Default::default(),
            notes: None,
        };
        svc.save_host(host).unwrap();
        svc.lock();
        assert_eq!(svc.status(), VaultStatus::Locked);

        // Locked vault rejects reads
        assert!(matches!(svc.list_hosts(), Err(VaultError::Locked)));

        // Inspect raw vault.db bytes: zero plaintext hostnames or secrets may appear!
        let raw_bytes = std::fs::read(&db_path).unwrap();
        let raw_lossy = String::from_utf8_lossy(&raw_bytes);
        assert!(!raw_lossy.contains("prod-api-secret-host.internal"));
        assert!(!raw_lossy.contains("ultra-secret-ssh-pass-999"));
        assert!(!raw_lossy.contains("Production API 01"));

        // Wrong password fails cleanly
        assert!(matches!(
            svc.unlock_with_password("WrongPassword"),
            Err(VaultError::InvalidPassword)
        ));
        assert_eq!(svc.status(), VaultStatus::Locked);

        // Correct password unlocks and restores record
        svc.unlock_with_password("SuperSecretMaster!123").unwrap();
        let hosts = svc.list_hosts().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "Production API 01");
    }

    #[test]
    fn master_password_change_rewraps_dek_without_data_loss() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("vault.db");
        let svc = make_test_vault(&db_path);

        svc.initialize("OldMasterPass").unwrap();
        svc.store_webdav_password("dav-secret-before-rotation")
            .unwrap();
        let encrypted_before = svc.store.lock().get_local_secret(WEBDAV_PASSWORD).unwrap();
        let host = svc
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "bastion".to_string(),
                group_id: None,
                tags: vec![],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("10.0.0.1", 22, "root")),
                appearance: Default::default(),
                notes: None,
            })
            .unwrap();
        let orig_rev = host.meta.revision;

        // Wrong current password rejected
        assert!(matches!(
            svc.change_master_password("Nope", "NewMasterPass"),
            Err(VaultError::InvalidPassword)
        ));

        // Rotate Master Password
        svc.change_master_password("OldMasterPass", "NewMasterPass")
            .unwrap();
        drop(svc);
        let svc = make_test_vault(&db_path);

        // Old password no longer works; new password works and preserves revision
        assert!(matches!(
            svc.unlock_with_password("OldMasterPass"),
            Err(VaultError::InvalidPassword)
        ));
        svc.unlock_with_password("NewMasterPass").unwrap();
        let loaded = svc.get_host(host.meta.id).unwrap();
        assert_eq!(loaded.name, "bastion");
        assert_eq!(loaded.meta.revision, orig_rev);
        assert_eq!(
            svc.load_webdav_password().unwrap().as_deref(),
            Some("dav-secret-before-rotation")
        );
        assert_eq!(
            svc.store.lock().get_local_secret(WEBDAV_PASSWORD).unwrap(),
            encrypted_before
        );
    }

    #[test]
    fn tombstone_deletion_persists_across_unlock() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("vault.db");
        let svc = make_test_vault(&db_path);

        svc.initialize("Master123").unwrap();
        let h1 = svc
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "ephemeral-node".to_string(),
                group_id: None,
                tags: vec![],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("10.0.0.9", 22, "ubuntu")),
                appearance: Default::default(),
                notes: None,
            })
            .unwrap();

        svc.delete_host(h1.meta.id).unwrap();
        assert!(svc.list_hosts().unwrap().is_empty());

        let all_with_tombstones = svc.list_hosts_including_tombstones().unwrap();
        assert_eq!(all_with_tombstones.len(), 1);
        assert!(all_with_tombstones[0].meta.is_deleted());
        assert_eq!(all_with_tombstones[0].meta.revision, 2);

        svc.lock();
        svc.unlock_with_password("Master123").unwrap();
        assert!(svc.list_hosts().unwrap().is_empty());
        assert!(
            svc.list_hosts_including_tombstones().unwrap()[0]
                .meta
                .is_deleted()
        );
    }

    #[test]
    fn known_hosts_revocation_and_idle_timeout() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("vault.db");
        let svc = make_test_vault(&db_path);

        svc.initialize("MasterPass!").unwrap();
        let kh = svc
            .upsert_known_host("prod-01", 22, "ssh-ed25519", "AAAA...", "SHA256:abc123")
            .unwrap();
        assert!(matches!(
            svc.upsert_known_host("prod-01", 22, "ssh-ed25519", "BBBB...", "SHA256:xyz123"),
            Err(VaultError::KnownHostChanged)
        ));
        let replacement = svc
            .replace_known_host(
                "prod-01",
                22,
                "ssh-ed25519",
                "BBBB...",
                "SHA256:xyz123",
                Some("SHA256:abc123"),
            )
            .unwrap();
        assert_eq!(replacement.meta.id, kh.meta.id);
        assert!(matches!(
            svc.replace_known_host(
                "prod-01",
                22,
                "ssh-ed25519",
                "CCCC...",
                "SHA256:stale",
                Some("SHA256:abc123")
            ),
            Err(VaultError::KnownHostChanged)
        ));
        assert_eq!(svc.list_known_hosts().unwrap().len(), 1);
        svc.delete_known_host(kh.meta.id).unwrap();
        assert!(svc.list_known_hosts().unwrap().is_empty());
        assert!(svc.find_known_host("prod-01", 22).unwrap().is_none());

        // Dynamic idle lock timeout
        svc.set_idle_lock_timeout(Some(Duration::ZERO));
        assert!(svc.check_idle_lock());
        assert_eq!(svc.status(), VaultStatus::Locked);
    }

    #[test]
    fn webdav_password_is_local_encrypted_and_requires_unlock_even_to_delete() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("vault.db");
        let svc = make_test_vault(&db_path);
        let password = "  app-password-密码-123  ";
        svc.initialize("test-master").unwrap();
        assert!(svc.load_webdav_password().unwrap().is_none());
        svc.store_webdav_password(password).unwrap();

        let ciphertext = svc
            .store
            .lock()
            .get_local_secret(WEBDAV_PASSWORD)
            .unwrap()
            .unwrap();
        let (_, dek) = svc.sync_crypto_material().unwrap();
        assert!(VaultCrypto::decrypt_local_secret(&dek, "other_secret", &ciphertext).is_err());
        let record_ciphertext = VaultCrypto::encrypt_record(
            &dek,
            Uuid::nil(),
            VaultRecordKind::Host,
            password.as_bytes(),
        )
        .unwrap();
        assert!(
            VaultCrypto::decrypt_local_secret(&dek, WEBDAV_PASSWORD, &record_ciphertext).is_err()
        );
        assert_eq!(
            svc.export_sync_snapshot().unwrap(),
            VaultSyncSnapshot::default()
        );
        for file in [&db_path, &dir.path().join("vault.db-wal")] {
            let bytes = std::fs::read(file).unwrap();
            assert!(
                !bytes
                    .windows(password.len())
                    .any(|window| window == password.as_bytes())
            );
        }
        drop(svc);

        let svc = make_test_vault(&db_path);
        assert!(matches!(
            svc.load_webdav_password(),
            Err(VaultError::Locked)
        ));
        assert!(matches!(
            svc.store_webdav_password("replacement"),
            Err(VaultError::Locked)
        ));
        assert!(matches!(
            svc.store_webdav_password(""),
            Err(VaultError::Locked)
        ));
        svc.unlock_with_password("test-master").unwrap();
        assert_eq!(
            svc.load_webdav_password().unwrap().as_deref(),
            Some(password)
        );
        svc.store_webdav_password("").unwrap();
        assert!(svc.load_webdav_password().unwrap().is_none());
        assert!(
            svc.store
                .lock()
                .get_local_secret(WEBDAV_PASSWORD)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn prepared_password_requires_explicit_acceptance_and_relock_cancels_it() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        svc.lock();
        let mut events = svc.subscribe();
        let attempt = svc.begin_unlock_attempt();
        let prepared = svc.prepare_unlock_with_password(attempt, "master").unwrap();
        assert_eq!(svc.status(), VaultStatus::Locked);
        assert!(events.try_recv().is_err());

        // A lock must cancel a late result even when the Vault is already locked.
        svc.lock();
        assert!(matches!(
            svc.complete_unlock(prepared),
            Err(VaultError::Canceled)
        ));
        assert_eq!(svc.status(), VaultStatus::Locked);
        assert_eq!(events.try_recv().unwrap(), VaultEvent::Locked);
        assert!(events.try_recv().is_err());
        svc.unlock_with_password("master").unwrap();
        assert_eq!(svc.status(), VaultStatus::Unlocked);
    }

    #[test]
    fn canceled_and_superseded_requests_cannot_unlock_or_create_a_vault() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        let attempt = svc.begin_unlock_attempt();
        let setup = svc.prepare_initialize(attempt, "master").unwrap();
        svc.invalidate_unlock_attempts();
        assert!(matches!(
            svc.complete_unlock(setup),
            Err(VaultError::Canceled)
        ));
        assert_eq!(svc.status(), VaultStatus::Uninitialized);
        assert!(svc.store.lock().load_header().unwrap().is_none());

        svc.initialize("master").unwrap();
        svc.lock();
        let older = svc.begin_unlock_attempt();
        let late = svc.prepare_unlock_with_password(older, "master").unwrap();
        let latest = svc.begin_unlock_attempt();
        assert!(matches!(
            svc.complete_unlock(late),
            Err(VaultError::Canceled)
        ));
        assert!(matches!(
            svc.prepare_unlock_with_password(older, "master"),
            Err(VaultError::Canceled)
        ));
        let current = svc.prepare_unlock_with_password(latest, "master").unwrap();
        svc.complete_unlock(current).unwrap();
        assert_eq!(svc.status(), VaultStatus::Unlocked);
    }

    #[test]
    fn idle_lock_and_password_rotation_invalidate_prepared_keys() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        let attempt = svc.begin_unlock_attempt();
        let prepared = svc.prepare_unlock_with_password(attempt, "master").unwrap();
        svc.set_idle_lock_timeout(Some(Duration::ZERO));
        assert!(svc.check_idle_lock());
        assert!(matches!(
            svc.complete_unlock(prepared),
            Err(VaultError::Canceled)
        ));
        assert_eq!(svc.status(), VaultStatus::Locked);

        svc.unlock_with_password("master").unwrap();
        let attempt = svc.begin_unlock_attempt();
        let prepared = svc.prepare_unlock_with_password(attempt, "master").unwrap();
        svc.change_master_password("master", "new master").unwrap();
        assert!(matches!(
            svc.complete_unlock(prepared),
            Err(VaultError::Canceled)
        ));
        svc.lock();
        assert!(matches!(
            svc.unlock_with_password("master"),
            Err(VaultError::InvalidPassword)
        ));
        assert!(matches!(
            svc.unlock_with_password(""),
            Err(VaultError::InvalidPassword)
        ));
        svc.unlock_with_password("new master").unwrap();
    }

    #[test]
    fn idle_lock_due_reports_expiry_without_locking_the_vault() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        svc.set_idle_lock_timeout(None);
        assert!(!svc.idle_lock_due());
        svc.set_idle_lock_timeout(Some(Duration::ZERO));
        assert!(svc.idle_lock_due());
        assert_eq!(svc.status(), VaultStatus::Unlocked);
        assert!(svc.list_hosts().is_ok());
    }

    #[test]
    fn prepared_keys_are_bound_to_the_service_that_verified_them() {
        let dir = tempdir().unwrap();
        let first = make_test_vault(&dir.path().join("first.db"));
        let second = make_test_vault(&dir.path().join("second.db"));
        first.initialize("master").unwrap();
        second.initialize("master").unwrap();
        first.lock();
        second.lock();
        let attempt = first.begin_unlock_attempt();
        let _other = second.begin_unlock_attempt();
        let prepared = first
            .prepare_unlock_with_password(attempt, "master")
            .unwrap();
        assert!(matches!(
            second.complete_unlock(prepared),
            Err(VaultError::Canceled)
        ));
        assert_eq!(first.status(), VaultStatus::Locked);
        assert_eq!(second.status(), VaultStatus::Locked);
    }

    #[derive(Default)]
    struct MemoryBiometricStore {
        tokens: Mutex<HashMap<Uuid, Zeroizing<Vec<u8>>>>,
        reject_verification: AtomicBool,
    }

    impl BiometricStore for MemoryBiometricStore {
        fn save(&self, id: Uuid, token: &[u8]) -> VaultResult<()> {
            self.tokens
                .lock()
                .insert(id, Zeroizing::new(token.to_vec()));
            Ok(())
        }
        fn load(&self, id: Uuid) -> VaultResult<Zeroizing<Vec<u8>>> {
            if self.reject_verification.load(Ordering::SeqCst) {
                return Err(VaultError::BiometricUnavailable);
            }
            self.tokens
                .lock()
                .get(&id)
                .cloned()
                .ok_or(VaultError::BiometricUnavailable)
        }
        fn revoke(&self, id: Uuid) -> VaultResult<()> {
            self.tokens.lock().remove(&id);
            Ok(())
        }
    }

    fn biometric_test_vault(path: &Path) -> (VaultService, Arc<MemoryBiometricStore>) {
        let backend = Arc::new(MemoryBiometricStore::default());
        let service = VaultService::open_with_biometric_store(
            VaultStore::open(path).unwrap(),
            KdfParams::fast_for_test(),
            None,
            backend.clone(),
        )
        .unwrap();
        (service, backend)
    }

    #[test]
    fn biometric_unlock_is_explicit_local_and_revoked_by_manual_lock() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("vault.db");
        let (svc, backend) = biometric_test_vault(&path);
        svc.initialize("master-enrollment").unwrap();
        let attempt = svc.begin_unlock_attempt();
        assert!(matches!(
            svc.enable_biometric_unlock(attempt, "wrong password"),
            Err(VaultError::InvalidPassword)
        ));
        assert!(!svc.has_biometric_unlock());
        let attempt = svc.begin_unlock_attempt();
        svc.enable_biometric_unlock(attempt, "master-enrollment")
            .unwrap();
        assert!(svc.has_biometric_unlock());
        let disk = std::fs::read(&path).unwrap();
        assert!(
            !disk
                .windows(b"master-enrollment".len())
                .any(|bytes| bytes == b"master-enrollment")
        );
        assert!(
            !disk
                .windows(BIOMETRIC_TOKEN_MAGIC.len())
                .any(|bytes| bytes == BIOMETRIC_TOKEN_MAGIC)
        );
        assert!(svc.export_sync_snapshot().unwrap().credentials.is_empty());

        svc.lock_for_inactivity();
        assert!(svc.has_biometric_unlock());
        let attempt = svc.begin_unlock_attempt();
        let prepared = svc.prepare_unlock_with_biometric(attempt).unwrap();
        assert_eq!(svc.status(), VaultStatus::Locked);
        svc.complete_unlock(prepared).unwrap();
        assert_eq!(svc.status(), VaultStatus::Unlocked);
        svc.lock();
        assert!(!svc.has_biometric_unlock());
        assert!(backend.tokens.lock().is_empty());
        svc.unlock_with_password("master-enrollment").unwrap();
    }

    #[test]
    fn biometric_failure_revokes_the_shortcut_but_password_rotation_preserves_it() {
        let dir = tempdir().unwrap();
        let (svc, backend) = biometric_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        svc.enable_biometric_unlock(svc.begin_unlock_attempt(), "master")
            .unwrap();
        svc.lock_for_inactivity();
        backend.reject_verification.store(true, Ordering::SeqCst);
        assert!(matches!(
            svc.prepare_unlock_with_biometric(svc.begin_unlock_attempt()),
            Err(VaultError::BiometricUnavailable)
        ));
        assert!(!svc.has_biometric_unlock());
        assert!(backend.tokens.lock().is_empty());
        assert_eq!(svc.status(), VaultStatus::Locked);
        svc.unlock_with_password("master").unwrap();

        backend.reject_verification.store(false, Ordering::SeqCst);
        svc.enable_biometric_unlock(svc.begin_unlock_attempt(), "master")
            .unwrap();
        svc.change_master_password("master", "new master").unwrap();
        assert!(svc.has_biometric_unlock());
        svc.lock_for_inactivity();
        let prepared = svc
            .prepare_unlock_with_biometric(svc.begin_unlock_attempt())
            .unwrap();
        svc.complete_unlock(prepared).unwrap();
        svc.lock();
        svc.unlock_with_password("new master").unwrap();
    }

    #[derive(Default)]
    struct MemoryDeviceUnlockStore {
        tokens: Mutex<HashMap<Uuid, Zeroizing<Vec<u8>>>>,
    }

    impl DeviceUnlockStore for MemoryDeviceUnlockStore {
        fn save(&self, vault_id: Uuid, token: &[u8]) -> VaultResult<()> {
            self.tokens
                .lock()
                .insert(vault_id, Zeroizing::new(token.to_vec()));
            Ok(())
        }

        fn load(&self, vault_id: Uuid) -> VaultResult<Option<Zeroizing<Vec<u8>>>> {
            Ok(self.tokens.lock().get(&vault_id).cloned())
        }

        fn revoke(&self, vault_id: Uuid) -> VaultResult<()> {
            self.tokens.lock().remove(&vault_id);
            Ok(())
        }
    }

    #[test]
    fn device_auto_unlock_survives_restart_and_master_password_rotation() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("vault.db");
        let device = Arc::new(MemoryDeviceUnlockStore::default());
        let open = || {
            VaultService::open_with_unlock_stores(
                VaultStore::open(&path).unwrap(),
                KdfParams::fast_for_test(),
                None,
                Arc::new(MemoryBiometricStore::default()),
                device.clone(),
            )
            .unwrap()
        };

        let svc = open();
        svc.initialize("master").unwrap();
        svc.enable_device_auto_unlock().unwrap();
        svc.change_master_password("master", "new master").unwrap();
        svc.lock_for_inactivity();

        let reopened = open();
        assert_eq!(reopened.status(), VaultStatus::Locked);
        assert!(reopened.try_device_auto_unlock().unwrap());
        assert_eq!(reopened.status(), VaultStatus::Unlocked);
        reopened.revoke_device_auto_unlock().unwrap();
        reopened.lock_for_inactivity();

        let third = open();
        assert!(!third.try_device_auto_unlock().unwrap());
        assert_eq!(third.status(), VaultStatus::Locked);
        third.unlock_with_password("new master").unwrap();
    }

    #[test]
    fn canceled_biometric_requests_cannot_enable_or_unlock() {
        let dir = tempdir().unwrap();
        let (svc, _) = biometric_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        let canceled = svc.begin_unlock_attempt();
        svc.cancel_unlock_attempt(canceled);
        assert!(matches!(
            svc.enable_biometric_unlock(canceled, "master"),
            Err(VaultError::Canceled)
        ));
        assert!(!svc.has_biometric_unlock());
        svc.enable_biometric_unlock(svc.begin_unlock_attempt(), "master")
            .unwrap();
        svc.lock_for_inactivity();
        let attempt = svc.begin_unlock_attempt();
        let prepared = svc.prepare_unlock_with_biometric(attempt).unwrap();
        svc.lock();
        assert!(matches!(
            svc.complete_unlock(prepared),
            Err(VaultError::Canceled)
        ));
        assert_eq!(svc.status(), VaultStatus::Locked);
    }

    #[test]
    fn background_inventory_reads_do_not_extend_user_idle_time() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        svc.set_idle_lock_timeout(Some(Duration::from_secs(60)));
        let idle_since = Instant::now() - Duration::from_secs(120);
        svc.unlocked.lock().as_mut().unwrap().last_activity = idle_since;
        svc.list_hosts().unwrap();
        svc.list_groups().unwrap();
        svc.list_credentials().unwrap();
        svc.list_known_hosts().unwrap();
        svc.export_sync_snapshot().unwrap();
        assert_eq!(
            svc.unlocked.lock().as_ref().unwrap().last_activity,
            idle_since
        );
        assert!(svc.check_idle_lock());
        svc.unlock_with_password("master").unwrap();
        svc.unlocked.lock().as_mut().unwrap().last_activity = idle_since;
        svc.touch_activity();
        assert!(!svc.check_idle_lock());
    }

    #[test]
    fn verify_only_checks_keep_the_unlocked_state_intact() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        let observed_epoch = svc
            .read_epoch()
            .load(std::sync::atomic::Ordering::Acquire);
        let host = svc
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "Prod".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("192.0.2.1", 22, "root")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();

        assert!(matches!(
            svc.verify_master_password(svc.begin_unlock_attempt(), "wrong"),
            Err(VaultError::InvalidPassword)
        ));
        assert!(matches!(
            svc.verify_master_password(svc.begin_unlock_attempt(), ""),
            Err(VaultError::InvalidPassword)
        ));
        svc.verify_master_password(svc.begin_unlock_attempt(), "master")
            .unwrap();
        assert_eq!(svc.status(), VaultStatus::Unlocked);
        assert_eq!(
            svc.read_epoch()
                .load(std::sync::atomic::Ordering::Acquire),
            observed_epoch
        );
        assert_eq!(svc.list_hosts().unwrap()[0].meta.id, host.meta.id);

        let canceled = svc.begin_unlock_attempt();
        svc.cancel_unlock_attempt(canceled);
        assert!(matches!(
            svc.verify_master_password(canceled, "master"),
            Err(VaultError::Canceled)
        ));
        assert!(matches!(
            svc.verify_biometric_unlock(svc.begin_unlock_attempt()),
            Err(VaultError::BiometricUnavailable)
        ));

        svc.lock();
        assert!(matches!(
            svc.verify_master_password(svc.begin_unlock_attempt(), "master"),
            Err(VaultError::Locked)
        ));
    }

    #[test]
    fn credential_visitors_never_run_after_locking() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master").unwrap();
        svc.lock();
        let used = AtomicBool::new(false);
        assert!(matches!(
            svc.with_credential(Uuid::nil(), |_| used.store(true, Ordering::SeqCst)),
            Err(VaultError::Locked)
        ));
        assert!(matches!(
            svc.with_host(Uuid::nil(), |_| used.store(true, Ordering::SeqCst)),
            Err(VaultError::Locked)
        ));
        assert!(!used.load(Ordering::SeqCst));
    }

    fn import_request(csv: &[u8], duplicate_policy: DuplicatePolicy) -> VaultImportRequest {
        use pipit_core::{ConfigImporter, TermiusImporter};
        VaultImportRequest {
            report: TermiusImporter.parse(csv),
            duplicate_policy,
            save_passwords: false,
            wrap_in_root_group: None,
        }
    }

    #[test]
    fn host_import_retires_replaced_keys_and_checks_reviewed_targets() {
        let dir = tempdir().unwrap();
        let vault = make_test_vault(&dir.path().join("vault.db"));
        vault.initialize("fixture password").unwrap();
        vault
            .commit_host_import(import_request(b"A,one,22,ops", DuplicatePolicy::Skip))
            .unwrap();
        let original = vault.list_hosts().unwrap().remove(0);
        let summary = vault
            .commit_host_import(import_request(
                b"A,two,22,ops\nB,one,22,ops",
                DuplicatePolicy::Overwrite,
            ))
            .unwrap();
        assert_eq!((summary.hosts_added, summary.hosts_overwritten), (1, 1));
        let hosts = vault.list_hosts().unwrap();
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].meta.id, original.meta.id);
        assert_eq!(hosts[0].ssh_config().hostname, "two");
        assert_eq!(hosts[1].ssh_config().hostname, "one");

        let request = import_request(b"A,one,22,ops", DuplicatePolicy::Overwrite);
        assert!(matches!(
            vault.commit_host_import(request.clone()),
            Err(VaultError::ImportConflict)
        ));
        assert_eq!(vault.list_hosts().unwrap(), hosts);
        let choices = HashMap::from([(0, ImportTarget::Existing(original.meta.id))]);
        let preview = vault
            .preview_host_import(&request.report, request.duplicate_policy, &choices)
            .unwrap();
        vault.save_host(hosts[0].clone()).unwrap();
        assert!(matches!(
            vault.commit_reviewed_host_import(&request, Some(&preview)),
            Err(VaultError::RecordChanged)
        ));
        let preview = vault
            .preview_host_import(&request.report, request.duplicate_policy, &choices)
            .unwrap();
        let result = vault
            .commit_reviewed_host_import(&request, Some(&preview))
            .unwrap();
        assert_eq!(result.hosts_overwritten, 1);
        assert_eq!(
            vault
                .get_host(original.meta.id)
                .unwrap()
                .ssh_config()
                .hostname,
            "one"
        );
        assert_eq!(vault.get_host(hosts[1].meta.id).unwrap(), hosts[1]);
    }

    #[test]
    fn portable_host_import_preserves_appearance_and_remaps_forward_jump_references() {
        use pipit_core::{HostOs, ImportSourceKind, RdpConfig, VncConfig, import_from_bytes};
        let dir = tempdir().unwrap();
        let src = make_test_vault(&dir.path().join("source.db"));
        src.initialize("fixture password").unwrap();
        src.save_snippet(SnippetRecord::new("test", "fixture-snippet-text"))
            .unwrap();
        let folder = src.save_note_folder("fixture-folder", None).unwrap();
        src.save_note(
            NoteRecord {
                meta: VaultRecordMeta::new(Uuid::nil()),
                title: "example".into(),
                folder_id: Some(folder.meta.id),
                tags: vec![],
                linked_host_ids: vec![],
                body_markdown: SecretText::new("fixture-note-text"),
            },
            None,
        )
        .unwrap();
        let mut hosts = import_request(b"relay,one,22,ops\napp,two,22,ops", DuplicatePolicy::Skip)
            .report
            .hosts;
        let jump = src.save_host(hosts.remove(0)).unwrap();
        let mut app = hosts.remove(0);
        app.appearance.icon = Some(HostOs::Linux);
        if let ProtocolConfig::Ssh(ssh) = &mut app.protocol {
            ssh.proxy_jump.push(ProxyJumpSpec::HostId(jump.meta.id));
        }
        src.save_host(app.clone()).unwrap();
        app.name = "desktop".into();
        app.protocol = ProtocolConfig::Rdp(RdpConfig {
            hostname: "desktop".into(),
            port: 3389,
            domain: None,
            username: "ops".into(),
            password: None,
            enable_nla: true,
            scaling_mode: Default::default(),
            via_ssh_jump: Some(jump.meta.id),
            clipboard_mode: None,
            clipboard_file_transfer: None,
            map_cmd_clipboard_shortcuts: None,
        });
        src.save_host(app.clone()).unwrap();
        app.name = "display".into();
        app.protocol = ProtocolConfig::Vnc(VncConfig {
            hostname: "display".into(),
            port: 5900,
            password: None,
            scaling_mode: Default::default(),
            via_ssh_jump: Some(jump.meta.id),
        });
        src.save_host(app).unwrap();
        let json = serde_json::to_string_pretty(&src.export_portable_bundle().unwrap()).unwrap();
        for text in [
            "fixture-note-text",
            "fixture-snippet-text",
            "fixture-folder",
        ] {
            assert!(!json.contains(text));
        }
        let report = import_from_bytes(
            ImportSourceKind::PipitPortable,
            "hosts.json",
            json.as_bytes(),
            &Default::default(),
        );
        let unrelated = make_test_vault(&dir.path().join("unrelated.db"));
        unrelated.initialize("fixture password").unwrap();
        unrelated
            .commit_host_import(import_request(b"relay,other,22,ops", DuplicatePolicy::Skip))
            .unwrap();
        let result = unrelated.commit_host_import(VaultImportRequest {
            report: report.clone(),
            duplicate_policy: DuplicatePolicy::Skip,
            save_passwords: false,
            wrap_in_root_group: Some("imported".into()),
        });
        assert!(matches!(result, Err(VaultError::InvalidImportJump(_))));
        assert_eq!(unrelated.list_hosts().unwrap().len(), 1);
        assert!(unrelated.list_groups().unwrap().is_empty());

        for policy in [
            DuplicatePolicy::Skip,
            DuplicatePolicy::Rename,
            DuplicatePolicy::Overwrite,
        ] {
            let dst = make_test_vault(&dir.path().join(format!("{policy:?}.db")));
            dst.initialize("fixture password").unwrap();
            let existing = dst.save_host(jump.clone()).unwrap();
            dst.commit_host_import(VaultImportRequest {
                report: report.clone(),
                duplicate_policy: policy,
                save_passwords: false,
                wrap_in_root_group: None,
            })
            .unwrap();
            dst.lock();
            dst.unlock_with_password("fixture password").unwrap();
            let saved = dst.list_hosts().unwrap();
            let relay = saved.last().unwrap().meta.id;
            assert_ne!(relay, jump.meta.id);
            assert_eq!(relay == existing.meta.id, policy != DuplicatePolicy::Rename);
            assert_eq!(saved[0].appearance.icon, Some(HostOs::Linux));
            assert_eq!(
                saved[0].ssh_config().proxy_jump,
                [ProxyJumpSpec::HostId(relay)]
            );
            assert!(
                matches!(&saved[1].protocol, ProtocolConfig::Rdp(c) if c.via_ssh_jump == Some(relay))
            );
            assert!(
                matches!(&saved[2].protocol, ProtocolConfig::Vnc(c) if c.via_ssh_jump == Some(relay))
            );
        }
    }

    #[test]
    fn commit_host_import_reuses_nested_groups_handles_duplicates_and_respects_password_opt_in() {
        let dir = tempdir().unwrap();
        let svc = make_test_vault(&dir.path().join("vault.db"));
        svc.initialize("master-pass").unwrap();

        let prod = svc.create_group_in("Prod", None).unwrap();
        let existing = svc
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "api-01".to_string(),
                group_id: Some(prod.meta.id),
                tags: vec![],
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("10.0.1.10", 22, "ubuntu")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();

        let mut report = ImportReport::new("Electerm");
        let mut s1 = SshHostConfig::new("10.0.1.10", 22, "ubuntu");
        s1.auth = AuthMethod::Password {
            password: pipit_core::SecretText::new("dup-secret"),
        };
        report.push_host(
            "api-01",
            Some(&["Prod".to_string(), "Web".to_string()]),
            ProtocolConfig::Ssh(s1),
            vec!["electerm".to_string()],
            None,
        );
        let mut s2 = SshHostConfig::new("10.0.1.11", 22, "ubuntu");
        s2.auth = AuthMethod::Password {
            password: pipit_core::SecretText::new("new-secret"),
        };
        report.push_host(
            "api-02",
            Some(&["Prod".to_string(), "Web".to_string()]),
            ProtocolConfig::Ssh(s2),
            vec!["electerm".to_string()],
            None,
        );

        let mut events = svc.subscribe();
        // 1. Skip duplicates + decline saving passwords
        let summary = svc
            .commit_host_import(VaultImportRequest {
                report: report.clone(),
                duplicate_policy: DuplicatePolicy::Skip,
                save_passwords: false,
                wrap_in_root_group: None,
            })
            .unwrap();
        assert_eq!(summary.hosts_added, 1);
        assert_eq!(summary.hosts_skipped, 1);
        assert_eq!(summary.hosts_overwritten, 0);
        assert_eq!(summary.groups_created, 1); // reused Prod, created Web
        assert_eq!(summary.passwords_saved, 0);
        assert!(matches!(events.try_recv(), Ok(VaultEvent::RecordsChanged)));
        assert!(events.try_recv().is_err());

        let groups = svc.list_groups().unwrap();
        let web = groups.iter().find(|g| g.name == "Web").unwrap();
        assert_eq!(web.parent_id, Some(prod.meta.id));

        let hosts = svc.list_hosts().unwrap();
        let api2 = hosts.iter().find(|h| h.name == "api-02").unwrap();
        assert_eq!(api2.group_id, Some(web.meta.id));
        assert!(matches!(api2.ssh_config().auth, AuthMethod::Prompt));

        // 2. Overwrite duplicates + save passwords + wrap into new root folder
        let summary2 = svc
            .commit_host_import(VaultImportRequest {
                report,
                duplicate_policy: DuplicatePolicy::Overwrite,
                save_passwords: true,
                wrap_in_root_group: Some("Imported · Electerm".to_string()),
            })
            .unwrap();
        assert_eq!(summary2.hosts_overwritten, 2);
        assert_eq!(summary2.passwords_saved, 2);
        let refreshed_existing = svc.get_host(existing.meta.id).unwrap();
        let AuthMethod::Password { password } = &refreshed_existing.ssh_config().auth else {
            panic!("expected overwritten host to retain saved password");
        };
        assert_eq!(password.expose(), "dup-secret");
        assert!(refreshed_existing.meta.revision > existing.meta.revision);

        // 3. Export credential-free portable bundle
        let bundle = svc.export_portable_bundle().unwrap();
        assert_eq!(bundle.hosts.len(), 2);
        assert!(bundle.hosts.iter().all(|h| h.authentication_required));
        assert!(
            bundle
                .hosts
                .iter()
                .all(|h| matches!(h.profile.ssh_config().auth, AuthMethod::Prompt))
        );
    }
}
