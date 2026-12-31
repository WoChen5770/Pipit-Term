use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io::{ErrorKind, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use futures_util::stream::{self, StreamExt};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use pipit_core::{CoreError, CoreResult, DirectoryArchiveMode};
use russh::keys::{PublicKeyBase64, ssh_key};
use russh_sftp::client::{RawSftpSession, SftpSession, error::Error as SftpError};
use russh_sftp::protocol::{FileAttributes, OpenFlags, Packet, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::ssh::SshConnectionHandle;

pub(crate) mod archive;
mod scp;
mod service;
pub use service::SftpService;

const CHUNK_SIZE: usize = 64 * 1024;
const MAX_KEEP_BOTH_NAMES: u16 = 1000;
const POSIX_RENAME: &str = "posix-rename@openssh.com";
pub const MAX_EDIT_BYTES: u64 = 4 * 1024 * 1024;
const CHECKPOINT_FILE_INTERVAL: usize = 32;
const CHECKPOINT_TIME_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpRevision {
    modified: u32,
    length: u64,
    permissions: u32,
}

/// Active transport strategy used for a transfer job (shown as a badge in the transfer center).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    #[default]
    Standard,
    ArchiveStream,
    ArchiveFallback,
}

impl TransferMode {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::ArchiveStream,
            2 => Self::ArchiveFallback,
            _ => Self::Standard,
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Standard => 0,
            Self::ArchiveStream => 1,
            Self::ArchiveFallback => 2,
        }
    }
}

/// Source file fingerprint used to validate upload checkpoints before resuming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
}

impl FileFingerprint {
    pub fn from_std_metadata(meta: &std::fs::Metadata) -> Self {
        let (mtime_secs, mtime_nanos) = meta
            .modified()
            .ok()
            .and_then(|t| match t.duration_since(UNIX_EPOCH) {
                Ok(d) => Some((d.as_secs() as i64, d.subsec_nanos())),
                Err(e) => {
                    let d = e.duration();
                    Some((-(d.as_secs() as i64), d.subsec_nanos()))
                }
            })
            .unwrap_or((0, 0));
        Self {
            size: meta.len(),
            mtime_secs,
            mtime_nanos,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadFileCheckpoint {
    pub remote_part: String,
    pub source: FileFingerprint,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeFileCheckpoint {
    pub relative: String,
    pub source: FileFingerprint,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_part: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<DownloadCheckpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryTransferCheckpoint {
    pub staging_path: String,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub completed_small_batches: u32,
    pub small_batch_plan_hash: String,
    #[serde(default)]
    pub used_archive: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_small_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub large_files: Vec<LargeFileCheckpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadCheckpoint {
    part: Uuid,
    revision: SftpRevision,
    offset: u64,
    digest: [u8; 32],
}

impl DownloadCheckpoint {
    pub(crate) fn path(&self, destination: &Path) -> PathBuf {
        download_part(destination, self.part)
    }
}

/// Unified persisted checkpoint covering downloads, single-file uploads, and directory transfers.
/// Custom deserialization stays backward-compatible with legacy bare `DownloadCheckpoint` objects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferCheckpoint {
    DownloadFile(DownloadCheckpoint),
    UploadFile(UploadFileCheckpoint),
    UploadDirectory(DirectoryTransferCheckpoint),
    DownloadDirectory(DirectoryTransferCheckpoint),
}

impl<'de> Deserialize<'de> for TransferCheckpoint {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.get("kind").is_some() {
            #[derive(Deserialize)]
            #[serde(tag = "kind", rename_all = "snake_case")]
            enum Tagged {
                DownloadFile(DownloadCheckpoint),
                UploadFile(UploadFileCheckpoint),
                UploadDirectory(DirectoryTransferCheckpoint),
                DownloadDirectory(DirectoryTransferCheckpoint),
            }
            let tagged: Tagged = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            return Ok(match tagged {
                Tagged::DownloadFile(cp) => Self::DownloadFile(cp),
                Tagged::UploadFile(cp) => Self::UploadFile(cp),
                Tagged::UploadDirectory(cp) => Self::UploadDirectory(cp),
                Tagged::DownloadDirectory(cp) => Self::DownloadDirectory(cp),
            });
        }
        // Legacy format: bare DownloadCheckpoint JSON object.
        let legacy: DownloadCheckpoint =
            serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self::DownloadFile(legacy))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DownloadControl {
    pub checkpoint: Option<DownloadCheckpoint>,
    pub pause: Arc<AtomicBool>,
}

pub(crate) type CheckpointCallback = Arc<dyn Fn(TransferCheckpoint) + Send + Sync>;

#[derive(Clone)]
pub(crate) struct ResumeControl {
    pub checkpoint: Option<TransferCheckpoint>,
    pub pause: Arc<AtomicBool>,
    pub on_checkpoint: Option<CheckpointCallback>,
}

impl std::fmt::Debug for ResumeControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResumeControl")
            .field("has_checkpoint", &self.checkpoint.is_some())
            .field("pause", &self.pause.load(Ordering::Relaxed))
            .finish()
    }
}

impl SftpRevision {
    fn from_attrs(attrs: &FileAttributes) -> Option<Self> {
        if !attrs.is_regular() {
            return None;
        }
        Some(Self {
            modified: attrs.mtime?,
            length: attrs.size?,
            permissions: attrs.permissions? & 0o777,
        })
    }
}

#[derive(Debug)]
pub struct RemoteText {
    pub text: String,
    pub revision: SftpRevision,
}

#[derive(Debug, Clone, Copy)]
pub enum RemoteEditPolicy {
    IfUnchanged(SftpRevision),
    Replace(SftpRevision),
    Create,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    Ask,
    Skip,
    Overwrite,
    KeepBoth,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TransferOutcome<T> {
    Committed {
        destination: T,
        cleanup_warning: Option<String>,
    },
    Skipped,
}

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("transfer cancelled")]
    Cancelled,
    #[error("transfer paused")]
    PausedDownload(DownloadCheckpoint),
    #[error("transfer paused")]
    Paused(TransferCheckpoint),
    #[error("The source or temporary file changed. Retry from the beginning.")]
    InvalidCheckpoint,
    #[error("destination already exists")]
    Conflict,
    #[error("the remote file changed while it was being edited")]
    RemoteChanged,
    #[error("the server does not support {0}; the destination was preserved")]
    Unsupported(&'static str),
    #[error("{0}")]
    Failed(String),
    #[error("{cause}; could not clean up {part}: {cleanup}")]
    Cleanup {
        cause: Box<TransferError>,
        part: String,
        cleanup: String,
    },
}

impl TransferError {
    fn failed(operation: &str, error: impl std::fmt::Display) -> Self {
        Self::Failed(format!("{operation}: {error}"))
    }
}

#[derive(Debug, Clone)]
pub struct TransferCopy {
    pub progress: Arc<AtomicU64>,
    pub cancel: CancellationToken,
    pub conflict: ConflictPolicy,
    pub(crate) download: Option<DownloadControl>,
    pub(crate) resume: Option<ResumeControl>,
    pub(crate) archive_mode: DirectoryArchiveMode,
    pub(crate) mode_sink: Option<Arc<AtomicU8>>,
    pub(crate) max_sub_concurrency: usize,
    /// Optional `(parent_progress, base_bytes)` bridged whenever a nested single-file transfer
    /// updates its own 0-based `progress`, keeping directory-level progress smooth.
    pub(crate) parent_progress: Option<(Arc<AtomicU64>, u64)>,
}

impl TransferCopy {
    pub fn new(
        progress: Arc<AtomicU64>,
        cancel: CancellationToken,
        conflict: ConflictPolicy,
    ) -> Self {
        Self {
            progress,
            cancel,
            conflict,
            download: None,
            resume: None,
            archive_mode: DirectoryArchiveMode::Auto,
            mode_sink: None,
            max_sub_concurrency: 1,
            parent_progress: None,
        }
    }

    pub(crate) fn set_progress(&self, value: u64) {
        self.progress.store(value, Ordering::Relaxed);
        if let Some((parent, base)) = &self.parent_progress {
            parent.store(base.saturating_add(value), Ordering::Relaxed);
        }
    }

    pub(crate) fn add_progress(&self, delta: u64) {
        let next = self
            .progress
            .fetch_add(delta, Ordering::Relaxed)
            .saturating_add(delta);
        if let Some((parent, base)) = &self.parent_progress {
            parent.store(base.saturating_add(next), Ordering::Relaxed);
        }
    }

    pub(crate) fn set_mode(&self, mode: TransferMode) {
        if let Some(sink) = &self.mode_sink {
            sink.store(mode.as_u8(), Ordering::Relaxed);
        }
    }

    pub(crate) fn is_pause_requested(&self) -> bool {
        self.resume
            .as_ref()
            .is_some_and(|r| r.pause.load(Ordering::Acquire))
            || self
                .download
                .as_ref()
                .is_some_and(|d| d.pause.load(Ordering::Acquire))
    }

    pub(crate) fn emit_checkpoint(&self, cp: TransferCheckpoint) {
        if let Some(cb) = self.resume.as_ref().and_then(|r| r.on_checkpoint.as_ref()) {
            cb(cp);
        }
    }

    async fn until_cancelled<T, E: std::fmt::Display>(
        &self,
        operation: &str,
        io: impl Future<Output = Result<T, E>>,
    ) -> Result<T, TransferError> {
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(TransferError::Cancelled),
            result = io => result.map_err(|error| TransferError::failed(operation, error)),
        }
    }

    fn check_cancelled(&self) -> Result<(), TransferError> {
        if self.cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        Ok(())
    }

    async fn copy(
        &self,
        source: &mut (impl AsyncRead + Unpin),
        part: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), TransferError> {
        let mut buffer = vec![0; CHUNK_SIZE];
        loop {
            let count = self
                .until_cancelled("read source", source.read(&mut buffer))
                .await?;
            if count == 0 {
                return self
                    .until_cancelled("flush temporary file", part.flush())
                    .await;
            }
            self.until_cancelled("write temporary file", part.write_all(&buffer[..count]))
                .await?;
            self.add_progress(count as u64);
        }
    }
}

/// Remote directory entry returned by `SftpService::list_dir`.
#[derive(Debug, Clone)]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub permissions: Option<u32>,
    pub mtime: Option<u32>,
}

/// Multiplexed SFTP service operating over an existing `SshConnectionHandle`.
struct SftpBackend {
    session: SftpSession,
    connection: SshConnectionHandle,
}

impl SftpBackend {
    /// Open an `"sftp"` subsystem channel on an active `SshConnectionHandle` without re-authenticating.
    pub async fn from_ssh(conn: &SshConnectionHandle) -> CoreResult<Self> {
        let subsystem = tokio::time::timeout(Duration::from_secs(4), async {
            let channel = conn.open_sftp_channel().await?;
            SftpSession::new(channel.into_stream())
                .await
                .map_err(|error| CoreError::Transport(format!("SFTP session init failed: {error}")))
        })
        .await
        .unwrap_or_else(|_| {
            Err(CoreError::Transport(
                "SFTP subsystem initialization timed out".into(),
            ))
        });
        let session = match subsystem {
            Ok(session) => session,
            Err(subsystem_error) => {
                let fallback = tokio::time::timeout(Duration::from_secs(4), async {
                    let channel = conn.open_sftp_exec_channel().await?;
                    SftpSession::new(channel.into_stream())
                        .await
                        .map_err(|error| {
                            CoreError::Transport(format!("SFTP server init failed: {error}"))
                        })
                })
                .await
                .unwrap_or_else(|_| {
                    Err(CoreError::Transport(
                        "SFTP server initialization timed out".into(),
                    ))
                });
                fallback.map_err(|error| {
                    CoreError::Transport(format!(
                        "SFTP unavailable: subsystem: {subsystem_error}; server exec: {error}"
                    ))
                })?
            }
        };
        Ok(Self {
            session,
            connection: conn.clone(),
        })
    }

    pub async fn list_dir(&self, path: &str) -> CoreResult<Vec<SftpEntry>> {
        let dir = self
            .session
            .read_dir(path)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP read_dir {path}: {e}")))?;

        let base = path.trim_end_matches('/');
        let mut entries = Vec::new();
        for entry in dir {
            let name = entry.file_name();
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
                continue;
            }
            let meta = entry.metadata();
            let full_path = if base.is_empty() {
                format!("/{name}")
            } else {
                format!("{base}/{name}")
            };
            entries.push(SftpEntry {
                name,
                path: full_path,
                is_dir: meta.is_dir(),
                size: meta.size.unwrap_or(0),
                permissions: meta.permissions.filter(|_| !meta.is_symlink()),
                mtime: meta.mtime,
            });
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
        Ok(entries)
    }

    pub async fn stat(&self, path: &str) -> CoreResult<FileAttributes> {
        self.session
            .metadata(path)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP stat {path}: {e}")))
    }

    pub async fn realpath(&self, path: &str) -> CoreResult<String> {
        self.session
            .canonicalize(path)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP realpath {path}: {e}")))
    }

    pub async fn create_file(&self, path: &str) -> CoreResult<()> {
        let remote = self
            .session
            .open_with_flags_and_attributes(
                path,
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes::empty(),
            )
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP create_file {path}: {e}")))?;
        remote
            .close()
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP close {path}: {e}")))
    }

    pub async fn mkdir(&self, path: &str) -> CoreResult<()> {
        self.session
            .create_dir(path)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP mkdir {path}: {e}")))
    }

    pub async fn rename(&self, old_path: &str, new_path: &str) -> CoreResult<()> {
        self.session
            .rename(old_path, new_path)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP rename: {e}")))
    }

    pub async fn remove_file(&self, path: &str) -> CoreResult<()> {
        self.session
            .remove_file(path)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP remove_file: {e}")))
    }

    pub async fn remove_dir(&self, path: &str) -> CoreResult<()> {
        self.session
            .remove_dir(path)
            .await
            .map_err(|error| CoreError::Transport(format!("SFTP remove directory: {error}")))
    }

    pub async fn chmod(&self, path: &str, mode: u32) -> CoreResult<()> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode);
        self.session
            .set_metadata(path, attrs)
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP chmod: {e}")))
    }

    pub async fn download(
        &self,
        remote_path: &str,
        destination: &Path,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<PathBuf>, TransferError> {
        if options.conflict == ConflictPolicy::Ask
            && options
                .download
                .as_ref()
                .is_none_or(|d| d.checkpoint.is_none())
            && tokio::fs::symlink_metadata(destination).await.is_ok()
        {
            return Err(TransferError::Conflict);
        }
        let mut remote = options
            .until_cancelled("open remote source", self.session.open(remote_path))
            .await?;
        let revision = if options.download.is_some() {
            remote
                .metadata()
                .await
                .ok()
                .and_then(|attrs| SftpRevision::from_attrs(&attrs))
        } else {
            None
        };
        let result = download_to_local(&mut remote, destination, options, revision).await;
        drop(remote);
        result
    }

    pub async fn upload(
        &self,
        local_src: &Path,
        destination: &str,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let resume_cp = options.resume.as_ref().and_then(|r| match &r.checkpoint {
            Some(TransferCheckpoint::UploadFile(cp)) => Some(cp.clone()),
            _ => None,
        });
        if options.conflict == ConflictPolicy::Ask
            && resume_cp.is_none()
            && options
                .until_cancelled("check destination", async {
                    match self.session.symlink_metadata(destination).await {
                        Ok(_) => Ok(true),
                        Err(e) if remote_missing(&e) => Ok(false),
                        Err(e) => Err(e),
                    }
                })
                .await?
        {
            return Err(TransferError::Conflict);
        }
        let metadata = options
            .until_cancelled("inspect local source", tokio::fs::metadata(local_src))
            .await?;
        if !metadata.is_file() {
            return Err(TransferError::Failed(
                "the upload source must be a file".into(),
            ));
        }
        let fingerprint = FileFingerprint::from_std_metadata(&metadata);
        let mut local = options
            .until_cancelled("open local source", tokio::fs::File::open(local_src))
            .await?;
        self.write_remote_resumable(
            &mut local,
            destination,
            options,
            fingerprint,
            resume_cp.as_ref(),
            true,
        )
        .await
    }

    /// Writes a single file into `staging/relative` for directory uploads without
    /// hardlink publish (the whole staging directory is published atomically at the end).
    async fn upload_file_into_staging(
        &self,
        local_src: &Path,
        remote_target: &str,
        options: &TransferCopy,
        fingerprint: FileFingerprint,
        existing_part: Option<&str>,
        sync_file: bool,
    ) -> Result<String, TransferError> {
        let mut local = options
            .until_cancelled("open local source", tokio::fs::File::open(local_src))
            .await?;
        let part = if let Some(part) = existing_part {
            part.to_owned()
        } else {
            remote_target.to_owned()
        };
        let mut offset = 0u64;
        let mut remote = if existing_part.is_some() {
            match self.session.symlink_metadata(&part).await {
                Ok(attrs)
                    if attrs.is_regular() && attrs.size.unwrap_or(u64::MAX) <= fingerprint.size =>
                {
                    offset = attrs.size.unwrap_or(0);
                    let mut file = self
                        .session
                        .open_with_flags(&part, OpenFlags::WRITE)
                        .await
                        .map_err(|e| TransferError::failed("reopen staged remote file", e))?;
                    if offset > 0 {
                        local
                            .seek(SeekFrom::Start(offset))
                            .await
                            .map_err(|e| TransferError::failed("seek local source", e))?;
                        file.seek(SeekFrom::Start(offset))
                            .await
                            .map_err(|e| TransferError::failed("seek staged remote file", e))?;
                    }
                    file
                }
                _ => {
                    let mut attrs = FileAttributes::empty();
                    attrs.permissions = Some(0o600);
                    self.session
                        .open_with_flags_and_attributes(
                            &part,
                            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                            attrs,
                        )
                        .await
                        .map_err(|e| TransferError::failed("create staged remote file", e))?
                }
            }
        } else {
            let mut attrs = FileAttributes::empty();
            attrs.permissions = Some(0o600);
            self.session
                .open_with_flags_and_attributes(
                    &part,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                    attrs,
                )
                .await
                .map_err(|e| TransferError::failed("create staged remote file", e))?
        };

        options.progress.fetch_add(offset, Ordering::Relaxed);
        let write_result = async {
            options.copy(&mut local, &mut remote).await?;
            if sync_file {
                options
                    .until_cancelled("sync remote file", remote.sync_all())
                    .await?;
            }
            Ok(())
        }
        .await;
        let close_result = remote.close().await;
        write_result?;
        close_result.map_err(|e| TransferError::failed("close staged remote file", e))?;
        self.verify_remote_file(&part, fingerprint.size).await?;
        Ok(part)
    }

    async fn write_remote_resumable(
        &self,
        source: &mut tokio::fs::File,
        destination: &str,
        options: &TransferCopy,
        fingerprint: FileFingerprint,
        resume: Option<&UploadFileCheckpoint>,
        publish: bool,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let name = destination.rsplit('/').next().unwrap_or_default();
        if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
            return Err(TransferError::Failed("invalid remote filename".into()));
        }
        let prefix = &destination[..destination.len() - name.len()];

        let (part, start_offset, mut remote) = if let Some(cp) = resume {
            if cp.source != fingerprint || cp.offset > fingerprint.size {
                let _ = self.session.remove_file(&cp.remote_part).await;
                return Err(TransferError::InvalidCheckpoint);
            }
            let remote_attrs = match self.session.symlink_metadata(&cp.remote_part).await {
                Ok(attrs) if attrs.is_regular() => attrs,
                Ok(_) | Err(_) => {
                    let _ = self.session.remove_file(&cp.remote_part).await;
                    return Err(TransferError::InvalidCheckpoint);
                }
            };
            let remote_size = remote_attrs.size.unwrap_or(0);
            if remote_size > fingerprint.size {
                let _ = self.session.remove_file(&cp.remote_part).await;
                return Err(TransferError::InvalidCheckpoint);
            }
            let mut file = self
                .session
                .open_with_flags(&cp.remote_part, OpenFlags::WRITE)
                .await
                .map_err(|e| TransferError::failed("open partial remote upload", e))?;
            source
                .seek(SeekFrom::Start(remote_size))
                .await
                .map_err(|e| TransferError::failed("seek local upload source", e))?;
            file.seek(SeekFrom::Start(remote_size))
                .await
                .map_err(|e| TransferError::failed("seek partial remote upload", e))?;
            options.progress.store(remote_size, Ordering::Relaxed);
            (cp.remote_part.clone(), remote_size, file)
        } else {
            let part = format!("{prefix}.pipit-{}.part", Uuid::new_v4());
            let mut attributes = FileAttributes::empty();
            attributes.permissions = Some(0o600);
            options.check_cancelled()?;
            let file = self
                .session
                .open_with_flags_and_attributes(
                    &part,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                    attributes,
                )
                .await
                .map_err(|error| {
                    TransferError::failed(
                        &format!("create exclusive remote temporary file {part}"),
                        error,
                    )
                })?;
            (part, 0u64, file)
        };

        let result = async {
            options.copy(source, &mut remote).await?;
            options
                .until_cancelled("sync remote temporary file", remote.sync_all())
                .await?;
            options
                .until_cancelled("close remote temporary file", remote.close())
                .await?;
            self.verify_remote_file(&part, fingerprint.size).await?;
            if publish {
                self.commit_remote(&part, destination, name, options, None, true)
                    .await
            } else {
                Ok(committed(part.clone()))
            }
        }
        .await;

        if matches!(result, Err(TransferError::Cancelled)) && options.is_pause_requested() {
            let reported = options.progress.load(Ordering::Relaxed);
            let persisted_offset = match self.session.symlink_metadata(&part).await {
                Ok(attrs) => attrs.size.unwrap_or(reported).min(reported),
                Err(_) => reported,
            }
            .max(start_offset)
            .min(fingerprint.size);
            if persisted_offset > 0 && persisted_offset < fingerprint.size {
                return Err(TransferError::Paused(TransferCheckpoint::UploadFile(
                    UploadFileCheckpoint {
                        remote_part: part,
                        source: fingerprint,
                        offset: persisted_offset,
                    },
                )));
            }
        }

        if matches!(&result, Err(TransferError::Failed(_))) && options.resume.is_some() {
            // Preserve the remote .part file on transient network errors so the user can resume.
            let reported = options.progress.load(Ordering::Relaxed);
            let persisted_offset = match self.session.symlink_metadata(&part).await {
                Ok(attrs) => attrs.size.unwrap_or(reported).min(reported),
                Err(_) => reported,
            }
            .max(start_offset)
            .min(fingerprint.size);
            if persisted_offset > 0 && persisted_offset < fingerprint.size {
                options.emit_checkpoint(TransferCheckpoint::UploadFile(UploadFileCheckpoint {
                    remote_part: part,
                    source: fingerprint,
                    offset: persisted_offset,
                }));
                return result;
            }
        }

        if options.conflict == ConflictPolicy::Overwrite
            && matches!(&result, Ok(TransferOutcome::Committed { .. }))
        {
            return result;
        }
        let cleanup = self.session.remove_file(&part).await;
        let cleanup_error = cleanup.err().filter(|error| !remote_missing(error));
        finish_cleanup(result, part, cleanup_error)
    }

    pub(crate) async fn download_directory(
        &self,
        remote: &str,
        destination: &Path,
        options: &TransferCopy,
        total: &AtomicU64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let parent = destination
            .parent()
            .ok_or_else(|| TransferError::Failed("invalid local folder".into()))?;
        let name = destination
            .file_name()
            .ok_or_else(|| TransferError::Failed("invalid local folder name".into()))?;
        options.check_cancelled()?;
        let resume_cp = options.resume.as_ref().and_then(|r| match &r.checkpoint {
            Some(TransferCheckpoint::DownloadDirectory(cp)) => Some(cp.clone()),
            _ => None,
        });
        if resume_cp.is_none() && tokio::fs::symlink_metadata(destination).await.is_ok() {
            match options.conflict {
                ConflictPolicy::KeepBoth | ConflictPolicy::Overwrite => {}
                ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                _ => return Err(TransferError::Conflict),
            }
        }

        let caps = if options.archive_mode != DirectoryArchiveMode::Never {
            self.connection.probe_archive_capabilities().await
        } else {
            archive::RemoteArchiveCapabilities::unavailable()
        };

        // Collect remote manifest (fast `find` over exec when available, else SFTP read_dir).
        let (dirs, planned_files) = self.scan_remote_directory(remote, options, caps).await?;
        let plan = archive::plan_directory_transfer(&planned_files, options.archive_mode);
        total.store(plan.total_bytes, Ordering::Relaxed);

        // Prepare or validate local sibling staging directory (kept on pause/interruption).
        let (staging_path, mut cp) = if let Some(saved) = resume_cp {
            let saved_path = PathBuf::from(&saved.staging_path);
            let valid_dir = tokio::fs::symlink_metadata(&saved_path)
                .await
                .is_ok_and(|m| m.is_dir());
            if !valid_dir || saved.small_batch_plan_hash != plan.small_batch_plan_hash {
                let _ = tokio::fs::remove_dir_all(&saved_path).await;
                return Err(TransferError::InvalidCheckpoint);
            }
            (saved_path, saved)
        } else {
            let staging_path = parent.join(format!(".pipit-{}.part", Uuid::new_v4()));
            tokio::fs::create_dir(&staging_path)
                .await
                .map_err(|e| TransferError::failed("create temporary download folder", e))?;
            let cp = DirectoryTransferCheckpoint {
                staging_path: staging_path.display().to_string(),
                total_bytes: plan.total_bytes,
                completed_bytes: 0,
                completed_small_batches: 0,
                small_batch_plan_hash: plan.small_batch_plan_hash.clone(),
                used_archive: false,
                completed_small_files: Vec::new(),
                large_files: plan
                    .large_files
                    .iter()
                    .map(|f| LargeFileCheckpoint {
                        relative: f.relative.clone(),
                        source: FileFingerprint {
                            size: f.size,
                            mtime_secs: f.mtime_secs,
                            mtime_nanos: f.mtime_nanos,
                        },
                        completed: false,
                        upload_part: None,
                        download: None,
                    })
                    .collect(),
            };
            (staging_path, cp)
        };

        options
            .progress
            .store(cp.completed_bytes, Ordering::Relaxed);

        // Create directory skeleton first so empty folders are preserved.
        for dir_rel in &dirs {
            if let Ok(safe_rel) = archive::validate_archive_entry_path(Path::new(dir_rel)) {
                let local_dir = staging_path.join(safe_rel);
                if let Err(e) = tokio::fs::create_dir_all(&local_dir).await {
                    let _ = tokio::fs::remove_dir_all(&staging_path).await;
                    return Err(TransferError::failed("create local subfolder", e));
                }
            }
        }

        let use_archive_stream = plan.use_archive && caps.can_download_archive();
        if plan.use_archive && !caps.can_download_archive() {
            options.set_mode(TransferMode::ArchiveFallback);
        } else if use_archive_stream {
            options.set_mode(TransferMode::ArchiveStream);
            cp.used_archive = true;
        } else {
            options.set_mode(TransferMode::Standard);
        }

        let result: Result<(), TransferError> = async {
            if use_archive_stream {
                let start_batch = cp.completed_small_batches as usize;
                for (batch_idx, batch) in plan.small_batches.iter().enumerate().skip(start_batch) {
                    options.check_cancelled()?;
                    let codec = plan.should_compress_batch(batch, caps.compression);
                    let null_delimited = caps.tar_supports_null
                        || batch.files.iter().all(|f| !f.relative.contains('\n'));
                    let stdin_payload = if caps.tar_supports_null {
                        let mut buf = Vec::new();
                        for f in &batch.files {
                            buf.extend_from_slice(f.relative.as_bytes());
                            buf.push(0);
                        }
                        buf
                    } else if null_delimited {
                        let mut buf = Vec::new();
                        for f in &batch.files {
                            buf.extend_from_slice(f.relative.as_bytes());
                            buf.push(b'\n');
                        }
                        buf
                    } else {
                        return Err(TransferError::Failed(
                            "remote tar does not support --null for filenames containing newlines"
                                .into(),
                        ));
                    };
                    let cmd = archive::create_command(remote, codec, caps.tar_supports_null);
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    let cancel_flag_dec = Arc::clone(&cancel_flag);
                    let cancel_watch = options.cancel.clone();
                    let cancel_flag_watch = Arc::clone(&cancel_flag);
                    let watcher = tokio::spawn(async move {
                        cancel_watch.cancelled().await;
                        cancel_flag_watch.store(true, Ordering::Release);
                    });

                    let stage_clone = staging_path.clone();
                    let progress_arc = Arc::clone(&options.progress);
                    let dec_task = tokio::task::spawn_blocking(move || {
                        archive::decode_tar_batch_blocking(
                            &stage_clone,
                            codec,
                            archive::ChannelSyncReader::new(rx, cancel_flag_dec.clone()),
                            &progress_arc,
                            &cancel_flag_dec,
                        )
                    });
                    let exec_res = self
                        .connection
                        .exec_stream_download(&cmd, stdin_payload, tx, &options.cancel)
                        .await;
                    let dec_res = dec_task.await;
                    watcher.abort();
                    exec_res.map_err(|e| {
                        if options.cancel.is_cancelled() {
                            TransferError::Cancelled
                        } else {
                            TransferError::Failed(e.to_string())
                        }
                    })?;
                    match dec_res {
                        Ok(Ok(count)) => {
                            if count < batch.files.len() {
                                return Err(TransferError::Failed(format!(
                                    "archive batch incomplete: expected {} files, extracted {count}",
                                    batch.files.len()
                                )));
                            }
                        }
                        Ok(Err(e)) => {
                            return Err(if options.cancel.is_cancelled() {
                                TransferError::Cancelled
                            } else {
                                TransferError::failed("extract remote archive batch", e)
                            });
                        }
                        Err(e) => {
                            return Err(TransferError::failed("archive decoder task failed", e));
                        }
                    }
                    cp.completed_small_batches = (batch_idx + 1) as u32;
                    cp.completed_bytes = cp.completed_bytes.saturating_add(batch.total_bytes);
                    options.progress.store(cp.completed_bytes, Ordering::Relaxed);
                    options.emit_checkpoint(TransferCheckpoint::DownloadDirectory(cp.clone()));
                }
            } else {
                // Pure SFTP fallback path for small files with file-level resume.
                let done_set: std::collections::HashSet<String> =
                    cp.completed_small_files.iter().cloned().collect();
                let mut files_since_checkpoint = 0usize;
                let mut last_checkpoint = Instant::now();
                for batch in &plan.small_batches {
                    for file in &batch.files {
                        if done_set.contains(&file.relative) {
                            continue;
                        }
                        options.check_cancelled()?;
                        let source = format!("{}/{}", remote.trim_end_matches('/'), file.relative);
                        let target = staging_path.join(
                            archive::validate_archive_entry_path(Path::new(&file.relative))
                                .map_err(TransferError::Failed)?,
                        );
                        if let Some(p) = target.parent() {
                            tokio::fs::create_dir_all(p)
                                .await
                                .map_err(|e| TransferError::failed("create local subfolder", e))?;
                        }
                        let mut file_options = options.clone();
                        file_options.conflict = ConflictPolicy::Overwrite;
                        file_options.download = None;
                        file_options.resume = None;
                        self.download(&source, &target, &file_options).await?;
                        cp.completed_small_files.push(file.relative.clone());
                        cp.completed_bytes = cp.completed_bytes.saturating_add(file.size);
                        options.progress.store(cp.completed_bytes, Ordering::Relaxed);
                        files_since_checkpoint += 1;
                        if files_since_checkpoint >= CHECKPOINT_FILE_INTERVAL
                            || last_checkpoint.elapsed() >= CHECKPOINT_TIME_INTERVAL
                        {
                            options.emit_checkpoint(TransferCheckpoint::DownloadDirectory(
                                cp.clone(),
                            ));
                            files_since_checkpoint = 0;
                            last_checkpoint = Instant::now();
                        }
                    }
                }
                if files_since_checkpoint > 0 {
                    options.emit_checkpoint(TransferCheckpoint::DownloadDirectory(cp.clone()));
                }
            }

            // Large files always use byte-level resumable single-file downloads into staging.
            for idx in 0..cp.large_files.len() {
                if cp.large_files[idx].completed {
                    continue;
                }
                options.check_cancelled()?;
                let relative = cp.large_files[idx].relative.clone();
                let large_size = cp.large_files[idx].source.size;
                let source = format!("{}/{}", remote.trim_end_matches('/'), relative);
                let target = staging_path.join(
                    archive::validate_archive_entry_path(Path::new(&relative))
                        .map_err(TransferError::Failed)?,
                );
                if let Some(p) = target.parent() {
                    tokio::fs::create_dir_all(p)
                        .await
                        .map_err(|e| TransferError::failed("create local subfolder", e))?;
                }
                let file_progress = Arc::new(AtomicU64::new(0));
                let pause_flag = options
                    .resume
                    .as_ref()
                    .map(|r| Arc::clone(&r.pause))
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                let file_options = TransferCopy {
                    progress: Arc::clone(&file_progress),
                    cancel: options.cancel.clone(),
                    conflict: ConflictPolicy::Overwrite,
                    download: Some(DownloadControl {
                        checkpoint: cp.large_files[idx].download.clone(),
                        pause: pause_flag,
                    }),
                    resume: None,
                    archive_mode: DirectoryArchiveMode::Never,
                    mode_sink: None,
                    max_sub_concurrency: 1,
                    parent_progress: Some((Arc::clone(&options.progress), cp.completed_bytes)),
                };
                match self.download(&source, &target, &file_options).await {
                    Ok(_) => {
                        cp.large_files[idx].completed = true;
                        cp.large_files[idx].download = None;
                        cp.completed_bytes = cp.completed_bytes.saturating_add(large_size);
                        options.progress.store(cp.completed_bytes, Ordering::Relaxed);
                        options.emit_checkpoint(TransferCheckpoint::DownloadDirectory(cp.clone()));
                    }
                    Err(TransferError::PausedDownload(file_cp)) => {
                        cp.large_files[idx].download = Some(file_cp);
                        return Err(TransferError::Cancelled);
                    }
                    Err(TransferError::InvalidCheckpoint) => {
                        cp.large_files[idx].download = None;
                        return Err(TransferError::InvalidCheckpoint);
                    }
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        }
        .await;

        if let Err(err) = result {
            if matches!(err, TransferError::Cancelled) && options.is_pause_requested() {
                return Err(TransferError::Paused(
                    TransferCheckpoint::DownloadDirectory(cp),
                ));
            }
            if matches!(err, TransferError::Failed(_)) && options.resume.is_some() {
                options.emit_checkpoint(TransferCheckpoint::DownloadDirectory(cp));
                return Err(err);
            }
            let _ = tokio::fs::remove_dir_all(&staging_path).await;
            return Err(err);
        }

        // Atomically commit the completed staging folder to destination.
        for number in 0..=MAX_KEEP_BOTH_NAMES {
            options.check_cancelled()?;
            let target = if number == 0 {
                destination.to_owned()
            } else {
                destination.with_file_name(copy_name(name, number, true))
            };
            match rename_directory_exclusive(&staging_path, &target) {
                Ok(()) => return Ok(committed(target.display().to_string())),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => match options.conflict {
                    ConflictPolicy::Overwrite => {
                        if !tokio::fs::symlink_metadata(&target)
                            .await
                            .is_ok_and(|m| m.is_dir())
                        {
                            let _ = tokio::fs::remove_dir_all(&staging_path).await;
                            return Err(TransferError::Failed(
                                "cannot replace a non-directory with a folder".into(),
                            ));
                        }
                        return replace_local_directory_path(&staging_path, &target);
                    }
                    ConflictPolicy::KeepBoth => continue,
                    ConflictPolicy::Skip => {
                        let _ = tokio::fs::remove_dir_all(&staging_path).await;
                        return Ok(TransferOutcome::Skipped);
                    }
                    _ => {
                        let _ = tokio::fs::remove_dir_all(&staging_path).await;
                        return Err(TransferError::Conflict);
                    }
                },
                Err(e) => {
                    let _ = tokio::fs::remove_dir_all(&staging_path).await;
                    return Err(TransferError::failed("commit download folder", e));
                }
            }
        }
        let _ = tokio::fs::remove_dir_all(&staging_path).await;
        Err(TransferError::Conflict)
    }

    async fn scan_remote_directory(
        &self,
        remote: &str,
        options: &TransferCopy,
        caps: archive::RemoteArchiveCapabilities,
    ) -> Result<(Vec<String>, Vec<archive::PlannedFile>), TransferError> {
        if caps.has_find {
            let cmd = archive::find_manifest_command(remote);
            if let Ok(bytes) = self
                .connection
                .exec_raw_stdout_checked(&cmd, 64 * 1024 * 1024, &options.cancel)
                .await
                && let Ok(items) = archive::parse_remote_find_manifest(&bytes)
            {
                let mut dirs = Vec::new();
                let mut files = Vec::new();
                for item in items {
                    match item {
                        archive::RemoteManifestItem::Directory { relative } => dirs.push(relative),
                        archive::RemoteManifestItem::File {
                            relative,
                            size,
                            mtime_secs,
                            mtime_nanos,
                        } => files.push(archive::PlannedFile {
                            relative,
                            size,
                            mtime_secs,
                            mtime_nanos,
                        }),
                    }
                }
                dirs.sort();
                return Ok((dirs, files));
            }
            options.check_cancelled()?;
        }

        // Fallback to SFTP recursive read_dir.
        let mut pending = vec![(remote.to_owned(), String::new())];
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        while let Some((path, rel_prefix)) = pending.pop() {
            let attrs = options
                .until_cancelled(
                    "inspect remote folder",
                    self.session.symlink_metadata(&path),
                )
                .await?;
            if !attrs.file_type().is_dir() {
                return Err(TransferError::Failed(format!(
                    "not a remote directory: {path}"
                )));
            }
            let children = options
                .until_cancelled("list remote folder", self.session.read_dir(&path))
                .await?;
            for child in children {
                options.check_cancelled()?;
                let child_name = child.file_name();
                if matches!(child_name.as_str(), "." | "..") {
                    continue;
                }
                let component = safe_download_name(&child_name).ok_or_else(|| {
                    TransferError::Failed("invalid filename in remote folder".into())
                })?;
                let source = format!("{}/{component}", path.trim_end_matches('/'));
                let relative = if rel_prefix.is_empty() {
                    component.to_owned()
                } else {
                    format!("{rel_prefix}/{component}")
                };
                let attrs = child.metadata();
                if attrs.file_type().is_dir() {
                    dirs.push(relative.clone());
                    pending.push((source, relative));
                } else if attrs.file_type().is_file() {
                    files.push(archive::PlannedFile {
                        relative,
                        size: attrs.size.unwrap_or(0),
                        mtime_secs: attrs.mtime.unwrap_or(0) as i64,
                        mtime_nanos: 0,
                    });
                } else {
                    return Err(TransferError::Failed(format!(
                        "folder download cannot include links or special files: {source}"
                    )));
                }
            }
        }
        dirs.sort();
        Ok((dirs, files))
    }

    pub(crate) async fn upload_directory(
        &self,
        local: &Path,
        destination: &str,
        options: &TransferCopy,
        total: &AtomicU64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let name = destination.rsplit('/').next().unwrap_or_default();
        if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
            return Err(TransferError::Failed("invalid remote folder name".into()));
        }
        let resume_cp = options.resume.as_ref().and_then(|r| match &r.checkpoint {
            Some(TransferCheckpoint::UploadDirectory(cp)) => Some(cp.clone()),
            _ => None,
        });
        let first_number = if resume_cp.is_none() {
            let Some((_, first)) = self
                .directory_upload_target(destination, options, 0)
                .await?
            else {
                return Ok(TransferOutcome::Skipped);
            };
            first
        } else {
            0
        };

        let (entries, _) = collect_upload_directory(local, options).await?;
        let mut dirs = Vec::new();
        let mut planned_files = Vec::new();
        for entry in &entries {
            if entry.directory {
                dirs.push(entry.relative.clone());
            } else if !archive::is_apple_double_path(&entry.relative) {
                let meta = upload_source_metadata(&entry.local, options).await?;
                let fp = FileFingerprint::from_std_metadata(&meta);
                planned_files.push(archive::PlannedFile {
                    relative: entry.relative.clone(),
                    size: fp.size,
                    mtime_secs: fp.mtime_secs,
                    mtime_nanos: fp.mtime_nanos,
                });
            }
        }
        dirs.sort();

        let plan = archive::plan_directory_transfer(&planned_files, options.archive_mode);
        total.store(plan.total_bytes, Ordering::Relaxed);

        let prefix = &destination[..destination.len() - name.len()];
        let caps = if options.archive_mode != DirectoryArchiveMode::Never {
            self.connection.probe_archive_capabilities().await
        } else {
            archive::RemoteArchiveCapabilities::unavailable()
        };

        let (staging, mut cp) = if let Some(saved) = resume_cp {
            let exists = self
                .session
                .symlink_metadata(&saved.staging_path)
                .await
                .is_ok_and(|m| m.is_dir());
            if !exists || saved.small_batch_plan_hash != plan.small_batch_plan_hash {
                let _ = self
                    .remove_remote_staging_fast(&saved.staging_path, caps.has_rm)
                    .await;
                return Err(TransferError::InvalidCheckpoint);
            }
            (saved.staging_path.clone(), saved)
        } else {
            let staging = format!("{prefix}.pipit-{}.part", Uuid::new_v4());
            options.check_cancelled()?;
            self.session
                .create_dir(&staging)
                .await
                .map_err(|error| TransferError::failed("create temporary remote folder", error))?;
            let cp = DirectoryTransferCheckpoint {
                staging_path: staging.clone(),
                total_bytes: plan.total_bytes,
                completed_bytes: 0,
                completed_small_batches: 0,
                small_batch_plan_hash: plan.small_batch_plan_hash.clone(),
                used_archive: false,
                completed_small_files: Vec::new(),
                large_files: plan
                    .large_files
                    .iter()
                    .map(|f| LargeFileCheckpoint {
                        relative: f.relative.clone(),
                        source: FileFingerprint {
                            size: f.size,
                            mtime_secs: f.mtime_secs,
                            mtime_nanos: f.mtime_nanos,
                        },
                        completed: false,
                        upload_part: None,
                        download: None,
                    })
                    .collect(),
            };
            (staging, cp)
        };

        options
            .progress
            .store(cp.completed_bytes, Ordering::Relaxed);

        let use_archive_stream = plan.use_archive && caps.can_upload_archive();
        if plan.use_archive && !caps.can_upload_archive() {
            options.set_mode(TransferMode::ArchiveFallback);
        } else if use_archive_stream {
            options.set_mode(TransferMode::ArchiveStream);
            cp.used_archive = true;
        } else {
            options.set_mode(TransferMode::Standard);
        }

        let result: Result<TransferOutcome<String>, TransferError> = async {
            // Ensure remote subdirectories exist (for empty folders & large file targets).
            for rel_dir in &dirs {
                options.check_cancelled()?;
                let remote_dir = format!("{staging}/{rel_dir}");
                match self.session.create_dir(&remote_dir).await {
                    Ok(()) => {}
                    Err(_)
                        if self
                            .session
                            .symlink_metadata(&remote_dir)
                            .await
                            .is_ok_and(|m| m.is_dir()) => {}
                    Err(error) => {
                        return Err(TransferError::failed(
                            &format!("create remote folder {rel_dir}"),
                            error,
                        ));
                    }
                }
            }

            if use_archive_stream {
                let start_batch = cp.completed_small_batches as usize;
                for (batch_idx, batch) in plan.small_batches.iter().enumerate().skip(start_batch) {
                    options.check_cancelled()?;
                    let codec = plan.should_compress_batch(batch, caps.compression);
                    let cmd = archive::extract_command(&staging, codec);
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    let cancel_flag_enc = Arc::clone(&cancel_flag);
                    let cancel_watch = options.cancel.clone();
                    let cancel_flag_watch = Arc::clone(&cancel_flag);
                    let watcher = tokio::spawn(async move {
                        cancel_watch.cancelled().await;
                        cancel_flag_watch.store(true, Ordering::Release);
                    });

                    let local_root = local.to_path_buf();
                    let batch_files = batch.files.clone();
                    let progress_arc = Arc::clone(&options.progress);
                    let enc_task = tokio::task::spawn_blocking(move || {
                        archive::encode_tar_batch_blocking(
                            &local_root,
                            &batch_files,
                            codec,
                            archive::ChannelSyncWriter::new(tx, cancel_flag_enc.clone()),
                            &progress_arc,
                            &cancel_flag_enc,
                        )
                    });
                    let exec_res = self
                        .connection
                        .exec_stream_upload(&cmd, rx, &options.cancel)
                        .await;
                    let enc_res = enc_task.await;
                    watcher.abort();
                    exec_res.map_err(|e| {
                        if options.cancel.is_cancelled() {
                            TransferError::Cancelled
                        } else {
                            TransferError::Failed(e.to_string())
                        }
                    })?;
                    match enc_res {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            return Err(if options.cancel.is_cancelled() {
                                TransferError::Cancelled
                            } else {
                                TransferError::failed("encode upload archive batch", e)
                            });
                        }
                        Err(e) => {
                            return Err(TransferError::failed("archive encoder task failed", e));
                        }
                    }
                    cp.completed_small_batches = (batch_idx + 1) as u32;
                    cp.completed_bytes = cp.completed_bytes.saturating_add(batch.total_bytes);
                    options
                        .progress
                        .store(cp.completed_bytes, Ordering::Relaxed);
                    options.emit_checkpoint(TransferCheckpoint::UploadDirectory(cp.clone()));
                }
            } else {
                // Pure SFTP fallback path: bounded sub-concurrency and no per-file sync_all.
                let done_set: std::collections::HashSet<String> =
                    cp.completed_small_files.iter().cloned().collect();
                let pending_small: Vec<archive::PlannedFile> = plan
                    .small_batches
                    .iter()
                    .flat_map(|b| b.files.iter().cloned())
                    .filter(|f| !done_set.contains(&f.relative))
                    .collect();
                let sub_conc = options.max_sub_concurrency.clamp(1, 4);
                let mut uploads = stream::iter(pending_small.into_iter().map(|file| {
                    let local_file = local.join(&file.relative);
                    let remote_file = format!("{staging}/{}", file.relative);
                    let file_opts = options.clone();
                    async move {
                        let fp = FileFingerprint {
                            size: file.size,
                            mtime_secs: file.mtime_secs,
                            mtime_nanos: file.mtime_nanos,
                        };
                        self.upload_file_into_staging(
                            &local_file,
                            &remote_file,
                            &file_opts,
                            fp,
                            None,
                            false,
                        )
                        .await?;
                        Ok::<archive::PlannedFile, TransferError>(file)
                    }
                }))
                .buffer_unordered(sub_conc);

                let mut files_since_checkpoint = 0usize;
                let mut last_checkpoint = Instant::now();
                while let Some(res) = uploads.next().await {
                    let file = res?;
                    cp.completed_small_files.push(file.relative);
                    cp.completed_bytes = cp.completed_bytes.saturating_add(file.size);
                    files_since_checkpoint += 1;
                    if files_since_checkpoint >= CHECKPOINT_FILE_INTERVAL
                        || last_checkpoint.elapsed() >= CHECKPOINT_TIME_INTERVAL
                    {
                        options.emit_checkpoint(TransferCheckpoint::UploadDirectory(cp.clone()));
                        files_since_checkpoint = 0;
                        last_checkpoint = Instant::now();
                    }
                }
                if files_since_checkpoint > 0 {
                    options.emit_checkpoint(TransferCheckpoint::UploadDirectory(cp.clone()));
                }
            }

            // Large files always support byte-level resume inside the shared staging folder.
            for idx in 0..cp.large_files.len() {
                if cp.large_files[idx].completed {
                    continue;
                }
                options.check_cancelled()?;
                let relative = cp.large_files[idx].relative.clone();
                let expected_source = cp.large_files[idx].source;
                let existing = cp.large_files[idx].upload_part.clone();
                let local_file = local.join(&relative);
                let remote_file = format!("{staging}/{relative}");
                let meta = upload_source_metadata(&local_file, options).await?;
                let fp = FileFingerprint::from_std_metadata(&meta);
                if fp != expected_source {
                    return Err(TransferError::InvalidCheckpoint);
                }
                let part = self
                    .upload_file_into_staging(
                        &local_file,
                        &remote_file,
                        options,
                        fp,
                        existing.as_deref(),
                        true,
                    )
                    .await;
                match part {
                    Ok(_) => {
                        cp.large_files[idx].completed = true;
                        cp.large_files[idx].upload_part = Some(remote_file);
                        cp.completed_bytes = cp.completed_bytes.saturating_add(fp.size);
                        options
                            .progress
                            .store(cp.completed_bytes, Ordering::Relaxed);
                        options.emit_checkpoint(TransferCheckpoint::UploadDirectory(cp.clone()));
                    }
                    Err(TransferError::Cancelled) if options.is_pause_requested() => {
                        cp.large_files[idx].upload_part = Some(remote_file);
                        return Err(TransferError::Cancelled);
                    }
                    Err(err) => {
                        cp.large_files[idx].upload_part = Some(remote_file);
                        return Err(err);
                    }
                }
            }

            self.publish_upload_directory(&staging, destination, options, first_number)
                .await
        }
        .await;

        if matches!(result, Ok(TransferOutcome::Committed { .. })) {
            return result;
        }
        if matches!(result, Err(TransferError::Cancelled)) && options.is_pause_requested() {
            return Err(TransferError::Paused(TransferCheckpoint::UploadDirectory(
                cp,
            )));
        }
        if matches!(result, Err(TransferError::Failed(_))) && options.resume.is_some() {
            options.emit_checkpoint(TransferCheckpoint::UploadDirectory(cp));
            return result;
        }

        let cleanup_error = self
            .remove_remote_staging_fast(&staging, caps.has_rm)
            .await
            .err();
        finish_cleanup(result, staging, cleanup_error)
    }

    async fn remove_remote_staging_fast(
        &self,
        staging: &str,
        has_rm: bool,
    ) -> Result<(), TransferError> {
        if has_rm
            && self
                .connection
                .exec_status(&archive::rm_rf_command(staging), Duration::from_secs(30))
                .await
                .is_ok()
        {
            return Ok(());
        }
        self.remove_previous_directory(staging).await
    }

    async fn directory_upload_target(
        &self,
        destination: &str,
        options: &TransferCopy,
        start: u16,
    ) -> Result<Option<(String, u16)>, TransferError> {
        for number in start..=MAX_KEEP_BOTH_NAMES {
            options.check_cancelled()?;
            let target = if number == 0 {
                destination.to_owned()
            } else {
                format!("{destination}{}", copy_suffix(number))
            };
            match self.session.symlink_metadata(&target).await {
                Err(error) if remote_missing(&error) => return Ok(Some((target, number))),
                Err(error) => return Err(TransferError::failed("check remote folder", error)),
                Ok(attrs)
                    if options.conflict == ConflictPolicy::Overwrite
                        && attrs.file_type().is_dir() =>
                {
                    return Ok(Some((target, number)));
                }
                Ok(_) => match options.conflict {
                    ConflictPolicy::KeepBoth => continue,
                    ConflictPolicy::Skip => return Ok(None),
                    ConflictPolicy::Overwrite => {
                        return Err(TransferError::Failed(
                            "cannot replace a non-directory with a folder".into(),
                        ));
                    }
                    ConflictPolicy::Ask => {
                        return Err(TransferError::Conflict);
                    }
                },
            }
        }
        Err(TransferError::Conflict)
    }

    async fn publish_upload_directory(
        &self,
        staging: &str,
        destination: &str,
        options: &TransferCopy,
        mut start: u16,
    ) -> Result<TransferOutcome<String>, TransferError> {
        while let Some((target, number)) = self
            .directory_upload_target(destination, options, start)
            .await?
        {
            options.check_cancelled()?;
            if options.conflict == ConflictPolicy::Overwrite
                && self.session.symlink_metadata(&target).await.is_ok()
            {
                return self.replace_remote_directory(staging, &target).await;
            }
            // SFTP v3 RENAME requires the destination name to be free.
            match self.session.rename(staging, &target).await {
                Ok(()) => return Ok(committed(target)),
                Err(error) => {
                    if self.session.symlink_metadata(&target).await.is_err() {
                        return Err(TransferError::failed("publish remote folder", error));
                    }
                    match options.conflict {
                        ConflictPolicy::KeepBoth => start = number + 1,
                        ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                        ConflictPolicy::Ask | ConflictPolicy::Overwrite => {
                            return Err(TransferError::Conflict);
                        }
                    }
                }
            }
        }
        Ok(TransferOutcome::Skipped)
    }

    async fn replace_remote_directory(
        &self,
        staging: &str,
        target: &str,
    ) -> Result<TransferOutcome<String>, TransferError> {
        // SFTP v3 cannot atomically exchange two populated directories. Keep the
        // old tree recoverable until the completed replacement is in place.
        let backup = format!("{staging}.previous");
        self.session
            .rename(target, &backup)
            .await
            .map_err(|e| TransferError::failed("stage previous remote folder", e))?;
        if let Err(error) = self.session.rename(staging, target).await {
            if let Err(rollback) = self.session.rename(&backup, target).await {
                return Err(TransferError::Failed(format!(
                    "publish folder: {error}; restore failed: {rollback}; original at {backup}"
                )));
            }
            return Err(TransferError::failed("publish remote folder", error));
        }
        let cleanup_warning = self
            .remove_previous_directory(&backup)
            .await
            .err()
            .map(|e| format!("previous folder at {backup}: {e}"));
        Ok(TransferOutcome::Committed {
            destination: target.into(),
            cleanup_warning,
        })
    }

    async fn remove_previous_directory(&self, root: &str) -> Result<(), TransferError> {
        let mut pending = vec![(root.to_owned(), false)];
        while let Some((path, visited)) = pending.pop() {
            if visited {
                self.session
                    .remove_dir(&path)
                    .await
                    .map_err(|e| TransferError::failed("remove previous directory", e))?;
                continue;
            }
            let attrs = self
                .session
                .symlink_metadata(&path)
                .await
                .map_err(|e| TransferError::failed("inspect previous item", e))?;
            if !attrs.file_type().is_dir() {
                self.session
                    .remove_file(&path)
                    .await
                    .map_err(|e| TransferError::failed("remove previous file", e))?;
                continue;
            }
            let children = self
                .list_dir(&path)
                .await
                .map_err(|e| TransferError::failed("list previous directory", e))?;
            pending.push((path, true));
            for child in children {
                if child.name.contains('\\') {
                    return Err(TransferError::Failed("unsafe remote path".into()));
                }
                pending.push((child.path, false));
            }
        }
        Ok(())
    }

    pub async fn read_text(&self, path: &str) -> Result<RemoteText, TransferError> {
        let attrs = self
            .session
            .symlink_metadata(path)
            .await
            .map_err(|error| TransferError::failed("inspect remote file", error))?;
        let initial = SftpRevision::from_attrs(&attrs).ok_or_else(|| {
            TransferError::Failed(
                "editing requires a regular file with modification time and size attributes".into(),
            )
        })?;
        if initial.length > MAX_EDIT_BYTES {
            return Err(TransferError::Failed(
                "the file exceeds the 4 MiB editing limit".into(),
            ));
        }
        let file = self
            .session
            .open(path)
            .await
            .map_err(|error| TransferError::failed("open remote file", error))?;
        let mut bytes = Vec::with_capacity(initial.length as usize);
        file.take(MAX_EDIT_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| TransferError::failed("read remote text", error))?;
        let last = self
            .session
            .symlink_metadata(path)
            .await
            .map_err(|error| TransferError::failed("verify remote file", error))?;
        if SftpRevision::from_attrs(&last) != Some(initial) || bytes.len() as u64 != initial.length
        {
            return Err(TransferError::RemoteChanged);
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| TransferError::Failed("remote text must be UTF-8".into()))?;
        if text.contains('\0') {
            return Err(TransferError::Failed(
                "the remote file contains binary data".into(),
            ));
        }
        Ok(RemoteText {
            text,
            revision: initial,
        })
    }

    pub async fn save_text(
        &self,
        path: &str,
        text: &str,
        policy: RemoteEditPolicy,
        cancel: CancellationToken,
    ) -> Result<(SftpRevision, Option<String>), TransferError> {
        if text.len() as u64 > MAX_EDIT_BYTES || text.contains('\0') {
            return Err(TransferError::Failed(
                "the edited file must be UTF-8 text under 4 MiB".into(),
            ));
        }
        let options = TransferCopy {
            progress: Arc::new(AtomicU64::new(0)),
            cancel,
            conflict: match policy {
                RemoteEditPolicy::Create => ConflictPolicy::Ask,
                _ => ConflictPolicy::Overwrite,
            },
            download: None,
            resume: None,
            archive_mode: DirectoryArchiveMode::Never,
            mode_sink: None,
            max_sub_concurrency: 1,
            parent_progress: None,
        };
        let (result, revision) = self
            .write_remote(&mut text.as_bytes(), path, &options, Some(policy))
            .await?;
        match result {
            TransferOutcome::Committed {
                cleanup_warning, ..
            } => Ok((
                revision.expect("an edit requires a revision before commit"),
                cleanup_warning,
            )),
            TransferOutcome::Skipped => Err(TransferError::Conflict),
        }
    }

    /// Add an explicitly selected public key to the authenticated account's authorized keys.
    pub async fn deploy_public_key(&self, public_key: &str) -> Result<bool, TransferError> {
        let home = self
            .session
            .expand_path("~")
            .await
            .map_err(|error| TransferError::failed("resolve remote home", error))?
            .filter(|home| home.starts_with('/'))
            .ok_or(TransferError::Unsupported(
                "expansion of the authenticated user's home directory",
            ))?;
        self.deploy_public_key_at(&home, public_key).await
    }

    pub(crate) async fn deploy_public_key_at(
        &self,
        home: &str,
        public_key: &str,
    ) -> Result<bool, TransferError> {
        use ssh_key::authorized_keys::Entry;

        let key = ssh_key::PublicKey::from_openssh(public_key)
            .map_err(|_| TransferError::Failed("invalid SSH public key".into()))?;
        let directory = format!("{}/.ssh", home.trim_end_matches('/'));
        match self.session.symlink_metadata(&directory).await {
            Ok(attrs) if attrs.is_dir() => {}
            Ok(_) => {
                return Err(TransferError::Failed(
                    "remote .ssh is not a regular directory".into(),
                ));
            }
            Err(error) if remote_missing(&error) => {
                self.mkdir(&directory)
                    .await
                    .map_err(|error| TransferError::failed("create remote .ssh", error))?;
            }
            Err(error) => return Err(TransferError::failed("inspect remote .ssh", error)),
        }
        self.chmod(&directory, 0o700)
            .await
            .map_err(|error| TransferError::failed("protect remote .ssh", error))?;

        let lock = format!("{directory}/.pipit-key-deployment");
        self.mkdir(&lock)
            .await
            .map_err(|error| TransferError::failed("acquire remote key deployment lock", error))?;
        let result = async {
            let path = format!("{directory}/authorized_keys");
            let (mut contents, policy) = match self.session.symlink_metadata(&path).await {
                Ok(attrs) if attrs.is_regular() => {
                    self.chmod(&path, 0o600)
                        .await
                        .map_err(|error| TransferError::failed("protect authorized_keys", error))?;
                    let original = self.read_text(&path).await?;
                    (
                        original.text,
                        RemoteEditPolicy::IfUnchanged(original.revision),
                    )
                }
                Ok(_) => {
                    return Err(TransferError::Failed(
                        "remote authorized_keys is not a regular file".into(),
                    ));
                }
                Err(error) if remote_missing(&error) => (String::new(), RemoteEditPolicy::Create),
                Err(error) => {
                    return Err(TransferError::failed(
                        "inspect remote authorized_keys",
                        error,
                    ));
                }
            };
            if contents
                .lines()
                .filter_map(|line| line.trim().parse::<Entry>().ok())
                .any(|entry| entry.public_key().key_data() == key.key_data())
            {
                return Ok(false);
            }
            if !contents.is_empty() && !contents.ends_with('\n') {
                contents.push('\n');
            }
            contents.push_str(&format!(
                "{} {}\n",
                key.algorithm().as_str(),
                key.public_key_base64()
            ));
            let (_, cleanup_warning) = self
                .save_text(&path, &contents, policy, CancellationToken::new())
                .await?;
            if let Some(warning) = cleanup_warning {
                return Err(TransferError::Failed(format!(
                    "public key installed; {warning}"
                )));
            }
            Ok(true)
        }
        .await;
        let cleanup = self.remove_dir(&lock).await;
        match (result, cleanup) {
            (result, Ok(())) => result,
            (Ok(_), Err(error)) => Err(TransferError::failed(
                "public key installed; remove remote deployment lock",
                error,
            )),
            (Err(cause), Err(cleanup)) => Err(TransferError::Cleanup {
                cause: Box::new(cause),
                part: lock,
                cleanup: cleanup.to_string(),
            }),
        }
    }

    async fn write_remote(
        &self,
        source: &mut (impl AsyncRead + Unpin),
        destination: &str,
        options: &TransferCopy,
        edit: Option<RemoteEditPolicy>,
    ) -> Result<(TransferOutcome<String>, Option<SftpRevision>), TransferError> {
        let name = destination.rsplit('/').next().unwrap_or_default();
        if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
            return Err(TransferError::Failed("invalid remote filename".into()));
        }
        let prefix = &destination[..destination.len() - name.len()];
        let part = format!("{prefix}.pipit-{}.part", Uuid::new_v4());
        let mut attributes = FileAttributes::empty();
        attributes.permissions = Some(match edit {
            Some(RemoteEditPolicy::IfUnchanged(revision) | RemoteEditPolicy::Replace(revision)) => {
                revision.permissions
            }
            _ => 0o600,
        });
        options.check_cancelled()?;
        let mut remote = self
            .session
            .open_with_flags_and_attributes(
                &part,
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                attributes,
            )
            .await
            .map_err(|error| {
                TransferError::failed(
                    &format!("create exclusive remote temporary file {part}"),
                    error,
                )
            })?;
        let mut revision = None;
        let result = async {
            options.copy(source, &mut remote).await?;
            options
                .until_cancelled("sync remote temporary file", remote.sync_all())
                .await?;
            options
                .until_cancelled("close remote temporary file", remote.close())
                .await?;
            if edit.is_some() {
                let attrs = options
                    .until_cancelled("read replacement attributes", self.session.metadata(&part))
                    .await?;
                revision = Some(SftpRevision::from_attrs(&attrs).ok_or_else(|| {
                    TransferError::Failed(
                        "the server did not provide size and modification time for the replacement"
                            .into(),
                    )
                })?);
            }
            let expected = match edit {
                Some(RemoteEditPolicy::IfUnchanged(revision)) => Some(revision),
                _ => None,
            };
            self.commit_remote(&part, destination, name, options, expected, false)
                .await
        }
        .await;
        if options.conflict == ConflictPolicy::Overwrite
            && matches!(&result, Ok(TransferOutcome::Committed { .. }))
        {
            return result.map(|outcome| (outcome, revision));
        }
        let cleanup = self.session.remove_file(&part).await;
        let cleanup_error = cleanup.err().filter(|error| !remote_missing(error));
        finish_cleanup(result, part, cleanup_error).map(|outcome| (outcome, revision))
    }

    async fn commit_remote(
        &self,
        part: &str,
        destination: &str,
        name: &str,
        options: &TransferCopy,
        expected: Option<SftpRevision>,
        allow_replace_fallback: bool,
    ) -> Result<TransferOutcome<String>, TransferError> {
        options.check_cancelled()?;
        let source = self.session.symlink_metadata(part).await.map_err(|error| {
            TransferError::failed("inspect completed remote temporary file", error)
        })?;
        let size = source.size.filter(|_| source.is_regular()).ok_or_else(|| {
            TransferError::Failed(
                "the server did not provide the completed remote file size".into(),
            )
        })?;
        if options.conflict == ConflictPolicy::Overwrite {
            let outcome = if allow_replace_fallback {
                self.replace_uploaded_remote(part, destination, options, size)
                    .await?
            } else {
                self.replace_remote(part, destination, options, expected)
                    .await?;
                committed(destination.to_owned())
            };
            self.verify_remote_file(destination, size).await?;
            self.verify_remote_moved(part).await?;
            return Ok(outcome);
        }
        let prefix = &destination[..destination.len() - name.len()];
        for number in 0..=MAX_KEEP_BOTH_NAMES {
            let target = if number == 0 {
                destination.to_owned()
            } else {
                let name = copy_name(OsStr::new(name), number, false);
                let name = name.to_string_lossy();
                format!("{prefix}{name}")
            };
            options.check_cancelled()?;
            match self.session.symlink_metadata(&target).await {
                Ok(_) => match options.conflict {
                    ConflictPolicy::Ask => return Err(TransferError::Conflict),
                    ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                    ConflictPolicy::KeepBoth => continue,
                    ConflictPolicy::Overwrite => unreachable!(),
                },
                Err(error) if remote_missing(&error) => {}
                Err(error) => {
                    return Err(TransferError::failed(
                        "check remote destination before publish",
                        error,
                    ));
                }
            }
            let published = match self.session.hardlink(part, &target).await {
                Ok(true) => match self.session.symlink_metadata(&target).await {
                    Ok(_) => {
                        self.verify_remote_file(&target, size).await?;
                        return Ok(committed(target));
                    }
                    Err(error) if remote_missing(&error) => {
                        self.verify_remote_file(part, size).await?;
                        options.check_cancelled()?;
                        self.session.rename(part, &target).await
                    }
                    Err(error) => {
                        return Err(TransferError::failed(
                            "verify SFTP hardlink destination",
                            error,
                        ));
                    }
                },
                Ok(false) => self.session.rename(part, &target).await,
                Err(SftpError::Status(status))
                    if status.status_code == StatusCode::OpUnsupported =>
                {
                    self.session.rename(part, &target).await
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Failure => {
                    match self.session.symlink_metadata(&target).await {
                        Err(error) if remote_missing(&error) => {
                            self.session.rename(part, &target).await
                        }
                        _ => Err(SftpError::Status(status)),
                    }
                }
                Err(error) => Err(error),
            };
            match published {
                Ok(()) => {
                    self.verify_remote_file(&target, size)
                        .await
                        .map_err(|error| {
                            TransferError::failed("verify SFTP rename result", error)
                        })?;
                    self.verify_remote_moved(part).await?;
                    return Ok(committed(target));
                }
                Err(SftpError::Status(status)) if status.status_code == StatusCode::Failure => {
                    match self.session.symlink_metadata(&target).await {
                        Ok(_) => match options.conflict {
                            ConflictPolicy::Ask => return Err(TransferError::Conflict),
                            ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                            ConflictPolicy::KeepBoth => continue,
                            ConflictPolicy::Overwrite => unreachable!(),
                        },
                        Err(stat_error) if remote_missing(&stat_error) => {
                            return Err(TransferError::failed(
                                "commit remote file",
                                SftpError::Status(status),
                            ));
                        }
                        Err(stat_error) => {
                            return Err(TransferError::failed(
                                "check remote destination",
                                stat_error,
                            ));
                        }
                    }
                }
                Err(SftpError::Status(status))
                    if status.status_code == StatusCode::OpUnsupported =>
                {
                    return Err(TransferError::Unsupported(
                        "atomic creation without replacement",
                    ));
                }
                Err(error) => return Err(TransferError::failed("commit remote file", error)),
            }
        }
        Err(TransferError::Conflict)
    }

    async fn verify_remote_file(&self, path: &str, size: u64) -> Result<(), TransferError> {
        let attrs = self.session.symlink_metadata(path).await.map_err(|error| {
            TransferError::failed(&format!("verify uploaded file {path}"), error)
        })?;
        if !attrs.is_regular() || attrs.size != Some(size) {
            return Err(TransferError::Failed(format!(
                "uploaded file verification failed for {path}: expected {size} bytes, got {:?}",
                attrs.size
            )));
        }
        Ok(())
    }

    async fn verify_remote_moved(&self, part: &str) -> Result<(), TransferError> {
        match self.session.symlink_metadata(part).await {
            Err(error) if remote_missing(&error) => Ok(()),
            Err(error) => Err(TransferError::failed("verify remote rename", error)),
            Ok(_) => Err(TransferError::Failed(format!(
                "the server acknowledged the rename but the temporary file still exists: {part}"
            ))),
        }
    }

    async fn replace_uploaded_remote(
        &self,
        part: &str,
        destination: &str,
        options: &TransferCopy,
        size: u64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let previous = match self.session.symlink_metadata(destination).await {
            Ok(attrs) if attrs.is_regular() => attrs,
            Ok(_) => {
                return Err(TransferError::Failed(
                    "the upload destination is not a regular file".into(),
                ));
            }
            Err(error) if remote_missing(&error) => {
                options.check_cancelled()?;
                self.session
                    .rename(part, destination)
                    .await
                    .map_err(|error| TransferError::failed("publish remote file", error))?;
                return Ok(committed(destination.to_owned()));
            }
            Err(error) => return Err(TransferError::failed("inspect upload destination", error)),
        };
        match self.replace_remote(part, destination, options, None).await {
            Ok(()) => return Ok(committed(destination.to_owned())),
            Err(TransferError::Cancelled) => return Err(TransferError::Cancelled),
            Err(error) => {
                self.verify_remote_file(part, size).await?;
                let current = self
                    .session
                    .symlink_metadata(destination)
                    .await
                    .map_err(|_| error)?;
                if !current.is_regular()
                    || current.size != previous.size
                    || current.mtime != previous.mtime
                    || current.permissions != previous.permissions
                {
                    return Err(TransferError::RemoteChanged);
                }
            }
        }
        options.check_cancelled()?;
        let backup = format!("{part}.previous");
        self.session
            .rename(destination, &backup)
            .await
            .map_err(|error| TransferError::failed("stage previous remote file", error))?;
        self.verify_remote_moved(destination)
            .await
            .map_err(|error| {
                TransferError::Failed(format!("{error}; original may be at {backup}"))
            })?;
        let publish = async {
            self.session
                .rename(part, destination)
                .await
                .map_err(|error| TransferError::failed("publish remote file", error))?;
            self.verify_remote_file(destination, size).await?;
            self.verify_remote_moved(part).await
        }
        .await;
        if let Err(error) = publish {
            if let Err(rollback) = self.session.rename(&backup, destination).await {
                return Err(TransferError::Failed(format!(
                    "{error}; restore failed: {rollback}; original at {backup}"
                )));
            }
            return Err(error);
        }
        let cleanup_warning = self
            .session
            .remove_file(&backup)
            .await
            .err()
            .map(|error| format!("previous file at {backup}: {error}"));
        Ok(TransferOutcome::Committed {
            destination: destination.to_owned(),
            cleanup_warning,
        })
    }

    async fn replace_remote(
        &self,
        part: &str,
        destination: &str,
        options: &TransferCopy,
        expected: Option<SftpRevision>,
    ) -> Result<(), TransferError> {
        let channel = options
            .until_cancelled(
                "open SFTP commit channel",
                self.connection.open_sftp_channel(),
            )
            .await?;
        let session = RawSftpSession::new(channel.into_stream());
        let version = options
            .until_cancelled("negotiate SFTP commit", session.init())
            .await?;
        if version.extensions.get(POSIX_RENAME).map(String::as_str) != Some("1") {
            return Err(TransferError::Unsupported("atomic replacement"));
        }
        let source = self
            .session
            .symlink_metadata(part)
            .await
            .map_err(|error| TransferError::failed("inspect replacement source", error))?;
        let commit_source = session
            .lstat(part)
            .await
            .map_err(|error| {
                TransferError::failed("inspect replacement source on commit channel", error)
            })?
            .attrs;
        if !commit_source.is_regular() || commit_source.size != source.size {
            return Err(TransferError::Failed(
                "the SFTP commit channel sees a different temporary file".into(),
            ));
        }
        let mut data = Vec::new();
        for path in [part, destination] {
            let length = u32::try_from(path.len())
                .map_err(|error| TransferError::failed("encode remote path", error))?;
            data.extend(length.to_be_bytes());
            data.extend(path.as_bytes());
        }
        if let Some(expected) = expected {
            let attrs = match session.lstat(destination).await {
                Ok(result) => result.attrs,
                Err(error) if remote_missing(&error) => return Err(TransferError::RemoteChanged),
                Err(error) => {
                    return Err(TransferError::failed(
                        "verify remote revision before replacement",
                        error,
                    ));
                }
            };
            if SftpRevision::from_attrs(&attrs) != Some(expected) {
                return Err(TransferError::RemoteChanged);
            }
        }
        options.check_cancelled()?;
        // Once submitted, wait for the server's decision before reporting the result.
        match session.extended(POSIX_RENAME, data).await {
            Ok(Packet::Status(status)) if status.status_code == StatusCode::Ok => Ok(()),
            Ok(Packet::Status(status)) => Err(TransferError::failed(
                "replace remote file",
                SftpError::Status(status),
            )),
            Ok(_) => Err(TransferError::Failed(
                "unexpected SFTP replacement response".into(),
            )),
            Err(error) => Err(TransferError::failed(
                "remote replacement result is unknown",
                error,
            )),
        }
    }
}

struct UploadDirectoryEntry {
    local: PathBuf,
    relative: String,
    directory: bool,
}

async fn upload_source_metadata(
    path: &Path,
    options: &TransferCopy,
) -> Result<std::fs::Metadata, TransferError> {
    let metadata = options
        .until_cancelled("inspect local source", tokio::fs::symlink_metadata(path))
        .await?;
    let link = metadata.is_symlink();
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        link || metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    if link || (!metadata.is_dir() && !metadata.is_file()) {
        return Err(TransferError::Failed(format!(
            "folder upload cannot read links or special files: {}",
            path.display()
        )));
    }
    Ok(metadata)
}

async fn collect_upload_directory(
    source: &Path,
    options: &TransferCopy,
) -> Result<(Vec<UploadDirectoryEntry>, u64), TransferError> {
    let mut pending = vec![(source.to_path_buf(), String::new())];
    let mut entries = Vec::new();
    let mut total = 0u64;
    while let Some((local, relative)) = pending.pop() {
        let metadata = upload_source_metadata(&local, options).await?;
        let directory = metadata.is_dir();
        if directory {
            let mut children = options
                .until_cancelled("read local folder", tokio::fs::read_dir(&local))
                .await?;
            while let Some(child) = options
                .until_cancelled("list local folder", children.next_entry())
                .await?
            {
                let name = child.file_name();
                let name = name
                    .to_str()
                    .filter(|name| !name.contains(['\\', '\0']))
                    .ok_or_else(|| {
                        TransferError::Failed(format!(
                            "invalid Unicode name: {}",
                            child.path().display()
                        ))
                    })?;
                let path = if relative.is_empty() {
                    name.to_owned()
                } else {
                    format!("{relative}/{name}")
                };
                pending.push((child.path(), path));
            }
        } else {
            if relative.is_empty() {
                return Err(TransferError::Failed(
                    "the upload source must be a folder".into(),
                ));
            }
            total = total.saturating_add(metadata.len());
        }
        if !relative.is_empty() {
            entries.push(UploadDirectoryEntry {
                local,
                relative,
                directory,
            });
        }
    }
    Ok((entries, total))
}

pub fn safe_download_name(name: &str) -> Option<&str> {
    if name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
        return None;
    }
    #[cfg(windows)]
    {
        let device = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (device.len() == 4
                && (device.starts_with("COM") || device.starts_with("LPT"))
                && matches!(device.as_bytes()[3], b'1'..=b'9'));
        if reserved
            || name.ends_with([' ', '.'])
            || name.contains([':', '*', '?', '"', '<', '>', '|'])
            || name.chars().any(char::is_control)
        {
            return None;
        }
    }
    let path = Path::new(name);
    (path.file_name().and_then(|value| value.to_str()) == Some(name)).then_some(name)
}

fn rename_directory_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
    }
    #[cfg(windows)]
    {
        std::fs::rename(from, to)
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "android",
        windows
    )))]
    {
        Err(std::io::Error::new(
            ErrorKind::Unsupported,
            "exclusive directory rename unavailable",
        ))
    }
}

async fn download_to_local(
    source: &mut (impl AsyncRead + Unpin),
    destination: &Path,
    options: &TransferCopy,
    revision: Option<SftpRevision>,
) -> Result<TransferOutcome<PathBuf>, TransferError> {
    let name = destination
        .file_name()
        .ok_or_else(|| TransferError::Failed("invalid local filename".into()))?;
    options.check_cancelled()?;
    let checkpoint = options
        .download
        .as_ref()
        .and_then(|control| control.checkpoint.as_ref());
    let part_id = checkpoint.map_or_else(Uuid::new_v4, |checkpoint| checkpoint.part);
    let part = download_part(destination, part_id);
    let mut local = if let Some(checkpoint) = checkpoint {
        match open_download_checkpoint(source, &part, checkpoint, options, revision).await {
            Ok(file) => file,
            Err(error) => {
                if matches!(error, TransferError::InvalidCheckpoint) {
                    let cleanup = tokio::fs::remove_file(&part)
                        .await
                        .err()
                        .filter(|error| error.kind() != ErrorKind::NotFound);
                    return finish_cleanup(Err(error), part.display().to_string(), cleanup);
                }
                return Err(error);
            }
        }
    } else {
        let mut open = tokio::fs::OpenOptions::new();
        open.create_new(true).write(true).read(true);
        #[cfg(unix)]
        open.mode(0o600);
        open.open(&part).await.map_err(|error| {
            TransferError::failed("create exclusive local temporary file", error)
        })?
    };
    let written = async {
        options.copy(source, &mut local).await?;
        options
            .until_cancelled("sync local temporary file", local.sync_all())
            .await
    }
    .await;
    if matches!(written, Err(TransferError::Cancelled))
        && options
            .download
            .as_ref()
            .is_some_and(|control| control.pause.load(Ordering::Acquire))
        && let Some(revision) = revision
        && let Ok(checkpoint) = checkpoint_partial(&mut local, part_id, revision, options).await
    {
        return Err(TransferError::PausedDownload(checkpoint));
    }
    drop(local);
    let result = match written {
        Ok(())
            if revision.is_some_and(|revision| {
                options.progress.load(Ordering::Relaxed) != revision.length
            }) =>
        {
            Err(TransferError::Failed(
                "the remote source size changed during download".into(),
            ))
        }
        Ok(()) => commit_local(&part, destination, name, options).await,
        Err(error) => Err(error),
    };
    if matches!(&result, Ok(TransferOutcome::Committed { .. }))
        && options.conflict == ConflictPolicy::Overwrite
    {
        return result;
    }
    let cleanup = tokio::fs::remove_file(&part).await;
    let error = cleanup
        .err()
        .filter(|error| error.kind() != ErrorKind::NotFound);
    finish_cleanup(result, part.display().to_string(), error)
}

fn download_part(destination: &Path, id: Uuid) -> PathBuf {
    destination.with_file_name(format!(".pipit-{id}.part"))
}

async fn open_download_checkpoint(
    source: &mut (impl AsyncRead + Unpin),
    part: &Path,
    checkpoint: &DownloadCheckpoint,
    options: &TransferCopy,
    revision: Option<SftpRevision>,
) -> Result<tokio::fs::File, TransferError> {
    if Some(checkpoint.revision) != revision
        || checkpoint.offset == 0
        || checkpoint.offset >= checkpoint.revision.length
    {
        return Err(TransferError::InvalidCheckpoint);
    }
    let metadata = tokio::fs::symlink_metadata(part)
        .await
        .map_err(|_| TransferError::InvalidCheckpoint)?;
    if !metadata.is_file() || metadata.len() != checkpoint.offset {
        return Err(TransferError::InvalidCheckpoint);
    }
    let mut local = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(part)
        .await
        .map_err(|error| TransferError::failed("open saved partial download", error))?;
    let local_hash = options
        .until_cancelled(
            "verify local checkpoint",
            hash_prefix(&mut local, checkpoint.offset),
        )
        .await?;
    if local_hash != checkpoint.digest {
        return Err(TransferError::InvalidCheckpoint);
    }
    let remote_hash = options
        .until_cancelled(
            "verify remote checkpoint",
            hash_prefix(source, checkpoint.offset),
        )
        .await?;
    if remote_hash != checkpoint.digest {
        return Err(TransferError::InvalidCheckpoint);
    }
    options.set_progress(checkpoint.offset);
    Ok(local)
}

async fn checkpoint_partial(
    file: &mut tokio::fs::File,
    part: Uuid,
    revision: SftpRevision,
    options: &TransferCopy,
) -> std::io::Result<DownloadCheckpoint> {
    use tokio::io::AsyncSeekExt;
    let offset = options.progress.load(Ordering::Relaxed);
    if offset == 0 || offset >= revision.length {
        return Err(std::io::Error::other("no partial bytes to retain"));
    }
    file.flush().await?;
    file.set_len(offset).await?;
    file.sync_all().await?;
    file.seek(std::io::SeekFrom::Start(0)).await?;
    let digest = hash_prefix(file, offset).await?;
    Ok(DownloadCheckpoint {
        part,
        revision,
        offset,
        digest,
    })
}

async fn hash_prefix(
    reader: &mut (impl AsyncRead + Unpin),
    mut prefix: u64,
) -> std::io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK_SIZE];
    while prefix != 0 {
        let length = prefix.min(CHUNK_SIZE as u64) as usize;
        reader.read_exact(&mut buffer[..length]).await?;
        hash.update(&buffer[..length]);
        prefix -= length as u64;
    }
    Ok(hash.finalize().into())
}

async fn commit_local(
    part: &Path,
    destination: &Path,
    name: &OsStr,
    options: &TransferCopy,
) -> Result<TransferOutcome<PathBuf>, TransferError> {
    options.check_cancelled()?;
    if options.conflict == ConflictPolicy::Overwrite {
        tokio::fs::rename(part, destination)
            .await
            .map_err(|error| TransferError::failed("replace local file atomically", error))?;
        return Ok(committed(destination.to_path_buf()));
    }
    for number in 0..=MAX_KEEP_BOTH_NAMES {
        let target = if number == 0 {
            destination.to_path_buf()
        } else {
            destination.with_file_name(copy_name(name, number, false))
        };
        options.check_cancelled()?;
        match tokio::fs::hard_link(part, &target).await {
            Ok(()) => return Ok(committed(target)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => match options.conflict {
                ConflictPolicy::Ask => return Err(TransferError::Conflict),
                ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                ConflictPolicy::KeepBoth => continue,
                ConflictPolicy::Overwrite => unreachable!(),
            },
            Err(error) => {
                return Err(TransferError::failed(
                    "commit local file without replacement",
                    error,
                ));
            }
        }
    }
    Err(TransferError::Conflict)
}

fn copy_suffix(number: u16) -> String {
    let timestamp = chrono::Local::now().format("_%Y%m%d_%H%M%S").to_string();
    if number == 1 {
        timestamp
    } else {
        format!("{timestamp}_{number}")
    }
}

fn copy_name(name: &OsStr, number: u16, directory: bool) -> OsString {
    let path = Path::new(name);
    let mut result = if directory {
        name
    } else {
        path.file_stem().unwrap_or(name)
    }
    .to_owned();
    result.push(copy_suffix(number));
    if !directory && let Some(extension) = path.extension() {
        result.push(".");
        result.push(extension);
    }
    result
}

fn replace_local_directory(
    staging: tempfile::TempDir,
    target: &Path,
) -> Result<TransferOutcome<String>, TransferError> {
    let outcome = replace_local_directory_path(staging.path(), target);
    let _ = staging.keep();
    outcome
}

fn replace_local_directory_path(
    staging: &Path,
    target: &Path,
) -> Result<TransferOutcome<String>, TransferError> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, staging, CWD, target, RenameFlags::EXCHANGE)
            .map_err(|e| TransferError::failed("exchange local directories", e))?;
        let cleanup_warning = std::fs::remove_dir_all(staging)
            .err()
            .map(|e| format!("previous folder at {}: {e}", staging.display()));
        Ok(TransferOutcome::Committed {
            destination: target.display().to_string(),
            cleanup_warning,
        })
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
    {
        let backup = staging.with_extension("previous");
        rename_directory_exclusive(target, &backup)
            .map_err(|e| TransferError::failed("stage previous folder", e))?;
        if let Err(e) = rename_directory_exclusive(staging, target) {
            rename_directory_exclusive(&backup, target).map_err(|err| {
                TransferError::failed(&format!("original at {}", backup.display()), err)
            })?;
            return Err(TransferError::failed("publish local folder", e));
        }
        let cleanup_warning = std::fs::remove_dir_all(&backup)
            .err()
            .map(|e| format!("previous folder at {}: {e}", backup.display()));
        Ok(TransferOutcome::Committed {
            destination: target.display().to_string(),
            cleanup_warning,
        })
    }
}

fn remote_missing(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile)
}

fn committed<T>(destination: T) -> TransferOutcome<T> {
    TransferOutcome::Committed {
        destination,
        cleanup_warning: None,
    }
}

fn finish_cleanup<T>(
    result: Result<TransferOutcome<T>, TransferError>,
    part: String,
    cleanup: Option<impl std::fmt::Display>,
) -> Result<TransferOutcome<T>, TransferError> {
    let Some(cleanup) = cleanup else {
        return result;
    };
    match result {
        Ok(TransferOutcome::Committed { destination, .. }) => Ok(TransferOutcome::Committed {
            destination,
            cleanup_warning: Some(format!("could not remove {part}: {cleanup}")),
        }),
        other => {
            let cause = other
                .err()
                .unwrap_or_else(|| TransferError::Failed("transfer skipped".into()));
            Err(TransferError::Cleanup {
                cause: Box::new(cause),
                part,
                cleanup: cleanup.to_string(),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Local-Edit-Then-Auto-Upload Watcher (`notify` + 400ms debounce + hash dedup)
// ---------------------------------------------------------------------------

/// Watches a local temp file's parent directory so atomic-rename saves (vim, VS Code, Zed)
/// trigger a debounced upload callback only when file content actually changed.
pub struct LocalEditWatcher {
    _watcher: RecommendedWatcher,
}

impl LocalEditWatcher {
    pub fn watch<F>(file_path: PathBuf, debounce: Duration, on_modified: F) -> CoreResult<Self>
    where
        F: Fn(PathBuf) + Send + 'static,
    {
        let parent = file_path
            .parent()
            .ok_or_else(|| CoreError::Transport("watch file has no parent dir".to_string()))?
            .to_path_buf();
        let target_name = file_path
            .file_name()
            .map(|n| n.to_os_string())
            .ok_or_else(|| CoreError::Transport("watch file has no filename".to_string()))?;

        let mut last_hash = hash_file(&file_path);
        let (signal, changes) = std::sync::mpsc::sync_channel(1);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(ev) = res else { return };
            if ev
                .paths
                .iter()
                .any(|p| p.file_name().is_some_and(|n| n == target_name))
            {
                let _ = signal.try_send(());
            }
        })
        .map_err(|e| CoreError::Transport(format!("create file watcher: {e}")))?;

        watcher
            .watch(&parent, RecursiveMode::NonRecursive)
            .map_err(|e| CoreError::Transport(format!("watch parent dir: {e}")))?;
        std::thread::Builder::new()
            .name("pipit-local-edit".into())
            .spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                while changes.recv().is_ok() {
                    loop {
                        match changes.recv_timeout(debounce) {
                            Ok(()) => continue,
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    let hash = hash_file(&file_path);
                    if hash.is_some() && hash != last_hash {
                        last_hash = hash;
                        on_modified(file_path.clone());
                    }
                }
            })
            .map_err(|error| CoreError::Transport(format!("start file watcher: {error}")))?;

        Ok(Self { _watcher: watcher })
    }
}

fn hash_file(path: &Path) -> Option<[u8; 32]> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::pin::Pin;
    use std::sync::atomic::AtomicBool;
    use std::task::{Context, Poll};

    use tempfile::tempdir;
    use tokio::io::ReadBuf;

    use super::*;

    fn copy_options(conflict: ConflictPolicy) -> TransferCopy {
        TransferCopy {
            progress: Arc::new(AtomicU64::new(0)),
            cancel: CancellationToken::new(),
            conflict,
            download: None,
            resume: None,
            archive_mode: DirectoryArchiveMode::Never,
            mode_sink: None,
            max_sub_concurrency: 1,
            parent_progress: None,
        }
    }

    #[tokio::test]
    async fn download_bridges_live_progress_to_parent_counter() {
        let dir = tempdir().unwrap();
        let destination = dir.path().join("large.bin");
        let parent_progress = Arc::new(AtomicU64::new(100));
        let mut options = copy_options(ConflictPolicy::Overwrite);
        options.parent_progress = Some((Arc::clone(&parent_progress), 100));
        let payload = b"hello world!";
        download_to_local(&mut payload.as_slice(), &destination, &options, None)
            .await
            .unwrap();
        assert_eq!(
            options.progress.load(Ordering::Relaxed),
            payload.len() as u64
        );
        assert_eq!(
            parent_progress.load(Ordering::Relaxed),
            100 + payload.len() as u64
        );
    }

    #[tokio::test]
    async fn concurrent_keep_both_publishes_separate_numbered_files() {
        let dir = tempdir().unwrap();
        let destination = dir.path().join("archive.txt");
        std::fs::write(&destination, b"existing").unwrap();
        let first = copy_options(ConflictPolicy::KeepBoth);
        let second = copy_options(ConflictPolicy::KeepBoth);
        let mut a = &b"first"[..];
        let mut b = &b"second"[..];
        let (first_result, second_result) = tokio::join!(
            download_to_local(&mut a, &destination, &first, None),
            download_to_local(&mut b, &destination, &second, None),
        );
        let original = std::fs::read(&destination).unwrap();
        assert_eq!(original, b"existing");
        let mut names = Vec::new();
        for (result, contents) in [
            (first_result, b"first".as_slice()),
            (second_result, b"second"),
        ] {
            let TransferOutcome::Committed {
                destination,
                cleanup_warning: None,
            } = result.unwrap()
            else {
                panic!("expected a published file without a cleanup warning");
            };
            assert_eq!(std::fs::read(&destination).unwrap(), contents);
            names.push(destination);
        }
        assert_ne!(names[0], names[1]);
        for name in names {
            let name = name.file_name().unwrap().to_str().unwrap();
            let suffix = name
                .strip_prefix("archive_")
                .unwrap()
                .strip_suffix(".txt")
                .unwrap();
            chrono::NaiveDateTime::parse_from_str(suffix.trim_end_matches("_2"), "%Y%m%d_%H%M%S")
                .unwrap();
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[tokio::test]
    async fn download_commit_handles_skip_overwrite_and_failed_reads() {
        struct FailingSource(bool);
        impl AsyncRead for FailingSource {
            fn poll_read(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
                buffer: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                if self.0 {
                    return Poll::Ready(Err(io::Error::other("connection lost")));
                }
                self.0 = true;
                buffer.put_slice(b"incomplete");
                Poll::Ready(Ok(()))
            }
        }
        let dir = tempdir().unwrap();
        let destination = dir.path().join("report");
        std::fs::write(&destination, b"existing").unwrap();
        let replacement = b"replacement";
        for policy in [ConflictPolicy::Ask, ConflictPolicy::Skip] {
            let result = download_to_local(
                &mut replacement.as_slice(),
                &destination,
                &copy_options(policy),
                None,
            )
            .await;
            match policy {
                ConflictPolicy::Ask => assert!(matches!(result, Err(TransferError::Conflict))),
                ConflictPolicy::Skip => assert_eq!(result.unwrap(), TransferOutcome::Skipped),
                _ => unreachable!(),
            }
        }
        let options = copy_options(ConflictPolicy::Overwrite);
        let result =
            download_to_local(&mut FailingSource(false), &destination, &options, None).await;
        assert!(matches!(result, Err(TransferError::Failed(_))));
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(
            download_to_local(&mut replacement.as_slice(), &destination, &options, None)
                .await
                .unwrap(),
            committed(destination.clone()),
        );
        assert_eq!(std::fs::read(&destination).unwrap(), replacement);
    }

    #[tokio::test]
    async fn cancel_while_waiting_for_input_removes_partial_download() {
        let dir = tempdir().unwrap();
        let destination = dir.path().join("report");
        std::fs::write(&destination, b"existing").unwrap();
        let (mut source, mut writer) = tokio::io::duplex(64);
        writer.write_all(b"partial").await.unwrap();
        let options = copy_options(ConflictPolicy::Overwrite);
        let cancellation = async {
            while options.progress.load(Ordering::Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
            options.cancel.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                download_to_local(&mut source, &destination, &options, None),
                cancellation
            )
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(TransferError::Cancelled)));
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn local_edit_watcher_detects_atomic_rename_save() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("nginx.conf");
        std::fs::write(&target, b"worker_processes 1;\n").unwrap();

        let triggered = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&triggered);
        let _watcher =
            LocalEditWatcher::watch(target.clone(), Duration::from_millis(50), move |_| {
                flag.store(true, Ordering::SeqCst);
            })
            .unwrap();

        // Simulate vim/VS Code atomic rename save
        std::thread::sleep(Duration::from_millis(100));
        let tmp = dir.path().join(".nginx.conf.tmp");
        std::fs::write(&tmp, b"worker_processes auto;\n").unwrap();
        std::fs::rename(&tmp, &target).unwrap();

        for _ in 0..30 {
            if triggered.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            triggered.load(Ordering::SeqCst),
            "expected watcher to trigger on atomic rename save"
        );
    }

    #[tokio::test]
    async fn persisted_download_checkpoint_requires_matching_prefix_and_offset() {
        let dir = tempdir().unwrap();
        let dest = dir.path().join("report.txt");
        let revision = SftpRevision {
            modified: 1,
            length: 14,
            permissions: 0o600,
        };
        let mut first = copy_options(ConflictPolicy::Ask);
        let pause = Arc::new(AtomicBool::new(false));
        first.download = Some(DownloadControl {
            checkpoint: None,
            pause: pause.clone(),
        });
        let (mut source, mut producer) = tokio::io::duplex(32);
        producer.write_all(b"prefix ").await.unwrap();
        let pause_after_write = async {
            while first.progress.load(Ordering::Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
            pause.store(true, Ordering::Release);
            first.cancel.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                download_to_local(&mut source, &dest, &first, Some(revision)),
                pause_after_write
            )
        })
        .await
        .unwrap();
        let Err(TransferError::PausedDownload(checkpoint)) = result else {
            panic!("expected a verified partial file: {result:?}");
        };
        assert_eq!(checkpoint.offset, 7);
        assert!(!dest.exists());
        let parts = checkpoint.path(&dest);
        assert_eq!(std::fs::read(&parts).unwrap(), b"prefix ");

        let mut resumed = copy_options(ConflictPolicy::Ask);
        resumed.download = Some(DownloadControl {
            checkpoint: Some(
                serde_json::from_slice(&serde_json::to_vec(&checkpoint).unwrap()).unwrap(),
            ),
            pause: Arc::new(AtomicBool::new(false)),
        });
        assert_eq!(
            download_to_local(
                &mut b"prefix suffix!".as_slice(),
                &dest,
                &resumed,
                Some(revision)
            )
            .await
            .unwrap(),
            committed(dest.clone()),
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"prefix suffix!");
        assert!(!parts.exists());

        std::fs::write(&parts, b"prefix ").unwrap();
        let error = download_to_local(
            &mut b"change suffix!".as_slice(),
            &dest,
            &resumed,
            Some(revision),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, TransferError::InvalidCheckpoint));
        assert_eq!(std::fs::read(&dest).unwrap(), b"prefix suffix!");
        assert!(!parts.exists());
    }
}
