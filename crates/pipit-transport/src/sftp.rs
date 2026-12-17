use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use pipit_core::{CoreError, CoreResult};
use russh::keys::{PublicKeyBase64, ssh_key};
use russh_sftp::client::{RawSftpSession, SftpSession, error::Error as SftpError};
use russh_sftp::protocol::{FileAttributes, OpenFlags, Packet, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::ssh::SshConnectionHandle;

const CHUNK_SIZE: usize = 64 * 1024;
const MAX_KEEP_BOTH_NAMES: u16 = 1000;
const POSIX_RENAME: &str = "posix-rename@openssh.com";
pub const MAX_EDIT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpRevision {
    modified: u32,
    length: u64,
    permissions: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone)]
pub(crate) struct DownloadControl {
    pub checkpoint: Option<DownloadCheckpoint>,
    pub pause: Arc<AtomicBool>,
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
            self.progress.fetch_add(count as u64, Ordering::Relaxed);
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
pub struct SftpService {
    session: SftpSession,
    connection: SshConnectionHandle,
}

impl SftpService {
    /// Open an `"sftp"` subsystem channel on an active `SshConnectionHandle` without re-authenticating.
    pub async fn from_ssh(conn: &SshConnectionHandle) -> CoreResult<Self> {
        let channel = conn.open_sftp_channel().await?;
        let session = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP session init failed: {e}")))?;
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

    /// Download without replacing any existing file.
    pub async fn download_file(
        &self,
        remote_path: &str,
        local_dest: &Path,
        progress: Arc<AtomicU64>,
        cancel: CancellationToken,
    ) -> CoreResult<()> {
        let options = TransferCopy {
            progress,
            cancel,
            conflict: ConflictPolicy::Ask,
            download: None,
        };
        self.download(remote_path, local_dest, &options)
            .await
            .map(|_| ())
            .map_err(|error| CoreError::Transport(error.to_string()))
    }

    /// Upload without replacing any existing file.
    pub async fn upload_file(
        &self,
        local_src: &Path,
        remote_dest: &str,
        progress: Arc<AtomicU64>,
        cancel: CancellationToken,
    ) -> CoreResult<()> {
        let options = TransferCopy {
            progress,
            cancel,
            conflict: ConflictPolicy::Ask,
            download: None,
        };
        self.upload(local_src, remote_dest, &options)
            .await
            .map(|_| ())
            .map_err(|error| CoreError::Transport(error.to_string()))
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
        if options.conflict == ConflictPolicy::Ask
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
        let mut local = options
            .until_cancelled("open local source", tokio::fs::File::open(local_src))
            .await?;
        self.write_remote(&mut local, destination, options, None)
            .await
            .map(|(outcome, _)| outcome)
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
        if tokio::fs::symlink_metadata(destination).await.is_ok() {
            match options.conflict {
                ConflictPolicy::KeepBoth | ConflictPolicy::Overwrite => {}
                ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                _ => return Err(TransferError::Conflict),
            }
        }
        // Build a private sibling tree. Never merge into pre-existing directories or follow links.
        let staging = tempfile::Builder::new()
            .prefix(".pipit-")
            .suffix(".part")
            .tempdir_in(parent)
            .map_err(|e| TransferError::failed("create temporary download folder", e))?;
        let mut pending = vec![(remote.to_owned(), staging.path().to_owned())];
        let mut files = Vec::new();
        let mut size = 0u64;
        while let Some((path, local)) = pending.pop() {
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
                let target = local.join(component);
                let attrs = child.metadata();
                if attrs.file_type().is_dir() {
                    tokio::fs::create_dir(&target)
                        .await
                        .map_err(|e| TransferError::failed("create local subfolder", e))?;
                    pending.push((source, target));
                } else if attrs.file_type().is_file() {
                    size = size.saturating_add(attrs.size.unwrap_or(0));
                    files.push((source, target));
                } else {
                    return Err(TransferError::Failed(format!(
                        "folder download cannot include links or special files: {source}"
                    )));
                }
            }
        }
        total.store(size, Ordering::Relaxed);
        let mut file_options = options.clone();
        file_options.conflict = ConflictPolicy::Ask;
        for (source, target) in files {
            let attrs = options
                .until_cancelled(
                    "inspect remote file",
                    self.session.symlink_metadata(&source),
                )
                .await?;
            if !attrs.file_type().is_file() {
                return Err(TransferError::Failed(format!(
                    "remote file changed: {source}"
                )));
            }
            match self.download(&source, &target, &file_options).await {
                Err(TransferError::Conflict) => {
                    return Err(TransferError::Failed(
                        "duplicate filename in downloaded folder".into(),
                    ));
                }
                result => {
                    result?;
                }
            }
        }
        for number in 0..=MAX_KEEP_BOTH_NAMES {
            options.check_cancelled()?;
            let target = if number == 0 {
                destination.to_owned()
            } else {
                destination.with_file_name(copy_name(name, number, true))
            };
            match rename_directory_exclusive(staging.path(), &target) {
                Ok(()) => {
                    let _ = staging.keep();
                    return Ok(committed(target.display().to_string()));
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => match options.conflict {
                    ConflictPolicy::Overwrite => {
                        if !tokio::fs::symlink_metadata(&target)
                            .await
                            .is_ok_and(|m| m.is_dir())
                        {
                            return Err(TransferError::Failed(
                                "cannot replace a non-directory with a folder".into(),
                            ));
                        }
                        return replace_local_directory(staging, &target);
                    }
                    ConflictPolicy::KeepBoth => continue,
                    ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                    _ => return Err(TransferError::Conflict),
                },
                Err(e) => return Err(TransferError::failed("commit download folder", e)),
            }
        }
        Err(TransferError::Conflict)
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
        let Some((_, first_number)) = self
            .directory_upload_target(destination, options, 0)
            .await?
        else {
            return Ok(TransferOutcome::Skipped);
        };
        let (entries, size) = collect_upload_directory(local, options).await?;
        total.store(size, Ordering::Relaxed);

        let prefix = &destination[..destination.len() - name.len()];
        let staging = format!("{prefix}.pipit-{}.part", Uuid::new_v4());
        options.check_cancelled()?;
        self.session
            .create_dir(&staging)
            .await
            .map_err(|error| TransferError::failed("create temporary remote folder", error))?;
        let mut created = Vec::new();
        let result = async {
            for entry in entries {
                options.check_cancelled()?;
                let remote = format!("{staging}/{}", entry.relative);
                if entry.directory {
                    self.session.create_dir(&remote).await.map_err(|error| {
                        TransferError::failed(
                            &format!("create remote folder {}", entry.relative),
                            error,
                        )
                    })?;
                    created.push((remote, true));
                    continue;
                }

                let metadata = upload_source_metadata(&entry.local, options).await?;
                if !metadata.is_file() {
                    return Err(TransferError::Failed(format!(
                        "the local file changed: {}",
                        entry.local.display()
                    )));
                }
                let mut local = options
                    .until_cancelled("open local source", tokio::fs::File::open(&entry.local))
                    .await?;
                let mut attributes = FileAttributes::empty();
                attributes.permissions = Some(0o600);
                let mut file = self
                    .session
                    .open_with_flags_and_attributes(
                        &remote,
                        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                        attributes,
                    )
                    .await
                    .map_err(|error| {
                        TransferError::failed(
                            &format!("create remote file {}", entry.relative),
                            error,
                        )
                    })?;
                created.push((remote, false));
                let write = async {
                    options.copy(&mut local, &mut file).await?;
                    options
                        .until_cancelled("sync remote file", file.sync_all())
                        .await
                }
                .await;
                let close = file.close().await;
                write?;
                close.map_err(|error| TransferError::failed("close remote file", error))?;
            }
            self.publish_upload_directory(&staging, destination, options, first_number)
                .await
        }
        .await;
        if matches!(result, Ok(TransferOutcome::Committed { .. })) {
            return result;
        }

        let mut cleanup_error = None;
        for (path, directory) in created.into_iter().rev().chain([(staging.clone(), true)]) {
            let cleanup = if directory {
                self.session.remove_dir(path).await
            } else {
                self.session.remove_file(path).await
            };
            if let Err(error) = cleanup
                && !remote_missing(&error)
            {
                cleanup_error.get_or_insert(error);
            }
        }
        finish_cleanup(result, staging, cleanup_error)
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
            self.commit_remote(&part, destination, name, options, expected)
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
    ) -> Result<TransferOutcome<String>, TransferError> {
        options.check_cancelled()?;
        if options.conflict == ConflictPolicy::Overwrite {
            self.replace_remote(part, destination, options, expected)
                .await?;
            return Ok(committed(destination.to_owned()));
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
            match self.session.hardlink(part, &target).await {
                Ok(true) => return Ok(committed(target)),
                Ok(false) => {
                    return Err(TransferError::Unsupported(
                        "atomic creation without replacement",
                    ));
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
    options.progress.store(checkpoint.offset, Ordering::Relaxed);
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
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, staging.path(), CWD, target, RenameFlags::EXCHANGE)
            .map_err(|e| TransferError::failed("exchange local directories", e))?;
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
    {
        let backup = staging.path().with_extension("previous");
        rename_directory_exclusive(target, &backup)
            .map_err(|e| TransferError::failed("stage previous folder", e))?;
        if let Err(e) = rename_directory_exclusive(staging.path(), target) {
            rename_directory_exclusive(&backup, target).map_err(|err| {
                TransferError::failed(&format!("original at {}", backup.display()), err)
            })?;
            return Err(TransferError::failed("publish local folder", e));
        }
        let _ = staging.keep();
        let cleanup_warning = std::fs::remove_dir_all(&backup)
            .err()
            .map(|e| format!("previous folder at {}: {e}", backup.display()));
        return Ok(TransferOutcome::Committed {
            destination: target.display().to_string(),
            cleanup_warning,
        });
    }
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        let previous = staging.path().display().to_string();
        let cleanup_warning = staging
            .close()
            .err()
            .map(|e| format!("previous folder at {previous}: {e}"));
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
        }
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
