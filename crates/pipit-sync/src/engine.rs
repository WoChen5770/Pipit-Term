use std::sync::Arc;

use pipit_core::cloud::CloudSyncScope;
use pipit_core::{SecretText, SettingsStore};
use pipit_vault::{VaultError, VaultService, VaultSyncSnapshot};
use uuid::Uuid;

use crate::container::VaultContainerCodec;
use crate::error::{SyncError, SyncResult};
use crate::merger::{ConflictPolicy, Decisions, SyncConflict, ThreeWayMerger};
use crate::remote::RemoteBlobStore;

const MAX_PRECONDITION_RETRIES: usize = 3;

#[derive(Debug, Clone)]
pub struct SyncReport {
    pub no_op_fast_path: bool,
    pub uploaded: bool,
    pub downloaded: bool,
    pub conflicts: Vec<SyncConflict>,
    pub new_etag: Option<String>,
}

pub struct SyncEngine {
    vault: Arc<VaultService>,
    remote: Arc<dyn RemoteBlobStore>,
    conflict_policy: ConflictPolicy,
    cloud: Option<(Uuid, SecretText)>,
    scope: CloudSyncScope,
    settings_store: Option<Arc<SettingsStore>>,
}

impl SyncEngine {
    pub fn new(
        vault: Arc<VaultService>,
        remote: Arc<dyn RemoteBlobStore>,
        conflict_policy: ConflictPolicy,
    ) -> Self {
        Self {
            vault,
            remote,
            conflict_policy,
            cloud: None,
            scope: CloudSyncScope::default(),
            settings_store: None,
        }
    }

    pub fn with_passphrase(mut self, scope: Uuid, passphrase: SecretText) -> Self {
        self.cloud = Some((scope, passphrase));
        self
    }

    pub fn with_sync_scope(mut self, scope: CloudSyncScope) -> Self {
        self.scope = scope;
        self
    }

    pub fn with_settings_store(mut self, settings_store: Arc<SettingsStore>) -> Self {
        self.settings_store = Some(settings_store);
        self
    }

    fn export_local_snapshot(&self) -> SyncResult<VaultSyncSnapshot> {
        let mut snapshot = self.vault.export_sync_snapshot()?;
        if let Some(settings_store) = &self.settings_store {
            let settings = settings_store.snapshot();
            snapshot.ai_providers = settings
                .ai
                .providers
                .iter()
                .map(|provider| (provider.id, provider.clone()))
                .collect();
            snapshot.ai_active_provider = settings.ai.active_provider;
            snapshot.host_manual_order = settings.host_manual_order.clone();
        }
        Ok(snapshot)
    }

    fn apply_local_snapshot(
        &self,
        expected: &VaultSyncSnapshot,
        snapshot: VaultSyncSnapshot,
    ) -> SyncResult<()> {
        self.vault
            .apply_sync_snapshot_if_current(expected, snapshot.clone())?;
        if let Some(settings_store) = &self.settings_store {
            let current = settings_store.snapshot();
            let mut ordered = Vec::with_capacity(snapshot.ai_providers.len());
            let mut included = std::collections::HashSet::new();
            for existing in &current.ai.providers {
                if let Some(provider) = snapshot.ai_providers.get(&existing.id) {
                    ordered.push(provider.clone());
                    included.insert(existing.id);
                }
            }
            for (id, provider) in &snapshot.ai_providers {
                if included.insert(*id) {
                    ordered.push(provider.clone());
                }
            }
            let next_active = snapshot
                .ai_active_provider
                .filter(|id| snapshot.ai_providers.contains_key(id));
            let next_host_order = snapshot.host_manual_order.clone();
            if current.ai.providers != ordered
                || current.ai.active_provider != next_active
                || current.host_manual_order != next_host_order
            {
                settings_store
                    .update(|settings| {
                        settings.ai.providers = ordered;
                        settings.ai.active_provider = next_active;
                        settings.host_manual_order = next_host_order;
                    })
                    .map_err(|error| SyncError::Config(error.to_string()))?;
            }
        }
        Ok(())
    }

    pub async fn test_connection(&self) -> SyncResult<()> {
        self.remote.test_connection().await
    }

    pub async fn sync_once(&self) -> SyncResult<SyncReport> {
        for attempt in 0..MAX_PRECONDITION_RETRIES {
            match self.cycle(None).await {
                Err(
                    SyncError::PreconditionFailed | SyncError::Vault(VaultError::RecordChanged),
                ) if attempt + 1 < MAX_PRECONDITION_RETRIES => continue,
                result => return result,
            }
        }
        Err(SyncError::PreconditionFailed)
    }

    pub async fn resolve(
        &self,
        reviewed: &SyncReport,
        decisions: &Decisions,
    ) -> SyncResult<SyncReport> {
        self.cycle(Some((reviewed, decisions))).await
    }

    /// Push the selected local Vault categories to the remote destination.
    pub async fn push_to_remote(&self) -> SyncResult<SyncReport> {
        if !self.scope.any_enabled() {
            return Err(SyncError::Config(
                "Select at least one sync content category".into(),
            ));
        }
        let (vault_header, vault_dek) = self.vault.sync_crypto_material()?;
        let full_local = self.export_local_snapshot()?;
        let (_, raw_base) = self.load_checkpoint()?;
        let payload = filter_snapshot(&full_local, self.scope);
        let head = self.remote.head_meta().await?;
        let (bytes, expected_etag) = if head.exists {
            let (existing_bytes, read_tag) = self.remote.get_blob().await?;
            let etag = read_tag.or(head.etag);
            if etag.is_none() {
                return Err(SyncError::Config(
                    "The cloud server did not supply a revision for safe writes".into(),
                ));
            }
            let (header, dek, existing_remote) = match &self.cloud {
                Some((_, passphrase)) => {
                    VaultContainerCodec::decode_with_password(&existing_bytes, passphrase.expose())?
                }
                None => {
                    let (_, existing_remote) =
                        VaultContainerCodec::decode(&existing_bytes, &vault_dek)?;
                    (vault_header, vault_dek, existing_remote)
                }
            };
            let merged_remote = overlay_snapshot(&existing_remote, &payload, self.scope);
            (
                VaultContainerCodec::encode(&header, &dek, &merged_remote)?,
                etag,
            )
        } else {
            let encoded = match &self.cloud {
                Some((_, passphrase)) => {
                    VaultContainerCodec::encode_with_password(passphrase.expose(), &payload)?
                }
                None => VaultContainerCodec::encode(&vault_header, &vault_dek, &payload)?,
            };
            (encoded, head.etag)
        };
        let new_etag = self.remote.put_blob(bytes, expected_etag).await?;
        let checkpoint = overlay_snapshot(&raw_base, &payload, self.scope);
        self.save_checkpoint(new_etag.clone(), &checkpoint)?;
        Ok(SyncReport {
            no_op_fast_path: false,
            uploaded: true,
            downloaded: false,
            conflicts: Vec::new(),
            new_etag,
        })
    }

    /// Restore the selected categories from the remote backup into the local Vault,
    /// leaving unchecked local categories untouched.
    pub async fn restore_from_remote(&self) -> SyncResult<SyncReport> {
        if !self.scope.any_enabled() {
            return Err(SyncError::Config(
                "Select at least one sync content category".into(),
            ));
        }
        let (_, vault_dek) = self.vault.sync_crypto_material()?;
        let head = self.remote.head_meta().await?;
        if !head.exists {
            return Err(SyncError::Config(
                "No remote backup found to restore".into(),
            ));
        }
        let (bytes, read_tag) = self.remote.get_blob().await?;
        let etag = read_tag.or(head.etag);
        let remote = match &self.cloud {
            Some((_, passphrase)) => {
                VaultContainerCodec::decode_with_password(&bytes, passphrase.expose())?.2
            }
            None => VaultContainerCodec::decode(&bytes, &vault_dek)?.1,
        };
        let full_local = self.export_local_snapshot()?;
        let (_, raw_base) = self.load_checkpoint()?;
        let restored = overlay_snapshot(&full_local, &remote, self.scope);
        if restored != full_local {
            self.apply_local_snapshot(&full_local, restored.clone())?;
        }
        let checkpoint = overlay_snapshot(&raw_base, &restored, self.scope);
        self.save_checkpoint(etag.clone(), &checkpoint)?;
        Ok(SyncReport {
            no_op_fast_path: false,
            uploaded: false,
            downloaded: true,
            conflicts: Vec::new(),
            new_etag: etag,
        })
    }

    /// Explicitly convert the previous WebDAV container to this destination's passphrase.
    ///
    /// The caller must serialize this with other sync operations and retain the legacy
    /// settings until this returns `Ok`. Checkpoints stay unchanged; call `sync_once`
    /// afterward to merge. Ordinary sync never falls back to the local Vault DEK.
    pub async fn migrate_legacy_container(&self) -> SyncResult<()> {
        let Some((_, passphrase)) = &self.cloud else {
            return Err(SyncError::Config(
                "Choose a cloud destination with its own synchronization passphrase".into(),
            ));
        };
        if passphrase.expose().chars().count() < 8 {
            return Err(SyncError::Config(
                "Enter a synchronization passphrase of at least eight characters".into(),
            ));
        }
        let (vault_header, vault_dek) = self.vault.sync_crypto_material()?;
        if !self.remote.head_meta().await?.exists {
            return Ok(());
        }
        let (before, revision) = self.remote.get_blob().await?;
        let passphrase_error =
            match VaultContainerCodec::decode_with_password(&before, passphrase.expose()) {
                Ok(_) => return Ok(()),
                Err(error) => error,
            };
        let (legacy_header, snapshot) = match VaultContainerCodec::decode(&before, &vault_dek) {
            Ok(decoded) => decoded,
            Err(_) => return Err(passphrase_error),
        };
        if legacy_header.vault_id != vault_header.vault_id {
            return Err(SyncError::Config(
                "The legacy container does not belong to the unlocked Vault".into(),
            ));
        }
        // Only the GET revision is bound to the authenticated legacy ciphertext.
        let revision = revision
            .filter(|tag| !tag.is_empty())
            .ok_or_else(|| SyncError::Config("Legacy migration requires a GET revision".into()))?;
        let candidate = VaultContainerCodec::encode_with_password(passphrase.expose(), &snapshot)?;
        let (_, _, decoded) =
            VaultContainerCodec::decode_with_password(&candidate, passphrase.expose())?;
        if decoded != snapshot {
            return Err(SyncError::Codec(
                "The generated migration container did not preserve its snapshot".into(),
            ));
        }
        self.vault.sync_crypto_material()?;
        let upload = self
            .remote
            .put_blob(candidate.clone(), Some(revision))
            .await;
        if matches!(upload, Err(SyncError::PreconditionFailed)) {
            return Err(SyncError::PreconditionFailed);
        }
        let readback = self.remote.get_blob().await;
        let published = match upload {
            Ok(tag) => tag,
            Err(error) if readback.as_ref().is_ok_and(|(actual, _)| actual == &before) => {
                return Err(error);
            }
            Err(_) => None,
        };
        if readback.as_ref().is_ok_and(|(actual, _)| {
            actual == &candidate
                && VaultContainerCodec::decode_with_password(actual, passphrase.expose())
                    .is_ok_and(|(_, _, decoded)| decoded == snapshot)
        }) {
            return Ok(());
        }
        // Roll back only our published revision; never replace a concurrent writer's data.
        if let Some(tag) = published.or_else(|| {
            readback
                .ok()
                .filter(|(bytes, _)| bytes == &candidate)
                .and_then(|(_, tag)| tag)
        }) {
            if !tag.is_empty()
                && self
                    .remote
                    .put_blob(before.clone(), Some(tag))
                    .await
                    .is_ok()
                && self
                    .remote
                    .get_blob()
                    .await
                    .is_ok_and(|(blob, _)| blob == before)
            {
                return Err(SyncError::RotationReverted);
            }
        }
        Err(SyncError::RotationUncertain)
    }

    fn load_checkpoint(&self) -> SyncResult<(Option<String>, VaultSyncSnapshot)> {
        Ok(match &self.cloud {
            Some((scope, _)) => self.vault.load_cloud_checkpoint(*scope)?,
            None => self.vault.load_local_sync_state()?,
        })
    }

    fn save_checkpoint(
        &self,
        etag: Option<String>,
        snapshot: &VaultSyncSnapshot,
    ) -> SyncResult<()> {
        match &self.cloud {
            Some((scope, _)) => self.vault.save_cloud_checkpoint(*scope, etag, snapshot)?,
            None => self.vault.save_local_sync_state(etag, snapshot)?,
        }
        Ok(())
    }

    async fn cycle(&self, review: Option<(&SyncReport, &Decisions)>) -> SyncResult<SyncReport> {
        if !self.scope.any_enabled() {
            return Ok(SyncReport {
                no_op_fast_path: true,
                uploaded: false,
                downloaded: false,
                conflicts: Vec::new(),
                new_etag: None,
            });
        }
        let (vault_header, vault_dek) = self.vault.sync_crypto_material()?;
        let full_local = self.export_local_snapshot()?;
        let local = filter_snapshot(&full_local, self.scope);
        let (last_etag, raw_base) = self.load_checkpoint()?;
        let base = filter_snapshot(&raw_base, self.scope);
        let head = self.remote.head_meta().await?;
        if review.is_none()
            && head.exists
            && head.etag.is_some()
            && head.etag == last_etag
            && local == base
        {
            return Ok(SyncReport {
                no_op_fast_path: true,
                uploaded: false,
                downloaded: false,
                conflicts: Vec::new(),
                new_etag: head.etag,
            });
        }
        if !head.exists {
            if review.is_some() {
                return Err(SyncError::StaleReview);
            }
            let bytes = match &self.cloud {
                Some((_, passphrase)) => {
                    VaultContainerCodec::encode_with_password(passphrase.expose(), &local)?
                }
                None => VaultContainerCodec::encode(&vault_header, &vault_dek, &local)?,
            };
            let etag = self.remote.put_blob(bytes, head.etag).await?;
            let checkpoint = overlay_snapshot(&raw_base, &local, self.scope);
            self.save_checkpoint(etag.clone(), &checkpoint)?;
            return Ok(SyncReport {
                no_op_fast_path: false,
                uploaded: true,
                downloaded: false,
                conflicts: Vec::new(),
                new_etag: etag,
            });
        }
        let (bytes, read_tag) = self.remote.get_blob().await?;
        let etag = read_tag.or(head.etag);
        let (header, dek, remote_raw) = match &self.cloud {
            Some((_, passphrase)) => {
                VaultContainerCodec::decode_with_password(&bytes, passphrase.expose())?
            }
            None => {
                let (_, snapshot) = VaultContainerCodec::decode(&bytes, &vault_dek)?;
                (vault_header, vault_dek, snapshot)
            }
        };
        let remote = filter_snapshot(&remote_raw, self.scope);
        let preview = ThreeWayMerger::merge(&base, &local, &remote, self.conflict_policy);
        let outcome = if let Some((reviewed, decisions)) = review {
            if reviewed.new_etag != etag || reviewed.conflicts != preview.conflicts {
                return Err(SyncError::StaleReview);
            }
            ThreeWayMerger::resolve(&base, &local, &remote, self.conflict_policy, decisions)
        } else {
            preview
        };
        if !outcome.conflicts.is_empty() {
            return Ok(SyncReport {
                no_op_fast_path: false,
                uploaded: false,
                downloaded: true,
                conflicts: outcome.conflicts,
                new_etag: etag,
            });
        }
        let checkpoint_payload = overlay_snapshot(&raw_base, &outcome.merged, self.scope);
        let remote_payload = overlay_snapshot(&remote_raw, &outcome.merged, self.scope);
        let needs_upload = outcome.changed_vs_remote;
        let remote_tag = if needs_upload {
            if etag.is_none() {
                return Err(SyncError::Config(
                    "The cloud server did not supply a revision for safe writes".into(),
                ));
            }
            if self.export_local_snapshot()? != full_local {
                return Err(VaultError::RecordChanged.into());
            }
            let next = VaultContainerCodec::encode(&header, &dek, &remote_payload)?;
            // Only the PUT response can identify this snapshot; a later HEAD
            // may already refer to another device's write.
            self.remote.put_blob(next, etag).await?
        } else {
            etag
        };
        if outcome.changed_vs_local {
            let merged_local = overlay_snapshot(&full_local, &outcome.merged, self.scope);
            self.apply_local_snapshot(&full_local, merged_local)?;
        }
        self.save_checkpoint(remote_tag.clone(), &checkpoint_payload)?;
        Ok(SyncReport {
            no_op_fast_path: false,
            uploaded: needs_upload,
            downloaded: true,
            conflicts: Vec::new(),
            new_etag: remote_tag,
        })
    }

    pub async fn rotate_passphrase(&self, replacement: SecretText) -> SyncResult<()> {
        let Some((scope, current)) = &self.cloud else {
            return Err(SyncError::Config(
                "Choose a cloud destination with its own synchronization passphrase".into(),
            ));
        };
        if replacement.expose().chars().count() < 8 || replacement == *current {
            return Err(SyncError::Config(
                "Enter a different synchronization passphrase of at least eight characters".into(),
            ));
        }
        let head = self.remote.head_meta().await?;
        if !head.exists {
            return Err(SyncError::Config(
                "No remote backup found to rotate".into(),
            ));
        }
        let (before, revision) = self.remote.get_blob().await?;
        // Only the GET revision is bound to the authenticated ciphertext being rotated.
        let revision = revision
            .filter(|tag| !tag.is_empty())
            .ok_or_else(|| SyncError::Config("Rotation requires a GET revision".into()))?;
        let (_, _, snapshot) =
            VaultContainerCodec::decode_with_password(&before, current.expose())?;
        let candidate = VaultContainerCodec::encode_with_password(replacement.expose(), &snapshot)?;
        let upload = self
            .remote
            .put_blob(candidate.clone(), Some(revision))
            .await;
        if matches!(upload, Err(SyncError::PreconditionFailed)) {
            return Err(SyncError::PreconditionFailed);
        }
        let readback = self.remote.get_blob().await;
        let published = match upload {
            Ok(tag) => tag,
            Err(error) if readback.as_ref().is_ok_and(|(actual, _)| actual == &before) => {
                return Err(error);
            }
            Err(_) => None,
        };
        let verified = readback.as_ref().is_ok_and(|(actual, _)| {
            actual == &candidate
                && VaultContainerCodec::decode_with_password(actual, replacement.expose())
                    .is_ok_and(|(_, _, decoded)| decoded == snapshot)
        });
        if verified
            && self
                .vault
                .store_cloud_passphrase(*scope, replacement.expose().as_bytes())
                .is_ok()
        {
            // Rotation changes encryption without applying unseen remote changes locally.
            // Keep both the checkpoint revision and base until a normal sync merges them.
            return Ok(());
        }
        let failure = if let Some(tag) = published.or_else(|| {
            readback
                .ok()
                .filter(|(bytes, _)| bytes == &candidate)
                .and_then(|(_, tag)| tag)
        }) {
            if !tag.is_empty()
                && self
                    .remote
                    .put_blob(before.clone(), Some(tag))
                    .await
                    .is_ok()
                && self
                    .remote
                    .get_blob()
                    .await
                    .is_ok_and(|(blob, _)| blob == before)
            {
                SyncError::RotationReverted
            } else {
                SyncError::RotationUncertain
            }
        } else {
            SyncError::RotationUncertain
        };
        Err(failure)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use pipit_core::{
        AuthMethod, HostProfile, ProtocolConfig, SecretText, SshHostConfig, VaultRecordMeta,
    };
    use pipit_vault::{KdfParams, VaultStore};
    use tempfile::tempdir;
    use tokio::sync::{Mutex, Notify};
    use uuid::Uuid;

    use super::*;
    use crate::remote::RemoteBlobMeta;

    /// Simulated WebDAV server supporting ETag tracking, `If-Match` -> HTTP 412, and raw blob inspection.
    struct MockWebDavServer {
        blob: Mutex<Option<Vec<u8>>>,
        etag_counter: AtomicUsize,
        get_count: AtomicUsize,
        put_count: AtomicUsize,
        inject_412_once: AtomicBool,
        corrupt_read_at: AtomicUsize,
        omit_put_etag_once: AtomicBool,
        omit_get_etag: AtomicBool,
        untagged_put_committed: Notify,
        release_untagged_put: Notify,
    }

    impl MockWebDavServer {
        fn new() -> Self {
            Self {
                blob: Mutex::new(None),
                etag_counter: AtomicUsize::new(0),
                get_count: AtomicUsize::new(0),
                put_count: AtomicUsize::new(0),
                inject_412_once: AtomicBool::new(false),
                corrupt_read_at: AtomicUsize::new(usize::MAX),
                omit_put_etag_once: AtomicBool::new(false),
                omit_get_etag: AtomicBool::new(false),
                untagged_put_committed: Notify::new(),
                release_untagged_put: Notify::new(),
            }
        }

        fn current_etag(&self) -> Option<String> {
            let n = self.etag_counter.load(Ordering::SeqCst);
            (n > 0).then(|| format!("etag-{n}"))
        }
    }

    impl RemoteBlobStore for MockWebDavServer {
        fn head_meta(
            &self,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = SyncResult<RemoteBlobMeta>> + Send + '_>,
        > {
            Box::pin(async move {
                let exists = self.blob.lock().await.is_some();
                Ok(RemoteBlobMeta {
                    exists,
                    etag: self.current_etag(),
                })
            })
        }

        fn get_blob(
            &self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = SyncResult<(Vec<u8>, Option<String>)>> + Send + '_,
            >,
        > {
            Box::pin(async move {
                self.get_count.fetch_add(1, Ordering::SeqCst);
                let mut data = self
                    .blob
                    .lock()
                    .await
                    .clone()
                    .ok_or_else(|| SyncError::Remote("404".to_string()))?;
                if self.corrupt_read_at.load(Ordering::SeqCst)
                    == self.etag_counter.load(Ordering::SeqCst)
                {
                    self.corrupt_read_at.store(usize::MAX, Ordering::SeqCst);
                    if let Some(byte) = data.last_mut() {
                        *byte ^= 1;
                    }
                }
                let tag = if self.omit_get_etag.load(Ordering::SeqCst) {
                    None
                } else {
                    self.current_etag()
                };
                Ok((data, tag))
            })
        }

        fn put_blob(
            &self,
            bytes: Vec<u8>,
            if_match: Option<String>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = SyncResult<Option<String>>> + Send + '_>,
        > {
            Box::pin(async move {
                self.put_count.fetch_add(1, Ordering::SeqCst);
                if self.inject_412_once.swap(false, Ordering::SeqCst) {
                    return Err(SyncError::PreconditionFailed);
                }
                let cur = self.current_etag();
                if let Some(expected) = if_match
                    && cur.as_deref() != Some(expected.as_str())
                {
                    return Err(SyncError::PreconditionFailed);
                }
                *self.blob.lock().await = Some(bytes);
                let next = self.etag_counter.fetch_add(1, Ordering::SeqCst) + 1;
                if self.omit_put_etag_once.swap(false, Ordering::SeqCst) {
                    self.untagged_put_committed.notify_one();
                    self.release_untagged_put.notified().await;
                    return Ok(None);
                }
                Ok(Some(format!("etag-{next}")))
            })
        }

        fn test_connection(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SyncResult<()>> + Send + '_>>
        {
            Box::pin(async { Ok(()) })
        }
    }

    fn make_vault(path: &std::path::Path, master: &str) -> Arc<VaultService> {
        let store = VaultStore::open(path).unwrap();
        let svc = VaultService::open_with_options(store, KdfParams::fast_for_test(), None).unwrap();
        svc.initialize(master).unwrap();
        Arc::new(svc)
    }

    fn make_host(name: &str, hostname: &str) -> HostProfile {
        let mut ssh = SshHostConfig::new(hostname, 22, "ubuntu");
        ssh.auth = AuthMethod::Password {
            password: SecretText::new("super-secret-password-xyz"),
        };
        HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: name.to_string(),
            group_id: None,
            tags: vec![],
            protocol: ProtocolConfig::Ssh(ssh),
            appearance: Default::default(),
            notes: None,
        }
    }

    #[tokio::test]
    async fn webdav_sync_fast_path_zero_plaintext_disjoint_merge_tombstone_conflict_and_412_retry()
    {
        let dir = tempdir().unwrap();
        let server = Arc::new(MockWebDavServer::new());

        // Device A initializes vault and pushes Host H1 + H2
        let vault_a = make_vault(&dir.path().join("a.db"), "SharedMaster!1");
        let h1 = vault_a.save_host(make_host("host-1", "10.0.0.1")).unwrap();
        let h2 = vault_a.save_host(make_host("host-2", "10.0.0.2")).unwrap();

        let engine_a = SyncEngine::new(vault_a.clone(), server.clone(), ConflictPolicy::Report);
        let r1 = engine_a.sync_once().await.unwrap();
        assert!(r1.uploaded);

        // Verify ZERO plaintext in uploaded container bytes!
        let uploaded_bytes = server.blob.lock().await.clone().unwrap();
        assert_eq!(&uploaded_bytes[0..4], b"PPTV");
        let lossy = String::from_utf8_lossy(&uploaded_bytes);
        assert!(!lossy.contains("10.0.0.1"));
        assert!(!lossy.contains("super-secret-password-xyz"));

        // ETag no-op fast path performs ZERO GET/PUT
        let gets_before = server.get_count.load(Ordering::SeqCst);
        let r2 = engine_a.sync_once().await.unwrap();
        assert!(r2.no_op_fast_path);
        assert_eq!(server.get_count.load(Ordering::SeqCst), gets_before);

        // Clone Device A's vault SQLite files (including WAL) to simulate Device B sharing the same Vault
        std::fs::copy(dir.path().join("a.db"), dir.path().join("b.db")).unwrap();
        let wal = dir.path().join("a.db-wal");
        if wal.exists() {
            std::fs::copy(&wal, dir.path().join("b.db-wal")).unwrap();
        }
        let store_b = VaultStore::open(&dir.path().join("b.db")).unwrap();
        let vault_b = Arc::new(
            VaultService::open_with_options(store_b, KdfParams::fast_for_test(), None).unwrap(),
        );
        vault_b.unlock_with_password("SharedMaster!1").unwrap();
        let engine_b = SyncEngine::new(vault_b.clone(), server.clone(), ConflictPolicy::Report);

        // Disjoint edits: Device A edits H1 and deletes H2; Device B adds H3 offline
        let mut h1_edit = h1.clone();
        h1_edit.name = "host-1-renamed".to_string();
        vault_a.save_host(h1_edit).unwrap();
        vault_a.delete_host(h2.meta.id).unwrap();
        engine_a.sync_once().await.unwrap();

        let h3 = vault_b.save_host(make_host("host-3", "10.0.0.3")).unwrap();

        // Inject HTTP 412 once to verify bounded retry succeeds automatically!
        server.inject_412_once.store(true, Ordering::SeqCst);
        let rb = engine_b.sync_once().await.unwrap();
        assert!(rb.conflicts.is_empty());
        assert!(rb.uploaded);

        // Device B now sees renamed H1, tombstone-deleted H2 (hidden), and its own H3!
        let hosts_b = vault_b.list_hosts().unwrap();
        assert_eq!(hosts_b.len(), 2);
        assert!(hosts_b.iter().any(|h| h.name == "host-1-renamed"));
        assert!(hosts_b.iter().any(|h| h.meta.id == h3.meta.id));

        // Sync Device A to converge, then create a true same-record conflict on H1
        engine_a.sync_once().await.unwrap();
        let mut h1_a = vault_a.get_host(h1.meta.id).unwrap();
        h1_a.name = "conflict-from-A".to_string();
        vault_a.save_host(h1_a).unwrap();
        engine_a.sync_once().await.unwrap();

        let mut h1_b = vault_b.get_host(h1.meta.id).unwrap();
        h1_b.name = "conflict-from-B".to_string();
        vault_b.save_host(h1_b).unwrap();

        let rc = engine_b.sync_once().await.unwrap();
        assert_eq!(rc.conflicts.len(), 1);
        assert_eq!(rc.conflicts[0].id, h1.meta.id);
    }
    #[tokio::test]
    async fn two_independent_vaults_sync_notes_resolve_fields_and_verify_rotation_rollback() {
        use crate::merger::Resolution;
        use pipit_core::{NoteRecord, VaultRecordKind};
        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let first = make_vault(&directory.path().join("a.db"), "first master password");
        let second = make_vault(
            &directory.path().join("b.db"),
            "independent master password",
        );
        let credentials = "fixture sync passphrase";
        let scope_a = Uuid::new_v4();
        let scope_b = Uuid::new_v4();
        first
            .store_cloud_passphrase(scope_a, credentials.as_bytes())
            .unwrap();
        second
            .store_cloud_passphrase(scope_b, credentials.as_bytes())
            .unwrap();
        let a = SyncEngine::new(first.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_a, SecretText::new(credentials));
        let b = SyncEngine::new(second.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_b, SecretText::new(credentials));
        let host = first
            .save_host(make_host("fixture-host", "fixture.test"))
            .unwrap();
        let note = first
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "fixture note".into(),
                    folder_id: None,
                    tags: vec!["qa".into()],
                    linked_host_ids: vec![host.meta.id],
                    body_markdown: SecretText::new("fixture document initial"),
                },
                None,
            )
            .unwrap();
        assert!(a.sync_once().await.unwrap().uploaded);
        let protected = remote.blob.lock().await.clone().unwrap();
        assert!(!String::from_utf8_lossy(&protected).contains("fixture document initial"));
        assert!(b.sync_once().await.unwrap().downloaded);
        assert_eq!(second.list_notes().unwrap(), [note.clone()]);
        let mut changed_a = note.clone();
        let mut changed_b = note.clone();
        changed_a.body_markdown = SecretText::new("from first device");
        changed_b.body_markdown = SecretText::new("from second device");
        first
            .save_note(changed_a, Some(note.meta.revision))
            .unwrap();
        second
            .save_note(changed_b, Some(note.meta.revision))
            .unwrap();
        a.sync_once().await.unwrap();
        let review = b.sync_once().await.unwrap();
        assert_eq!(review.conflicts[0].fields[0].name, "body_markdown");
        let decision = Decisions::from([((VaultRecordKind::Note, note.meta.id), Resolution::Both)]);
        assert!(b.resolve(&review, &decision).await.unwrap().uploaded);
        assert_eq!(second.list_notes().unwrap().len(), 2);
        let previous = remote.blob.lock().await.clone().unwrap();
        let before_rotate = remote.etag_counter.load(Ordering::SeqCst);
        remote
            .corrupt_read_at
            .store(before_rotate + 1, Ordering::SeqCst);
        assert!(matches!(
            b.rotate_passphrase(SecretText::new("rotated passphrase"))
                .await,
            Err(SyncError::RotationReverted)
        ));
        assert_eq!(&*remote.blob.lock().await, &Some(previous));
        assert_eq!(
            second
                .load_cloud_passphrase(scope_b)
                .unwrap()
                .unwrap()
                .as_slice(),
            credentials.as_bytes()
        );
        b.rotate_passphrase(SecretText::new("rotated passphrase"))
            .await
            .unwrap();
        let blob = remote.blob.lock().await.clone().unwrap();
        assert!(VaultContainerCodec::decode_with_password(&blob, credentials).is_err());
        assert_eq!(
            VaultContainerCodec::decode_with_password(&blob, "rotated passphrase")
                .unwrap()
                .2
                .notes
                .len(),
            2
        );
        assert_eq!(
            second
                .load_cloud_passphrase(scope_b)
                .unwrap()
                .unwrap()
                .as_slice(),
            b"rotated passphrase"
        );
    }

    #[tokio::test]
    async fn passphrase_rotation_preserves_checkpoint_and_unseen_remote_updates() {
        use pipit_core::NoteRecord;

        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let first = make_vault(&directory.path().join("a.db"), "first master password");
        let second = make_vault(&directory.path().join("b.db"), "second master password");
        let current = "fixture sync passphrase";
        let replacement = "rotated sync passphrase";
        let scope_a = Uuid::new_v4();
        let scope_b = Uuid::new_v4();
        first
            .store_cloud_passphrase(scope_a, current.as_bytes())
            .unwrap();
        second
            .store_cloud_passphrase(scope_b, current.as_bytes())
            .unwrap();
        let a = SyncEngine::new(first.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_a, SecretText::new(current));
        let b = SyncEngine::new(second.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_b, SecretText::new(current));
        let note = first
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "fixture note".into(),
                    folder_id: None,
                    tags: vec![],
                    linked_host_ids: vec![],
                    body_markdown: SecretText::new("initial document"),
                },
                None,
            )
            .unwrap();
        assert!(a.sync_once().await.unwrap().uploaded);
        assert!(b.sync_once().await.unwrap().downloaded);
        let checkpoint_before = first.load_cloud_checkpoint(scope_a).unwrap();

        // B publishes an edit that A has not downloaded before rotating the passphrase.
        let mut changed = note.clone();
        changed.body_markdown = SecretText::new("unseen change from second device");
        let changed = second.save_note(changed, Some(note.meta.revision)).unwrap();
        assert!(b.sync_once().await.unwrap().uploaded);
        assert_eq!(first.list_notes().unwrap(), [note]);
        a.rotate_passphrase(SecretText::new(replacement))
            .await
            .unwrap();
        let checkpoint_after_rotation = first.load_cloud_checkpoint(scope_a).unwrap();
        assert_eq!(
            first
                .load_cloud_passphrase(scope_a)
                .unwrap()
                .unwrap()
                .as_slice(),
            replacement.as_bytes()
        );

        // Rebuild with the stored replacement, as the next scheduled sync does.
        let rotated = SyncEngine::new(first.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_a, SecretText::new(replacement));
        let puts_before_sync = remote.put_count.load(Ordering::SeqCst);
        let report = rotated.sync_once().await.unwrap();
        assert!(!report.no_op_fast_path);
        assert!(report.downloaded);
        assert!(!report.uploaded);
        assert!(report.conflicts.is_empty());
        assert_eq!(first.list_notes().unwrap(), [changed.clone()]);
        assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before_sync);

        let blob = remote.blob.lock().await.clone().unwrap();
        let (_, _, snapshot) =
            VaultContainerCodec::decode_with_password(&blob, replacement).unwrap();
        assert_eq!(snapshot.notes.get(&changed.meta.id), Some(&changed));
        assert_eq!(checkpoint_after_rotation, checkpoint_before);
    }

    #[tokio::test]
    async fn untagged_put_preserves_unknown_revision_and_downloads_interleaved_remote_update() {
        use pipit_core::NoteRecord;

        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let first = make_vault(&directory.path().join("a.db"), "first master password");
        let second = make_vault(&directory.path().join("b.db"), "second master password");
        let passphrase = "fixture sync passphrase";
        let scope_a = Uuid::new_v4();
        let scope_b = Uuid::new_v4();
        first
            .store_cloud_passphrase(scope_a, passphrase.as_bytes())
            .unwrap();
        second
            .store_cloud_passphrase(scope_b, passphrase.as_bytes())
            .unwrap();
        let a = SyncEngine::new(first.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_a, SecretText::new(passphrase));
        let b = SyncEngine::new(second.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_b, SecretText::new(passphrase));
        let note = first
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "fixture note".into(),
                    folder_id: None,
                    tags: vec![],
                    linked_host_ids: vec![],
                    body_markdown: SecretText::new("initial document"),
                },
                None,
            )
            .unwrap();
        assert!(a.sync_once().await.unwrap().uploaded);
        assert!(b.sync_once().await.unwrap().downloaded);

        let mut changed_a = note.clone();
        changed_a.title = "updated by first device".into();
        let changed_a = first
            .save_note(changed_a, Some(note.meta.revision))
            .unwrap();
        remote.omit_put_etag_once.store(true, Ordering::SeqCst);
        let upload = a.sync_once();
        tokio::pin!(upload);
        tokio::select! {
            _ = remote.untagged_put_committed.notified() => {}
            result = &mut upload => panic!("A finished before its PUT was paused: {result:?}"),
        }

        // B writes after A's upload, before A receives its untagged PUT response.
        // A fallback HEAD would therefore observe B's revision, not A's snapshot.
        assert!(b.sync_once().await.unwrap().downloaded);
        assert_eq!(second.list_notes().unwrap(), [changed_a.clone()]);
        let mut changed_b = changed_a.clone();
        changed_b.body_markdown = SecretText::new("updated by second device after A's PUT");
        let changed_b = second
            .save_note(changed_b, Some(changed_a.meta.revision))
            .unwrap();
        assert!(b.sync_once().await.unwrap().uploaded);
        remote.release_untagged_put.notify_one();
        let untagged_report = upload.await.unwrap();
        let checkpoint_after_upload = first.load_cloud_checkpoint(scope_a).unwrap();
        assert_eq!(first.list_notes().unwrap(), [changed_a.clone()]);

        // A must GET B's newer snapshot rather than treating its own base as current.
        let gets_before_sync = remote.get_count.load(Ordering::SeqCst);
        let puts_before_sync = remote.put_count.load(Ordering::SeqCst);
        let report = a.sync_once().await.unwrap();
        assert!(!report.no_op_fast_path);
        assert!(report.downloaded);
        assert!(!report.uploaded);
        assert!(report.conflicts.is_empty());
        assert_eq!(
            remote.get_count.load(Ordering::SeqCst),
            gets_before_sync + 1
        );
        assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before_sync);
        assert_eq!(first.list_notes().unwrap(), [changed_b.clone()]);

        let blob = remote.blob.lock().await.clone().unwrap();
        let (_, _, snapshot) =
            VaultContainerCodec::decode_with_password(&blob, passphrase).unwrap();
        assert_eq!(snapshot.notes.get(&changed_b.meta.id), Some(&changed_b));
        assert!(untagged_report.uploaded);
        assert!(untagged_report.new_etag.is_none());
        assert!(checkpoint_after_upload.0.is_none());
        assert_eq!(
            checkpoint_after_upload.1.notes.get(&changed_a.meta.id),
            Some(&changed_a)
        );
        assert_eq!(
            first.load_cloud_checkpoint(scope_a).unwrap(),
            (remote.current_etag(), snapshot)
        );
    }

    #[tokio::test]
    async fn legacy_migration_converts_and_verifies_before_normal_sync() {
        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let vault = make_vault(
            &directory.path().join("legacy.db"),
            "legacy master password",
        );
        let host = vault
            .save_host(make_host("legacy host", "legacy.test"))
            .unwrap();
        let legacy = SyncEngine::new(vault.clone(), remote.clone(), ConflictPolicy::Report);
        assert!(legacy.sync_once().await.unwrap().uploaded);
        let before = remote.blob.lock().await.clone().unwrap();
        let legacy_checkpoint = vault.load_local_sync_state().unwrap();
        let scope = Uuid::new_v4();
        let cloud_checkpoint = vault.load_cloud_checkpoint(scope).unwrap();
        let passphrase = "different cloud sync passphrase";
        let cloud = SyncEngine::new(vault.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope, SecretText::new(passphrase));
        assert!(VaultContainerCodec::decode_with_password(&before, passphrase).is_err());
        assert!(cloud.sync_once().await.is_err());
        let puts_before = remote.put_count.load(Ordering::SeqCst);

        cloud.migrate_legacy_container().await.unwrap();
        let converted = remote.blob.lock().await.clone().unwrap();
        assert_ne!(converted, before);
        let (_, _, snapshot) =
            VaultContainerCodec::decode_with_password(&converted, passphrase).unwrap();
        assert_eq!(snapshot, vault.export_sync_snapshot().unwrap());
        assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before + 1);
        assert_eq!(vault.load_local_sync_state().unwrap(), legacy_checkpoint);
        assert_eq!(
            vault.load_cloud_checkpoint(scope).unwrap(),
            cloud_checkpoint
        );

        let report = cloud.sync_once().await.unwrap();
        assert!(report.downloaded);
        assert!(!report.uploaded);
        assert!(report.conflicts.is_empty());
        let independent = make_vault(
            &directory.path().join("independent.db"),
            "independent master password",
        );
        let peer = SyncEngine::new(independent.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(Uuid::new_v4(), SecretText::new(passphrase));
        assert!(peer.sync_once().await.unwrap().downloaded);
        assert_eq!(independent.list_hosts().unwrap(), [host]);

        // Retrying after a UI persistence failure is read-only and already verified.
        cloud.migrate_legacy_container().await.unwrap();
        assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before + 1);
    }

    #[tokio::test]
    async fn legacy_migration_failures_preserve_original_container_and_checkpoints() {
        #[derive(Clone, Copy)]
        enum Failure {
            MissingRevision,
            Precondition,
            Verification,
        }

        for failure in [
            Failure::MissingRevision,
            Failure::Precondition,
            Failure::Verification,
        ] {
            let directory = tempdir().unwrap();
            let remote = Arc::new(MockWebDavServer::new());
            let vault = make_vault(
                &directory.path().join("legacy.db"),
                "legacy master password",
            );
            vault
                .save_host(make_host("legacy host", "legacy.test"))
                .unwrap();
            let legacy = SyncEngine::new(vault.clone(), remote.clone(), ConflictPolicy::Report);
            legacy.sync_once().await.unwrap();
            let before = remote.blob.lock().await.clone().unwrap();
            let legacy_checkpoint = vault.load_local_sync_state().unwrap();
            let scope = Uuid::new_v4();
            let cloud_checkpoint = vault.load_cloud_checkpoint(scope).unwrap();
            let cloud = SyncEngine::new(vault.clone(), remote.clone(), ConflictPolicy::Report)
                .with_passphrase(scope, SecretText::new("different cloud sync passphrase"));
            let puts_before = remote.put_count.load(Ordering::SeqCst);
            match failure {
                Failure::MissingRevision => remote.omit_get_etag.store(true, Ordering::SeqCst),
                Failure::Precondition => remote.inject_412_once.store(true, Ordering::SeqCst),
                Failure::Verification => remote.corrupt_read_at.store(
                    remote.etag_counter.load(Ordering::SeqCst) + 1,
                    Ordering::SeqCst,
                ),
            }

            let result = cloud.migrate_legacy_container().await;
            match failure {
                Failure::MissingRevision => {
                    assert!(matches!(result, Err(SyncError::Config(_))));
                    assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before);
                }
                Failure::Precondition => {
                    assert!(matches!(result, Err(SyncError::PreconditionFailed)));
                    assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before + 1);
                }
                Failure::Verification => {
                    assert!(matches!(result, Err(SyncError::RotationReverted)));
                    assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before + 2);
                }
            }
            assert_eq!(remote.blob.lock().await.as_ref(), Some(&before));
            let (_, dek) = vault.sync_crypto_material().unwrap();
            let (_, snapshot) = VaultContainerCodec::decode(&before, &dek).unwrap();
            assert_eq!(snapshot, vault.export_sync_snapshot().unwrap());
            assert_eq!(vault.load_local_sync_state().unwrap(), legacy_checkpoint);
            assert_eq!(
                vault.load_cloud_checkpoint(scope).unwrap(),
                cloud_checkpoint
            );
        }
    }

    #[tokio::test]
    async fn legacy_migration_rejects_wrong_passphrase_without_overwriting_foreign_container() {
        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let foreign = make_vault(
            &directory.path().join("foreign.db"),
            "foreign master password",
        );
        foreign
            .save_host(make_host("foreign host", "foreign.test"))
            .unwrap();
        let foreign_passphrase = "foreign cloud sync passphrase";
        let owner = SyncEngine::new(foreign.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(Uuid::new_v4(), SecretText::new(foreign_passphrase));
        owner.sync_once().await.unwrap();
        let before = remote.blob.lock().await.clone().unwrap();
        let puts_before = remote.put_count.load(Ordering::SeqCst);
        let vault = make_vault(&directory.path().join("local.db"), "local master password");
        let scope = Uuid::new_v4();
        let cloud = SyncEngine::new(vault.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope, SecretText::new("incorrect cloud sync passphrase"));

        assert!(cloud.migrate_legacy_container().await.is_err());
        assert_eq!(remote.put_count.load(Ordering::SeqCst), puts_before);
        assert_eq!(remote.blob.lock().await.as_ref(), Some(&before));
        let (_, _, snapshot) =
            VaultContainerCodec::decode_with_password(&before, foreign_passphrase).unwrap();
        assert_eq!(snapshot, foreign.export_sync_snapshot().unwrap());
        assert_eq!(
            vault.load_cloud_checkpoint(scope).unwrap(),
            (None, VaultSyncSnapshot::default())
        );
    }

    #[tokio::test]
    async fn push_and_restore_respect_sync_scope() {
        use pipit_core::NoteRecord;
        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let source = make_vault(&directory.path().join("source.db"), "source password");
        source
            .save_host(make_host("prod", "prod.example.com"))
            .unwrap();
        source
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "ops-note".into(),
                    folder_id: None,
                    tags: vec![],
                    linked_host_ids: vec![],
                    body_markdown: SecretText::new("body"),
                },
                None,
            )
            .unwrap();

        let scope_id = Uuid::new_v4();
        let passphrase = "shared sync passphrase";
        let hosts_only = CloudSyncScope {
            hosts: true,
            credentials: false,
            known_hosts: false,
            snippets: false,
            notes: false,
            ai_keys: false,
            mcp_token: false,
        };
        let push_engine = SyncEngine::new(source.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(hosts_only);
        let pushed = push_engine.push_to_remote().await.unwrap();
        assert!(pushed.uploaded);

        let target = make_vault(&directory.path().join("target.db"), "target password");
        target
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "local-only".into(),
                    folder_id: None,
                    tags: vec![],
                    linked_host_ids: vec![],
                    body_markdown: SecretText::new("keep me"),
                },
                None,
            )
            .unwrap();

        let restore_engine =
            SyncEngine::new(target.clone(), remote.clone(), ConflictPolicy::Report)
                .with_passphrase(scope_id, SecretText::new(passphrase))
                .with_sync_scope(hosts_only);
        let restored = restore_engine.restore_from_remote().await.unwrap();
        assert!(restored.downloaded);
        assert_eq!(target.list_hosts().unwrap().len(), 1);
        assert_eq!(target.list_notes().unwrap().len(), 1);
        assert_eq!(target.list_notes().unwrap()[0].title, "local-only");
    }

    #[tokio::test]
    async fn ai_keys_and_mcp_token_sync_without_erasing_unselected_local_data() {
        use pipit_core::ai_settings::{AiProtocol, AiProvider};
        use pipit_core::{NoteRecord, SettingsStore, VaultRecordMeta};

        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let scope_id = Uuid::new_v4();
        let passphrase = "shared sync passphrase";
        let ai_and_mcp = CloudSyncScope {
            hosts: false,
            credentials: false,
            known_hosts: false,
            snippets: false,
            notes: false,
            ai_keys: true,
            mcp_token: true,
        };

        let source = make_vault(&directory.path().join("source.db"), "source password");
        let provider = AiProvider::new(AiProtocol::OpenAiChat);
        let provider_id = provider.id;
        let source_settings = Arc::new(SettingsStore::open(
            directory.path().join("source-settings.json"),
        ));
        source_settings
            .update(|settings| {
                settings.ai.providers = vec![provider.clone()];
                settings.ai.active_provider = Some(provider_id);
            })
            .unwrap();
        source
            .store_ai_provider_secret(provider_id, b"sk-source-secret")
            .unwrap();
        source.store_mcp_fixed_token("source-fixed-token").unwrap();

        SyncEngine::new(source.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(ai_and_mcp)
            .with_settings_store(source_settings)
            .push_to_remote()
            .await
            .unwrap();

        let target = make_vault(&directory.path().join("target.db"), "target password");
        target
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: "local-only".into(),
                    folder_id: None,
                    tags: vec![],
                    linked_host_ids: vec![],
                    body_markdown: SecretText::new("keep me"),
                },
                None,
            )
            .unwrap();
        let target_settings = Arc::new(SettingsStore::open(
            directory.path().join("target-settings.json"),
        ));
        SyncEngine::new(target.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(ai_and_mcp)
            .with_settings_store(target_settings.clone())
            .restore_from_remote()
            .await
            .unwrap();

        let restored = target_settings.snapshot();
        assert_eq!(restored.ai.providers, vec![provider]);
        assert_eq!(restored.ai.active_provider, Some(provider_id));
        assert_eq!(
            target
                .load_ai_provider_secret(provider_id)
                .unwrap()
                .as_deref(),
            Some(&b"sk-source-secret".to_vec())
        );
        assert_eq!(
            target
                .load_mcp_fixed_token()
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("source-fixed-token")
        );
        assert_eq!(target.list_notes().unwrap()[0].title, "local-only");

        let mcp_only = CloudSyncScope {
            hosts: false,
            credentials: false,
            known_hosts: false,
            snippets: false,
            notes: false,
            ai_keys: false,
            mcp_token: true,
        };
        let local = make_vault(&directory.path().join("local.db"), "local password");
        let local_provider = AiProvider::new(AiProtocol::Anthropic);
        let local_provider_id = local_provider.id;
        let local_settings = Arc::new(SettingsStore::open(
            directory.path().join("local-settings.json"),
        ));
        local_settings
            .update(|settings| {
                settings.ai.providers = vec![local_provider.clone()];
                settings.ai.active_provider = Some(local_provider_id);
            })
            .unwrap();
        local
            .store_ai_provider_secret(local_provider_id, b"local-secret")
            .unwrap();

        SyncEngine::new(local.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(mcp_only)
            .with_settings_store(local_settings.clone())
            .restore_from_remote()
            .await
            .unwrap();

        assert_eq!(local_settings.snapshot().ai.providers, vec![local_provider]);
        assert_eq!(
            local
                .load_ai_provider_secret(local_provider_id)
                .unwrap()
                .as_deref(),
            Some(&b"local-secret".to_vec())
        );
        assert_eq!(
            local
                .load_mcp_fixed_token()
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("source-fixed-token")
        );
    }

    #[tokio::test]
    async fn host_manual_order_syncs_with_hosts_scope_in_both_directions() {
        use pipit_core::SettingsStore;

        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let scope_id = Uuid::new_v4();
        let passphrase = "shared sync passphrase";
        let hosts_scope = CloudSyncScope {
            hosts: true,
            credentials: false,
            known_hosts: false,
            snippets: false,
            notes: false,
            ai_keys: false,
            mcp_token: false,
        };

        let source = make_vault(&directory.path().join("source.db"), "source password");
        let first = source
            .save_host(make_host("first", "first.example.com"))
            .unwrap();
        let second = source
            .save_host(make_host("second", "second.example.com"))
            .unwrap();
        let source_settings = Arc::new(SettingsStore::open(
            directory.path().join("source-settings.json"),
        ));
        source_settings
            .update(|settings| {
                settings.host_manual_order = vec![second.meta.id, first.meta.id];
            })
            .unwrap();
        SyncEngine::new(source.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(hosts_scope)
            .with_settings_store(source_settings.clone())
            .push_to_remote()
            .await
            .unwrap();

        let target = make_vault(&directory.path().join("target.db"), "target password");
        let target_settings = Arc::new(SettingsStore::open(
            directory.path().join("target-settings.json"),
        ));
        SyncEngine::new(target.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(hosts_scope)
            .with_settings_store(target_settings.clone())
            .restore_from_remote()
            .await
            .unwrap();
        assert_eq!(
            target_settings.snapshot().host_manual_order,
            vec![second.meta.id, first.meta.id]
        );

        let third = target
            .save_host(make_host("third", "third.example.com"))
            .unwrap();
        let reordered = vec![third.meta.id, second.meta.id, first.meta.id];
        target_settings
            .update(|settings| settings.host_manual_order = reordered.clone())
            .unwrap();
        let uploaded = SyncEngine::new(target.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(hosts_scope)
            .with_settings_store(target_settings.clone())
            .sync_once()
            .await
            .unwrap();
        assert!(uploaded.uploaded);
        assert!(uploaded.conflicts.is_empty());

        let synced = SyncEngine::new(source.clone(), remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(hosts_scope)
            .with_settings_store(source_settings.clone())
            .sync_once()
            .await
            .unwrap();
        assert!(synced.conflicts.is_empty());
        assert_eq!(source_settings.snapshot().host_manual_order, reordered);
        assert_eq!(source.list_hosts().unwrap().len(), 3);

        // Manual order stays local when the hosts scope is disabled.
        let notes_remote = Arc::new(MockWebDavServer::new());
        let notes_scope = CloudSyncScope {
            hosts: false,
            notes: true,
            ..hosts_scope
        };
        let excluded_settings = Arc::new(SettingsStore::open(
            directory.path().join("excluded-settings.json"),
        ));
        excluded_settings
            .update(|settings| {
                settings.host_manual_order = vec![first.meta.id, second.meta.id];
            })
            .unwrap();
        SyncEngine::new(source.clone(), notes_remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(notes_scope)
            .with_settings_store(excluded_settings)
            .push_to_remote()
            .await
            .unwrap();
        let blob = notes_remote.blob.lock().await.clone().unwrap();
        let (_, _, snapshot) =
            VaultContainerCodec::decode_with_password(&blob, passphrase).unwrap();
        assert!(snapshot.host_manual_order.is_empty());

        let kept_settings = Arc::new(SettingsStore::open(
            directory.path().join("kept-settings.json"),
        ));
        kept_settings
            .update(|settings| settings.host_manual_order = vec![first.meta.id])
            .unwrap();
        SyncEngine::new(target.clone(), notes_remote.clone(), ConflictPolicy::Report)
            .with_passphrase(scope_id, SecretText::new(passphrase))
            .with_sync_scope(notes_scope)
            .with_settings_store(kept_settings.clone())
            .restore_from_remote()
            .await
            .unwrap();
        assert_eq!(
            kept_settings.snapshot().host_manual_order,
            vec![first.meta.id]
        );
    }

    #[tokio::test]
    async fn concurrent_group_reorders_converge_without_blocking_sync() {
        let directory = tempdir().unwrap();
        let remote = Arc::new(MockWebDavServer::new());
        let scope_id = Uuid::new_v4();
        let passphrase = "shared sync passphrase";
        let device_a = make_vault(&directory.path().join("device-a.db"), "device a password");
        device_a.create_group_in("Alpha", None).unwrap();
        let beta = device_a.create_group_in("Beta", None).unwrap();
        let gamma = device_a.create_group_in("Gamma", None).unwrap();

        let device_b = make_vault(&directory.path().join("device-b.db"), "device b password");
        let sync = |vault: Arc<VaultService>| {
            SyncEngine::new(vault, remote.clone(), ConflictPolicy::Report)
                .with_passphrase(scope_id, SecretText::new(passphrase))
        };
        let group_names = |vault: &VaultService| -> Vec<String> {
            vault
                .list_groups()
                .unwrap()
                .into_iter()
                .map(|group| group.name)
                .collect()
        };

        assert!(sync(device_a.clone()).sync_once().await.unwrap().uploaded);
        let initial = sync(device_b.clone()).sync_once().await.unwrap();
        assert!(initial.conflicts.is_empty());
        assert_eq!(group_names(&device_b), ["Alpha", "Beta", "Gamma"]);

        // Device A moves Gamma to the front; the later edit on device B moves Beta
        // to the front. Both reorders must sync without raising a conflict.
        device_a.reorder_group(gamma.meta.id, None, 0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        device_b.reorder_group(beta.meta.id, None, 0).unwrap();

        let report_a = sync(device_a.clone()).sync_once().await.unwrap();
        assert!(report_a.conflicts.is_empty());
        assert_eq!(group_names(&device_a), ["Gamma", "Alpha", "Beta"]);

        let report_b = sync(device_b.clone()).sync_once().await.unwrap();
        assert!(report_b.conflicts.is_empty());
        assert!(report_b.uploaded);
        assert_eq!(group_names(&device_b), ["Beta", "Alpha", "Gamma"]);

        let report_a2 = sync(device_a.clone()).sync_once().await.unwrap();
        assert!(report_a2.conflicts.is_empty());
        assert_eq!(group_names(&device_a), ["Beta", "Alpha", "Gamma"]);
        assert_eq!(group_names(&device_b), ["Beta", "Alpha", "Gamma"]);
        let sort_orders: Vec<i32> = device_a
            .list_groups()
            .unwrap()
            .into_iter()
            .map(|group| group.sort_order)
            .collect();
        assert_eq!(sort_orders, [0, 1, 2]);
    }
}

fn filter_snapshot(snapshot: &VaultSyncSnapshot, scope: CloudSyncScope) -> VaultSyncSnapshot {
    VaultSyncSnapshot {
        groups: if scope.hosts {
            snapshot.groups.clone()
        } else {
            Default::default()
        },
        hosts: if scope.hosts {
            snapshot.hosts.clone()
        } else {
            Default::default()
        },
        host_manual_order: if scope.hosts {
            snapshot.host_manual_order.clone()
        } else {
            Default::default()
        },
        credentials: if scope.credentials {
            snapshot.credentials.clone()
        } else {
            Default::default()
        },
        known_hosts: if scope.known_hosts {
            snapshot.known_hosts.clone()
        } else {
            Default::default()
        },
        tunnels: if scope.hosts {
            snapshot.tunnels.clone()
        } else {
            Default::default()
        },
        snippets: if scope.snippets {
            snapshot.snippets.clone()
        } else {
            Default::default()
        },
        snippet_folders: if scope.snippets {
            snapshot.snippet_folders.clone()
        } else {
            Default::default()
        },
        notes: if scope.notes {
            snapshot.notes.clone()
        } else {
            Default::default()
        },
        note_folders: if scope.notes {
            snapshot.note_folders.clone()
        } else {
            Default::default()
        },
        ai_providers: if scope.ai_keys {
            snapshot.ai_providers.clone()
        } else {
            Default::default()
        },
        ai_active_provider: if scope.ai_keys {
            snapshot.ai_active_provider
        } else {
            None
        },
        ai_secrets: if scope.ai_keys {
            snapshot.ai_secrets.clone()
        } else {
            Default::default()
        },
        mcp_fixed_token: if scope.mcp_token {
            snapshot.mcp_fixed_token.clone()
        } else {
            None
        },
    }
}

fn overlay_snapshot(
    base: &VaultSyncSnapshot,
    incoming: &VaultSyncSnapshot,
    scope: CloudSyncScope,
) -> VaultSyncSnapshot {
    VaultSyncSnapshot {
        groups: if scope.hosts {
            incoming.groups.clone()
        } else {
            base.groups.clone()
        },
        hosts: if scope.hosts {
            incoming.hosts.clone()
        } else {
            base.hosts.clone()
        },
        host_manual_order: if scope.hosts {
            incoming.host_manual_order.clone()
        } else {
            base.host_manual_order.clone()
        },
        credentials: if scope.credentials {
            incoming.credentials.clone()
        } else {
            base.credentials.clone()
        },
        known_hosts: if scope.known_hosts {
            incoming.known_hosts.clone()
        } else {
            base.known_hosts.clone()
        },
        tunnels: if scope.hosts {
            incoming.tunnels.clone()
        } else {
            base.tunnels.clone()
        },
        snippets: if scope.snippets {
            incoming.snippets.clone()
        } else {
            base.snippets.clone()
        },
        snippet_folders: if scope.snippets {
            incoming.snippet_folders.clone()
        } else {
            base.snippet_folders.clone()
        },
        notes: if scope.notes {
            incoming.notes.clone()
        } else {
            base.notes.clone()
        },
        note_folders: if scope.notes {
            incoming.note_folders.clone()
        } else {
            base.note_folders.clone()
        },
        ai_providers: if scope.ai_keys {
            incoming.ai_providers.clone()
        } else {
            base.ai_providers.clone()
        },
        ai_active_provider: if scope.ai_keys {
            incoming.ai_active_provider
        } else {
            base.ai_active_provider
        },
        ai_secrets: if scope.ai_keys {
            incoming.ai_secrets.clone()
        } else {
            base.ai_secrets.clone()
        },
        mcp_fixed_token: if scope.mcp_token {
            incoming.mcp_fixed_token.clone()
        } else {
            base.mcp_fixed_token.clone()
        },
    }
}
