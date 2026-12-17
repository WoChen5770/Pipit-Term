//! A bounded worker for a local-only encrypted sidecar, separate from the sync Vault.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak, mpsc};

use parking_lot::Mutex;
use pipit_core::command_history::{
    CommandEvent, CommandHistoryData, HistoryRetention, HistoryScope, HistorySnapshot,
    HistoryTombstone, RecordingAnchor, SubmissionId, command_digest,
};
use pipit_core::{SecretText, VaultStatus};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{VaultCrypto, VaultError, VaultResult, VaultService};

const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const KEY_AAD: &str = "local-command-history-key-v1";
const CONTENT_AAD: &str = "local-command-history-content-v1";

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    vault_id: Uuid,
    wrapped_key: Vec<u8>,
    ciphertext: Vec<u8>,
}

#[derive(Clone)]
pub enum HistoryDelete {
    Command {
        scope: HistoryScope,
        command: SecretText,
    },
    Attempt(Uuid),
    Session(Uuid),
    Host(Uuid),
    All,
}

impl HistoryDelete {
    fn matches(&self, event: &CommandEvent) -> bool {
        match self {
            Self::Command { scope, command } => &event.scope == scope && &event.command == command,
            Self::Attempt(id) => event.id.attempt_id == *id,
            Self::Session(id) => event.id.attempt_id == *id,
            Self::Host(id) => event.scope.host_id == *id,
            Self::All => true,
        }
    }
}

#[derive(Debug, Default)]
pub struct HistoryDeleteResult {
    pub removed_events: usize,
    pub affected_attempts: Vec<Uuid>,
}

enum Operation {
    Refresh,
    Append(CommandEvent),
    Finish(SubmissionId, Option<i32>),
    Snippet(Uuid, Uuid, u64),
    RemoveAnchors(Vec<Uuid>),
    Delete(
        HistoryDelete,
        u64,
        oneshot::Sender<VaultResult<HistoryDeleteResult>>,
    ),
}

struct Job {
    epoch: u64,
    vault_epoch: u64,
    operation: Operation,
}

#[derive(Default)]
struct State {
    vault_id: Option<Uuid>,
    key: Option<Zeroizing<[u8; 32]>>,
    wrapped_key: Vec<u8>,
    data: CommandHistoryData,
}

pub struct LocalHistoryStore {
    directory: PathBuf,
    vault: Weak<VaultService>,
    vault_epoch: Arc<AtomicU64>,
    epoch: Arc<AtomicU64>,
    write_epoch: AtomicU64,
    enabled: AtomicBool,
    paused: AtomicBool,
    policy: Mutex<HistoryRetention>,
    state: Mutex<State>,
    published: Mutex<Option<HistorySnapshot>>,
    last_error: Mutex<Option<String>>,
    sender: mpsc::SyncSender<Job>,
    changed: broadcast::Sender<()>,
}

impl LocalHistoryStore {
    /// Creating the service performs no disk work on the caller's executor.
    pub fn new(directory: PathBuf, vault: &Arc<VaultService>) -> Arc<Self> {
        let (sender, receiver) = mpsc::sync_channel(256);
        let (changed, _) = broadcast::channel(16);
        let service = Arc::new(Self {
            directory,
            vault: Arc::downgrade(vault),
            vault_epoch: vault.read_epoch(),
            epoch: Arc::new(AtomicU64::new(1)),
            write_epoch: AtomicU64::new(1),
            enabled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            policy: Mutex::new(HistoryRetention::default()),
            state: Mutex::new(State::default()),
            published: Mutex::new(None),
            last_error: Mutex::new(None),
            sender,
            changed,
        });
        vault.register_history_store(Arc::downgrade(&service));
        let weak = Arc::downgrade(&service);
        std::thread::Builder::new()
            .name("pipit-local-history".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    let Some(service) = weak.upgrade() else {
                        break;
                    };
                    service.process(job);
                }
            })
            .expect("local history worker");
        service
    }

    pub fn configure(&self, save_commands: bool, policy: HistoryRetention) {
        let policy_changed = {
            let mut current = self.policy.lock();
            let changed = *current != policy;
            *current = policy;
            changed
        };
        if self.enabled.swap(save_commands, Ordering::AcqRel) != save_commands || policy_changed {
            self.invalidate();
        }
        self.paused.store(false, Ordering::Release);
        self.refresh();
    }

    pub fn refresh(&self) {
        let _ = self.enqueue(Operation::Refresh);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn snapshot(&self) -> Option<HistorySnapshot> {
        self.published
            .lock()
            .as_ref()
            .filter(|snapshot| snapshot.is_current())
            .cloned()
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }

    pub fn can_capture(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
            && !self.paused.load(Ordering::Acquire)
            && self.vault_epoch.load(Ordering::Acquire) & 1 == 1
    }

    pub fn append(&self, event: CommandEvent) -> VaultResult<()> {
        if !self.can_capture() {
            return Err(VaultError::Canceled);
        }
        self.enqueue(Operation::Append(event))
    }

    pub fn finish_command(&self, id: SubmissionId, exit_code: Option<i32>) {
        if self.can_capture() {
            let _ = self.enqueue(Operation::Finish(id, exit_code));
        }
    }

    pub fn use_snippet(&self, vault_id: Uuid, snippet_id: Uuid, time_ms: u64) {
        if !self.paused.load(Ordering::Acquire) && self.vault_epoch.load(Ordering::Acquire) & 1 == 1
        {
            let _ = self.enqueue(Operation::Snippet(vault_id, snippet_id, time_ms));
        }
    }

    pub fn remove_recording_anchors(&self, segments: Vec<Uuid>) -> VaultResult<()> {
        self.enqueue(Operation::RemoveAnchors(segments))
    }

    /// Revocation happens before enqueueing, so queued writes/queries cannot resurrect deleted data.
    pub fn delete(
        &self,
        selector: HistoryDelete,
    ) -> VaultResult<oneshot::Receiver<VaultResult<HistoryDeleteResult>>> {
        self.invalidate();
        let (sender, receiver) = oneshot::channel();
        self.enqueue(Operation::Delete(
            selector,
            pipit_core::now_ms().max(0) as u64,
            sender,
        ))?;
        Ok(receiver)
    }

    fn invalidate(&self) {
        self.write_epoch.fetch_add(2, Ordering::AcqRel);
        self.epoch.fetch_add(2, Ordering::AcqRel);
        self.published.lock().take();
        let _ = self.changed.send(());
    }

    /// Invoked synchronously by Vault lock, including idle lock and sleep lock.
    pub(crate) fn revoke(&self) {
        self.invalidate();
        *self.state.lock() = State::default();
    }

    fn enqueue(&self, operation: Operation) -> VaultResult<()> {
        let vault_epoch = self.vault_epoch.load(Ordering::Acquire);
        if vault_epoch & 1 == 0 {
            return Err(VaultError::Locked);
        }
        let job = Job {
            epoch: self.write_epoch.load(Ordering::Acquire),
            vault_epoch,
            operation,
        };
        self.sender.try_send(job).map_err(|_| {
            self.paused.store(true, Ordering::Release);
            let message = "Local history capture paused: background queue is full";
            *self.last_error.lock() = Some(message.into());
            let _ = self.changed.send(());
            VaultError::Storage(message.into())
        })
    }

    fn current(&self, job: &Job) -> bool {
        let vault_ok =
            self.vault_epoch.load(Ordering::Acquire) == job.vault_epoch && job.vault_epoch & 1 == 1;
        if matches!(job.operation, Operation::Delete(..)) {
            vault_ok
        } else {
            vault_ok && self.write_epoch.load(Ordering::Acquire) == job.epoch
        }
    }

    fn process(&self, job: Job) {
        if !self.current(&job) {
            if let Operation::Delete(_, _, sender) = job.operation {
                let _ = sender.send(Err(VaultError::Canceled));
            }
            return;
        }
        let result = self.apply(&job);
        if let Err(error) = &result {
            if !matches!(error, VaultError::Locked | VaultError::Canceled) {
                self.paused.store(true, Ordering::Release);
                *self.last_error.lock() = Some(error.to_string());
            }
        } else {
            *self.last_error.lock() = None;
        }
        if let Operation::Delete(_, _, sender) = job.operation {
            let _ = sender.send(result);
        }
        let _ = self.changed.send(());
    }

    fn apply(&self, job: &Job) -> VaultResult<HistoryDeleteResult> {
        let vault = self.vault.upgrade().ok_or(VaultError::Locked)?;
        if vault.status() != VaultStatus::Unlocked {
            return Err(VaultError::Locked);
        }
        let vault_id = vault.local_history_vault_id()?;
        let mut state = self.state.lock();
        if !self.current(job) {
            return Err(VaultError::Canceled);
        }
        let needs_key =
            self.enabled.load(Ordering::Acquire) || matches!(job.operation, Operation::Snippet(..));
        if state.vault_id != Some(vault_id) || state.key.is_none() && needs_key {
            *state = self.load(&vault, vault_id, needs_key)?;
        }
        let previous = state.data.clone();
        let mut deleted = HistoryDeleteResult::default();
        let mut modified = false;
        match &job.operation {
            Operation::Refresh => {}
            Operation::Append(event) if self.can_capture() && event.scope.vault_id == vault_id => {
                modified = state.data.append(event.clone());
            }
            Operation::Finish(id, code) => {
                if let Some(event) = state.data.events.iter_mut().find(|event| event.id == *id) {
                    modified = event.exit_code != *code;
                    event.exit_code = *code;
                }
            }
            Operation::Snippet(id, snippet, time)
                if !self.paused.load(Ordering::Acquire) && *id == vault_id =>
            {
                state.data.use_snippet(*id, *snippet, *time);
                modified = true;
            }
            Operation::RemoveAnchors(segments) => {
                for event in &mut state.data.events {
                    if event
                        .recording
                        .is_some_and(|RecordingAnchor { segment_id, .. }| {
                            segments.contains(&segment_id)
                        })
                    {
                        event.recording = None;
                        modified = true;
                    }
                }
            }
            Operation::Delete(selector, until_ms, _) => {
                for event in state
                    .data
                    .events
                    .iter()
                    .filter(|event| selector.matches(event))
                {
                    deleted.removed_events += 1;
                    if !deleted.affected_attempts.contains(&event.id.attempt_id) {
                        deleted.affected_attempts.push(event.id.attempt_id);
                    }
                }
                state.data.events.retain(|event| !selector.matches(event));
                if matches!(selector, HistoryDelete::All) {
                    state.data.snippet_usage.clear();
                }
                let tombstone = match selector {
                    HistoryDelete::Command { scope, command } => HistoryTombstone::Command {
                        scope: scope.clone(),
                        digest: command_digest(command.expose()),
                        until_ms: *until_ms,
                    },
                    HistoryDelete::Attempt(id) => HistoryTombstone::Attempt(*id),
                    HistoryDelete::Session(id) => HistoryTombstone::Session(*id),
                    HistoryDelete::Host(id) => HistoryTombstone::Host {
                        host_id: *id,
                        until_ms: *until_ms,
                    },
                    HistoryDelete::All => HistoryTombstone::All {
                        until_ms: *until_ms,
                    },
                };
                if matches!(selector, HistoryDelete::All) {
                    state.data.tombstones.clear();
                }
                if state.data.tombstones.len() >= 50_000 {
                    return Err(VaultError::Storage(
                        "Local history cleanup index capacity reached".into(),
                    ));
                }
                state.data.tombstones.push(tombstone);
                modified = state.key.is_some();
            }
            _ => {}
        }
        modified |= state
            .data
            .retain(pipit_core::now_ms().max(0) as u64, *self.policy.lock());
        if modified {
            if let Err(error) = self.save(&state, job) {
                state.data = previous;
                return Err(error);
            }
            self.epoch.fetch_add(2, Ordering::AcqRel);
        }
        // A lock or Vault mutation invalidates the result, even if it happened during file I/O.
        if self.vault_epoch.load(Ordering::Acquire) != job.vault_epoch {
            return Err(VaultError::Canceled);
        }
        *self.published.lock() = Some(HistorySnapshot::new(
            state.data.clone(),
            self.epoch.clone(),
            self.vault_epoch.clone(),
        ));
        Ok(deleted)
    }

    fn load(&self, vault: &VaultService, vault_id: Uuid, create_key: bool) -> VaultResult<State> {
        let path = self.directory.join(format!("{vault_id}.history"));
        if path.exists() {
            if fs::metadata(&path).map_err(storage)?.len() > MAX_FILE_BYTES as u64 {
                return Err(VaultError::Storage(
                    "Local history exceeds its supported size".into(),
                ));
            }
            let envelope: Envelope = serde_json::from_slice(&fs::read(&path).map_err(storage)?)
                .map_err(serialization)?;
            if envelope.version != 1 || envelope.vault_id != vault_id {
                return Err(VaultError::Storage(
                    "Unsupported local history format or identity".into(),
                ));
            }
            let decoded = vault.unwrap_history_key(KEY_AAD, &envelope.wrapped_key)?;
            let key: [u8; 32] = decoded
                .as_slice()
                .try_into()
                .map_err(|_| VaultError::Crypto("Invalid history key".into()))?;
            let key = Zeroizing::new(key);
            let plaintext =
                VaultCrypto::decrypt_local_secret(&key, CONTENT_AAD, &envelope.ciphertext)?;
            let data = serde_json::from_slice(&plaintext).map_err(serialization)?;
            Ok(State {
                vault_id: Some(vault_id),
                key: Some(key),
                wrapped_key: envelope.wrapped_key,
                data,
            })
        } else if create_key {
            let key = VaultCrypto::generate_dek();
            let wrapped_key = vault.wrap_history_key(KEY_AAD, key.as_ref())?;
            Ok(State {
                vault_id: Some(vault_id),
                key: Some(key),
                wrapped_key,
                data: CommandHistoryData::default(),
            })
        } else {
            Ok(State {
                vault_id: Some(vault_id),
                ..State::default()
            })
        }
    }

    fn save(&self, state: &State, job: &Job) -> VaultResult<()> {
        let key = state.key.as_ref().ok_or(VaultError::Locked)?;
        let vault_id = state.vault_id.ok_or(VaultError::Locked)?;
        let plaintext = Zeroizing::new(serde_json::to_vec(&state.data).map_err(serialization)?);
        let envelope = Envelope {
            version: 1,
            vault_id,
            wrapped_key: state.wrapped_key.clone(),
            ciphertext: VaultCrypto::encrypt_local_secret(key, CONTENT_AAD, &plaintext)?,
        };
        let bytes = serde_json::to_vec(&envelope).map_err(serialization)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(VaultError::Storage(
                "Local history capacity reached; clear older commands".into(),
            ));
        }
        fs::create_dir_all(&self.directory).map_err(storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))
                .map_err(storage)?;
        }
        let path = self.directory.join(format!("{vault_id}.history"));
        let temporary = self.directory.join(format!("{}.part", Uuid::new_v4()));
        let result = (|| {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary).map_err(storage)?;
            file.write_all(&bytes).map_err(storage)?;
            file.sync_all().map_err(storage)?;
            if !self.current(job) {
                return Err(VaultError::Canceled);
            }
            fs::rename(&temporary, &path).map_err(storage)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }
}

fn storage(error: std::io::Error) -> VaultError {
    VaultError::Storage(error.to_string())
}
fn serialization(error: serde_json::Error) -> VaultError {
    VaultError::Serialization(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KdfParams, VaultStore};
    use std::time::{Duration, Instant};

    fn wait(
        store: &LocalHistoryStore,
        predicate: impl Fn(&HistorySnapshot) -> bool,
    ) -> HistorySnapshot {
        let start = Instant::now();
        loop {
            if let Some(snapshot) = store.snapshot()
                && predicate(&snapshot)
            {
                return snapshot;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "history worker did not complete: {:?}",
                store.last_error()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn fixture(
        directory: &std::path::Path,
    ) -> (Arc<VaultService>, Arc<LocalHistoryStore>, HistoryScope) {
        let vault = Arc::new(
            VaultService::open_with_options(
                VaultStore::open_in_memory().unwrap(),
                KdfParams::fast_for_test(),
                None,
            )
            .unwrap(),
        );
        vault.initialize("fixture").unwrap();
        let store = LocalHistoryStore::new(directory.into(), &vault);
        let scope = HistoryScope::ssh(
            vault.local_history_vault_id().unwrap(),
            Some(Uuid::new_v4()),
            "fixture.invalid",
            22,
            "alice",
        )
        .unwrap();
        (vault, store, scope)
    }
    fn event(scope: &HistoryScope, attempt: Uuid, command: &str, time: u64) -> CommandEvent {
        CommandEvent {
            id: SubmissionId {
                attempt_id: attempt,
                prompt_generation: 1,
                sequence: 1,
            },
            scope: scope.clone(),
            command: SecretText::new(command),
            submitted_ms: time,
            exit_code: None,
            recording: None,
            session_summary: None,
        }
    }
    #[tokio::test]
    async fn selectors_recompute_counts_and_reject_delayed_deleted_events() {
        let directory = tempfile::tempdir().unwrap();
        let (_vault, store, scope) = fixture(directory.path());
        store.configure(
            true,
            HistoryRetention {
                max_events_per_scope: 10,
                max_age_days: 0,
            },
        );
        let now = pipit_core::now_ms().max(0) as u64;
        let mut other = scope.clone();
        other.host_id = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let records = vec![
            event(&scope, attempt, "echo repeated", now - 4),
            event(&scope, Uuid::new_v4(), "echo repeated", now - 3),
            event(&scope, Uuid::new_v4(), "echo retained", now - 2),
            event(&other, Uuid::new_v4(), "echo other host", now - 1),
        ];
        for record in &records {
            store.append(record.clone()).unwrap();
        }
        let old = wait(&store, |snapshot| snapshot.events().len() == 4);
        let deleted = store
            .delete(HistoryDelete::Command {
                scope: scope.clone(),
                command: SecretText::new("echo repeated"),
            })
            .unwrap();
        assert!(old.events().is_empty());
        assert_eq!(deleted.await.unwrap().unwrap().removed_events, 2);
        for record in records.iter().take(2) {
            store.append(record.clone()).unwrap();
        }
        wait(&store, |snapshot| snapshot.events().len() == 2);
        assert_eq!(
            store
                .delete(HistoryDelete::Host(scope.host_id))
                .unwrap()
                .await
                .unwrap()
                .unwrap()
                .removed_events,
            1
        );
        let remaining = wait(&store, |snapshot| snapshot.events().len() == 1);
        assert_eq!(remaining.events()[0].scope, other);
        store.append(records[2].clone()).unwrap();
        wait(&store, |snapshot| snapshot.events().len() == 1);
        let removed = store
            .delete(HistoryDelete::Session(records[3].id.attempt_id))
            .unwrap()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(removed.removed_events, 1);
        let snapshot = wait(&store, |snapshot| snapshot.events().is_empty());
        assert!(snapshot.session_removed(records[3].id.attempt_id));
        store.append(records[3].clone()).unwrap();
        wait(&store, |snapshot| snapshot.events().is_empty());
        assert_eq!(
            store
                .delete(HistoryDelete::All)
                .unwrap()
                .await
                .unwrap()
                .unwrap()
                .removed_events,
            0
        );
        store.revoke();
        store.refresh();
        wait(&store, |snapshot| snapshot.events().is_empty());
    }
    #[tokio::test]
    async fn snippet_usage_is_encrypted_and_independent_of_command_capture() {
        let directory = tempfile::tempdir().unwrap();
        let (vault, store, scope) = fixture(directory.path());
        store.configure(false, HistoryRetention::default());
        assert!(
            store
                .append(event(
                    &scope,
                    Uuid::new_v4(),
                    "echo not authorized",
                    pipit_core::now_ms() as u64
                ))
                .is_err()
        );
        let snippet = Uuid::new_v4();
        store.use_snippet(scope.vault_id, snippet, 1);
        store.use_snippet(scope.vault_id, snippet, 2);
        let first = wait(&store, |snapshot| {
            snapshot
                .snippet_usage()
                .first()
                .is_some_and(|usage| usage.count == 2)
        });
        assert!(first.events().is_empty());
        let bytes = fs::read(directory.path().join(format!("{}.history", scope.vault_id))).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(&snippet.to_string()));
        vault.lock_for_inactivity();
        assert!(first.snippet_usage().is_empty());
        store.use_snippet(scope.vault_id, snippet, 3);
        vault.unlock_with_password("fixture").unwrap();
        store.refresh();
        let restored = wait(&store, |snapshot| {
            snapshot
                .snippet_usage()
                .first()
                .is_some_and(|usage| usage.count == 2)
        });
        assert!(restored.events().is_empty());
    }

    #[tokio::test]
    async fn encrypted_restart_cleanup_and_lock_revoke_old_results() {
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(
            VaultService::open_with_options(
                VaultStore::open_in_memory().unwrap(),
                KdfParams::fast_for_test(),
                None,
            )
            .unwrap(),
        );
        vault.initialize("master").unwrap();
        let store = LocalHistoryStore::new(directory.path().into(), &vault);
        store.configure(true, HistoryRetention::default());
        let vault_id = vault.local_history_vault_id().unwrap();
        let scope = HistoryScope::ssh(
            vault_id,
            Some(Uuid::new_v4()),
            "private.example",
            22,
            "alice",
        )
        .unwrap();
        let event = CommandEvent {
            id: SubmissionId {
                attempt_id: Uuid::new_v4(),
                prompt_generation: 1,
                sequence: 1,
            },
            scope,
            command: SecretText::new("echo local-history-example"),
            submitted_ms: pipit_core::now_ms() as u64,
            exit_code: None,
            recording: None,
            session_summary: None,
        };
        store.append(event.clone()).unwrap();
        let first = wait(&store, |snapshot| snapshot.events().len() == 1);
        let file = fs::read(directory.path().join(format!("{vault_id}.history"))).unwrap();
        assert!(!String::from_utf8_lossy(&file).contains("local-history-example"));
        assert!(!String::from_utf8_lossy(&file).contains("private.example"));
        assert!(
            serde_json::to_string(&vault.export_sync_snapshot().unwrap())
                .unwrap()
                .find("local-history-example")
                .is_none()
        );
        vault.lock_for_inactivity();
        assert!(first.events().is_empty());
        assert!(store.snapshot().is_none());
        assert!(store.state.lock().key.is_none());
        assert!(store.append(event.clone()).is_err());
        vault.unlock_with_password("master").unwrap();
        store.refresh();
        let restored = wait(&store, |snapshot| snapshot.events().len() == 1);
        let result = store
            .delete(HistoryDelete::Attempt(event.id.attempt_id))
            .unwrap();
        assert!(restored.events().is_empty());
        assert_eq!(result.await.unwrap().unwrap().removed_events, 1);
        store.append(event.clone()).unwrap();
        wait(&store, |snapshot| snapshot.events().is_empty());
        store.revoke();
        store.refresh();
        wait(&store, |snapshot| snapshot.events().is_empty());
    }
}
