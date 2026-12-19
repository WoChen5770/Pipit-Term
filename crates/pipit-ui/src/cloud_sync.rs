//! Shared background periodic Cloud Sync scheduler and manual/auto coordination state.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::Sender;
use gpui_kit::{App, Global};
use parking_lot::RwLock;
use pipit_core::cloud::{CloudDestination, CloudSyncScope};
use pipit_core::{
    ResolvedLanguage, SecretText, SettingsEvent, SettingsStore, SyncStatus, VaultEvent, VaultStatus,
};
use pipit_sync::{
    CloudCredentials, ConflictPolicy, Decisions, SyncEngine, SyncError, SyncReport, cloud_remote,
};
use pipit_vault::VaultService;
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{Mutex as TokioMutex, Notify};
use tokio_util::sync::CancellationToken;

use crate::shell::ShellAsyncMessage;

/// Shared observable snapshot of Cloud Sync activity for both `AppShell` and `SettingsWindow`.
#[derive(Debug, Clone)]
pub(crate) struct CloudSyncSnapshot {
    pub status: SyncStatus,
    pub last_sync_ms: Option<u64>,
    pub last_error: Option<String>,
    pub pending_conflicts: Option<SyncReport>,
    generation: u64,
    destination: Option<CloudDestination>,
}

impl Default for CloudSyncSnapshot {
    fn default() -> Self {
        Self {
            status: SyncStatus::Disabled,
            last_sync_ms: None,
            last_error: None,
            pending_conflicts: None,
            generation: 0,
            destination: None,
        }
    }
}

/// Thread-safe runtime shared between the background periodic scheduler and Preferences manual actions.
pub(crate) struct CloudSyncShared {
    pub sync_lock: TokioMutex<()>,
    wake: Notify,
    snapshot: RwLock<CloudSyncSnapshot>,
    shell_tx: RwLock<Option<Sender<ShellAsyncMessage>>>,
    updates: tokio::sync::watch::Sender<u64>,
}

impl CloudSyncShared {
    pub(crate) fn new(shell_tx: Option<Sender<ShellAsyncMessage>>) -> Self {
        Self {
            sync_lock: TokioMutex::new(()),
            wake: Notify::new(),
            snapshot: RwLock::new(CloudSyncSnapshot::default()),
            shell_tx: RwLock::new(shell_tx),
            updates: tokio::sync::watch::channel(0).0,
        }
    }

    pub(crate) fn snapshot(&self) -> CloudSyncSnapshot {
        self.snapshot.read().clone()
    }

    pub(crate) fn notify_wake(&self) {
        self.wake.notify_one();
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.updates.subscribe()
    }

    fn is_current_destination(&self, destination: &CloudDestination, generation: u64) -> bool {
        let snapshot = self.snapshot.read();
        snapshot.generation == generation && snapshot.destination.as_ref() == Some(destination)
    }

    pub(crate) fn activate_destination(&self, destination: &CloudDestination) -> u64 {
        let mut snap = self.snapshot.write();
        if snap.destination.as_ref() != Some(destination) {
            let generation = snap.generation.wrapping_add(1);
            *snap = CloudSyncSnapshot {
                generation,
                destination: Some(destination.clone()),
                ..Default::default()
            };
            self.emit_shell_status(SyncStatus::Disabled);
        }
        snap.generation
    }

    pub(crate) fn set_status(&self, generation: u64, status: SyncStatus) {
        let mut snap = self.snapshot.write();
        if snap.generation != generation {
            return;
        }
        snap.status = status.clone();
        self.emit_shell_status(status);
    }

    pub(crate) fn record_sync_report(&self, generation: u64, report: Option<SyncReport>) {
        let mut snap = self.snapshot.write();
        if snap.generation != generation {
            return;
        }
        if let Some(report) = report.filter(|r| !r.conflicts.is_empty()) {
            let count = report.conflicts.len();
            snap.pending_conflicts = Some(report);
            snap.last_error = None;
            let status = SyncStatus::Conflict(count);
            snap.status = status.clone();
            drop(snap);
            self.emit_shell_status(status);
        } else {
            snap.pending_conflicts = None;
            snap.last_error = None;
            snap.last_sync_ms = Some(now_epoch_ms());
            snap.status = SyncStatus::Synced;
            drop(snap);
            self.emit_shell_status(SyncStatus::Synced);
        }
    }

    pub(crate) fn record_sync_error(&self, generation: u64, message: String) {
        let mut snap = self.snapshot.write();
        if snap.generation != generation {
            return;
        }
        snap.last_error = Some(message.clone());
        let status = SyncStatus::Offline(message);
        snap.status = status.clone();
        drop(snap);
        self.emit_shell_status(status);
    }

    pub(crate) fn clear_for_removed_destination(&self) {
        let mut snap = self.snapshot.write();
        let generation = snap.generation.wrapping_add(1);
        *snap = CloudSyncSnapshot {
            generation,
            ..Default::default()
        };
        drop(snap);
        self.emit_shell_status(SyncStatus::Disabled);
        self.wake.notify_one();
    }

    pub(crate) fn clear_for_locked_vault(&self) {
        let mut snap = self.snapshot.write();
        if snap.destination.is_none()
            && snap.status == SyncStatus::Disabled
            && snap.pending_conflicts.is_none()
            && snap.last_error.is_none()
        {
            return;
        }
        let generation = snap.generation.wrapping_add(1);
        let destination = snap.destination.clone();
        *snap = CloudSyncSnapshot {
            generation,
            destination,
            ..Default::default()
        };
        drop(snap);
        self.emit_shell_status(SyncStatus::Disabled);
        self.wake.notify_one();
    }

    fn emit_shell_status(&self, status: SyncStatus) {
        self.updates
            .send_modify(|version| *version = version.wrapping_add(1));
        if let Some(tx) = self.shell_tx.read().as_ref() {
            let _ = tx.try_send(ShellAsyncMessage::SyncStatusChanged(status));
        }
    }
}

/// Global handle registered by `AppShell` so `SettingsWindow` shares the same lock, status, and conflicts.
pub(crate) struct CloudSyncRuntime {
    pub shared: Arc<CloudSyncShared>,
    cancel: CancellationToken,
}

impl Global for CloudSyncRuntime {}

impl Drop for CloudSyncRuntime {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl CloudSyncRuntime {
    /// Start the periodic background cloud auto-sync scheduler and register it globally.
    pub(crate) fn start(
        settings_store: Arc<SettingsStore>,
        vault: Arc<VaultService>,
        tokio_handle: TokioHandle,
        shell_tx: Sender<ShellAsyncMessage>,
        cx: &mut App,
    ) -> Arc<CloudSyncShared> {
        let shared = Arc::new(CloudSyncShared::new(Some(shell_tx)));
        let cancel = CancellationToken::new();

        let mut events = vault.subscribe();
        let lock_shared = Arc::clone(&shared);
        let lock_cancel = cancel.clone();
        tokio_handle.spawn(async move {
            loop {
                tokio::select! {
                    _ = lock_cancel.cancelled() => break,
                    event = events.recv() => match event {
                        Ok(VaultEvent::Locked | VaultEvent::PasswordChanged)
                        | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            lock_shared.clear_for_locked_vault();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
            }
        });

        spawn_auto_sync_loop(
            Arc::clone(&shared),
            settings_store,
            vault,
            tokio_handle,
            cancel.clone(),
        );

        cx.set_global(Self {
            shared: Arc::clone(&shared),
            cancel,
        });
        shared
    }

    /// Retrieve the global shared coordinator, or return a detached one when running isolated tests.
    pub(crate) fn shared_or_detached(cx: &App) -> Arc<CloudSyncShared> {
        cx.try_global::<Self>()
            .map(|rt| Arc::clone(&rt.shared))
            .unwrap_or_else(|| Arc::new(CloudSyncShared::new(None)))
    }
}

/// Build an authenticated `SyncEngine` for the configured `CloudDestination`.
pub(crate) fn build_cloud_engine(
    vault: Arc<VaultService>,
    settings_store: Arc<SettingsStore>,
    config: &CloudDestination,
    sync_scope: CloudSyncScope,
) -> Result<SyncEngine, SyncError> {
    let credentials: CloudCredentials = vault
        .load_cloud_secret(config.id)?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()
        .map_err(|_| SyncError::Config("Stored credentials are unreadable".into()))?
        .unwrap_or_default();
    let secret = vault
        .load_cloud_passphrase(config.id)?
        .ok_or_else(|| SyncError::Config("Enter the synchronization passphrase".into()))?;
    let passphrase = std::str::from_utf8(&secret)
        .map_err(|_| SyncError::Config("Invalid synchronization passphrase".into()))?;
    let remote = cloud_remote(config, credentials)?;
    Ok(SyncEngine::new(vault, remote, ConflictPolicy::Report)
        .with_passphrase(config.id, SecretText::new(passphrase))
        .with_sync_scope(sync_scope)
        .with_settings_store(settings_store))
}

#[allow(dead_code)]
pub(crate) enum CloudOperation {
    Test,
    Sync,
    Push,
    Restore,
    Resolve(SyncReport, Decisions),
    Rotate(SecretText),
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum CloudOperationKind {
    Test,
    Sync,
    Push,
    Restore,
    Resolve,
    Rotate,
}

/// Localize user-facing cloud sync error messages produced by `cloud_sync` without altering
/// internal/API English strings checked by unit tests.
pub(crate) fn localize_cloud_sync_error(message: &str, lang: ResolvedLanguage) -> String {
    if !lang.is_zh() {
        return message.to_owned();
    }
    match message {
        "Stored credentials are unreadable" => "无法读取已保存的云端凭据。",
        "Enter the synchronization passphrase" => "请输入同步加密口令。",
        "Invalid synchronization passphrase" => "同步加密口令无效。",
        "The cloud destination changed" => "云同步目标已变更。",
        "Unlock the workspace before synchronizing" => "请先解锁工作台后再进行同步。",
        "Cloud synchronization was interrupted" => "云同步操作已中断。",
        "The legacy cloud configuration changed" => "旧版云同步配置已变更。",
        other => return other.to_owned(),
    }
    .to_owned()
}

/// Publish results independently of the lifetime of the Preferences window.
pub(crate) async fn run_cloud_operation(
    shared: Arc<CloudSyncShared>,
    settings_store: Arc<SettingsStore>,
    vault: Arc<VaultService>,
    config: CloudDestination,
    generation: u64,
    operation: CloudOperation,
) -> Result<(CloudOperationKind, Option<SyncReport>), SyncError> {
    let _guard = shared.sync_lock.lock().await;
    if settings_store.snapshot().cloud_destination.as_ref() != Some(&config)
        || !shared.is_current_destination(&config, generation)
    {
        return Err(SyncError::Config("The cloud destination changed".into()));
    }
    if vault.status() != VaultStatus::Unlocked {
        shared.clear_for_locked_vault();
        return Err(SyncError::Config(
            "Unlock the workspace before synchronizing".into(),
        ));
    }
    let is_test = matches!(operation, CloudOperation::Test);
    let is_sync = matches!(
        operation,
        CloudOperation::Sync
            | CloudOperation::Push
            | CloudOperation::Restore
            | CloudOperation::Resolve(_, _)
    );
    if is_sync {
        shared.set_status(generation, SyncStatus::Syncing);
    }
    let sync_scope = settings_store.snapshot().cloud_sync_scope;
    let result: Result<(CloudOperationKind, Option<SyncReport>), SyncError> = async {
        let engine = build_cloud_engine(
            Arc::clone(&vault),
            Arc::clone(&settings_store),
            &config,
            sync_scope,
        )?;
        Ok(match operation {
            CloudOperation::Test => {
                engine.test_connection().await?;
                (CloudOperationKind::Test, None)
            }
            CloudOperation::Sync => (CloudOperationKind::Sync, Some(engine.sync_once().await?)),
            CloudOperation::Push => (
                CloudOperationKind::Push,
                Some(engine.push_to_remote().await?),
            ),
            CloudOperation::Restore => (
                CloudOperationKind::Restore,
                Some(engine.restore_from_remote().await?),
            ),
            CloudOperation::Resolve(review, choices) => (
                CloudOperationKind::Resolve,
                Some(engine.resolve(&review, &choices).await?),
            ),
            CloudOperation::Rotate(next) => {
                engine.rotate_passphrase(next).await?;
                (CloudOperationKind::Rotate, None)
            }
        })
    }
    .await;
    if vault.status() == VaultStatus::Unlocked
        && settings_store.snapshot().cloud_destination.as_ref() == Some(&config)
    {
        match &result {
            Ok((_, report)) if is_sync => shared.record_sync_report(generation, report.clone()),
            Err(error) if !is_test => shared.record_sync_error(generation, error.to_string()),
            _ => {}
        }
    } else if vault.status() != VaultStatus::Unlocked {
        shared.clear_for_locked_vault();
    }
    shared.notify_wake();
    result
}

fn spawn_auto_sync_loop(
    shared: Arc<CloudSyncShared>,
    settings_store: Arc<SettingsStore>,
    vault: Arc<VaultService>,
    tokio_handle: TokioHandle,
    cancel: CancellationToken,
) {
    tokio_handle.spawn(async move {
        let mut settings_rx = settings_store.subscribe();
        let mut vault_rx = vault.subscribe();
        let initial = settings_store.snapshot();
        let mut last_attempt: Option<Instant> = None;
        let mut dirty_since: Option<Instant> = None;
        let mut was_auto_enabled = false;
        let mut last_destination = None;
        let mut last_auto_sync = initial.cloud_auto_sync.clone();
        let mut last_sync_scope = initial.cloud_sync_scope;

        const DEBOUNCE: Duration = Duration::from_secs(3);

        loop {
            if cancel.is_cancelled() {
                break;
            }

            let settings = settings_store.snapshot();
            let dest = settings.cloud_destination.clone();
            let auto = settings.cloud_auto_sync.clone();

            if dest.is_none() {
                was_auto_enabled = false;
                last_destination = None;
                last_attempt = None;
                dirty_since = None;
                if shared.snapshot().status != SyncStatus::Disabled {
                    shared.clear_for_removed_destination();
                }
            } else if let Some(config) = dest {
                let generation = shared.activate_destination(&config);
                if last_destination.as_ref() != Some(&config) {
                    last_destination = Some(config.clone());
                    last_attempt = None;
                    dirty_since = None;
                }

                if auto.enabled {
                    let just_enabled = !was_auto_enabled;
                    was_auto_enabled = true;

                    let interval = Duration::from_secs(auto.interval_secs.clamp(60, 86_400));
                    let has_unresolved_conflicts = shared.snapshot().pending_conflicts.is_some();
                    let vault_unlocked = vault.status() == VaultStatus::Unlocked;

                    let interval_due = last_attempt
                        .map(|t| t.elapsed() >= interval)
                        .unwrap_or(true);
                    let dirty_due = dirty_since.is_some_and(|t| t.elapsed() >= DEBOUNCE);

                    if vault_unlocked
                        && !has_unresolved_conflicts
                        && (just_enabled || interval_due || dirty_due)
                    {
                        if let Ok(_guard) = shared.sync_lock.try_lock() {
                            let current = settings_store.snapshot();
                            if current.cloud_destination.as_ref() != Some(&config)
                                || !current.cloud_auto_sync.enabled
                                || vault.status() != VaultStatus::Unlocked
                                || !shared.is_current_destination(&config, generation)
                                || shared.snapshot().pending_conflicts.is_some()
                            {
                                continue;
                            }
                            dirty_since = None;
                            last_attempt = Some(Instant::now());
                            let result = match build_cloud_engine(
                                Arc::clone(&vault),
                                Arc::clone(&settings_store),
                                &config,
                                current.cloud_sync_scope,
                            ) {
                                Ok(engine) => {
                                    shared.set_status(generation, SyncStatus::Syncing);
                                    engine.sync_once().await
                                }
                                Err(error) => Err(error),
                            };
                            if vault.status() == VaultStatus::Unlocked
                                && settings_store.snapshot().cloud_destination.as_ref()
                                    == Some(&config)
                            {
                                match result {
                                    Ok(report) => {
                                        shared.record_sync_report(generation, Some(report))
                                    }
                                    Err(error) => {
                                        shared.record_sync_error(generation, error.to_string())
                                    }
                                }
                            } else if vault.status() != VaultStatus::Unlocked {
                                shared.clear_for_locked_vault();
                            }
                        }
                    }
                } else {
                    was_auto_enabled = false;
                    dirty_since = None;
                }
            }

            // Compute next wake duration cleanly.
            let sleep_for = {
                let settings = settings_store.snapshot();
                if settings.cloud_destination.is_some()
                    && settings.cloud_auto_sync.enabled
                    && vault.status() == VaultStatus::Unlocked
                    && shared.snapshot().pending_conflicts.is_none()
                {
                    let interval = Duration::from_secs(
                        settings.cloud_auto_sync.interval_secs.clamp(60, 86_400),
                    );
                    let next_interval = last_attempt
                        .map(|t| interval.saturating_sub(t.elapsed()))
                        .unwrap_or(Duration::from_secs(1));
                    let next_dirty = dirty_since
                        .map(|t| DEBOUNCE.saturating_sub(t.elapsed()))
                        .unwrap_or(next_interval);
                    next_interval
                        .min(next_dirty)
                        .max(Duration::from_millis(250))
                } else {
                    Duration::from_secs(30)
                }
            };

            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(sleep_for) => {}
                _ = shared.wake.notified() => {}
                ev = settings_rx.recv() => {
                    match ev {
                        Ok(SettingsEvent::Updated(_)) => {
                            let next = settings_store.snapshot();
                            if next.cloud_destination != last_destination
                                || next.cloud_auto_sync != last_auto_sync
                                || next.cloud_sync_scope != last_sync_scope
                            {
                                last_auto_sync = next.cloud_auto_sync.clone();
                                last_sync_scope = next.cloud_sync_scope;
                                last_attempt = None;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            last_attempt = None;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                ev = vault_rx.recv() => {
                    match ev {
                        Ok(VaultEvent::Unlocked) => {
                            last_attempt = None;
                        }
                        Ok(VaultEvent::RecordsChanged) => {
                            if dirty_since.is_none() {
                                dirty_since = Some(Instant::now());
                            }
                        }
                        Ok(VaultEvent::Locked | VaultEvent::PasswordChanged) => {
                            shared.clear_for_locked_vault();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            last_attempt = None;
                            if vault.status() != VaultStatus::Unlocked {
                                shared.clear_for_locked_vault();
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipit_core::{VaultRecordKind, cloud::CloudProvider};
    use pipit_sync::{FieldDiff, SyncConflict};
    use uuid::Uuid;

    fn conflict_report() -> SyncReport {
        SyncReport {
            no_op_fast_path: false,
            uploaded: false,
            downloaded: true,
            new_etag: Some("revision".into()),
            conflicts: vec![SyncConflict {
                id: Uuid::new_v4(),
                kind: VaultRecordKind::Note,
                label: "private note".into(),
                local_updated_at_ms: 1,
                remote_updated_at_ms: 2,
                local_revision: 1,
                remote_revision: 2,
                fields: vec![FieldDiff {
                    name: "body".into(),
                    local: "private local body".into(),
                    remote: "private remote body".into(),
                }],
            }],
        }
    }

    #[test]
    fn target_changes_and_lock_revoke_conflicts_and_late_results() {
        let shared = CloudSyncShared::new(None);
        let mut destination = CloudDestination::for_provider(CloudProvider::WebDav);
        destination.endpoint = "https://dav.example.com/pipit".into();
        let old_generation = shared.activate_destination(&destination);
        shared.record_sync_report(old_generation, Some(conflict_report()));
        assert!(shared.snapshot().pending_conflicts.is_some());
        destination.filename = "another.pipit".into();
        let generation = shared.activate_destination(&destination);
        assert!(shared.snapshot().pending_conflicts.is_none());
        shared.record_sync_report(old_generation, Some(conflict_report()));
        assert!(shared.snapshot().pending_conflicts.is_none());
        shared.record_sync_report(generation, Some(conflict_report()));
        shared.clear_for_locked_vault();
        shared.record_sync_report(generation, Some(conflict_report()));
        shared.record_sync_error(generation, "late error".into());
        let snapshot = shared.snapshot();
        assert!(snapshot.pending_conflicts.is_none());
        assert!(snapshot.last_error.is_none());
        assert_eq!(snapshot.status, SyncStatus::Disabled);
    }

    fn unconfigured_vault() -> (
        tempfile::TempDir,
        Arc<SettingsStore>,
        Arc<VaultService>,
        CloudDestination,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("disposable cloud test fixture").unwrap();
        let mut destination = CloudDestination::for_provider(CloudProvider::WebDav);
        destination.endpoint = "https://dav.example.com/pipit".into();
        settings
            .update(|s| s.cloud_destination = Some(destination.clone()))
            .unwrap();
        (directory, settings, vault, destination)
    }

    #[tokio::test]
    async fn manual_failure_is_published_without_a_preferences_window() {
        let (_directory, settings, vault, destination) = unconfigured_vault();
        let shared = Arc::new(CloudSyncShared::new(None));
        let generation = shared.activate_destination(&destination);
        let result = run_cloud_operation(
            Arc::clone(&shared),
            settings,
            vault,
            destination,
            generation,
            CloudOperation::Sync,
        )
        .await;
        assert!(result.is_err());
        let snapshot = shared.snapshot();
        assert!(matches!(snapshot.status, SyncStatus::Offline(_)));
        assert!(snapshot.last_error.unwrap().contains("passphrase"));
    }

    #[tokio::test]
    async fn manual_operation_rejects_a_generation_revoked_while_waiting_for_the_lock() {
        let (_directory, settings, vault, destination) = unconfigured_vault();
        let shared = Arc::new(CloudSyncShared::new(None));
        let generation = shared.activate_destination(&destination);
        let guard = shared.sync_lock.lock().await;
        let task = tokio::spawn(run_cloud_operation(
            Arc::clone(&shared),
            settings,
            vault,
            destination,
            generation,
            CloudOperation::Sync,
        ));
        shared.clear_for_locked_vault();
        drop(guard);
        let result = task.await.unwrap();
        assert!(
            matches!(result, Err(SyncError::Config(message)) if message.contains("destination changed"))
        );
        assert_eq!(shared.snapshot().status, SyncStatus::Disabled);
        assert!(shared.snapshot().last_error.is_none());
    }

    #[tokio::test]
    async fn automatic_sync_publishes_initialization_failure() {
        let (_directory, settings, vault, _destination) = unconfigured_vault();
        settings
            .update(|s| s.cloud_auto_sync.enabled = true)
            .unwrap();
        let shared = Arc::new(CloudSyncShared::new(None));
        let mut changes = shared.subscribe();
        let cancel = CancellationToken::new();
        spawn_auto_sync_loop(
            Arc::clone(&shared),
            settings,
            vault,
            TokioHandle::current(),
            cancel.clone(),
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while !matches!(shared.snapshot().status, SyncStatus::Offline(_)) {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        cancel.cancel();
        assert!(shared.snapshot().last_error.unwrap().contains("passphrase"));
    }
}
