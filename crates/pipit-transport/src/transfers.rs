use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::sftp::{DownloadCheckpoint, DownloadControl};
use parking_lot::Mutex;
use pipit_core::{SessionDestination, SessionId};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, broadcast};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    ConflictPolicy, SftpService, SshConnectionHandle, TransferCopy, TransferError, TransferOutcome,
};

const RECORD_VERSION: u32 = 1;
#[cfg(not(test))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(test)]
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);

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
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<DownloadCheckpoint>,
}

impl TransferJob {
    pub fn can_resume(&self) -> bool {
        self.checkpoint.is_some()
    }

    fn checkpoint_path(&self) -> Option<PathBuf> {
        match (&self.operation, &self.checkpoint) {
            (TransferOperation::Download { local, .. }, Some(checkpoint)) => {
                Some(checkpoint.path(local))
            }
            _ => None,
        }
    }
}

struct Attempt {
    copy: TransferCopy,
    started: Option<Instant>,
    pause: bool,
    reported_total: Option<Arc<AtomicU64>>,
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
}

/// Workspace-owned queue. Only queued and running workers retain SSH connections.
pub struct TransferManager {
    path: PathBuf,
    runtime: Handle,
    permits: Semaphore,
    queue: Mutex<Queue>,
    uploads: broadcast::Sender<(TransferTarget, String)>,
    downloads: broadcast::Sender<PathBuf>,
}

impl TransferManager {
    pub fn open(path: PathBuf, max_concurrency: usize, runtime: Handle) -> Self {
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
        Self {
            path,
            runtime,
            permits: Semaphore::new(max_concurrency.max(1)),
            uploads,
            downloads,
            queue: Mutex::new(Queue {
                jobs,
                batch_policies: HashMap::new(),
                can_write_history: history_error.is_none(),
                history_error,
                paused: false,
            }),
        }
    }

    pub fn enqueue(
        self: &Arc<Self>,
        target: TransferTarget,
        connection: &SshConnectionHandle,
        operations: impl IntoIterator<Item = TransferOperation>,
    ) {
        let batch = Uuid::new_v4();
        let mut queue = self.queue.lock();
        let paused = queue.paused;
        for operation in operations {
            let bytes_total = match &operation {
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
        self.persist(&mut queue);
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
                generation: 1,
                checkpoint: None,
            },
            attempt: Some(Attempt {
                copy: TransferCopy {
                    progress,
                    cancel,
                    conflict: ConflictPolicy::Ask,
                    download: None,
                },
                started: Some(Instant::now()),
                pause: false,
                reported_total: Some(total),
            }),
        });
        self.persist(&mut queue);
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
        self.persist(&mut queue);
        true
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
        for job in &mut queue.jobs {
            if job.record.state == TransferState::Conflict
                && (job.record.id == id || apply_to_batch && job.record.batch == batch)
            {
                job.record.state = TransferState::Skipped;
            }
        }
        self.persist(&mut queue);
    }

    pub fn cancel(&self, id: Uuid) {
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
                attempt.copy.cancel.cancel();
            } else if !job.record.state.is_complete() {
                job.record.state = discard_checkpoint(&mut job.record)
                    .map_or_else(TransferState::Failed, |_| TransferState::Cancelled);
            }
        }
        self.persist(&mut queue);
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
                    attempt.copy.cancel.cancel();
                }
            }
        }
    }

    pub fn clear_completed(&self) {
        let mut queue = self.queue.lock();
        queue.jobs.retain(|job| !job.record.state.is_complete());
        let batches: std::collections::HashSet<_> =
            queue.jobs.iter().map(|job| job.record.batch).collect();
        queue
            .batch_policies
            .retain(|batch, _| batches.contains(batch));
        self.persist(&mut queue);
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
                        record.bytes_total = total.load(Ordering::Relaxed);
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

    fn launch(
        self: &Arc<Self>,
        job: &mut Job,
        connection: SshConnectionHandle,
        conflict: ConflictPolicy,
    ) {
        let copy = TransferCopy {
            progress: Arc::new(AtomicU64::new(0)),
            cancel: CancellationToken::new(),
            conflict,
            download: matches!(job.record.operation, TransferOperation::Download { .. }).then(
                || DownloadControl {
                    checkpoint: job.record.checkpoint.clone(),
                    pause: Arc::new(AtomicBool::new(false)),
                },
            ),
        };
        job.record.generation = job.record.generation.wrapping_add(1);
        job.record.bytes_done = 0;
        job.record.state = TransferState::Queued;
        let reported_total = matches!(
            job.record.operation,
            TransferOperation::UploadDirectory { .. } | TransferOperation::DownloadDirectory { .. }
        )
        .then(|| Arc::new(AtomicU64::new(0)));
        job.attempt = Some(Attempt {
            copy: copy.clone(),
            started: None,
            pause: false,
            reported_total: reported_total.clone(),
        });
        let record = job.record.clone();
        let manager = Arc::clone(self);
        self.runtime.spawn(async move {
            let result = manager
                .run(&record, connection.clone(), copy, reported_total.as_deref())
                .await;
            // Resolve a concurrent conflict under the same lock used by the All action.
            // Either that action sees our waiting job or we see its policy here.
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
                    );
                } else {
                    job.record.checkpoint = None;
                    manager.launch(job, connection, policy);
                }
            } else {
                manager.finish_locked(&mut queue, record.id, record.generation, result);
            }
        });
    }

    async fn run(
        &self,
        record: &TransferJob,
        connection: SshConnectionHandle,
        copy: TransferCopy,
        reported_total: Option<&AtomicU64>,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let _permit = tokio::select! {
            biased;
            _ = copy.cancel.cancelled() => return Err(TransferError::Cancelled),
            permit = self.permits.acquire() => permit.expect("queue semaphore is never closed"),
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
        self.finish_locked(&mut self.queue.lock(), id, generation, result);
    }

    fn finish_locked(
        &self,
        queue: &mut Queue,
        id: Uuid,
        generation: u64,
        result: Result<TransferOutcome<String>, TransferError>,
    ) {
        let Some(job) = current_job(queue, id, generation) else {
            return;
        };
        let Some(attempt) = job.attempt.take() else {
            return;
        };
        job.record.bytes_done = attempt.copy.progress.load(Ordering::Relaxed);
        if let Some(total) = attempt.reported_total {
            job.record.bytes_total = total.load(Ordering::Relaxed);
        }
        let mut cleanup_error = None;
        match &result {
            Err(TransferError::PausedDownload(checkpoint)) => {
                job.record.checkpoint = Some(checkpoint.clone());
                if !attempt.pause {
                    cleanup_error = discard_checkpoint(&mut job.record).err();
                }
            }
            Ok(_) | Err(TransferError::InvalidCheckpoint | TransferError::Conflict) => {
                job.record.checkpoint = None;
            }
            _ => {
                if job
                    .record
                    .checkpoint_path()
                    .is_some_and(|path| !path.exists())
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
            Err(TransferError::Cancelled | TransferError::PausedDownload(_)) if attempt.pause => {
                TransferState::Paused
            }
            Err(TransferError::Cancelled | TransferError::PausedDownload(_)) => {
                TransferState::Cancelled
            }
            Err(error) => TransferState::Failed(error.to_string()),
        };
        if let Some(error) = cleanup_error {
            job.record.state = TransferState::Failed(error);
        }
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
        self.persist(queue);
    }

    fn persist(&self, queue: &mut Queue) {
        if queue.can_write_history {
            let history = History {
                version: RECORD_VERSION,
                jobs: queue.jobs.iter().map(|job| job.record.clone()).collect(),
            };
            queue.history_error = write_history(&self.path, &history)
                .err()
                .map(|error| error.to_string());
        }
    }
}

fn discard_checkpoint(job: &mut TransferJob) -> Result<(), String> {
    if let Some(path) = job.checkpoint_path() {
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("could not clean up {}: {error}", path.display()));
        }
        job.checkpoint = None;
    }
    Ok(())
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
                generation: 1,
                checkpoint: None,
            },
            attempt: Some(Attempt {
                copy: TransferCopy {
                    progress: Arc::new(AtomicU64::new(4)),
                    cancel: CancellationToken::new(),
                    conflict: ConflictPolicy::Ask,
                    download: None,
                },
                started: None,
                pause: false,
                reported_total: None,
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
}
