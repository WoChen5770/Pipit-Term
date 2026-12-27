use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::Mutex;
use pipit_core::{DirectoryArchiveMode, SessionDestination, SessionId};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::sftp::{DownloadControl, ResumeControl, archive};
use crate::{
    ConflictPolicy, SftpService, SshConnectionHandle, TransferCheckpoint, TransferCopy,
    TransferError, TransferMode, TransferOutcome,
};

const RECORD_VERSION: u32 = 1;
const MAX_CLEARABLE_HISTORY_JOBS: usize = 500;
#[cfg(not(test))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(test)]
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);

struct LimiterState {
    active: usize,
    limit: usize,
}

/// Runtime-adjustable concurrency limiter.
/// Raising the limit immediately wakes queued tasks; lowering it lets in-flight tasks finish
/// naturally and caps subsequent dispatches until `active < limit`.
pub(crate) struct DynamicConcurrencyLimiter {
    state: Mutex<LimiterState>,
    notify: Notify,
}

impl DynamicConcurrencyLimiter {
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(LimiterState {
                active: 0,
                limit: limit.max(1),
            }),
            notify: Notify::new(),
        }
    }

    pub fn limit(&self) -> usize {
        self.state.lock().limit
    }

    #[cfg(test)]
    pub fn active(&self) -> usize {
        self.state.lock().active
    }

    pub fn set_limit(&self, new_limit: usize) {
        let clamped = new_limit.max(1);
        let grew = {
            let mut state = self.state.lock();
            let old = state.limit;
            state.limit = clamped;
            clamped > old
        };
        if grew {
            self.notify.notify_waiters();
        }
    }

    pub async fn acquire(
        self: &Arc<Self>,
        cancel: &CancellationToken,
    ) -> Option<DynamicPermit> {
        loop {
            let notified = {
                let mut state = self.state.lock();
                if state.active < state.limit {
                    state.active += 1;
                    return Some(DynamicPermit {
                        limiter: Arc::clone(self),
                    });
                }
                self.notify.notified()
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                _ = notified => {}
            }
        }
    }
}

pub(crate) struct DynamicPermit {
    limiter: Arc<DynamicConcurrencyLimiter>,
}

impl Drop for DynamicPermit {
    fn drop(&mut self) {
        {
            let mut state = self.limiter.state.lock();
            state.active = state.active.saturating_sub(1);
        }
        self.limiter.notify.notify_waiters();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferTarget {
    pub session: SessionId,
    pub title: String,
    pub destination: SessionDestination,
}

impl TransferTarget {
    pub fn matches(&self, session: SessionId, destination: &SessionDestination) -> bool {
        &self.destination == destination
            && (self.session == session || self.destination.host_profile_id.is_some())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TransferOperation {
    Upload {
        local: PathBuf,
        remote: String,
    },
    UploadDirectory {
        local: PathBuf,
        remote: String,
    },
    DownloadDirectory {
        remote: String,
        local: PathBuf,
    },
    Download {
        remote: String,
        local: PathBuf,
        size: u64,
    },
    Stream {
        label: String,
        upload: bool,
    },
    File(RemoteFileOperation),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RemoteFileOperation {
    CreateFile(String),
    Mkdir(String),
    Rename { from: String, to: String },
    Permissions { path: String, mode: u32 },
    Delete { path: String, directory: bool },
}

impl RemoteFileOperation {
    fn path(&self) -> &str {
        match self {
            Self::CreateFile(path)
            | Self::Mkdir(path)
            | Self::Permissions { path, .. }
            | Self::Delete { path, .. } => path,
            Self::Rename { to, .. } => to,
        }
    }
}

impl TransferOperation {
    pub fn filename(&self) -> String {
        match self {
            Self::Upload { local, .. } | Self::UploadDirectory { local, .. } => local
                .file_name()
                .unwrap_or(local.as_os_str())
                .to_string_lossy()
                .into_owned(),
            Self::Download { remote, .. } | Self::DownloadDirectory { remote, .. } => {
                remote.rsplit('/').next().unwrap_or(remote).to_owned()
            }
            Self::Stream { label, .. } => label.clone(),
            Self::File(action) => action
                .path()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned(),
        }
    }

    pub fn is_upload(&self) -> bool {
        matches!(
            self,
            Self::Upload { .. } | Self::UploadDirectory { .. } | Self::Stream { upload: true, .. }
        )
    }

    pub fn is_stream(&self) -> bool {
        matches!(self, Self::Stream { .. })
    }

    pub fn is_file_operation(&self) -> bool {
        matches!(self, Self::File(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferState {
    Queued,
    Running,
    Conflict,
    Completed {
        destination: String,
        warning: Option<String>,
    },
    Skipped,
    Paused,
    Cancelled,
    Interrupted,
    Failed(String),
}

impl TransferState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Completed { .. } | Self::Skipped)
    }

    pub fn can_clear(&self) -> bool {
        self.is_complete() || matches!(self, Self::Cancelled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferJob {
    pub id: Uuid,
    pub batch: Uuid,
    pub target: TransferTarget,
    pub operation: TransferOperation,
    pub state: TransferState,
    pub bytes_done: u64,
    pub bytes_total: u64,
    #[serde(skip)]
    pub bytes_per_second: u64,
    #[serde(default)]
    pub mode: TransferMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<TransferCheckpoint>,
}

fn now_unix_ms() -> i64 {
    Utc::now().timestamp_millis()
}

impl TransferJob {
    pub fn can_resume(&self) -> bool {
        self.checkpoint.is_some()
    }

    pub fn checkpoint(&self) -> Option<&TransferCheckpoint> {
        self.checkpoint.as_ref()
    }

    fn local_checkpoint_path(&self) -> Option<(PathBuf, bool)> {
        match (&self.operation, &self.checkpoint) {
            (
                TransferOperation::Download { local, .. },
                Some(TransferCheckpoint::DownloadFile(checkpoint)),
            ) => Some((checkpoint.path(local), false)),
            (
                TransferOperation::DownloadDirectory { .. },
                Some(TransferCheckpoint::DownloadDirectory(checkpoint)),
            ) => Some((PathBuf::from(&checkpoint.staging_path), true)),
            _ => None,
        }
    }

    fn remote_checkpoint_path(&self) -> Option<(String, bool)> {
        match &self.checkpoint {
            Some(TransferCheckpoint::UploadFile(cp)) => Some((cp.remote_part.clone(), false)),
            Some(TransferCheckpoint::UploadDirectory(cp)) => Some((cp.staging_path.clone(), true)),
            _ => None,
        }
    }
}

struct Attempt {
    copy: TransferCopy,
    started: Option<Instant>,
    pause: bool,
    reported_total: Option<Arc<AtomicU64>>,
    reported_mode: Option<Arc<AtomicU8>>,
}

struct Job {
    record: TransferJob,
    attempt: Option<Attempt>,
}

#[derive(Serialize, Deserialize)]
struct History {
    version: u32,
    jobs: Vec<TransferJob>,
}

struct Queue {
    jobs: Vec<Job>,
    batch_policies: HashMap<Uuid, ConflictPolicy>,
    history_error: Option<String>,
    can_write_history: bool,
    paused: bool,
    persist_seq: u64,
}

fn archive_mode_to_u8(mode: DirectoryArchiveMode) -> u8 {
    match mode {
        DirectoryArchiveMode::Auto => 0,
        DirectoryArchiveMode::Always => 1,
        DirectoryArchiveMode::Never => 2,
    }
}

fn archive_mode_from_u8(val: u8) -> DirectoryArchiveMode {
    match val {
        1 => DirectoryArchiveMode::Always,
        2 => DirectoryArchiveMode::Never,
        _ => DirectoryArchiveMode::Auto,
    }
}

/// Workspace-owned queue. Only queued and running workers retain SSH connections.
pub struct TransferManager {
    path: PathBuf,
    runtime: Handle,
    upload_limiter: Arc<DynamicConcurrencyLimiter>,
    download_limiter: Arc<DynamicConcurrencyLimiter>,
    archive_mode: Arc<AtomicU8>,
    queue: Mutex<Queue>,
    persist_lock: Mutex<u64>,
    uploads: broadcast::Sender<(TransferTarget, String)>,
    downloads: broadcast::Sender<PathBuf>,
}

impl TransferManager {
    pub fn open(path: PathBuf, max_concurrency: usize, runtime: Handle) -> Self {
        Self::open_with_options(path, max_concurrency, DirectoryArchiveMode::Auto, runtime)
    }

    pub fn open_with_options(
        path: PathBuf,
        max_concurrent_uploads: usize,
        archive_mode: DirectoryArchiveMode,
        runtime: Handle,
    ) -> Self {
        let (records, history_error) = match read_history(&path) {
            Ok(records) => (records, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let jobs = records
            .into_iter()
            .map(|mut record| {
                if record.state.is_active() {
                    record.state = TransferState::Interrupted;
                }
                Job {
                    record,
                    attempt: None,
                }
            })
            .collect();
        let (uploads, _) = broadcast::channel(32);
        let (downloads, _) = broadcast::channel(32);
        let mut queue = Queue {
            jobs,
            batch_policies: HashMap::new(),
            can_write_history: history_error.is_none(),
            history_error,
            paused: false,
            persist_seq: 0,
        };
        prune_clearable_jobs(&mut queue, MAX_CLEARABLE_HISTORY_JOBS);
        Self {
            path,
            runtime,
            upload_limiter: Arc::new(DynamicConcurrencyLimiter::new(max_concurrent_uploads)),
            download_limiter: Arc::new(DynamicConcurrencyLimiter::new(3)),
            archive_mode: Arc::new(AtomicU8::new(archive_mode_to_u8(archive_mode))),
            uploads,
            downloads,
            persist_lock: Mutex::new(0),
            queue: Mutex::new(queue),
        }
    }

    /// Hot-updates the maximum number of concurrent upload jobs without restarting the app.
    pub fn set_max_concurrent_uploads(&self, limit: usize) {
        self.upload_limiter.set_limit(limit.clamp(1, 8));
    }

    pub fn max_concurrent_uploads(&self) -> usize {
        self.upload_limiter.limit()
    }

    /// Hot-updates the directory archive acceleration mode for subsequent folder transfers.
    pub fn set_directory_archive_mode(&self, mode: DirectoryArchiveMode) {
        self.archive_mode
            .store(archive_mode_to_u8(mode), Ordering::Relaxed);
    }

    pub fn directory_archive_mode(&self) -> DirectoryArchiveMode {
        archive_mode_from_u8(self.archive_mode.load(Ordering::Relaxed))
    }

    pub fn enqueue(
        self: &Arc<Self>,
        target: TransferTarget,
        connection: &SshConnectionHandle,
        operations: impl IntoIterator<Item = TransferOperation>,
    ) {
        let batch = Uuid::new_v4();
        let now_ms = now_unix_ms();
        let mut queue = self.queue.lock();
        let paused = queue.paused;
        for operation in operations {
            let bytes_total = match &operation {
                TransferOperation::Upload { local, .. } => {
                    fs::metadata(local).ok().map(|data| data.len()).unwrap_or(0)
                }
                TransferOperation::Download { size, .. } => *size,
                _ => 0,
            };
            let mut job = Job {
                record: TransferJob {
                    id: Uuid::new_v4(),
                    batch,
                    target: target.clone(),
                    operation,
                    state: TransferState::Paused,
                    bytes_done: 0,
                    bytes_total,
                    bytes_per_second: 0,
                    mode: TransferMode::Standard,
                    created_at_ms: Some(now_ms),
                    updated_at_ms: Some(now_ms),
                    generation: 0,
                    checkpoint: None,
                },
                attempt: None,
            };
            if !paused {
                self.launch(&mut job, connection.clone(), ConflictPolicy::Ask);
            } else if job.record.operation.is_file_operation() {
                job.record.state =
                    TransferState::Failed("resume the queue and repeat the operation".into());
            }
            queue.jobs.push(job);
        }
        let snapshot = self.snapshot_for_persist(&mut queue);
        drop(queue);
        self.write_snapshot(snapshot);
    }

    pub fn track_stream(
        &self,
        target: TransferTarget,
        label: String,
        upload: bool,
        progress: Arc<AtomicU64>,
        total: Arc<AtomicU64>,
        cancel: CancellationToken,
    ) -> Uuid {
        let id = Uuid::new_v4();
        let now_ms = now_unix_ms();
        let mut queue = self.queue.lock();
        queue.jobs.push(Job {
            record: TransferJob {
                id,
                batch: id,
                target,
                operation: TransferOperation::Stream { label, upload },
                state: TransferState::Running,
                bytes_done: 0,
                bytes_total: 0,
                bytes_per_second: 0,
                mode: TransferMode::Standard,
                created_at_ms: Some(now_ms),
                updated_at_ms: Some(now_ms),
                generation: 1,
                checkpoint: None,
            },
            attempt: Some(Attempt {
                copy: TransferCopy::new(progress, cancel, ConflictPolicy::Ask),
                started: Some(Instant::now()),
                pause: false,
                reported_total: Some(total),
                reported_mode: None,
            }),
        });
        let snapshot = self.snapshot_for_persist(&mut queue);
        drop(queue);
        self.write_snapshot(snapshot);
        id
    }

    pub fn finish_stream(&self, id: Uuid, result: Result<(), TransferError>) {
        self.finish(
            id,
            1,
            result.map(|()| TransferOutcome::Committed {
                destination: String::new(),
                cleanup_warning: None,
            }),
        );
    }

    /// The caller supplies a currently authorized connection for the captured destination.
    pub fn restart(
        self: &Arc<Self>,
        id: Uuid,
        target: &TransferTarget,
        connection: SshConnectionHandle,
        policy: Option<ConflictPolicy>,
        batch_policy: bool,
    ) -> bool {
        let mut queue = self.queue.lock();
        let Some(index) = queue.jobs.iter().position(|job| job.record.id == id) else {
            return false;
        };
        let record = &queue.jobs[index].record;
        if queue.paused
            || record.operation.is_stream()
            || record.operation.is_file_operation()
            || record.state.is_active()
            || record.state.is_complete()
            || !record.target.matches(target.session, &target.destination)
            || record.state == TransferState::Conflict && policy.is_none()
        {
            return false;
        }
        let batch = record.batch;
        if let Some(policy) = policy.filter(|_| batch_policy) {
            queue.batch_policies.insert(batch, policy);
        }
        let policy = policy
            .or_else(|| queue.batch_policies.get(&batch).copied())
            .unwrap_or(ConflictPolicy::Ask);
        for job in &mut queue.jobs {
            if job.record.id == id
                || (batch_policy
                    && job.record.batch == batch
                    && job.record.state == TransferState::Conflict
                    && job
                        .record
                        .target
                        .matches(target.session, &target.destination))
            {
                self.launch(job, connection.clone(), policy);
            }
        }
        let snapshot = self.snapshot_for_persist(&mut queue);
        drop(queue);
        self.write_snapshot(snapshot);
        true
    }

    pub fn pause_job(&self, id: Uuid) {
        let mut queue = self.queue.lock();
        if let Some(job) = queue.jobs.iter_mut().find(|job| job.record.id == id)
            && let Some(attempt) = &mut job.attempt
            && !attempt.copy.cancel.is_cancelled()
            && !job.record.operation.is_stream()
            && !job.record.operation.is_file_operation()
        {
            attempt.pause = true;
            if let Some(download) = &attempt.copy.download {
                download.pause.store(true, Ordering::Release);
            }
            if let Some(resume) = &attempt.copy.resume {
                resume.pause.store(true, Ordering::Release);
            }
            attempt.copy.cancel.cancel();
        }
    }

    pub fn skip_conflict(&self, id: Uuid, apply_to_batch: bool) {
        let mut queue = self.queue.lock();
        let Some(selected) = queue
            .jobs
            .iter()
            .find(|job| job.record.id == id && job.record.state == TransferState::Conflict)
        else {
            return;
        };
        let batch = selected.record.batch;
        if apply_to_batch {
            queue.batch_policies.insert(batch, ConflictPolicy::Skip);
        }
        let now_ms = now_unix_ms();
        for job in &mut queue.jobs {
            if job.record.state == TransferState::Conflict
                && (job.record.id == id || apply_to_batch && job.record.batch == batch)
            {
                job.record.state = TransferState::Skipped;
                job.record.updated_at_ms = Some(now_ms);
            }
        }
        let snapshot = self.snapshot_for_persist(&mut queue);
        drop(queue);
        self.write_snapshot(snapshot);
    }

    pub fn cancel(&self, id: Uuid) {
        self.cancel_internal(id, None);
    }

    /// Cancels a transfer job and, when paused/interrupted with a remote staging path and an
    /// active SSH connection is supplied, cleans up the remote `.part` file or directory.
    pub fn cancel_with_connection(
        self: &Arc<Self>,
        id: Uuid,
        connection: Option<SshConnectionHandle>,
    ) {
        self.cancel_internal(id, connection);
    }

    fn cancel_internal(&self, id: Uuid, connection: Option<SshConnectionHandle>) {
        let mut remote_cleanup: Option<(SshConnectionHandle, String, bool)> = None;
        let snapshot = {
            let mut queue = self.queue.lock();
            if let Some(job) = queue.jobs.iter_mut().find(|job| job.record.id == id) {
                if job.record.operation.is_file_operation()
                    && job.record.state == TransferState::Running
                {
                    return;
                }
                if let Some(attempt) = &mut job.attempt {
                    attempt.pause = false;
                    if let Some(download) = &attempt.copy.download {
                        download.pause.store(false, Ordering::Release);
                    }
                    if let Some(resume) = &attempt.copy.resume {
                        resume.pause.store(false, Ordering::Release);
                    }
                    attempt.copy.cancel.cancel();
                } else if !job.record.state.is_complete() {
                    if let Some((path, is_dir)) = job.record.remote_checkpoint_path() {
                        if let Some(conn) = connection {
                            remote_cleanup = Some((conn, path, is_dir));
                        }
                        job.record.checkpoint = None;
                        job.record.state = TransferState::Cancelled;
                    } else {
                        job.record.state = discard_local_checkpoint(&mut job.record)
                            .map_or_else(TransferState::Failed, |_| TransferState::Cancelled);
                    }
                    job.record.updated_at_ms = Some(now_unix_ms());
                }
            }
            self.snapshot_for_persist(&mut queue)
        };
        self.write_snapshot(snapshot);
        if let Some((conn, path, is_dir)) = remote_cleanup {
            self.runtime.spawn(async move {
                cleanup_remote_path(&conn, &path, is_dir).await;
            });
        }
    }

    pub fn set_paused(&self, pause: bool) {
        let mut queue = self.queue.lock();
        queue.paused = pause;
        if pause {
            for job in &mut queue.jobs {
                if let Some(attempt) = &mut job.attempt
                    && !attempt.copy.cancel.is_cancelled()
                    && !(job.record.operation.is_file_operation()
                        && job.record.state == TransferState::Running)
                {
                    attempt.pause = !job.record.operation.is_stream()
                        && !job.record.operation.is_file_operation();
                    if let Some(download) = &attempt.copy.download {
                        download.pause.store(true, Ordering::Release);
                    }
                    if let Some(resume) = &attempt.copy.resume {
                        resume.pause.store(true, Ordering::Release);
                    }
                    attempt.copy.cancel.cancel();
                }
            }
        }
    }

    pub fn clear_completed(&self) {
        self.clear_completed_matching(|_| true);
    }

    pub fn clear_completed_matching(&self, predicate: impl Fn(&TransferTarget) -> bool) {
        let mut queue = self.queue.lock();
        queue
            .jobs
            .retain(|job| !(job.record.state.can_clear() && predicate(&job.record.target)));
        let batches: std::collections::HashSet<_> =
            queue.jobs.iter().map(|job| job.record.batch).collect();
        queue
            .batch_policies
            .retain(|batch, _| batches.contains(batch));
        let snapshot = self.snapshot_for_persist(&mut queue);
        drop(queue);
        self.write_snapshot(snapshot);
    }

    pub fn is_paused(&self) -> bool {
        self.queue.lock().paused
    }

    pub fn has_active(&self) -> bool {
        self.queue
            .lock()
            .jobs
            .iter()
            .any(|job| job.record.state.is_active())
    }

    pub fn list(&self) -> Vec<TransferJob> {
        self.queue
            .lock()
            .jobs
            .iter()
            .rev()
            .map(|job| {
                let mut record = job.record.clone();
                if let Some(attempt) = &job.attempt {
                    record.bytes_done = attempt.copy.progress.load(Ordering::Relaxed);
                    if let Some(total) = &attempt.reported_total {
                        let reported = total.load(Ordering::Relaxed);
                        if reported > 0 {
                            record.bytes_total = reported;
                        }
                    }
                    if let Some(mode) = &attempt.reported_mode {
                        record.mode = TransferMode::from_u8(mode.load(Ordering::Relaxed));
                    }
                    if let Some(started) = attempt.started {
                        record.bytes_per_second = (record.bytes_done as f64
                            / started.elapsed().as_secs_f64().max(0.001))
                            as u64;
                    }
                }
                record
            })
            .collect()
    }

    pub fn history_error(&self) -> Option<String> {
        self.queue.lock().history_error.clone()
    }

    pub fn subscribe_uploads(&self) -> broadcast::Receiver<(TransferTarget, String)> {
        self.uploads.subscribe()
    }

    pub fn subscribe_downloads(&self) -> broadcast::Receiver<PathBuf> {
        self.downloads.subscribe()
    }

    fn record_checkpoint(&self, id: Uuid, generation: u64, checkpoint: TransferCheckpoint) {
        let snapshot = {
            let mut queue = self.queue.lock();
            if let Some(job) = current_job(&mut queue, id, generation) {
                job.record.checkpoint = Some(checkpoint);
                self.snapshot_for_persist(&mut queue)
            } else {
                None
            }
        };
        self.write_snapshot(snapshot);
    }

    fn launch(
        self: &Arc<Self>,
        job: &mut Job,
        connection: SshConnectionHandle,
        conflict: ConflictPolicy,
    ) {
        job.record.generation = job.record.generation.wrapping_add(1);
        let job_id = job.record.id;
        let generation = job.record.generation;
        let manager_cb = Arc::clone(self);
        let on_checkpoint = Arc::new(move |cp: TransferCheckpoint| {
            manager_cb.record_checkpoint(job_id, generation, cp);
        });
        let pause_flag = Arc::new(AtomicBool::new(false));
        let mode_sink = Arc::new(AtomicU8::new(TransferMode::Standard.as_u8()));
        let download_cp = match &job.record.checkpoint {
            Some(TransferCheckpoint::DownloadFile(cp)) => Some(cp.clone()),
            _ => None,
        };
        let sub_conc = self.upload_limiter.limit().clamp(1, 4);
        let archive_mode = self.directory_archive_mode();

        let copy = TransferCopy {
            progress: Arc::new(AtomicU64::new(0)),
            cancel: CancellationToken::new(),
            conflict,
            download: matches!(job.record.operation, TransferOperation::Download { .. }).then(
                || DownloadControl {
                    checkpoint: download_cp,
                    pause: Arc::clone(&pause_flag),
                },
            ),
            resume: (!job.record.operation.is_stream()
                && !job.record.operation.is_file_operation())
            .then(|| ResumeControl {
                checkpoint: job.record.checkpoint.clone(),
                pause: pause_flag,
                on_checkpoint: Some(on_checkpoint),
            }),
            archive_mode,
            mode_sink: Some(Arc::clone(&mode_sink)),
            max_sub_concurrency: sub_conc,
            parent_progress: None,
        };

        job.record.bytes_done = 0;
        job.record.mode = TransferMode::Standard;
        job.record.state = TransferState::Queued;
        job.record.updated_at_ms = Some(now_unix_ms());
        let reported_total = matches!(
            job.record.operation,
            TransferOperation::UploadDirectory { .. } | TransferOperation::DownloadDirectory { .. }
        )
        .then(|| Arc::new(AtomicU64::new(job.record.bytes_total)));
        job.attempt = Some(Attempt {
            copy: copy.clone(),
            started: None,
            pause: false,
            reported_total: reported_total.clone(),
            reported_mode: Some(mode_sink),
        });
        let record = job.record.clone();
        let manager = Arc::clone(self);
        self.runtime.spawn(async move {
            let result = manager
                .run(&record, connection.clone(), copy, reported_total.as_deref())
                .await;
            // Resolve a concurrent conflict under the same lock used by the All action.
            // Either that action sees our waiting job or we see its policy here.
            let snapshot = {
                let mut queue = manager.queue.lock();
                if conflict == ConflictPolicy::Ask
                    && matches!(result, Err(TransferError::Conflict))
                    && let Some(policy) = queue.batch_policies.get(&record.batch).copied()
                    && let Some(job) = current_job(&mut queue, record.id, record.generation)
                    && !job
                        .attempt
                        .as_ref()
                        .is_some_and(|a| a.copy.cancel.is_cancelled())
                {
                    if policy == ConflictPolicy::Skip {
                        manager.finish_locked(
                            &mut queue,
                            record.id,
                            record.generation,
                            Ok(TransferOutcome::Skipped),
                        )
                    } else {
                        job.record.checkpoint = None;
                        manager.launch(job, connection, policy);
                        None
                    }
                } else {
                    manager.finish_locked(&mut queue, record.id, record.generation, result)
                }
            };
            manager.write_snapshot(snapshot);
        });
    }

    async fn run(
        &self,
        record: &TransferJob,
        connection: SshConnectionHandle,
        copy: TransferCopy,
        reported_total: Option<&AtomicU64>,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let limiter = if record.operation.is_upload() {
            &self.upload_limiter
        } else {
            &self.download_limiter
        };
        let Some(_permit) = limiter.acquire(&copy.cancel).await else {
            return Err(TransferError::Cancelled);
        };
        let service = tokio::select! {
            biased;
            _ = copy.cancel.cancelled() => return Err(TransferError::Cancelled),
            service = tokio::time::timeout(OPEN_TIMEOUT, SftpService::from_ssh(&connection)) => {
                service.map_err(|_| TransferError::Failed("opening SFTP timed out".into()))?
                    .map_err(|error| TransferError::Failed(error.to_string()))?
            }
        };
        let size = match &record.operation {
            TransferOperation::Upload { local, .. } => {
                tokio::fs::metadata(local).await.ok().map(|data| data.len())
            }
            TransferOperation::Download { remote, .. } => {
                service.stat(remote).await.ok().and_then(|data| data.size)
            }
            _ => None,
        };
        {
            let mut queue = self.queue.lock();

            let Some(job) = current_job(&mut queue, record.id, record.generation) else {
                return Err(TransferError::Cancelled);
            };
            if copy.cancel.is_cancelled() {
                return Err(TransferError::Cancelled);
            }
            job.record.bytes_total = size.unwrap_or(record.bytes_total);
            job.record.state = TransferState::Running;
            job.record.updated_at_ms = Some(now_unix_ms());
            if let Some(attempt) = &mut job.attempt {
                attempt.started = Some(Instant::now());
            }
        }
        transfer(&service, &record.operation, &copy, reported_total).await
    }

    fn finish(
        &self,
        id: Uuid,
        generation: u64,
        result: Result<TransferOutcome<String>, TransferError>,
    ) {
        let snapshot = {
            let mut queue = self.queue.lock();
            self.finish_locked(&mut queue, id, generation, result)
        };
        self.write_snapshot(snapshot);
    }

    fn finish_locked(
        &self,
        queue: &mut Queue,
        id: Uuid,
        generation: u64,
        result: Result<TransferOutcome<String>, TransferError>,
    ) -> Option<(u64, History)> {
        let Some(job) = current_job(queue, id, generation) else {
            return None;
        };
        let Some(attempt) = job.attempt.take() else {
            return None;
        };
        job.record.bytes_done = attempt.copy.progress.load(Ordering::Relaxed);
        if let Some(total) = attempt.reported_total {
            let reported = total.load(Ordering::Relaxed);
            if reported > 0 {
                job.record.bytes_total = reported;
            }
        }
        if let Some(mode) = attempt.reported_mode {
            job.record.mode = TransferMode::from_u8(mode.load(Ordering::Relaxed));
        }
        let mut cleanup_error = None;
        match &result {
            Err(TransferError::PausedDownload(checkpoint)) => {
                job.record.checkpoint = Some(TransferCheckpoint::DownloadFile(checkpoint.clone()));
                if !attempt.pause {
                    cleanup_error = discard_local_checkpoint(&mut job.record).err();
                }
            }
            Err(TransferError::Paused(checkpoint)) => {
                job.record.checkpoint = Some(checkpoint.clone());
                if !attempt.pause {
                    cleanup_error = discard_local_checkpoint(&mut job.record).err();
                }
            }
            Ok(_) | Err(TransferError::InvalidCheckpoint | TransferError::Conflict) => {
                job.record.checkpoint = None;
            }
            _ => {
                if job
                    .record
                    .local_checkpoint_path()
                    .is_some_and(|(path, _)| !path.exists())
                {
                    job.record.checkpoint = None;
                }
            }
        }
        job.record.state = match result {
            Ok(TransferOutcome::Committed {
                destination,
                cleanup_warning,
            }) => TransferState::Completed {
                destination,
                warning: cleanup_warning,
            },
            Ok(TransferOutcome::Skipped) => TransferState::Skipped,
            Err(TransferError::Conflict) => TransferState::Conflict,
            Err(
                TransferError::Cancelled
                | TransferError::PausedDownload(_)
                | TransferError::Paused(_),
            ) if attempt.pause => TransferState::Paused,
            Err(
                TransferError::Cancelled
                | TransferError::PausedDownload(_)
                | TransferError::Paused(_),
            ) => TransferState::Cancelled,
            Err(error) => TransferState::Failed(error.to_string()),
        };
        if let Some(error) = cleanup_error {
            job.record.state = TransferState::Failed(error);
        }
        job.record.updated_at_ms = Some(now_unix_ms());
        if let TransferState::Completed { destination, .. } = &job.record.state
            && (job.record.operation.is_upload() || job.record.operation.is_file_operation())
            && let Some((directory, _)) = destination.rsplit_once('/')
        {
            let directory = if directory.is_empty() { "/" } else { directory };
            let _ = self
                .uploads
                .send((job.record.target.clone(), directory.to_owned()));
        }
        if matches!(job.record.state, TransferState::Completed { .. })
            && let TransferOperation::Download { local, .. }
            | TransferOperation::DownloadDirectory { local, .. } = &job.record.operation
            && let Some(directory) = local.parent()
        {
            let _ = self.downloads.send(directory.to_path_buf());
        }
        self.snapshot_for_persist(queue)
    }

    fn snapshot_for_persist(&self, queue: &mut Queue) -> Option<(u64, History)> {
        prune_clearable_jobs(queue, MAX_CLEARABLE_HISTORY_JOBS);
        if !queue.can_write_history {
            return None;
        }
        queue.persist_seq = queue.persist_seq.wrapping_add(1);
        Some((
            queue.persist_seq,
            History {
                version: RECORD_VERSION,
                jobs: queue.jobs.iter().map(|job| job.record.clone()).collect(),
            },
        ))
    }

    fn write_snapshot(&self, snapshot: Option<(u64, History)>) {
        let Some((seq, history)) = snapshot else {
            return;
        };
        let mut last_written = self.persist_lock.lock();
        if seq <= *last_written {
            return;
        }
        let error = write_history(&self.path, &history)
            .err()
            .map(|error| error.to_string());
        *last_written = seq;
        drop(last_written);

        let mut queue = self.queue.lock();
        if queue.persist_seq == seq {
            queue.history_error = error;
        }
    }
}

async fn cleanup_remote_path(conn: &SshConnectionHandle, path: &str, is_dir: bool) {
    if is_dir {
        let caps = conn.probe_archive_capabilities().await;
        if caps.has_rm
            && conn
                .exec_status(&archive::rm_rf_command(path), Duration::from_secs(30))
                .await
                .is_ok()
        {
            return;
        }
    }
    if let Ok(sftp) = SftpService::from_ssh(conn).await {
        if is_dir {
            let _ = sftp.remove_dir(path).await;
        } else {
            let _ = sftp.remove_file(path).await;
        }
    }
}

fn discard_local_checkpoint(job: &mut TransferJob) -> Result<(), String> {
    if let Some((path, is_dir)) = job.local_checkpoint_path() {
        let res = if is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(error) = res
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("could not clean up {}: {error}", path.display()));
        }
        job.checkpoint = None;
    }
    Ok(())
}

fn prune_clearable_jobs(queue: &mut Queue, max_clearable: usize) {
    let clearable = queue
        .jobs
        .iter()
        .filter(|job| job.record.state.can_clear())
        .count();
    let Some(mut excess) = clearable.checked_sub(max_clearable).filter(|&n| n > 0) else {
        return;
    };
    queue.jobs.retain(|job| {
        if excess > 0 && job.record.state.can_clear() {
            excess -= 1;
            false
        } else {
            true
        }
    });
    let batches: std::collections::HashSet<_> =
        queue.jobs.iter().map(|job| job.record.batch).collect();
    queue
        .batch_policies
        .retain(|batch, _| batches.contains(batch));
}

fn current_job(queue: &mut Queue, id: Uuid, generation: u64) -> Option<&mut Job> {
    queue
        .jobs
        .iter_mut()
        .find(|job| job.record.id == id && job.record.generation == generation)
}

async fn transfer(
    service: &SftpService,
    operation: &TransferOperation,
    copy: &TransferCopy,
    reported_total: Option<&AtomicU64>,
) -> Result<TransferOutcome<String>, TransferError> {
    match operation {
        TransferOperation::Upload { local, remote } => service.upload(local, remote, copy).await,
        TransferOperation::UploadDirectory { local, remote } => {
            let total = reported_total.expect("directory jobs track aggregate upload size");
            service.upload_directory(local, remote, copy, total).await
        }
        TransferOperation::DownloadDirectory { remote, local } => {
            let total = reported_total.expect("directory jobs track aggregate download size");
            service.download_directory(remote, local, copy, total).await
        }
        TransferOperation::Download { remote, local, .. } => {
            Ok(match service.download(remote, local, copy).await? {
                TransferOutcome::Committed {
                    destination,
                    cleanup_warning,
                } => TransferOutcome::Committed {
                    destination: destination.display().to_string(),
                    cleanup_warning,
                },
                TransferOutcome::Skipped => TransferOutcome::Skipped,
            })
        }
        TransferOperation::Stream { .. } => Err(TransferError::Failed(
            "restart the transfer in its terminal".into(),
        )),
        TransferOperation::File(action) => {
            match action {
                RemoteFileOperation::CreateFile(path) => service.create_file(path).await,
                RemoteFileOperation::Mkdir(path) => service.mkdir(path).await,
                RemoteFileOperation::Rename { from, to } => service.rename(from, to).await,
                RemoteFileOperation::Permissions { path, mode } => service.chmod(path, *mode).await,
                RemoteFileOperation::Delete {
                    path,
                    directory: true,
                } => service.remove_dir(path).await,
                RemoteFileOperation::Delete {
                    path,
                    directory: false,
                } => service.remove_file(path).await,
            }
            .map_err(|error| TransferError::Failed(error.to_string()))?;
            Ok(TransferOutcome::Committed {
                destination: action.path().to_owned(),
                cleanup_warning: None,
            })
        }
    }
}

fn read_history(path: &Path) -> io::Result<Vec<TransferJob>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let history: History = serde_json::from_reader(io::BufReader::new(file))?;
    if history.version != RECORD_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported transfer history version",
        ));
    }
    Ok(history.jobs)
}

fn write_history(path: &Path, history: &History) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(file.as_file_mut(), history)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::{DirectoryTransferCheckpoint, FileFingerprint, UploadFileCheckpoint};

    #[tokio::test]
    async fn dynamic_concurrency_limiter_expands_immediately_and_shrinks_gracefully() {
        let limiter = Arc::new(DynamicConcurrencyLimiter::new(2));
        let cancel = CancellationToken::new();

        let p1 = limiter.acquire(&cancel).await.unwrap();
        let p2 = limiter.acquire(&cancel).await.unwrap();
        assert_eq!(limiter.active(), 2);

        // Third acquisition blocks until limit increases.
        let lim_clone = Arc::clone(&limiter);
        let cancel_clone = cancel.clone();
        let third = tokio::spawn(async move { lim_clone.acquire(&cancel_clone).await });
        tokio::task::yield_now().await;
        assert!(!third.is_finished());

        limiter.set_limit(4);
        let p3 = tokio::time::timeout(Duration::from_secs(1), third)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(limiter.active(), 3);

        // Shrinking to 1 does not interrupt active permits, and blocks a new acquirer until active == 0.
        limiter.set_limit(1);
        assert_eq!(limiter.active(), 3);
        let lim_clone = Arc::clone(&limiter);
        let cancel_clone = cancel.clone();
        let fourth = tokio::spawn(async move { lim_clone.acquire(&cancel_clone).await });
        drop(p1);
        drop(p2);
        tokio::task::yield_now().await;
        assert_eq!(limiter.active(), 1);
        assert!(!fourth.is_finished());

        drop(p3);
        let _p4 = tokio::time::timeout(Duration::from_secs(1), fourth)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(limiter.active(), 1);
    }

    #[test]
    fn transfer_checkpoint_deserializes_legacy_download_and_new_variants() {
        // Legacy bare DownloadCheckpoint JSON must deserialize as DownloadFile.
        let legacy_json = r#"{
            "part": "00000000-0000-0000-0000-000000000001",
            "revision": {"modified": 123, "length": 1024, "permissions": 420},
            "offset": 512,
            "digest": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]
        }"#;
        let cp: TransferCheckpoint = serde_json::from_str(legacy_json).unwrap();
        assert!(matches!(cp, TransferCheckpoint::DownloadFile(_)));

        // UploadFile variant round-trip.
        let upload_cp = TransferCheckpoint::UploadFile(UploadFileCheckpoint {
            remote_part: "/tmp/.pipit-test.part".into(),
            source: FileFingerprint {
                size: 4096,
                mtime_secs: 1700000000,
                mtime_nanos: 123,
            },
            offset: 2048,
        });
        let encoded = serde_json::to_string(&upload_cp).unwrap();
        assert_eq!(
            serde_json::from_str::<TransferCheckpoint>(&encoded).unwrap(),
            upload_cp
        );

        // UploadDirectory variant round-trip.
        let dir_cp = TransferCheckpoint::UploadDirectory(DirectoryTransferCheckpoint {
            staging_path: "/tmp/.pipit-dir.part".into(),
            total_bytes: 1000,
            completed_bytes: 400,
            completed_small_batches: 2,
            small_batch_plan_hash: "abc".into(),
            used_archive: true,
            completed_small_files: Vec::new(),
            large_files: Vec::new(),
        });
        let encoded = serde_json::to_string(&dir_cp).unwrap();
        assert_eq!(
            serde_json::from_str::<TransferCheckpoint>(&encoded).unwrap(),
            dir_cp
        );
    }

    #[tokio::test]
    async fn only_committed_downloads_notify_the_local_directory() {
        let directory = tempfile::tempdir().unwrap();
        let manager =
            TransferManager::open(directory.path().join("history.json"), 1, Handle::current());
        let mut events = manager.subscribe_downloads();
        let target = TransferTarget {
            session: SessionId::new(),
            title: "Fixture".into(),
            destination: SessionDestination {
                host_profile_id: None,
                address: "fixture".into(),
                temporary_ssh: true,
            },
        };
        let make_job = |id| Job {
            record: TransferJob {
                id,
                batch: Uuid::new_v4(),
                target: target.clone(),
                operation: TransferOperation::Download {
                    local: directory.path().join("download.txt"),
                    remote: "/download.txt".into(),
                    size: 4,
                },
                state: TransferState::Running,
                bytes_done: 0,
                bytes_total: 4,
                bytes_per_second: 0,
                mode: TransferMode::Standard,
                created_at_ms: None,
                updated_at_ms: None,
                generation: 1,
                checkpoint: None,
            },
            attempt: Some(Attempt {
                copy: TransferCopy::new(
                    Arc::new(AtomicU64::new(4)),
                    CancellationToken::new(),
                    ConflictPolicy::Ask,
                ),
                started: None,
                pause: false,
                reported_total: None,
                reported_mode: None,
            }),
        };
        let failed = Uuid::new_v4();
        let completed = Uuid::new_v4();
        manager
            .queue
            .lock()
            .jobs
            .extend([make_job(failed), make_job(completed)]);
        manager.finish(failed, 1, Err(TransferError::Failed("test".into())));
        assert!(events.try_recv().is_err());
        manager.finish(
            completed,
            1,
            Ok(TransferOutcome::Committed {
                destination: directory.path().join("download.txt").display().to_string(),
                cleanup_warning: None,
            }),
        );
        assert_eq!(events.try_recv().unwrap(), directory.path());
    }

    #[tokio::test]
    async fn failed_transfers_can_be_cancelled_and_cleared_without_deleting_files() {
        let directory = tempfile::tempdir().unwrap();
        let history = directory.path().join("history.json");
        let source = directory.path().join("source.zip");
        let destination = directory.path().join("destination.zip");
        fs::write(&source, b"source").unwrap();
        fs::write(&destination, b"destination").unwrap();
        let manager = TransferManager::open(history.clone(), 1, Handle::current());
        let target = TransferTarget {
            session: SessionId::new(),
            title: "Fixture".into(),
            destination: SessionDestination {
                host_profile_id: None,
                address: "fixture".into(),
                temporary_ssh: true,
            },
        };
        let add_job = || {
            manager.track_stream(
                target.clone(),
                "upload.zip".into(),
                true,
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(6)),
                CancellationToken::new(),
            )
        };
        let cancelled = add_job();
        let failed = add_job();
        manager.clear_completed();
        assert_eq!(manager.list().len(), 2);
        {
            let mut queue = manager.queue.lock();
            queue.jobs[1].record.batch = cancelled;
            queue.batch_policies.insert(cancelled, ConflictPolicy::Skip);
        }
        for id in [cancelled, failed] {
            manager.finish_stream(id, Err(TransferError::Failed("network reset".into())));
        }
        manager.clear_completed();
        assert_eq!(manager.list().len(), 2);
        {
            let mut queue = manager.queue.lock();
            for job in &mut queue.jobs {
                job.record.operation = TransferOperation::Upload {
                    local: source.clone(),
                    remote: destination.display().to_string(),
                };
            }
        }
        manager.cancel(cancelled);
        assert_eq!(manager.list()[1].state, TransferState::Cancelled);
        assert!(!manager.list()[1].state.is_complete());
        manager.clear_completed_matching(|target| target.destination.address == "other");
        assert_eq!(manager.list().len(), 2);
        manager.clear_completed();
        assert_eq!(manager.list().len(), 1);
        assert_eq!(manager.list()[0].id, failed);
        assert!(manager.queue.lock().batch_policies.contains_key(&cancelled));
        manager.finish_stream(cancelled, Ok(()));
        let recovered = TransferManager::open(history.clone(), 1, Handle::current()).list();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, failed);
        manager.cancel(failed);
        manager.clear_completed();
        assert!(manager.queue.lock().batch_policies.is_empty());
        assert!(manager.list().is_empty());
        assert!(
            TransferManager::open(history, 1, Handle::current())
                .list()
                .is_empty()
        );
        assert_eq!(fs::read(source).unwrap(), b"source");
        assert_eq!(fs::read(destination).unwrap(), b"destination");
    }

    #[tokio::test]
    async fn interrupted_history_and_late_completion_keep_original_target() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("transfers.json");
        let manager = TransferManager::open(path.clone(), 1, Handle::current());
        let target = TransferTarget {
            session: SessionId::new(),
            title: "Fixture".into(),
            destination: SessionDestination {
                host_profile_id: Some(Uuid::new_v4()),
                address: "upload@example.invalid:22".into(),
                temporary_ssh: false,
            },
        };
        let token = CancellationToken::new();
        let job = manager.track_stream(
            target.clone(),
            "report".into(),
            true,
            Arc::new(AtomicU64::new(9)),
            Arc::new(AtomicU64::new(19)),
            token.clone(),
        );
        let recovered = TransferManager::open(path, 1, Handle::current())
            .list()
            .pop()
            .unwrap();
        assert_eq!(recovered.state, TransferState::Interrupted);
        let mut changed = target.destination.clone();
        changed.address = "upload@other.example.invalid:22".into();
        assert!(!recovered.target.matches(target.session, &changed));
        manager.finish(job, 99, Err(TransferError::Failed("stale attempt".into())));
        assert_eq!(manager.list()[0].state, TransferState::Running);
        manager.cancel(job);
        assert!(token.is_cancelled());
        manager.finish_stream(job, Err(TransferError::Cancelled));
        assert_eq!(manager.list()[0].state, TransferState::Cancelled);
        assert_eq!(manager.list()[0].bytes_done, 9);
    }

    #[tokio::test]
    async fn prunes_oldest_clearable_history_beyond_limit_while_keeping_non_clearable_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.json");
        let manager = TransferManager::open(path.clone(), 1, Handle::current());
        let target = TransferTarget {
            session: SessionId::new(),
            title: "Fixture".into(),
            destination: SessionDestination {
                host_profile_id: None,
                address: "fixture".into(),
                temporary_ssh: true,
            },
        };
        let make_job = |state: TransferState| {
            let id = Uuid::new_v4();
            Job {
                record: TransferJob {
                    id,
                    batch: id,
                    target: target.clone(),
                    operation: TransferOperation::Stream {
                        label: "item".into(),
                        upload: true,
                    },
                    state,
                    bytes_done: 0,
                    bytes_total: 10,
                    bytes_per_second: 0,
                    mode: TransferMode::Standard,
                    created_at_ms: None,
                    updated_at_ms: None,
                    generation: 1,
                    checkpoint: None,
                },
                attempt: None,
            }
        };
        let oldest_clearable = make_job(TransferState::Cancelled);
        let oldest_id = oldest_clearable.record.id;
        let failed_job = make_job(TransferState::Failed("boom".into()));
        let failed_id = failed_job.record.id;
        let newest_clearable = make_job(TransferState::Skipped);
        let newest_id = newest_clearable.record.id;
        {
            let mut queue = manager.queue.lock();
            queue.batch_policies.insert(oldest_id, ConflictPolicy::Skip);
            queue.batch_policies.insert(failed_id, ConflictPolicy::Skip);
            queue.jobs.push(oldest_clearable);
            queue.jobs.push(failed_job);
            for _ in 0..MAX_CLEARABLE_HISTORY_JOBS {
                queue.jobs.push(make_job(TransferState::Skipped));
            }
            queue.jobs.push(newest_clearable);
            prune_clearable_jobs(&mut queue, MAX_CLEARABLE_HISTORY_JOBS);
            assert_eq!(queue.jobs.len(), MAX_CLEARABLE_HISTORY_JOBS + 1);
            assert!(queue.jobs.iter().any(|job| job.record.id == failed_id));
            assert!(queue.jobs.iter().any(|job| job.record.id == newest_id));
            assert!(!queue.jobs.iter().any(|job| job.record.id == oldest_id));
            assert!(!queue.batch_policies.contains_key(&oldest_id));
            assert!(queue.batch_policies.contains_key(&failed_id));
        }
    }
}
