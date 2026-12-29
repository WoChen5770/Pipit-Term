//! Shared background periodic Cloud Sync scheduler and per-destination coordination state.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::Sender;
use gpui_kit::{App, Global, SharedString};
use parking_lot::RwLock;
use pipit_core::cloud::{CloudDestination, CloudSyncMode, CloudSyncScope};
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
use uuid::Uuid;

use crate::i18n::{sync_status_label, tr};
use crate::shell::ShellAsyncMessage;

/// Live runtime status for a single configured `CloudDestination`.
#[derive(Debug, Clone)]
pub(crate) struct DestinationSyncState {
    pub status: SyncStatus,
    pub last_sync_ms: Option<u64>,
    pub last_error: Option<String>,
    pub pending_conflicts: Option<SyncReport>,
    pub generation: u64,
    pub destination: CloudDestination,
    pub consecutive_failures: u32,
}

/// Shared observable snapshot of Cloud Sync activity for both `AppShell` and `SettingsWindow`.
#[derive(Debug, Clone, Default)]
pub(crate) struct CloudSyncSnapshot {
    /// Aggregated status across all enabled destinations.
    pub status: SyncStatus,
    /// Per-destination live states keyed by destination UUID.
    pub destinations: BTreeMap<Uuid, DestinationSyncState>,
    pub enabled_count: usize,
    pub synced_count: usize,
    pub error_count: usize,
    pub conflict_count: usize,
    pub syncing_count: usize,
}

impl CloudSyncSnapshot {
    pub(crate) fn for_destination(&self, id: Uuid) -> Option<&DestinationSyncState> {
        self.destinations.get(&id)
    }

    #[cfg(test)]
    pub(crate) fn first_conflict_destination(&self) -> Option<Uuid> {
        self.destinations
            .values()
            .find(|state| {
                state.destination.enabled
                    && state
                        .pending_conflicts
                        .as_ref()
                        .is_some_and(|report| !report.conflicts.is_empty())
            })
            .map(|state| state.destination.id)
    }

    pub(crate) fn conflicting_destinations(&self) -> Vec<(Uuid, SyncReport)> {
        self.destinations
            .values()
            .filter_map(|state| {
                if !state.destination.enabled {
                    return None;
                }
                let report = state.pending_conflicts.clone()?;
                (!report.conflicts.is_empty()).then_some((state.destination.id, report))
            })
            .collect()
    }
}

fn recompute_snapshot(snapshot: &mut CloudSyncSnapshot) {
    let mut enabled_count = 0usize;
    let mut synced_count = 0usize;
    let mut error_count = 0usize;
    let mut conflict_destinations = 0usize;
    let mut total_conflict_items = 0usize;
    let mut syncing_count = 0usize;
    let mut first_error: Option<String> = None;

    for state in snapshot.destinations.values() {
        if !state.destination.enabled {
            continue;
        }
        enabled_count += 1;
        match &state.status {
            SyncStatus::Synced => synced_count += 1,
            SyncStatus::Syncing => syncing_count += 1,
            SyncStatus::Conflict(count) => {
                conflict_destinations += 1;
                total_conflict_items += (*count).max(1);
            }
            SyncStatus::Offline(err) => {
                error_count += 1;
                if first_error.is_none() {
                    first_error = Some(err.clone());
                }
            }
            SyncStatus::Disabled => {}
        }
    }

    snapshot.enabled_count = enabled_count;
    snapshot.synced_count = synced_count;
    snapshot.error_count = error_count;
    snapshot.conflict_count = conflict_destinations;
    snapshot.syncing_count = syncing_count;
    snapshot.status = if enabled_count == 0 {
        SyncStatus::Disabled
    } else if conflict_destinations > 0 {
        SyncStatus::Conflict(total_conflict_items)
    } else if syncing_count > 0 {
        SyncStatus::Syncing
    } else if error_count > 0 {
        SyncStatus::Offline(first_error.unwrap_or_default())
    } else if synced_count == enabled_count {
        SyncStatus::Synced
    } else {
        SyncStatus::Disabled
    };
}

/// Aggregated Cloud Sync label shared by the status bar and the sidebar footer.
pub(crate) fn sync_indicator_label(
    lang: ResolvedLanguage,
    status: &SyncStatus,
    snapshot: &CloudSyncSnapshot,
) -> SharedString {
    if snapshot.enabled_count > 1 {
        match status {
            SyncStatus::Conflict(count) => {
                let label = if lang.is_zh() {
                    format!("同步冲突 ({count})")
                } else {
                    format!("Conflict ({count})")
                };
                label.into()
            }
            SyncStatus::Offline(_) => {
                let ok = snapshot.synced_count;
                let total = snapshot.enabled_count;
                if lang.is_zh() {
                    format!("部分异常 ({ok}/{total})")
                } else {
                    format!("Sync Error ({ok}/{total})")
                }
                .into()
            }
            SyncStatus::Synced => {
                let total = snapshot.enabled_count;
                if lang.is_zh() {
                    format!("已同步 ({total})")
                } else {
                    format!("Synced ({total})")
                }
                .into()
            }
            SyncStatus::Syncing => sync_status_label(lang, status).into(),
            SyncStatus::Disabled => {
                let total = snapshot.enabled_count;
                if lang.is_zh() {
                    format!("云同步 ({total})")
                } else {
                    format!("Sync ({total})")
                }
                .into()
            }
        }
    } else {
        sync_status_label(lang, status).into()
    }
}

/// Per-destination Cloud Sync tooltip shared by the status bar and the sidebar footer.
pub(crate) fn sync_indicator_tooltip(
    lang: ResolvedLanguage,
    snapshot: &CloudSyncSnapshot,
) -> SharedString {
    if snapshot.enabled_count > 0 {
        let mut lines = Vec::with_capacity(snapshot.enabled_count + 1);
        for state in snapshot.destinations.values() {
            if !state.destination.enabled {
                continue;
            }
            let st_label = sync_status_label(lang, &state.status);
            lines.push(format!(
                "{}: {}",
                state.destination.display_name(),
                st_label
            ));
        }
        lines.push(tr(lang, "Open Cloud Sync Settings", "打开云同步设置").to_owned());
        lines.join("\n").into()
    } else {
        tr(lang, "Open Cloud Sync Settings", "打开云同步设置").into()
    }
}

/// Compute failure backoff duration so broken remotes do not hammer the network.
pub(crate) fn failure_backoff(consecutive_failures: u32) -> Duration {
    match consecutive_failures {
        0 => Duration::ZERO,
        1 => Duration::from_secs(60),
        2 => Duration::from_secs(120),
        3 => Duration::from_secs(300),
        _ => Duration::from_secs(900),
    }
}

/// Thread-safe runtime shared between the background periodic scheduler and Preferences manual actions.
pub(crate) struct CloudSyncShared {
    pub sync_lock: TokioMutex<()>,
    wake: Notify,
    snapshot: RwLock<CloudSyncSnapshot>,
    next_generation: RwLock<u64>,
    shell_tx: RwLock<Option<Sender<ShellAsyncMessage>>>,
    updates: tokio::sync::watch::Sender<u64>,
}

impl CloudSyncShared {
    pub(crate) fn new(shell_tx: Option<Sender<ShellAsyncMessage>>) -> Self {
        Self {
            sync_lock: TokioMutex::new(()),
            wake: Notify::new(),
            snapshot: RwLock::new(CloudSyncSnapshot::default()),
            next_generation: RwLock::new(1),
            shell_tx: RwLock::new(shell_tx),
            updates: tokio::sync::watch::channel(0).0,
        }
    }

    fn alloc_generation(&self) -> u64 {
        let mut next = self.next_generation.write();
        let current = *next;
        *next = next.wrapping_add(1).max(1);
        current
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
        self.snapshot
            .read()
            .destinations
            .get(&destination.id)
            .is_some_and(|state| {
                state.generation == generation && state.destination.same_location(destination)
            })
    }

    pub(crate) fn activate_destination(&self, destination: &CloudDestination) -> u64 {
        let mut snap = self.snapshot.write();
        let mut changed = false;
        let generation = if let Some(existing) = snap.destinations.get_mut(&destination.id) {
            let location_changed = !existing.destination.same_location(destination);
            let mode_to_push = !existing.destination.mode.is_push_only()
                && destination.mode.is_push_only();
            let disabled = existing.destination.enabled && !destination.enabled;
            let enabled_toggled = existing.destination.enabled != destination.enabled;

            if location_changed || disabled {
                let next_gen = self.alloc_generation();
                *existing = DestinationSyncState {
                    status: SyncStatus::Disabled,
                    last_sync_ms: None,
                    last_error: None,
                    pending_conflicts: None,
                    generation: next_gen,
                    destination: destination.clone(),
                    consecutive_failures: 0,
                };
                changed = true;
                next_gen
            } else {
                existing.destination = destination.clone();
                if mode_to_push && existing.pending_conflicts.is_some() {
                    existing.pending_conflicts = None;
                    if matches!(existing.status, SyncStatus::Conflict(_)) {
                        existing.status = SyncStatus::Disabled;
                    }
                    changed = true;
                }
                if enabled_toggled {
                    changed = true;
                }
                existing.generation
            }
        } else {
            let next_gen = self.alloc_generation();
            snap.destinations.insert(
                destination.id,
                DestinationSyncState {
                    status: SyncStatus::Disabled,
                    last_sync_ms: None,
                    last_error: None,
                    pending_conflicts: None,
                    generation: next_gen,
                    destination: destination.clone(),
                    consecutive_failures: 0,
                },
            );
            changed = true;
            next_gen
        };
        if changed {
            recompute_snapshot(&mut snap);
            let overall = snap.status.clone();
            drop(snap);
            self.emit_shell_status(overall);
        }
        generation
    }

    pub(crate) fn prune_destinations(&self, active: &[CloudDestination]) {
        let mut snap = self.snapshot.write();
        let before = snap.destinations.len();
        let keep: std::collections::HashSet<Uuid> = active.iter().map(|d| d.id).collect();
        snap.destinations.retain(|id, _| keep.contains(id));
        if snap.destinations.len() != before {
            recompute_snapshot(&mut snap);
            let overall = snap.status.clone();
            drop(snap);
            self.emit_shell_status(overall);
        }
    }

    pub(crate) fn set_status(&self, id: Uuid, generation: u64, status: SyncStatus) {
        let mut snap = self.snapshot.write();
        let Some(state) = snap.destinations.get_mut(&id) else {
            return;
        };
        if state.generation != generation {
            return;
        }
        state.status = status;
        recompute_snapshot(&mut snap);
        let overall = snap.status.clone();
        drop(snap);
        self.emit_shell_status(overall);
    }

    pub(crate) fn record_sync_report(
        &self,
        id: Uuid,
        generation: u64,
        report: Option<SyncReport>,
    ) {
        let mut snap = self.snapshot.write();
        let Some(state) = snap.destinations.get_mut(&id) else {
            return;
        };
        if state.generation != generation {
            return;
        }
        state.consecutive_failures = 0;
        if let Some(report) = report.filter(|r| !r.conflicts.is_empty()) {
            let count = report.conflicts.len();
            state.pending_conflicts = Some(report);
            state.last_error = None;
            state.status = SyncStatus::Conflict(count);
        } else {
            state.pending_conflicts = None;
            state.last_error = None;
            state.last_sync_ms = Some(now_epoch_ms());
            state.status = SyncStatus::Synced;
        }
        recompute_snapshot(&mut snap);
        let overall = snap.status.clone();
        drop(snap);
        self.emit_shell_status(overall);
    }

    pub(crate) fn record_sync_error(&self, id: Uuid, generation: u64, message: String) {
        let mut snap = self.snapshot.write();
        let Some(state) = snap.destinations.get_mut(&id) else {
            return;
        };
        if state.generation != generation {
            return;
        }
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        state.last_error = Some(message.clone());
        state.status = SyncStatus::Offline(message);
        recompute_snapshot(&mut snap);
        let overall = snap.status.clone();
        drop(snap);
        self.emit_shell_status(overall);
    }

    pub(crate) fn remove_destination(&self, id: Uuid) {
        let mut snap = self.snapshot.write();
        if snap.destinations.remove(&id).is_some() {
            recompute_snapshot(&mut snap);
            let overall = snap.status.clone();
            drop(snap);
            self.emit_shell_status(overall);
            self.wake.notify_one();
        }
    }

    pub(crate) fn clear_for_locked_vault(&self) {
        let mut snap = self.snapshot.write();
        let mut any_dirty = false;
        for state in snap.destinations.values_mut() {
            if state.status != SyncStatus::Disabled
                || state.pending_conflicts.is_some()
                || state.last_error.is_some()
                || state.last_sync_ms.is_some()
                || state.consecutive_failures > 0
            {
                any_dirty = true;
            }
            state.generation = self.alloc_generation();
            state.status = SyncStatus::Disabled;
            state.pending_conflicts = None;
            state.last_error = None;
            state.last_sync_ms = None;
            state.consecutive_failures = 0;
        }
        if !any_dirty && snap.status == SyncStatus::Disabled {
            return;
        }
        recompute_snapshot(&mut snap);
        let overall = snap.status.clone();
        drop(snap);
        self.emit_shell_status(overall);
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

        // Seed initial destinations so SettingsWindow / statusbar see them right away.
        for dest in &settings_store.snapshot().cloud_destinations {
            shared.activate_destination(dest);
        }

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

#[derive(Debug, Clone, Default)]
pub(crate) struct SyncAllSummary {
    pub succeeded: usize,
    pub failed: usize,
    pub conflicts: usize,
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
    let current_settings = settings_store.snapshot();
    let Some(current_dest) = current_settings
        .cloud_destinations
        .iter()
        .find(|d| d.id == config.id)
        .cloned()
    else {
        return Err(SyncError::Config("The cloud destination changed".into()));
    };
    if !current_dest.same_location(&config) || !shared.is_current_destination(&config, generation) {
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
        shared.set_status(config.id, generation, SyncStatus::Syncing);
    }
    let sync_scope = current_dest.effective_scope(current_settings.cloud_sync_scope);
    let result: Result<(CloudOperationKind, Option<SyncReport>), SyncError> = async {
        let engine = build_cloud_engine(
            Arc::clone(&vault),
            Arc::clone(&settings_store),
            &current_dest,
            sync_scope,
        )?;
        Ok(match operation {
            CloudOperation::Test => {
                engine.test_connection().await?;
                (CloudOperationKind::Test, None)
            }
            CloudOperation::Sync => {
                let report = if current_dest.mode == CloudSyncMode::MirrorPush {
                    engine.push_to_remote().await?
                } else {
                    engine.sync_once().await?
                };
                (CloudOperationKind::Sync, Some(report))
            }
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
    let still_exists = settings_store
        .snapshot()
        .cloud_destinations
        .iter()
        .any(|d| d.id == config.id && d.same_location(&config));
    if vault.status() == VaultStatus::Unlocked && still_exists {
        match &result {
            Ok((_, report)) if is_sync => {
                shared.record_sync_report(config.id, generation, report.clone())
            }
            Err(error) if !is_test => {
                shared.record_sync_error(config.id, generation, error.to_string())
            }
            _ => {}
        }
    } else if vault.status() != VaultStatus::Unlocked {
        shared.clear_for_locked_vault();
    }
    shared.notify_wake();
    result
}

/// Synchronize all enabled destinations sequentially (failures are isolated per destination).
pub(crate) async fn run_sync_all_enabled(
    shared: Arc<CloudSyncShared>,
    settings_store: Arc<SettingsStore>,
    vault: Arc<VaultService>,
) -> SyncAllSummary {
    let destinations: Vec<CloudDestination> = settings_store
        .snapshot()
        .cloud_destinations
        .iter()
        .filter(|d| d.enabled)
        .cloned()
        .collect();
    let mut summary = SyncAllSummary::default();
    for dest in destinations {
        if vault.status() != VaultStatus::Unlocked {
            shared.clear_for_locked_vault();
            break;
        }
        let generation = shared.activate_destination(&dest);
        match run_cloud_operation(
            Arc::clone(&shared),
            Arc::clone(&settings_store),
            Arc::clone(&vault),
            dest,
            generation,
            CloudOperation::Sync,
        )
        .await
        {
            Ok((_, Some(report))) if !report.conflicts.is_empty() => summary.conflicts += 1,
            Ok(_) => summary.succeeded += 1,
            Err(_) => summary.failed += 1,
        }
    }
    summary
}

struct DestinationSchedule {
    last_attempt: Option<Instant>,
    last_download_at: Option<Instant>,
    last_config: CloudDestination,
    last_effective_scope: CloudSyncScope,
    was_auto_enabled: bool,
    dirty_since: Option<Instant>,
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
        let mut schedules: HashMap<Uuid, DestinationSchedule> = HashMap::new();
        let mut last_host_order = settings_store.snapshot().host_manual_order.clone();

        const DEBOUNCE: Duration = Duration::from_secs(3);
        const SELF_DOWNLOAD_GRACE: Duration = Duration::from_secs(2);

        loop {
            if cancel.is_cancelled() {
                break;
            }

            let settings = settings_store.snapshot();
            let destinations = settings.cloud_destinations.clone();
            let default_scope = settings.cloud_sync_scope;
            let host_order_changed = settings.host_manual_order != last_host_order;
            if host_order_changed {
                last_host_order = settings.host_manual_order.clone();
            }
            let keep_ids: std::collections::HashSet<Uuid> =
                destinations.iter().map(|d| d.id).collect();
            schedules.retain(|id, _| keep_ids.contains(id));
            shared.prune_destinations(&destinations);

            let vault_unlocked = vault.status() == VaultStatus::Unlocked;
            let mut ran_download_from: Option<Uuid> = None;

            for config in &destinations {
                let generation = shared.activate_destination(config);
                let effective_scope = config.effective_scope(default_scope);
                let entry = schedules
                    .entry(config.id)
                    .or_insert_with(|| DestinationSchedule {
                        last_attempt: None,
                        last_download_at: None,
                        last_config: config.clone(),
                        last_effective_scope: effective_scope,
                        was_auto_enabled: false,
                        dirty_since: None,
                    });

                let config_changed = !entry.last_config.same_location(config)
                    || entry.last_config.mode != config.mode
                    || entry.last_config.auto_sync != config.auto_sync
                    || entry.last_effective_scope != effective_scope;
                if config_changed {
                    entry.last_config = config.clone();
                    entry.last_effective_scope = effective_scope;
                    entry.last_attempt = None;
                }

                if !config.enabled || !config.auto_sync.enabled {
                    entry.was_auto_enabled = false;
                    entry.dirty_since = None;
                    continue;
                }

                let just_enabled = !entry.was_auto_enabled;
                entry.was_auto_enabled = true;

                if host_order_changed {
                    let recently_downloaded = entry
                        .last_download_at
                        .is_some_and(|t| t.elapsed() < SELF_DOWNLOAD_GRACE);
                    if !recently_downloaded && entry.dirty_since.is_none() {
                        entry.dirty_since = Some(Instant::now());
                    }
                }

                let failures = shared
                    .snapshot()
                    .for_destination(config.id)
                    .map(|s| s.consecutive_failures)
                    .unwrap_or(0);
                let backoff = failure_backoff(failures);
                let interval = Duration::from_secs(config.auto_sync.interval_secs.clamp(60, 86_400));
                let has_unresolved_conflicts = config.mode == CloudSyncMode::Bidirectional
                    && shared
                        .snapshot()
                        .for_destination(config.id)
                        .is_some_and(|s| s.pending_conflicts.is_some());

                let backoff_elapsed = entry
                    .last_attempt
                    .map(|t| t.elapsed() >= backoff)
                    .unwrap_or(true);
                let interval_due = entry
                    .last_attempt
                    .map(|t| t.elapsed() >= interval.max(backoff))
                    .unwrap_or(true);
                let dirty_due =
                    backoff_elapsed && entry.dirty_since.is_some_and(|t| t.elapsed() >= DEBOUNCE);

                if !vault_unlocked
                    || has_unresolved_conflicts
                    || !(just_enabled || interval_due || dirty_due)
                {
                    continue;
                }

                let Ok(_guard) = shared.sync_lock.try_lock() else {
                    break;
                };

                let current = settings_store.snapshot();
                let Some(current_config) = current
                    .cloud_destinations
                    .iter()
                    .find(|d| d.id == config.id)
                    .cloned()
                else {
                    continue;
                };
                if !current_config.enabled
                    || !current_config.auto_sync.enabled
                    || !current_config.same_location(config)
                    || vault.status() != VaultStatus::Unlocked
                    || !shared.is_current_destination(&current_config, generation)
                    || (current_config.mode == CloudSyncMode::Bidirectional
                        && shared
                            .snapshot()
                            .for_destination(config.id)
                            .is_some_and(|s| s.pending_conflicts.is_some()))
                {
                    continue;
                }

                entry.dirty_since = None;
                entry.last_attempt = Some(Instant::now());
                let scope = current_config.effective_scope(current.cloud_sync_scope);
                let result = match build_cloud_engine(
                    Arc::clone(&vault),
                    Arc::clone(&settings_store),
                    &current_config,
                    scope,
                ) {
                    Ok(engine) => {
                        shared.set_status(current_config.id, generation, SyncStatus::Syncing);
                        if current_config.mode == CloudSyncMode::MirrorPush {
                            engine.push_to_remote().await
                        } else {
                            engine.sync_once().await
                        }
                    }
                    Err(error) => Err(error),
                };

                if vault.status() == VaultStatus::Unlocked
                    && settings_store
                        .snapshot()
                        .cloud_destinations
                        .iter()
                        .any(|d| d.id == current_config.id && d.same_location(&current_config))
                {
                    match result {
                        Ok(report) => {
                            if report.downloaded {
                                entry.last_download_at = Some(Instant::now());
                                ran_download_from = Some(current_config.id);
                            }
                            shared.record_sync_report(current_config.id, generation, Some(report));
                        }
                        Err(error) => {
                            shared.record_sync_error(
                                current_config.id,
                                generation,
                                error.to_string(),
                            );
                        }
                    }
                } else if vault.status() != VaultStatus::Unlocked {
                    shared.clear_for_locked_vault();
                    break;
                }
            }

            // If one destination pulled new records into the local Vault, mark other enabled
            // auto-sync destinations dirty so they cascade cleanly.
            if let Some(source_id) = ran_download_from {
                for (id, sched) in &mut schedules {
                    if *id != source_id && sched.was_auto_enabled && sched.dirty_since.is_none() {
                        sched.dirty_since = Some(Instant::now());
                    }
                }
            }

            let sleep_for = {
                let settings = settings_store.snapshot();
                let live = shared.snapshot();
                let unlocked = vault.status() == VaultStatus::Unlocked;
                let mut soonest: Option<Duration> = None;
                if unlocked {
                    for dest in &settings.cloud_destinations {
                        if !dest.enabled || !dest.auto_sync.enabled {
                            continue;
                        }
                        let state = live.for_destination(dest.id);
                        if dest.mode == CloudSyncMode::Bidirectional
                            && state.is_some_and(|s| s.pending_conflicts.is_some())
                        {
                            continue;
                        }
                        let backoff = failure_backoff(
                            state.map(|s| s.consecutive_failures).unwrap_or(0),
                        );
                        let interval =
                            Duration::from_secs(dest.auto_sync.interval_secs.clamp(60, 86_400));
                        let sched = schedules.get(&dest.id);
                        let next_interval = sched
                            .and_then(|s| s.last_attempt)
                            .map(|t| interval.max(backoff).saturating_sub(t.elapsed()))
                            .unwrap_or(Duration::from_secs(1));
                        let next_dirty = sched
                            .and_then(|s| s.dirty_since)
                            .map(|d| {
                                let base = DEBOUNCE.saturating_sub(d.elapsed());
                                let bo = sched
                                    .and_then(|s| s.last_attempt)
                                    .map(|t| backoff.saturating_sub(t.elapsed()))
                                    .unwrap_or(Duration::ZERO);
                                base.max(bo)
                            })
                            .unwrap_or(next_interval);
                        let candidate = next_interval.min(next_dirty);
                        soonest = Some(match soonest {
                            Some(cur) => cur.min(candidate),
                            None => candidate,
                        });
                    }
                }
                soonest
                    .map(|d| d.max(Duration::from_millis(250)))
                    .unwrap_or(Duration::from_secs(30))
            };

            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(sleep_for) => {}
                _ = shared.wake.notified() => {}
                ev = settings_rx.recv() => {
                    match ev {
                        Ok(SettingsEvent::Updated(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            for sched in schedules.values_mut() {
                                sched.last_attempt = None;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                ev = vault_rx.recv() => {
                    match ev {
                        Ok(VaultEvent::Unlocked) => {
                            for sched in schedules.values_mut() {
                                sched.last_attempt = None;
                            }
                        }
                        Ok(VaultEvent::RecordsChanged) => {
                            let now = Instant::now();
                            for sched in schedules.values_mut() {
                                if !sched.was_auto_enabled {
                                    continue;
                                }
                                let recently_downloaded = sched
                                    .last_download_at
                                    .is_some_and(|t| t.elapsed() < SELF_DOWNLOAD_GRACE);
                                if !recently_downloaded && sched.dirty_since.is_none() {
                                    sched.dirty_since = Some(now);
                                }
                            }
                        }
                        Ok(VaultEvent::Locked | VaultEvent::PasswordChanged) => {
                            shared.clear_for_locked_vault();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            for sched in schedules.values_mut() {
                                sched.last_attempt = None;
                            }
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
        shared.record_sync_report(destination.id, old_generation, Some(conflict_report()));
        assert!(
            shared
                .snapshot()
                .for_destination(destination.id)
                .unwrap()
                .pending_conflicts
                .is_some()
        );
        destination.filename = "another.pipit".into();
        let generation = shared.activate_destination(&destination);
        assert!(
            shared
                .snapshot()
                .for_destination(destination.id)
                .unwrap()
                .pending_conflicts
                .is_none()
        );
        shared.record_sync_report(destination.id, old_generation, Some(conflict_report()));
        assert!(
            shared
                .snapshot()
                .for_destination(destination.id)
                .unwrap()
                .pending_conflicts
                .is_none()
        );
        shared.record_sync_report(destination.id, generation, Some(conflict_report()));
        shared.clear_for_locked_vault();
        shared.record_sync_report(destination.id, generation, Some(conflict_report()));
        shared.record_sync_error(destination.id, generation, "late error".into());
        let snapshot = shared.snapshot();
        let state = snapshot.for_destination(destination.id).unwrap();
        assert!(state.pending_conflicts.is_none());
        assert!(state.last_error.is_none());
        assert_eq!(snapshot.status, SyncStatus::Disabled);
    }

    #[test]
    fn multiple_destinations_isolate_states_and_aggregate_status_priority() {
        let shared = CloudSyncShared::new(None);
        let mut a = CloudDestination::for_provider(CloudProvider::WebDav);
        a.name = "Primary".into();
        a.endpoint = "https://dav.example.com/a".into();
        let mut b = CloudDestination::for_provider(CloudProvider::S3);
        b.name = "Backup".into();
        b.endpoint = "https://s3.example.com".into();
        b.bucket = "bucket".into();

        let gen_a = shared.activate_destination(&a);
        let gen_b = shared.activate_destination(&b);

        shared.record_sync_report(a.id, gen_a, None);
        // Only A is synced, B has not synced yet -> overall not fully Synced yet.
        assert_eq!(shared.snapshot().synced_count, 1);
        assert_eq!(shared.snapshot().enabled_count, 2);

        shared.record_sync_report(b.id, gen_b, None);
        assert_eq!(shared.snapshot().status, SyncStatus::Synced);

        // B errors, A stays synced.
        shared.record_sync_error(b.id, gen_b, "timeout".into());
        assert!(matches!(shared.snapshot().status, SyncStatus::Offline(_)));
        assert_eq!(
            shared.snapshot().for_destination(a.id).unwrap().status,
            SyncStatus::Synced
        );
        assert_eq!(
            shared
                .snapshot()
                .for_destination(b.id)
                .unwrap()
                .consecutive_failures,
            1
        );

        // A conflict overrides B error in aggregate status.
        shared.record_sync_report(a.id, gen_a, Some(conflict_report()));
        assert_eq!(shared.snapshot().status, SyncStatus::Conflict(1));
        assert_eq!(shared.snapshot().first_conflict_destination(), Some(a.id));

        // Disabling A removes its conflict from aggregate status; B error surfaces again.
        a.enabled = false;
        shared.activate_destination(&a);
        assert!(matches!(shared.snapshot().status, SyncStatus::Offline(_)));
        assert_eq!(shared.snapshot().enabled_count, 1);

        // Removing B leaves zero enabled destinations -> Disabled.
        shared.remove_destination(b.id);
        assert_eq!(shared.snapshot().status, SyncStatus::Disabled);
        assert_eq!(shared.snapshot().enabled_count, 0);
    }

    #[test]
    fn failure_backoff_steps_up_and_caps() {
        assert_eq!(failure_backoff(0), Duration::ZERO);
        assert_eq!(failure_backoff(1), Duration::from_secs(60));
        assert_eq!(failure_backoff(2), Duration::from_secs(120));
        assert_eq!(failure_backoff(3), Duration::from_secs(300));
        assert_eq!(failure_backoff(8), Duration::from_secs(900));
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
            .update(|s| s.cloud_destinations.push(destination.clone()))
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
            destination.clone(),
            generation,
            CloudOperation::Sync,
        )
        .await;
        assert!(result.is_err());
        let snapshot = shared.snapshot();
        assert!(matches!(snapshot.status, SyncStatus::Offline(_)));
        assert!(
            snapshot
                .for_destination(destination.id)
                .unwrap()
                .last_error
                .as_ref()
                .unwrap()
                .contains("passphrase")
        );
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
            destination.clone(),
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
        assert!(
            shared
                .snapshot()
                .for_destination(destination.id)
                .unwrap()
                .last_error
                .is_none()
        );
    }

    #[tokio::test]
    async fn automatic_sync_publishes_initialization_failure() {
        let (_directory, settings, vault, destination) = unconfigured_vault();
        settings
            .update(|s| s.cloud_destinations[0].auto_sync.enabled = true)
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
        assert!(
            shared
                .snapshot()
                .for_destination(destination.id)
                .unwrap()
                .last_error
                .as_ref()
                .unwrap()
                .contains("passphrase")
        );
    }
}
