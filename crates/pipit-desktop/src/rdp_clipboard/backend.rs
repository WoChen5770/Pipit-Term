//! `ironrdp_cliprdr` backend and raw-PDU validating SVC wrapper for PipitTerm.
//!
//! All `CliprdrBackend` callbacks are synchronous `&mut self` hooks invoked inside
//! `ActiveStage::process(...)`. Rather than blocking the Tokio event loop on OS clipboard
//! access, disk I/O, or channel sends, callbacks queue [`BackendAction`] items into
//! [`ClipboardSharedState`], which `run_rdp_client` drains immediately after each PDU step.
//!
//! [`ValidatingCliprdrClient`] wraps [`CliprdrClient`] to inspect raw `FileGroupDescriptorW`
//! payloads *before* `ironrdp-cliprdr` runs its lossy `sanitize_file_path`, ensuring traversal
//! sequences (`..\\..\\outside.txt`, `/etc/passwd`), reserved device names, and cap violations
//! abort the entire batch with zero disk writes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ironrdp::cliprdr::CliprdrClient;
use ironrdp::cliprdr::backend::CliprdrBackend;
use ironrdp::cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardFormatName, ClipboardGeneralCapabilityFlags,
    ClipboardPdu, FileContentsFlags, FileContentsRequest, FileContentsResponse, FileDescriptor,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp::core::{AsAny, encode_vec};
use ironrdp::pdu::PduResult;
use ironrdp::pdu::gcc::ChannelName;
use ironrdp::svc::{
    CompressionCondition, SvcClientProcessor, SvcMessage, SvcProcessor, SvcProcessorMessages,
};
use parking_lot::Mutex;
use pipit_core::{
    CoreResult, DesktopClipboardChannelState, DesktopClipboardDirection, DesktopClipboardEvent,
    DesktopClipboardNoticeSeverity, DesktopClipboardStatus, DesktopClipboardTransferPhase,
    DesktopClipboardTransferState, RdpClipboardFileMode, RdpClipboardMode,
    ResolvedRdpClipboardPolicy,
};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};

use crate::rdp_clipboard::bridge::{
    ClipboardChangeNotification, LocalClipboardPayload, LocalClipboardSnapshot,
};
use crate::rdp_clipboard::formats::{
    FORMAT_NAME_PNG, LOCAL_FORMAT_ID_PNG, PayloadKind, decode_cf_unicodetext, dib_to_png,
    encode_cf_unicodetext, png_to_dib, validate_png_bytes,
};
use crate::rdp_clipboard::path_guard::{
    FILE_CONTENTS_CHUNK_SIZE, FileSafetyError, FileTransferLimits, LocalFileEntry,
    StreamingByteBudget, ValidatedRemoteFileEntry, validate_remote_file_descriptors,
};
use crate::rdp_clipboard::policy::ClipboardPolicyFilter;
use crate::rdp_clipboard::staging::StagingSessionDir;

/// Default `CLIPRDR` file-transfer capabilities advertised by the client whenever the channel
/// is registered. Runtime policy still gates every direction and operation.
pub const DEFAULT_FILE_CLIPRDR_CAPABILITIES: ClipboardGeneralCapabilityFlags =
    ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
        .union(ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS)
        .union(ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED)
        .union(ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA);

const MAX_CANCELLED_SNAPSHOT_HISTORY: usize = 32;

/// Format expected for the next incoming `FormatDataResponse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingRemoteFormat {
    Text,
    ImagePng,
    ImageDib,
    ImageDibV5,
    FileList,
}

/// Snapshot of local files advertised over `CLIPRDR` (no file payload bytes buffered in RAM).
#[derive(Debug, Clone)]
pub struct LocalFileSnapshot {
    pub snapshot_id: u64,
    pub entries: Vec<LocalFileEntry>,
    pub total_files: usize,
    pub total_bytes: u64,
}

impl LocalFileSnapshot {
    pub fn descriptors(&self) -> Vec<FileDescriptor> {
        self.entries.iter().map(|e| e.descriptor.clone()).collect()
    }
}

/// Control/notification commands routed into the RDP `tokio::select!` loop.
#[derive(Debug)]
pub enum ClipboardCommand {
    LocalClipboardChanged(ClipboardChangeNotification),
    LocalSnapshotLoaded {
        snapshot: Option<LocalClipboardSnapshot>,
        force_init_list: bool,
    },
    LocalFilesPrepared {
        sequence: Option<u64>,
        result: Result<Vec<LocalFileEntry>, FileSafetyError>,
        force_init_list: bool,
    },
    LocalFileChunkRead {
        stream_id: u32,
        snapshot_id: u64,
        file_index: usize,
        file_name: String,
        offset: u64,
        expected_size: u64,
        result: Result<Vec<u8>, String>,
    },
    RemoteFileChunkWritten {
        transfer_id: u64,
        result: Result<Option<File>, String>,
    },
    ClearAdvertisedFormatList,
    CancelTransfer,
}

/// Side-effect actions queued by [`PipitCliprdrBackend`] callbacks and executed by the
/// owning session loop immediately after `ActiveStage::process(...)` returns.
#[derive(Debug)]
pub enum BackendAction {
    RequestLocalFormatList,
    InitiateCopy(Vec<ClipboardFormat>),
    InitiateFileCopy(Vec<FileDescriptor>),
    SubmitFormatData(OwnedFormatDataResponse),
    SubmitFileContents(FileContentsResponse<'static>),
    RequestFileContents(FileContentsRequest),
    InitiatePaste(ClipboardFormatId),
    WriteRemoteText(String),
    WriteRemoteImagePng(Vec<u8>),
    WriteRemoteFiles(Vec<PathBuf>),
    ReadLocalFileChunk {
        stream_id: u32,
        snapshot_id: u64,
        file_index: usize,
        file_name: String,
        path: PathBuf,
        offset: u64,
        length: u32,
        expected_size: u64,
    },
    WriteRemoteFileChunk {
        transfer_id: u64,
        file: File,
        chunk: Vec<u8>,
        is_file_done: bool,
    },
}

#[derive(Debug)]
struct ActiveUpload {
    transfer_id: u64,
    snapshot_id: u64,
    total_files: usize,
    total_bytes: u64,
    bytes_by_file: HashMap<usize, u64>,
    completed_files: HashSet<usize>,
    current_name: String,
}

#[derive(Debug)]
struct ActiveDownload {
    transfer_id: u64,
    batch_id: u64,
    batch_root: PathBuf,
    clip_data_id: Option<u32>,
    entries: Vec<ValidatedRemoteFileEntry>,
    top_level_paths: Vec<PathBuf>,
    total_regular_files: usize,
    completed_files: usize,
    total_bytes: u64,
    current_entry_idx: usize,
    current_file_offset: u64,
    current_file_target_size: Option<u64>,
    awaiting_size: bool,
    pending_stream_id: Option<u32>,
    current_open_file: Option<File>,
    budget: StreamingByteBudget,
}

#[derive(Debug)]
struct SharedInner {
    policy: ClipboardPolicyFilter,
    channel_state: DesktopClipboardChannelState,
    active_transfer: Option<DesktopClipboardTransferState>,
    negotiated_caps: ClipboardGeneralCapabilityFlags,
    client_extra_caps: ClipboardGeneralCapabilityFlags,
    local_snapshot: Option<LocalClipboardSnapshot>,
    local_file_snapshot: Option<Arc<LocalFileSnapshot>>,
    pending_files_after_ready: Option<(Option<u64>, Vec<LocalFileEntry>)>,
    locked_local_files: HashMap<u32, Arc<LocalFileSnapshot>>,
    cancelled_upload_snapshots: VecDeque<u64>,
    active_upload: Option<ActiveUpload>,
    active_download: Option<ActiveDownload>,
    raw_validated_remote_files: Option<Vec<ValidatedRemoteFileEntry>>,
    staging: Option<StagingSessionDir>,
    staging_base: Option<PathBuf>,
    last_completed_batch_id: Option<u64>,
    remote_formats: Vec<ClipboardFormat>,
    pending_paste_format: Option<PendingRemoteFormat>,
    pending_actions: VecDeque<BackendAction>,
    temp_dir: PathBuf,
    next_id: u64,
    next_stream_id: u32,
}

impl SharedInner {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn alloc_stream_id(&mut self) -> u32 {
        let id = self.next_stream_id;
        self.next_stream_id = self.next_stream_id.wrapping_add(1);
        if self.next_stream_id == 0 {
            self.next_stream_id = 1;
        }
        id
    }

    fn ensure_staging(&mut self) -> std::io::Result<&StagingSessionDir> {
        if self.staging.is_none() {
            let dir = match self.staging_base.as_deref() {
                Some(base) => StagingSessionDir::in_base(base)?,
                None => StagingSessionDir::new()?,
            };
            self.staging = Some(dir);
        }
        Ok(self.staging.as_ref().expect("staging initialized above"))
    }

    fn purge_batch_by_id(&mut self, batch_id: u64) {
        if let Some(staging) = &self.staging {
            staging.purge_batch(batch_id);
        }
    }

    fn mark_upload_snapshot_cancelled(&mut self, snapshot_id: u64) {
        if self.cancelled_upload_snapshots.contains(&snapshot_id) {
            return;
        }
        if self.cancelled_upload_snapshots.len() >= MAX_CANCELLED_SNAPSHOT_HISTORY {
            self.cancelled_upload_snapshots.pop_front();
        }
        self.cancelled_upload_snapshots.push_back(snapshot_id);
    }

    fn is_upload_snapshot_cancelled(&self, snapshot_id: u64) -> bool {
        self.cancelled_upload_snapshots.contains(&snapshot_id)
    }

    fn abort_active_download(
        &mut self,
        phase: DesktopClipboardTransferPhase,
        message: Option<String>,
    ) -> Option<DesktopClipboardTransferState> {
        let mut dl = self.active_download.take()?;
        drop(dl.current_open_file.take());
        self.purge_batch_by_id(dl.batch_id);
        let current_name = dl
            .entries
            .get(dl.current_entry_idx)
            .map(|e| e.relative_path.file_name().to_string())
            .unwrap_or_default();
        let state = DesktopClipboardTransferState {
            transfer_id: dl.transfer_id,
            direction: DesktopClipboardDirection::RemoteToLocal,
            phase,
            current_name,
            completed_files: dl.completed_files,
            total_files: dl.total_regular_files,
            transferred_bytes: dl.budget.total_written(),
            total_bytes: dl.total_bytes,
            message,
        };
        self.active_transfer = None;
        Some(state)
    }

    fn abort_active_upload(
        &mut self,
        phase: DesktopClipboardTransferPhase,
        message: Option<String>,
    ) -> Option<DesktopClipboardTransferState> {
        let up = self.active_upload.take()?;
        self.mark_upload_snapshot_cancelled(up.snapshot_id);
        let transferred_bytes = up.bytes_by_file.values().copied().sum();
        let state = DesktopClipboardTransferState {
            transfer_id: up.transfer_id,
            direction: DesktopClipboardDirection::LocalToRemote,
            phase,
            current_name: up.current_name,
            completed_files: up.completed_files.len(),
            total_files: up.total_files,
            transferred_bytes,
            total_bytes: up.total_bytes,
            message,
        };
        self.active_transfer = None;
        Some(state)
    }

    fn current_download_state(
        dl: &ActiveDownload,
        phase: DesktopClipboardTransferPhase,
        message: Option<String>,
    ) -> DesktopClipboardTransferState {
        let current_name = dl
            .entries
            .get(dl.current_entry_idx)
            .map(|e| e.relative_path.file_name().to_string())
            .or_else(|| {
                dl.entries
                    .last()
                    .map(|e| e.relative_path.file_name().to_string())
            })
            .unwrap_or_default();
        DesktopClipboardTransferState {
            transfer_id: dl.transfer_id,
            direction: DesktopClipboardDirection::RemoteToLocal,
            phase,
            current_name,
            completed_files: dl.completed_files,
            total_files: dl.total_regular_files,
            transferred_bytes: dl.budget.total_written(),
            total_bytes: dl.total_bytes,
            message,
        }
    }

    fn current_upload_state(
        up: &ActiveUpload,
        phase: DesktopClipboardTransferPhase,
        message: Option<String>,
    ) -> DesktopClipboardTransferState {
        let transferred_bytes = up.bytes_by_file.values().copied().sum();
        DesktopClipboardTransferState {
            transfer_id: up.transfer_id,
            direction: DesktopClipboardDirection::LocalToRemote,
            phase,
            current_name: up.current_name.clone(),
            completed_files: up.completed_files.len(),
            total_files: up.total_files,
            transferred_bytes,
            total_bytes: up.total_bytes,
            message,
        }
    }

    fn ensure_active_upload(
        &mut self,
        snap: &LocalFileSnapshot,
        file_name: &str,
    ) -> &mut ActiveUpload {
        let needs_new = self
            .active_upload
            .as_ref()
            .is_none_or(|up| up.snapshot_id != snap.snapshot_id);
        if needs_new {
            let transfer_id = self.alloc_id();
            self.active_upload = Some(ActiveUpload {
                transfer_id,
                snapshot_id: snap.snapshot_id,
                total_files: snap.total_files,
                total_bytes: snap.total_bytes,
                bytes_by_file: HashMap::new(),
                completed_files: HashSet::new(),
                current_name: file_name.to_string(),
            });
        }
        let up = self
            .active_upload
            .as_mut()
            .expect("upload initialized above");
        up.current_name = file_name.to_string();
        up
    }

    /// Advance the sequential remote-to-local download state machine until it either emits the
    /// next `RequestFileContents` action, completes the batch, or aborts with an error.
    fn advance_download(&mut self, events: &mut Vec<DesktopClipboardEvent>) {
        loop {
            let Some(mut dl) = self.active_download.take() else {
                return;
            };

            if !self.policy.allows_remote_to_local_files() {
                drop(dl.current_open_file.take());
                self.purge_batch_by_id(dl.batch_id);
                let state = Self::current_download_state(
                    &dl,
                    DesktopClipboardTransferPhase::Cancelled,
                    Some("Remote-to-local file transfer disabled by policy".to_string()),
                );
                self.active_transfer = None;
                events.push(DesktopClipboardEvent::TransferUpdated(state));
                return;
            }

            if dl.current_entry_idx >= dl.entries.len() {
                self.last_completed_batch_id = Some(dl.batch_id);
                let fp = file_list_fingerprint_bytes(&dl.top_level_paths);
                self.policy
                    .record_remote_write_fingerprint(PayloadKind::Files, &fp);
                let state = Self::current_download_state(
                    &dl,
                    DesktopClipboardTransferPhase::Completed,
                    None,
                );
                self.active_transfer = None;
                events.push(DesktopClipboardEvent::TransferUpdated(state));
                self.pending_actions
                    .push_back(BackendAction::WriteRemoteFiles(dl.top_level_paths));
                return;
            }

            let entry = dl.entries[dl.current_entry_idx].clone();
            if entry.is_directory {
                dl.current_entry_idx += 1;
                dl.current_file_offset = 0;
                dl.current_file_target_size = None;
                dl.awaiting_size = false;
                self.active_download = Some(dl);
                continue;
            }

            match entry.declared_size {
                None => {
                    let stream_id = self.alloc_stream_id();
                    dl.awaiting_size = true;
                    dl.current_file_offset = 0;
                    dl.current_file_target_size = None;
                    dl.pending_stream_id = Some(stream_id);
                    let req = FileContentsRequest {
                        stream_id,
                        index: entry.index as i32,
                        flags: FileContentsFlags::SIZE,
                        position: 0,
                        requested_size: 8,
                        data_id: dl.clip_data_id,
                    };
                    let state = Self::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::InProgress,
                        None,
                    );
                    self.active_transfer = Some(state.clone());
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                    self.pending_actions
                        .push_back(BackendAction::RequestFileContents(req));
                    self.active_download = Some(dl);
                    return;
                }
                Some(size) => {
                    if let Err(err) = dl.budget.begin_file(entry.index, Some(size)) {
                        self.purge_batch_by_id(dl.batch_id);
                        let msg = format!("Blocked remote file transfer: {err}");
                        let state = Self::current_download_state(
                            &dl,
                            DesktopClipboardTransferPhase::Failed,
                            Some(msg.clone()),
                        );
                        self.active_transfer = None;
                        events.push(DesktopClipboardEvent::Notice {
                            severity: DesktopClipboardNoticeSeverity::Error,
                            message: msg,
                        });
                        events.push(DesktopClipboardEvent::TransferUpdated(state));
                        return;
                    }

                    let create_res = self.ensure_staging().and_then(|staging| {
                        staging.create_safe_file(&dl.batch_root, &entry.relative_path)
                    });
                    let (_path, file) = match create_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            self.purge_batch_by_id(dl.batch_id);
                            let msg = format!("Failed creating staged file: {err}");
                            let state = Self::current_download_state(
                                &dl,
                                DesktopClipboardTransferPhase::Failed,
                                Some(msg.clone()),
                            );
                            self.active_transfer = None;
                            events.push(DesktopClipboardEvent::Notice {
                                severity: DesktopClipboardNoticeSeverity::Error,
                                message: msg,
                            });
                            events.push(DesktopClipboardEvent::TransferUpdated(state));
                            return;
                        }
                    };

                    if size == 0 {
                        // Do NOT issue RANGE with requested_size == 0 (rejected by ironrdp-cliprdr).
                        drop(file);
                        dl.completed_files += 1;
                        dl.current_entry_idx += 1;
                        let state = Self::current_download_state(
                            &dl,
                            DesktopClipboardTransferPhase::InProgress,
                            None,
                        );
                        self.active_transfer = Some(state.clone());
                        events.push(DesktopClipboardEvent::TransferUpdated(state));
                        self.active_download = Some(dl);
                        continue;
                    }

                    let chunk_len = size.min(u64::from(FILE_CONTENTS_CHUNK_SIZE)) as u32;
                    let stream_id = self.alloc_stream_id();
                    dl.current_open_file = Some(file);
                    dl.current_file_offset = 0;
                    dl.current_file_target_size = Some(size);
                    dl.awaiting_size = false;
                    dl.pending_stream_id = Some(stream_id);
                    let req = FileContentsRequest {
                        stream_id,
                        index: entry.index as i32,
                        flags: FileContentsFlags::RANGE,
                        position: 0,
                        requested_size: chunk_len,
                        data_id: dl.clip_data_id,
                    };
                    let state = Self::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::InProgress,
                        None,
                    );
                    self.active_transfer = Some(state.clone());
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                    self.pending_actions
                        .push_back(BackendAction::RequestFileContents(req));
                    self.active_download = Some(dl);
                    return;
                }
            }
        }
    }
}

/// Deterministic fingerprint input bytes for a list of local/staged file paths.
pub fn file_list_fingerprint_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, p) in paths.iter().enumerate() {
        if idx > 0 {
            out.push(0);
        }
        out.extend_from_slice(p.to_string_lossy().as_bytes());
    }
    out
}

/// Thread-safe runtime state shared between [`RdpSession`](crate::RdpSession),
/// [`PipitCliprdrBackend`], [`ValidatingCliprdrClient`], and the `run_rdp_client` event loop.
#[derive(Debug)]
pub struct ClipboardSharedState {
    inner: Mutex<SharedInner>,
    ready: AtomicBool,
    event_tx: mpsc::Sender<DesktopClipboardEvent>,
}

impl ClipboardSharedState {
    pub fn new(
        policy: ResolvedRdpClipboardPolicy,
        channel_registered: bool,
        temp_dir: PathBuf,
        event_tx: mpsc::Sender<DesktopClipboardEvent>,
    ) -> Arc<Self> {
        let channel_state = if channel_registered {
            DesktopClipboardChannelState::Pending
        } else {
            DesktopClipboardChannelState::Disabled
        };
        let extra_caps = if channel_registered {
            DEFAULT_FILE_CLIPRDR_CAPABILITIES
        } else {
            ClipboardGeneralCapabilityFlags::empty()
        };
        Arc::new(Self {
            inner: Mutex::new(SharedInner {
                policy: ClipboardPolicyFilter::new(policy, channel_registered),
                channel_state,
                active_transfer: None,
                negotiated_caps: ClipboardGeneralCapabilityFlags::empty(),
                client_extra_caps: extra_caps,
                local_snapshot: None,
                local_file_snapshot: None,
                pending_files_after_ready: None,
                locked_local_files: HashMap::new(),
                cancelled_upload_snapshots: VecDeque::new(),
                active_upload: None,
                active_download: None,
                raw_validated_remote_files: None,
                staging: None,
                staging_base: None,
                last_completed_batch_id: None,
                remote_formats: Vec::new(),
                pending_paste_format: None,
                pending_actions: VecDeque::new(),
                temp_dir,
                next_id: 1,
                next_stream_id: 1,
            }),
            ready: AtomicBool::new(false),
            event_tx,
        })
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn status(&self) -> DesktopClipboardStatus {
        let inner = self.inner.lock();
        inner
            .policy
            .snapshot_status(inner.channel_state, inner.active_transfer.clone())
    }

    pub fn policy(&self) -> ResolvedRdpClipboardPolicy {
        self.inner.lock().policy.policy()
    }

    pub fn file_transfer_limits(&self) -> FileTransferLimits {
        FileTransferLimits::from(&self.policy())
    }

    pub fn channel_registered(&self) -> bool {
        self.inner.lock().policy.channel_registered()
    }

    pub fn negotiated_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        self.inner.lock().negotiated_caps
    }

    pub fn supports_remote_file_transfer(&self) -> bool {
        self.inner
            .lock()
            .negotiated_caps
            .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
    }

    /// Update extra `CLIPRDR` capability bits advertised by the client (must be called before
    /// constructing `CliprdrClient`).
    pub fn set_client_extra_capabilities(&self, flags: ClipboardGeneralCapabilityFlags) {
        self.inner.lock().client_extra_caps = flags;
    }

    /// Override the base directory used when lazily creating the `0700` session staging directory
    /// (useful for deterministic unit/integration tests).
    pub fn set_staging_base(&self, base: PathBuf) {
        self.inner.lock().staging_base = Some(base);
    }

    /// Return the active session staging directory path, if initialized.
    pub fn staging_root(&self) -> Option<PathBuf> {
        self.inner
            .lock()
            .staging
            .as_ref()
            .map(|s| s.root().to_path_buf())
    }

    /// Immediately purge all staged files and remove the session staging root.
    pub fn purge_staging(&self) {
        let mut inner = self.inner.lock();
        if let Some(mut dl) = inner.active_download.take() {
            drop(dl.current_open_file.take());
        }
        inner.last_completed_batch_id = None;
        if let Some(staging) = inner.staging.take() {
            staging.purge_all();
        }
    }

    /// Purge a previously completed remote staging batch when local clipboard ownership changes.
    pub fn purge_completed_batch(&self) {
        let mut inner = self.inner.lock();
        if inner.active_download.is_none()
            && let Some(batch_id) = inner.last_completed_batch_id.take()
        {
            inner.purge_batch_by_id(batch_id);
        }
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.inner.lock().temp_dir.clone()
    }

    pub fn set_temp_dir(&self, temp_dir: PathBuf) {
        self.inner.lock().temp_dir = temp_dir;
    }

    pub fn emit_notice(
        &self,
        severity: DesktopClipboardNoticeSeverity,
        message: impl Into<String>,
    ) {
        let _ = self.event_tx.try_send(DesktopClipboardEvent::Notice {
            severity,
            message: message.into(),
        });
    }

    pub fn emit_status(&self) {
        let status = self.status();
        let _ = self
            .event_tx
            .try_send(DesktopClipboardEvent::StatusChanged(status));
    }

    fn emit_events(&self, events: Vec<DesktopClipboardEvent>) {
        for ev in events {
            let _ = self.event_tx.try_send(ev);
        }
    }

    pub fn set_channel_state(&self, state: DesktopClipboardChannelState) {
        let status = {
            let mut inner = self.inner.lock();
            if inner.channel_state == state {
                return;
            }
            inner.channel_state = state;
            inner
                .policy
                .snapshot_status(inner.channel_state, inner.active_transfer.clone())
        };
        let _ = self
            .event_tx
            .try_send(DesktopClipboardEvent::StatusChanged(status));
    }

    /// Apply a runtime policy change, aborting incompatible in-flight transfers and returning
    /// whether an empty `FormatList` should be sent to revoke previously advertised local data.
    pub fn update_policy(
        &self,
        mode: RdpClipboardMode,
        file_mode: RdpClipboardFileMode,
    ) -> CoreResult<bool> {
        let mut events = Vec::new();
        let should_clear_remote_advertisement = {
            let mut inner = self.inner.lock();
            let updated = inner.policy.update_modes(mode, file_mode)?;
            if !updated.clipboard_mode.allows_remote_to_local() {
                inner.pending_paste_format = None;
            }
            if !inner.policy.allows_remote_to_local_files()
                && let Some(state) = inner.abort_active_download(
                    DesktopClipboardTransferPhase::Cancelled,
                    Some("Transfer cancelled because clipboard policy changed".to_string()),
                )
            {
                events.push(DesktopClipboardEvent::TransferUpdated(state));
            }
            let mut clear_advertised = false;
            if !updated.clipboard_mode.allows_local_to_remote() {
                clear_advertised |= inner.local_snapshot.take().is_some();
            }
            if !inner.policy.allows_local_to_remote_files() {
                clear_advertised |= inner.local_file_snapshot.take().is_some();
                inner.pending_files_after_ready = None;
                if let Some(state) = inner.abort_active_upload(
                    DesktopClipboardTransferPhase::Cancelled,
                    Some("Transfer cancelled because clipboard policy changed".to_string()),
                ) {
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                }
            }
            let status = inner
                .policy
                .snapshot_status(inner.channel_state, inner.active_transfer.clone());
            events.push(DesktopClipboardEvent::StatusChanged(status));
            clear_advertised
        };
        self.emit_events(events);
        Ok(should_clear_remote_advertisement)
    }

    /// Cancel any active file transfer (either remote-to-local download or local-to-remote
    /// upload), purging partial staged artifacts immediately.
    pub fn cancel_transfer(&self) {
        let mut events = Vec::new();
        {
            let mut inner = self.inner.lock();
            if let Some(state) = inner.abort_active_download(
                DesktopClipboardTransferPhase::Cancelled,
                Some("Cancelled by user".to_string()),
            ) {
                events.push(DesktopClipboardEvent::TransferUpdated(state));
            }
            if let Some(state) = inner.abort_active_upload(
                DesktopClipboardTransferPhase::Cancelled,
                Some("Cancelled by user".to_string()),
            ) {
                events.push(DesktopClipboardEvent::TransferUpdated(state));
            }
            if !events.is_empty() {
                let status = inner
                    .policy
                    .snapshot_status(inner.channel_state, inner.active_transfer.clone());
                events.push(DesktopClipboardEvent::StatusChanged(status));
            }
        }
        self.emit_events(events);
    }

    /// Check whether a local clipboard change notification matches our last remote-to-local write.
    pub fn is_echo_sequence(&self, sequence: Option<u64>) -> bool {
        self.inner.lock().policy.is_echo_sequence(sequence)
    }

    /// Record the OS sequence number returned after writing remote content to the local clipboard.
    pub fn record_remote_write_sequence(&self, sequence: Option<u64>) {
        self.inner
            .lock()
            .policy
            .record_remote_write_sequence(sequence);
    }

    /// Drain all queued [`BackendAction`] items in FIFO order.
    pub fn drain_actions(&self) -> Vec<BackendAction> {
        self.inner.lock().pending_actions.drain(..).collect()
    }

    /// Check whether local-to-remote sync is currently allowed (text, images, or files).
    pub fn allows_local_to_remote_any(&self) -> bool {
        let inner = self.inner.lock();
        inner.policy.allows_local_to_remote_text()
            || inner.policy.allows_local_to_remote_image()
            || inner.policy.allows_local_to_remote_files()
    }

    pub fn allows_local_to_remote_files(&self) -> bool {
        self.inner.lock().policy.allows_local_to_remote_files()
    }

    pub fn allows_remote_to_local_files(&self) -> bool {
        self.inner.lock().policy.allows_remote_to_local_files()
    }

    fn set_raw_validated_remote_files(&self, entries: Vec<ValidatedRemoteFileEntry>) {
        self.inner.lock().raw_validated_remote_files = Some(entries);
    }

    fn reject_remote_file_batch(&self, message: String) {
        let mut events = Vec::new();
        {
            let mut inner = self.inner.lock();
            inner.raw_validated_remote_files = None;
            inner.pending_paste_format = None;
            let transfer_id = inner.alloc_id();
            let state = DesktopClipboardTransferState {
                transfer_id,
                direction: DesktopClipboardDirection::RemoteToLocal,
                phase: DesktopClipboardTransferPhase::Failed,
                current_name: String::new(),
                completed_files: 0,
                total_files: 0,
                transferred_bytes: 0,
                total_bytes: 0,
                message: Some(message.clone()),
            };
            events.push(DesktopClipboardEvent::Notice {
                severity: DesktopClipboardNoticeSeverity::Error,
                message,
            });
            events.push(DesktopClipboardEvent::TransferUpdated(state));
        }
        self.emit_events(events);
    }

    /// Check whether a freshly read local file list should be skipped (policy disabled, echo
    /// suppressed, or unsupported by server capabilities).
    pub fn should_scan_local_files(
        &self,
        sequence: Option<u64>,
        paths: &[PathBuf],
        force_init_list: bool,
    ) -> bool {
        let mut notice = None;
        let allowed = {
            let mut inner = self.inner.lock();
            if !inner.policy.allows_local_to_remote_files() {
                inner.local_file_snapshot = None;
                return false;
            }
            let fp = file_list_fingerprint_bytes(paths);
            if inner
                .policy
                .should_suppress_local_snapshot(sequence, PayloadKind::Files, &fp)
            {
                trace!("Suppressing local file clipboard echo");
                return false;
            }
            if !force_init_list
                && !inner
                    .negotiated_caps
                    .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
            {
                inner.local_file_snapshot = None;
                notice = Some((
                    DesktopClipboardNoticeSeverity::Warning,
                    "Remote server does not support CLIPRDR file copy/paste".to_string(),
                ));
                false
            } else {
                true
            }
        };
        if let Some((severity, message)) = notice {
            self.emit_notice(severity, message);
        }
        allowed
    }

    /// Evaluate a freshly loaded local text/image clipboard snapshot against echo suppression,
    /// direction policy, and size limits.
    ///
    /// For [`LocalClipboardPayload::Files`], callers should run `collect_local_file_descriptors`
    /// off the Tokio event loop and then call [`Self::prepare_local_files_advertisement`].
    pub fn prepare_local_snapshot_advertisement(
        &self,
        snapshot: Option<LocalClipboardSnapshot>,
        force_init_list: bool,
    ) -> Option<Vec<ClipboardFormat>> {
        let mut notice: Option<(DesktopClipboardNoticeSeverity, String)> = None;
        let result = {
            let mut inner = self.inner.lock();
            match snapshot {
                None => {
                    inner.local_snapshot = None;
                    inner.local_file_snapshot = None;
                    if force_init_list {
                        Some(Vec::new())
                    } else {
                        None
                    }
                }
                Some(snap) => match &snap.payload {
                    LocalClipboardPayload::Text(text) => {
                        if !inner.policy.allows_local_to_remote_text() {
                            inner.local_snapshot = None;
                            return force_init_list.then(Vec::new);
                        }
                        if inner.policy.should_suppress_local_snapshot(
                            snap.sequence,
                            PayloadKind::Text,
                            text.as_bytes(),
                        ) {
                            trace!("Suppressing local text clipboard echo");
                            force_init_list.then(Vec::new)
                        } else if let Err(msg) = inner.policy.check_text_size(text.len()) {
                            inner.local_snapshot = None;
                            notice = Some((DesktopClipboardNoticeSeverity::Warning, msg));
                            force_init_list.then(Vec::new)
                        } else {
                            // Genuine new local copy replaces previous staged remote batch if idle.
                            if inner.active_download.is_none()
                                && let Some(batch_id) = inner.last_completed_batch_id.take()
                            {
                                inner.purge_batch_by_id(batch_id);
                            }
                            inner.local_file_snapshot = None;
                            inner.local_snapshot = Some(snap);
                            Some(vec![ClipboardFormat::new(
                                ClipboardFormatId::CF_UNICODETEXT,
                            )])
                        }
                    }
                    LocalClipboardPayload::ImagePng(png_bytes) => {
                        if !inner.policy.allows_local_to_remote_image() {
                            inner.local_snapshot = None;
                            force_init_list.then(Vec::new)
                        } else if inner.policy.should_suppress_local_snapshot(
                            snap.sequence,
                            PayloadKind::ImagePng,
                            png_bytes,
                        ) {
                            trace!("Suppressing local image clipboard echo");
                            force_init_list.then(Vec::new)
                        } else if let Err(msg) = inner.policy.check_image_size(png_bytes.len()) {
                            inner.local_snapshot = None;
                            notice = Some((DesktopClipboardNoticeSeverity::Warning, msg));
                            force_init_list.then(Vec::new)
                        } else {
                            if inner.active_download.is_none()
                                && let Some(batch_id) = inner.last_completed_batch_id.take()
                            {
                                inner.purge_batch_by_id(batch_id);
                            }
                            inner.local_file_snapshot = None;
                            inner.local_snapshot = Some(snap);
                            Some(vec![
                                ClipboardFormat::new(ClipboardFormatId::new(LOCAL_FORMAT_ID_PNG))
                                    .with_name(ClipboardFormatName::new(FORMAT_NAME_PNG)),
                                ClipboardFormat::new(ClipboardFormatId::CF_DIB),
                            ])
                        }
                    }
                    LocalClipboardPayload::Files(_) => {
                        // Handled asynchronously via collect_local_file_descriptors +
                        // prepare_local_files_advertisement.
                        force_init_list.then(Vec::new)
                    }
                },
            }
        };
        if let Some((severity, message)) = notice {
            self.emit_notice(severity, message);
        }
        result
    }

    /// Store an enumerated local file snapshot and return descriptors to advertise via
    /// `ValidatingCliprdrClient::initiate_file_copy`.
    ///
    /// When `force_init_list` is true and the channel is not yet `Ready`, stashes the entries
    /// so `on_ready()` advertises them immediately after initialization completes.
    pub fn prepare_local_files_advertisement(
        &self,
        sequence: Option<u64>,
        entries: Vec<LocalFileEntry>,
        force_init_list: bool,
    ) -> Option<Vec<FileDescriptor>> {
        let mut notice = None;
        let result = {
            let mut inner = self.inner.lock();
            if !inner.policy.allows_local_to_remote_files() {
                inner.local_file_snapshot = None;
                inner.pending_files_after_ready = None;
                return None;
            }
            if entries.is_empty() {
                inner.local_file_snapshot = None;
                return None;
            }
            if force_init_list && !self.is_ready() {
                inner.pending_files_after_ready = Some((sequence, entries));
                return None;
            }
            if !inner
                .negotiated_caps
                .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
            {
                inner.local_file_snapshot = None;
                notice = Some((
                    DesktopClipboardNoticeSeverity::Warning,
                    "Remote server does not support CLIPRDR file copy/paste".to_string(),
                ));
                None
            } else {
                if inner.active_download.is_none()
                    && let Some(batch_id) = inner.last_completed_batch_id.take()
                {
                    inner.purge_batch_by_id(batch_id);
                }

                let total_files = entries.iter().filter(|e| !e.is_directory).count();
                let total_bytes = entries
                    .iter()
                    .filter(|e| !e.is_directory)
                    .fold(0_u64, |acc, e| acc.saturating_add(e.file_size));
                let snapshot_id = inner.alloc_id();
                let snap = Arc::new(LocalFileSnapshot {
                    snapshot_id,
                    entries,
                    total_files,
                    total_bytes,
                });
                let descriptors = snap.descriptors();
                inner.local_snapshot = None;
                inner.active_upload = None;
                inner.local_file_snapshot = Some(snap);
                Some(descriptors)
            }
        };
        if let Some((severity, message)) = notice {
            self.emit_notice(severity, message);
        }
        result
    }

    /// Complete an asynchronous local file chunk read triggered by
    /// [`BackendAction::ReadLocalFileChunk`], updating upload progress and returning the
    /// `FileContentsResponse` to submit over `CLIPRDR`.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_local_file_chunk(
        &self,
        stream_id: u32,
        snapshot_id: u64,
        file_index: usize,
        file_name: String,
        offset: u64,
        expected_size: u64,
        result: Result<Vec<u8>, String>,
    ) -> FileContentsResponse<'static> {
        let mut events = Vec::new();
        let response = {
            let mut inner = self.inner.lock();
            if !inner.policy.allows_local_to_remote_files()
                || inner.is_upload_snapshot_cancelled(snapshot_id)
            {
                FileContentsResponse::new_error(stream_id)
            } else {
                match result {
                    Ok(chunk) => {
                        let chunk_len = chunk.len() as u64;
                        if let Some(up) = inner
                            .active_upload
                            .as_mut()
                            .filter(|u| u.snapshot_id == snapshot_id)
                        {
                            up.current_name = file_name;
                            let new_end = offset.saturating_add(chunk_len).min(expected_size);
                            let entry = up.bytes_by_file.entry(file_index).or_insert(0);
                            if new_end > *entry {
                                *entry = new_end;
                            }
                            if new_end >= expected_size {
                                up.completed_files.insert(file_index);
                            }
                            let done = up.completed_files.len() >= up.total_files
                                && up.bytes_by_file.values().copied().sum::<u64>()
                                    >= up.total_bytes;
                            let phase = if done {
                                DesktopClipboardTransferPhase::Completed
                            } else {
                                DesktopClipboardTransferPhase::InProgress
                            };
                            let state = SharedInner::current_upload_state(up, phase, None);
                            if done {
                                inner.active_upload = None;
                                inner.active_transfer = None;
                            } else {
                                inner.active_transfer = Some(state.clone());
                            }
                            events.push(DesktopClipboardEvent::TransferUpdated(state));
                        }
                        FileContentsResponse::new_data_response(stream_id, chunk)
                    }
                    Err(err) => {
                        let msg = format!("Failed reading local file {file_name:?}: {err}");
                        events.push(DesktopClipboardEvent::Notice {
                            severity: DesktopClipboardNoticeSeverity::Error,
                            message: msg.clone(),
                        });
                        if let Some(state) = inner
                            .abort_active_upload(DesktopClipboardTransferPhase::Failed, Some(msg))
                        {
                            events.push(DesktopClipboardEvent::TransferUpdated(state));
                        }
                        FileContentsResponse::new_error(stream_id)
                    }
                }
            }
        };
        self.emit_events(events);
        response
    }

    /// Complete an asynchronous staged-file chunk write triggered by
    /// [`BackendAction::WriteRemoteFileChunk`], advancing to the next chunk or completing the batch.
    pub fn complete_remote_file_chunk(
        &self,
        transfer_id: u64,
        result: Result<Option<File>, String>,
    ) {
        let mut events = Vec::new();
        {
            let mut inner = self.inner.lock();
            let matches_active = inner
                .active_download
                .as_ref()
                .is_some_and(|dl| dl.transfer_id == transfer_id);
            if !matches_active {
                // Transfer was cancelled or superseded while `spawn_blocking` wrote the chunk.
                return;
            }
            if !inner.policy.allows_remote_to_local_files() {
                if let Some(state) = inner.abort_active_download(
                    DesktopClipboardTransferPhase::Cancelled,
                    Some("Remote-to-local file transfer disabled by policy".to_string()),
                ) {
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                }
            } else {
                match result {
                    Err(err) => {
                        let msg = format!("Failed writing staged file: {err}");
                        events.push(DesktopClipboardEvent::Notice {
                            severity: DesktopClipboardNoticeSeverity::Error,
                            message: msg.clone(),
                        });
                        if let Some(state) = inner
                            .abort_active_download(DesktopClipboardTransferPhase::Failed, Some(msg))
                        {
                            events.push(DesktopClipboardEvent::TransferUpdated(state));
                        }
                    }
                    Ok(maybe_file) => {
                        let dl = inner.active_download.as_mut().expect("checked above");
                        let target_size = dl.current_file_target_size.unwrap_or(0);
                        if dl.current_file_offset < target_size {
                            let Some(file) = maybe_file else {
                                let msg = "Internal error: staged file handle lost mid-transfer"
                                    .to_string();
                                if let Some(state) = inner.abort_active_download(
                                    DesktopClipboardTransferPhase::Failed,
                                    Some(msg.clone()),
                                ) {
                                    events.push(DesktopClipboardEvent::Notice {
                                        severity: DesktopClipboardNoticeSeverity::Error,
                                        message: msg,
                                    });
                                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                                }
                                self.emit_events(events);
                                return;
                            };
                            dl.current_open_file = Some(file);
                            let remaining = target_size - dl.current_file_offset;
                            let next_len =
                                remaining.min(u64::from(FILE_CONTENTS_CHUNK_SIZE)) as u32;
                            let entry_index = dl.entries[dl.current_entry_idx].index as i32;
                            let position = dl.current_file_offset;
                            let clip_data_id = dl.clip_data_id;
                            let stream_id = inner.alloc_stream_id();
                            let dl = inner.active_download.as_mut().expect("checked above");
                            dl.pending_stream_id = Some(stream_id);
                            let req = FileContentsRequest {
                                stream_id,
                                index: entry_index,
                                flags: FileContentsFlags::RANGE,
                                position,
                                requested_size: next_len,
                                data_id: clip_data_id,
                            };
                            let state = SharedInner::current_download_state(
                                dl,
                                DesktopClipboardTransferPhase::InProgress,
                                None,
                            );
                            inner.active_transfer = Some(state.clone());
                            inner
                                .pending_actions
                                .push_back(BackendAction::RequestFileContents(req));
                            events.push(DesktopClipboardEvent::TransferUpdated(state));
                        } else {
                            // File complete; advance to next entry.
                            drop(maybe_file);
                            dl.completed_files += 1;
                            dl.current_entry_idx += 1;
                            dl.current_file_offset = 0;
                            dl.current_file_target_size = None;
                            dl.pending_stream_id = None;
                            inner.advance_download(&mut events);
                        }
                    }
                }
            }
        }
        self.emit_events(events);
    }
}

/// `ironrdp_cliprdr` backend delegating state and actions to [`ClipboardSharedState`].
#[derive(Debug)]
pub struct PipitCliprdrBackend {
    shared: Arc<ClipboardSharedState>,
    temp_dir_str: String,
}

impl PipitCliprdrBackend {
    pub fn new(shared: Arc<ClipboardSharedState>) -> Self {
        let temp_dir_str = shared.temp_dir().to_string_lossy().into_owned();
        Self {
            shared,
            temp_dir_str,
        }
    }

    pub fn shared(&self) -> &Arc<ClipboardSharedState> {
        &self.shared
    }
}

impl AsAny for PipitCliprdrBackend {
    #[inline]
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    #[inline]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl CliprdrBackend for PipitCliprdrBackend {
    fn temporary_directory(&self) -> &str {
        &self.temp_dir_str
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        self.shared.inner.lock().client_extra_caps
    }

    fn on_ready(&mut self) {
        self.shared.ready.store(true, Ordering::Release);
        debug!("CLIPRDR channel ready");
        let pending_files = self.shared.inner.lock().pending_files_after_ready.take();
        self.shared
            .set_channel_state(DesktopClipboardChannelState::Ready);
        if let Some((seq, entries)) = pending_files
            && let Some(descriptors) = self
                .shared
                .prepare_local_files_advertisement(seq, entries, false)
        {
            self.shared
                .inner
                .lock()
                .pending_actions
                .push_back(BackendAction::InitiateFileCopy(descriptors));
        }
    }

    fn on_request_format_list(&mut self) {
        debug!("CLIPRDR server requested initial FormatList");
        self.shared
            .inner
            .lock()
            .pending_actions
            .push_back(BackendAction::RequestLocalFormatList);
    }

    fn on_format_list_response(&mut self, ok: bool) {
        if !ok {
            warn!("Remote rejected local CLIPRDR FormatList");
        } else {
            trace!("Remote accepted local CLIPRDR FormatList");
        }
    }

    fn on_process_negotiated_capabilities(
        &mut self,
        capabilities: ClipboardGeneralCapabilityFlags,
    ) {
        debug!(?capabilities, "CLIPRDR negotiated capabilities");
        self.shared.inner.lock().negotiated_caps = capabilities;
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let mut notice = None;
        {
            let mut inner = self.shared.inner.lock();
            inner.remote_formats = available_formats.to_vec();
            inner.pending_paste_format = None;
            inner.raw_validated_remote_files = None;

            if let Some(file_fmt) = find_file_list_format(available_formats) {
                if !inner.policy.allows_remote_to_local_files() {
                    trace!("Ignoring remote FileGroupDescriptorW due to clipboard file policy");
                    return;
                }
                if !inner
                    .negotiated_caps
                    .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
                {
                    notice = Some((
                        DesktopClipboardNoticeSeverity::Warning,
                        "Remote server advertised files without STREAM_FILECLIP_ENABLED"
                            .to_string(),
                    ));
                } else {
                    trace!(format_id = ?file_fmt.id, "Requesting remote FileGroupDescriptorW");
                    inner.pending_paste_format = Some(PendingRemoteFormat::FileList);
                    inner
                        .pending_actions
                        .push_back(BackendAction::InitiatePaste(file_fmt.id));
                }
            } else {
                let allow_text = inner.policy.allows_remote_to_local_text();
                let allow_image = inner.policy.allows_remote_to_local_image();
                if !allow_text && !allow_image {
                    trace!("Dropping remote FormatList due to clipboard policy");
                    return;
                }
                if let Some((kind, format_id)) =
                    select_remote_format(available_formats, allow_text, allow_image)
                {
                    trace!(?kind, ?format_id, "Requesting remote clipboard format");
                    inner.pending_paste_format = Some(kind);
                    inner
                        .pending_actions
                        .push_back(BackendAction::InitiatePaste(format_id));
                }
            }
        }
        if let Some((severity, message)) = notice {
            self.shared.emit_notice(severity, message);
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let mut notice: Option<(DesktopClipboardNoticeSeverity, String)> = None;
        let response = {
            let inner = self.shared.inner.lock();
            let max_text = inner.policy.policy().max_text_bytes;
            let max_image = inner.policy.policy().max_image_bytes;

            match request.format {
                id if id == ClipboardFormatId::CF_UNICODETEXT => {
                    if !inner.policy.allows_local_to_remote_text() {
                        OwnedFormatDataResponse::new_error()
                    } else if let Some(LocalClipboardSnapshot {
                        payload: LocalClipboardPayload::Text(text),
                        ..
                    }) = inner.local_snapshot.as_ref()
                    {
                        match encode_cf_unicodetext(text, max_text) {
                            Ok(bytes) => OwnedFormatDataResponse::new_data(bytes),
                            Err(err) => {
                                notice = Some((
                                    DesktopClipboardNoticeSeverity::Warning,
                                    format!("Failed to encode clipboard text: {err}"),
                                ));
                                OwnedFormatDataResponse::new_error()
                            }
                        }
                    } else {
                        OwnedFormatDataResponse::new_error()
                    }
                }
                id if id == ClipboardFormatId::new(LOCAL_FORMAT_ID_PNG) => {
                    if !inner.policy.allows_local_to_remote_image() {
                        OwnedFormatDataResponse::new_error()
                    } else if let Some(LocalClipboardSnapshot {
                        payload: LocalClipboardPayload::ImagePng(png),
                        ..
                    }) = inner.local_snapshot.as_ref()
                    {
                        match inner.policy.check_image_size(png.len()) {
                            Ok(()) => OwnedFormatDataResponse::new_data(png.clone()),
                            Err(msg) => {
                                notice = Some((DesktopClipboardNoticeSeverity::Warning, msg));
                                OwnedFormatDataResponse::new_error()
                            }
                        }
                    } else {
                        OwnedFormatDataResponse::new_error()
                    }
                }
                id if id == ClipboardFormatId::CF_DIB => {
                    if !inner.policy.allows_local_to_remote_image() {
                        OwnedFormatDataResponse::new_error()
                    } else if let Some(LocalClipboardSnapshot {
                        payload: LocalClipboardPayload::ImagePng(png),
                        ..
                    }) = inner.local_snapshot.as_ref()
                    {
                        match png_to_dib(png, max_image) {
                            Ok(dib) => OwnedFormatDataResponse::new_data(dib),
                            Err(err) => {
                                notice = Some((
                                    DesktopClipboardNoticeSeverity::Warning,
                                    format!("Failed to encode clipboard image as DIB: {err}"),
                                ));
                                OwnedFormatDataResponse::new_error()
                            }
                        }
                    } else {
                        OwnedFormatDataResponse::new_error()
                    }
                }
                _ => OwnedFormatDataResponse::new_error(),
            }
        };

        self.shared
            .inner
            .lock()
            .pending_actions
            .push_back(BackendAction::SubmitFormatData(response));
        if let Some((severity, message)) = notice {
            self.shared.emit_notice(severity, message);
        }
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let mut notice: Option<(DesktopClipboardNoticeSeverity, String)> = None;
        {
            let mut inner = self.shared.inner.lock();
            let Some(expected) = inner.pending_paste_format.take() else {
                trace!("Ignoring unexpected CLIPRDR FormatDataResponse");
                return;
            };
            if response.is_error() {
                debug!(?expected, "Remote returned error for FormatDataRequest");
                return;
            }
            let max_text = inner.policy.policy().max_text_bytes;
            let max_image = inner.policy.policy().max_image_bytes;

            match expected {
                PendingRemoteFormat::FileList => {
                    trace!("Remote FileList handled via on_remote_file_list");
                }
                PendingRemoteFormat::Text => {
                    if !inner.policy.allows_remote_to_local_text() {
                        trace!("Dropped remote text response after policy downgrade");
                        return;
                    }
                    match decode_cf_unicodetext(response.data(), max_text) {
                        Ok(text) => {
                            inner.policy.record_remote_write_fingerprint(
                                PayloadKind::Text,
                                text.as_bytes(),
                            );
                            inner
                                .pending_actions
                                .push_back(BackendAction::WriteRemoteText(text));
                        }
                        Err(err) => {
                            notice = Some((
                                DesktopClipboardNoticeSeverity::Warning,
                                format!("Blocked remote clipboard text: {err}"),
                            ));
                        }
                    }
                }
                PendingRemoteFormat::ImagePng => {
                    if !inner.policy.allows_remote_to_local_image() {
                        trace!("Dropped remote PNG response after policy downgrade");
                        return;
                    }
                    match validate_png_bytes(response.data(), max_image) {
                        Ok(()) => {
                            let png = response.data().to_vec();
                            inner
                                .policy
                                .record_remote_write_fingerprint(PayloadKind::ImagePng, &png);
                            inner
                                .pending_actions
                                .push_back(BackendAction::WriteRemoteImagePng(png));
                        }
                        Err(err) => {
                            notice = Some((
                                DesktopClipboardNoticeSeverity::Warning,
                                format!("Blocked remote clipboard PNG: {err}"),
                            ));
                        }
                    }
                }
                PendingRemoteFormat::ImageDib | PendingRemoteFormat::ImageDibV5 => {
                    if !inner.policy.allows_remote_to_local_image() {
                        trace!("Dropped remote DIB response after policy downgrade");
                        return;
                    }
                    match dib_to_png(response.data(), max_image, max_image) {
                        Ok(png) => {
                            inner
                                .policy
                                .record_remote_write_fingerprint(PayloadKind::ImagePng, &png);
                            inner
                                .pending_actions
                                .push_back(BackendAction::WriteRemoteImagePng(png));
                        }
                        Err(err) => {
                            notice = Some((
                                DesktopClipboardNoticeSeverity::Warning,
                                format!("Blocked remote clipboard image: {err}"),
                            ));
                        }
                    }
                }
            }
        }
        if let Some((severity, message)) = notice {
            self.shared.emit_notice(severity, message);
        }
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        let mut events = Vec::new();
        {
            let mut inner = self.shared.inner.lock();
            if !inner.policy.allows_local_to_remote_files() {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
                return;
            }
            let snap = if let Some(lock_id) = request.data_id {
                inner
                    .locked_local_files
                    .get(&lock_id)
                    .cloned()
                    .or_else(|| inner.local_file_snapshot.clone())
            } else {
                inner.local_file_snapshot.clone()
            };
            let Some(snap) = snap else {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
                return;
            };
            if inner.is_upload_snapshot_cancelled(snap.snapshot_id) {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
                return;
            }
            let Ok(file_index) = usize::try_from(request.index) else {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
                return;
            };
            let Some(entry) = snap.entries.get(file_index).cloned() else {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
                return;
            };
            if entry.is_directory {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
                return;
            }

            let file_name = entry.relative_path.file_name().to_string();
            if request.flags.contains(FileContentsFlags::SIZE) {
                let up = inner.ensure_active_upload(&snap, &file_name);
                if entry.file_size == 0 {
                    up.completed_files.insert(entry.index);
                    up.bytes_by_file.insert(entry.index, 0);
                }
                let done = up.completed_files.len() >= up.total_files
                    && up.bytes_by_file.values().copied().sum::<u64>() >= up.total_bytes;
                let phase = if done {
                    DesktopClipboardTransferPhase::Completed
                } else {
                    DesktopClipboardTransferPhase::InProgress
                };
                let state = SharedInner::current_upload_state(up, phase, None);
                if done {
                    inner.active_upload = None;
                    inner.active_transfer = None;
                } else {
                    inner.active_transfer = Some(state.clone());
                }
                events.push(DesktopClipboardEvent::TransferUpdated(state));
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_size_response(request.stream_id, entry.file_size),
                    ));
            } else if request.flags.contains(FileContentsFlags::RANGE) {
                if request.requested_size == 0 || request.position > entry.file_size {
                    inner
                        .pending_actions
                        .push_back(BackendAction::SubmitFileContents(
                            FileContentsResponse::new_error(request.stream_id),
                        ));
                    return;
                }
                let length = request.requested_size.min(FILE_CONTENTS_CHUNK_SIZE);
                let up = inner.ensure_active_upload(&snap, &file_name);
                let state = SharedInner::current_upload_state(
                    up,
                    DesktopClipboardTransferPhase::InProgress,
                    None,
                );
                inner.active_transfer = Some(state.clone());
                events.push(DesktopClipboardEvent::TransferUpdated(state));
                inner
                    .pending_actions
                    .push_back(BackendAction::ReadLocalFileChunk {
                        stream_id: request.stream_id,
                        snapshot_id: snap.snapshot_id,
                        file_index: entry.index,
                        file_name,
                        path: entry.source_path,
                        offset: request.position,
                        length,
                        expected_size: entry.file_size,
                    });
            } else {
                inner
                    .pending_actions
                    .push_back(BackendAction::SubmitFileContents(
                        FileContentsResponse::new_error(request.stream_id),
                    ));
            }
        }
        self.shared.emit_events(events);
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let mut events = Vec::new();
        {
            let mut inner = self.shared.inner.lock();
            let Some(mut dl) = inner.active_download.take() else {
                trace!(
                    stream_id = response.stream_id(),
                    "Ignoring FileContentsResponse with no active download"
                );
                return;
            };
            if dl.pending_stream_id != Some(response.stream_id()) {
                trace!(
                    stream_id = response.stream_id(),
                    expected = ?dl.pending_stream_id,
                    "Ignoring stale FileContentsResponse"
                );
                inner.active_download = Some(dl);
                return;
            }
            dl.pending_stream_id = None;

            if !inner.policy.allows_remote_to_local_files() {
                drop(dl.current_open_file.take());
                inner.purge_batch_by_id(dl.batch_id);
                let state = SharedInner::current_download_state(
                    &dl,
                    DesktopClipboardTransferPhase::Cancelled,
                    Some("Remote-to-local file transfer disabled by policy".to_string()),
                );
                inner.active_transfer = None;
                events.push(DesktopClipboardEvent::TransferUpdated(state));
                drop(inner);
                self.shared.emit_events(events);
                return;
            }

            if response.is_error() {
                drop(dl.current_open_file.take());
                inner.purge_batch_by_id(dl.batch_id);
                let msg = "Remote server returned an error while reading file contents".to_string();
                let state = SharedInner::current_download_state(
                    &dl,
                    DesktopClipboardTransferPhase::Failed,
                    Some(msg.clone()),
                );
                inner.active_transfer = None;
                events.push(DesktopClipboardEvent::Notice {
                    severity: DesktopClipboardNoticeSeverity::Error,
                    message: msg,
                });
                events.push(DesktopClipboardEvent::TransferUpdated(state));
                drop(inner);
                self.shared.emit_events(events);
                return;
            }

            if dl.awaiting_size {
                dl.awaiting_size = false;
                let size = match response.data_as_size() {
                    Ok(sz) => sz,
                    Err(err) => {
                        inner.purge_batch_by_id(dl.batch_id);
                        let msg = format!("Invalid remote SIZE response: {err}");
                        let state = SharedInner::current_download_state(
                            &dl,
                            DesktopClipboardTransferPhase::Failed,
                            Some(msg.clone()),
                        );
                        inner.active_transfer = None;
                        events.push(DesktopClipboardEvent::Notice {
                            severity: DesktopClipboardNoticeSeverity::Error,
                            message: msg,
                        });
                        events.push(DesktopClipboardEvent::TransferUpdated(state));
                        drop(inner);
                        self.shared.emit_events(events);
                        return;
                    }
                };
                let entry = dl.entries[dl.current_entry_idx].clone();
                if let Err(err) = dl.budget.begin_file(entry.index, Some(size)) {
                    inner.purge_batch_by_id(dl.batch_id);
                    let msg = format!("Blocked remote file transfer: {err}");
                    let state = SharedInner::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::Failed,
                        Some(msg.clone()),
                    );
                    inner.active_transfer = None;
                    events.push(DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        message: msg,
                    });
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                    drop(inner);
                    self.shared.emit_events(events);
                    return;
                }
                dl.total_bytes = dl.total_bytes.saturating_add(size);

                let create_res = inner.ensure_staging().and_then(|staging| {
                    staging.create_safe_file(&dl.batch_root, &entry.relative_path)
                });
                let (_path, file) = match create_res {
                    Ok(pair) => pair,
                    Err(err) => {
                        inner.purge_batch_by_id(dl.batch_id);
                        let msg = format!("Failed creating staged file: {err}");
                        let state = SharedInner::current_download_state(
                            &dl,
                            DesktopClipboardTransferPhase::Failed,
                            Some(msg.clone()),
                        );
                        inner.active_transfer = None;
                        events.push(DesktopClipboardEvent::Notice {
                            severity: DesktopClipboardNoticeSeverity::Error,
                            message: msg,
                        });
                        events.push(DesktopClipboardEvent::TransferUpdated(state));
                        drop(inner);
                        self.shared.emit_events(events);
                        return;
                    }
                };

                if size == 0 {
                    drop(file);
                    dl.completed_files += 1;
                    dl.current_entry_idx += 1;
                    inner.active_download = Some(dl);
                    inner.advance_download(&mut events);
                } else {
                    let chunk_len = size.min(u64::from(FILE_CONTENTS_CHUNK_SIZE)) as u32;
                    let stream_id = inner.alloc_stream_id();
                    dl.current_open_file = Some(file);
                    dl.current_file_offset = 0;
                    dl.current_file_target_size = Some(size);
                    dl.pending_stream_id = Some(stream_id);
                    let req = FileContentsRequest {
                        stream_id,
                        index: entry.index as i32,
                        flags: FileContentsFlags::RANGE,
                        position: 0,
                        requested_size: chunk_len,
                        data_id: dl.clip_data_id,
                    };
                    let state = SharedInner::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::InProgress,
                        None,
                    );
                    inner.active_transfer = Some(state.clone());
                    inner
                        .pending_actions
                        .push_back(BackendAction::RequestFileContents(req));
                    inner.active_download = Some(dl);
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                }
            } else {
                let chunk = response.data().to_vec();
                let target_size = dl.current_file_target_size.unwrap_or(0);
                if chunk.is_empty() && dl.current_file_offset < target_size {
                    drop(dl.current_open_file.take());
                    inner.purge_batch_by_id(dl.batch_id);
                    let msg = "Remote server returned empty chunk before EOF".to_string();
                    let state = SharedInner::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::Failed,
                        Some(msg.clone()),
                    );
                    inner.active_transfer = None;
                    events.push(DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        message: msg,
                    });
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                    drop(inner);
                    self.shared.emit_events(events);
                    return;
                }
                if let Err(err) = dl.budget.record_chunk(chunk.len() as u64) {
                    drop(dl.current_open_file.take());
                    inner.purge_batch_by_id(dl.batch_id);
                    let msg = format!("Blocked remote file transfer: {err}");
                    let state = SharedInner::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::Failed,
                        Some(msg.clone()),
                    );
                    inner.active_transfer = None;
                    events.push(DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        message: msg,
                    });
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                    drop(inner);
                    self.shared.emit_events(events);
                    return;
                }
                let Some(file) = dl.current_open_file.take() else {
                    inner.purge_batch_by_id(dl.batch_id);
                    let msg = "Internal error: missing staged file handle".to_string();
                    let state = SharedInner::current_download_state(
                        &dl,
                        DesktopClipboardTransferPhase::Failed,
                        Some(msg.clone()),
                    );
                    inner.active_transfer = None;
                    events.push(DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        message: msg,
                    });
                    events.push(DesktopClipboardEvent::TransferUpdated(state));
                    drop(inner);
                    self.shared.emit_events(events);
                    return;
                };
                dl.current_file_offset = dl.current_file_offset.saturating_add(chunk.len() as u64);
                let is_file_done = dl.current_file_offset >= target_size;
                let transfer_id = dl.transfer_id;
                inner
                    .pending_actions
                    .push_back(BackendAction::WriteRemoteFileChunk {
                        transfer_id,
                        file,
                        chunk,
                        is_file_done,
                    });
                inner.active_download = Some(dl);
            }
        }
        self.shared.emit_events(events);
    }

    fn on_lock(&mut self, data_id: LockDataId) {
        let mut inner = self.shared.inner.lock();
        if let Some(snap) = inner.local_file_snapshot.clone() {
            debug!(
                clip_data_id = data_id.0,
                snapshot_id = snap.snapshot_id,
                "Pinned local file snapshot to CLIPRDR lock"
            );
            inner.locked_local_files.insert(data_id.0, snap);
        } else {
            trace!(
                clip_data_id = data_id.0,
                "Received CLIPRDR lock without local file snapshot"
            );
        }
    }

    fn on_unlock(&mut self, data_id: LockDataId) {
        let mut inner = self.shared.inner.lock();
        if inner.locked_local_files.remove(&data_id.0).is_some() {
            debug!(
                clip_data_id = data_id.0,
                "Released locked local file snapshot"
            );
        }
    }

    fn on_outgoing_locks_expired(&mut self, clip_data_ids: &[LockDataId]) {
        trace!(
            ?clip_data_ids,
            "Outgoing CLIPRDR locks entered expiration grace period"
        );
    }

    fn on_outgoing_locks_cleared(&mut self, clip_data_ids: &[LockDataId]) {
        let mut events = Vec::new();
        {
            let mut inner = self.shared.inner.lock();
            let active_lock_cleared = inner
                .active_download
                .as_ref()
                .and_then(|dl| dl.clip_data_id)
                .is_some_and(|id| clip_data_ids.iter().any(|l| l.0 == id));
            if active_lock_cleared
                && let Some(state) = inner.abort_active_download(
                    DesktopClipboardTransferPhase::Failed,
                    Some("Remote clipboard lock expired before transfer completed".to_string()),
                )
            {
                events.push(DesktopClipboardEvent::Notice {
                    severity: DesktopClipboardNoticeSeverity::Warning,
                    message: "Remote clipboard lock expired before transfer completed".to_string(),
                });
                events.push(DesktopClipboardEvent::TransferUpdated(state));
            }
        }
        self.shared.emit_events(events);
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        let mut events = Vec::new();
        {
            let mut inner = self.shared.inner.lock();
            inner.pending_paste_format = None;

            if !inner.policy.allows_remote_to_local_files() {
                inner.raw_validated_remote_files = None;
                trace!("Ignoring remote file list due to clipboard file policy");
                return;
            }

            let limits = FileTransferLimits::from(&inner.policy.policy());
            let entries = match inner.raw_validated_remote_files.take() {
                Some(raw) if raw.len() == files.len() => raw,
                _ => match validate_remote_file_descriptors(files, &limits) {
                    Ok(validated) => validated,
                    Err(err) => {
                        let msg = format!("Blocked unsafe remote file list: {err}");
                        let transfer_id = inner.alloc_id();
                        events.push(DesktopClipboardEvent::Notice {
                            severity: DesktopClipboardNoticeSeverity::Error,
                            message: msg.clone(),
                        });
                        events.push(DesktopClipboardEvent::TransferUpdated(
                            DesktopClipboardTransferState {
                                transfer_id,
                                direction: DesktopClipboardDirection::RemoteToLocal,
                                phase: DesktopClipboardTransferPhase::Failed,
                                current_name: String::new(),
                                completed_files: 0,
                                total_files: files.len(),
                                transferred_bytes: 0,
                                total_bytes: 0,
                                message: Some(msg),
                            },
                        ));
                        drop(inner);
                        self.shared.emit_events(events);
                        return;
                    }
                },
            };

            if entries.is_empty() {
                return;
            }

            if let Some(state) = inner.abort_active_download(
                DesktopClipboardTransferPhase::Cancelled,
                Some("Superseded by a new remote file copy".to_string()),
            ) {
                events.push(DesktopClipboardEvent::TransferUpdated(state));
            }
            if let Some(prev_batch) = inner.last_completed_batch_id.take() {
                inner.purge_batch_by_id(prev_batch);
            }

            let batch_id = inner.alloc_id();
            let transfer_id = inner.alloc_id();
            let batch_root = match inner
                .ensure_staging()
                .and_then(|staging| staging.create_batch(batch_id))
            {
                Ok(root) => root,
                Err(err) => {
                    let msg = format!("Failed creating staging directory: {err}");
                    events.push(DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        message: msg.clone(),
                    });
                    events.push(DesktopClipboardEvent::TransferUpdated(
                        DesktopClipboardTransferState {
                            transfer_id,
                            direction: DesktopClipboardDirection::RemoteToLocal,
                            phase: DesktopClipboardTransferPhase::Failed,
                            current_name: String::new(),
                            completed_files: 0,
                            total_files: entries.len(),
                            transferred_bytes: 0,
                            total_bytes: 0,
                            message: Some(msg),
                        },
                    ));
                    drop(inner);
                    self.shared.emit_events(events);
                    return;
                }
            };

            // Materialize all declared directories first so empty folders are preserved.
            for entry in &entries {
                if entry.is_directory
                    && let Err(err) = inner.ensure_staging().and_then(|staging| {
                        staging.create_safe_dir(&batch_root, &entry.relative_path)
                    })
                {
                    inner.purge_batch_by_id(batch_id);
                    let msg = format!("Failed creating staged directory: {err}");
                    events.push(DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        message: msg.clone(),
                    });
                    events.push(DesktopClipboardEvent::TransferUpdated(
                        DesktopClipboardTransferState {
                            transfer_id,
                            direction: DesktopClipboardDirection::RemoteToLocal,
                            phase: DesktopClipboardTransferPhase::Failed,
                            current_name: entry.relative_path.file_name().to_string(),
                            completed_files: 0,
                            total_files: entries.len(),
                            transferred_bytes: 0,
                            total_bytes: 0,
                            message: Some(msg),
                        },
                    ));
                    drop(inner);
                    self.shared.emit_events(events);
                    return;
                }
            }

            let mut seen_top = HashSet::new();
            let mut top_level_paths = Vec::new();
            let mut total_regular_files = 0_usize;
            let mut total_bytes = 0_u64;
            for entry in &entries {
                let top = entry.relative_path.top_level_component().to_string();
                if seen_top.insert(top.to_lowercase()) {
                    top_level_paths.push(batch_root.join(&top));
                }
                if !entry.is_directory {
                    total_regular_files += 1;
                    total_bytes = total_bytes.saturating_add(entry.declared_size.unwrap_or(0));
                }
            }

            inner.active_download = Some(ActiveDownload {
                transfer_id,
                batch_id,
                batch_root,
                clip_data_id,
                entries,
                top_level_paths,
                total_regular_files,
                completed_files: 0,
                total_bytes,
                current_entry_idx: 0,
                current_file_offset: 0,
                current_file_target_size: None,
                awaiting_size: false,
                pending_stream_id: None,
                current_open_file: None,
                budget: StreamingByteBudget::new(limits.max_file_total_bytes),
            });

            inner.advance_download(&mut events);
        }
        self.shared.emit_events(events);
    }
}

/// Thin `SvcProcessor` wrapper around [`CliprdrClient`] that validates raw un-sanitized
/// `FileGroupDescriptorW` payloads before `ironrdp-cliprdr` strips traversal prefixes.
#[derive(Debug)]
pub struct ValidatingCliprdrClient {
    inner: CliprdrClient,
    shared: Arc<ClipboardSharedState>,
    remote_file_list_format_id: Option<ClipboardFormatId>,
    pending_format_request: Option<ClipboardFormatId>,
}

impl ValidatingCliprdrClient {
    pub fn new(inner: CliprdrClient, shared: Arc<ClipboardSharedState>) -> Self {
        Self {
            inner,
            shared,
            remote_file_list_format_id: None,
            pending_format_request: None,
        }
    }

    pub fn initiate_copy(
        &mut self,
        formats: &[ClipboardFormat],
    ) -> PduResult<SvcProcessorMessages<Self>> {
        let msgs: Vec<SvcMessage> = self.inner.initiate_copy(formats)?.into();
        Ok(msgs.into())
    }

    pub fn initiate_file_copy(
        &mut self,
        files: Vec<FileDescriptor>,
    ) -> PduResult<SvcProcessorMessages<Self>> {
        let msgs: Vec<SvcMessage> = self.inner.initiate_file_copy(files)?.into();
        Ok(msgs.into())
    }

    pub fn initiate_paste(
        &mut self,
        format_id: ClipboardFormatId,
    ) -> PduResult<SvcProcessorMessages<Self>> {
        self.pending_format_request = Some(format_id);
        match self.inner.initiate_paste(format_id) {
            Ok(msgs) => {
                let raw: Vec<SvcMessage> = msgs.into();
                Ok(raw.into())
            }
            Err(err) => {
                self.pending_format_request = None;
                Err(err)
            }
        }
    }

    pub fn submit_format_data(
        &self,
        response: OwnedFormatDataResponse,
    ) -> PduResult<SvcProcessorMessages<Self>> {
        let msgs: Vec<SvcMessage> = self.inner.submit_format_data(response)?.into();
        Ok(msgs.into())
    }

    pub fn submit_file_contents(
        &self,
        response: FileContentsResponse<'static>,
    ) -> PduResult<SvcProcessorMessages<Self>> {
        let msgs: Vec<SvcMessage> = self.inner.submit_file_contents(response)?.into();
        Ok(msgs.into())
    }

    pub fn request_file_contents(
        &mut self,
        request: FileContentsRequest,
    ) -> PduResult<SvcProcessorMessages<Self>> {
        let msgs: Vec<SvcMessage> = self.inner.request_file_contents(request)?.into();
        Ok(msgs.into())
    }

    pub fn drive_timeouts(&mut self) -> PduResult<SvcProcessorMessages<Self>> {
        let msgs: Vec<SvcMessage> = self.inner.drive_timeouts()?.into();
        Ok(msgs.into())
    }

    fn forward_synthetic_format_data_error(&mut self) -> PduResult<Vec<SvcMessage>> {
        let synthetic = ClipboardPdu::FormatDataResponse(FormatDataResponse::new_error());
        let bytes = encode_vec(&synthetic).map_err(|e| {
            ironrdp::pdu::PduError::new(
                "ValidatingCliprdrClient",
                ironrdp::pdu::PduErrorKind::Encode,
            )
            .with_source(e)
        })?;
        self.inner.process(&bytes)
    }
}

impl AsAny for ValidatingCliprdrClient {
    #[inline]
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    #[inline]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl SvcProcessor for ValidatingCliprdrClient {
    fn channel_name(&self) -> ChannelName {
        self.inner.channel_name()
    }

    fn compression_condition(&self) -> CompressionCondition {
        self.inner.compression_condition()
    }

    fn start(&mut self) -> PduResult<Vec<SvcMessage>> {
        self.inner.start()
    }

    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        if let Ok(pdu) = ironrdp::core::decode::<ClipboardPdu<'_>>(payload) {
            match pdu {
                ClipboardPdu::FormatList(ref fl) => {
                    self.remote_file_list_format_id = None;
                    self.pending_format_request = None;
                    let negotiated = self.shared.negotiated_capabilities();
                    let long_names = negotiated.is_empty()
                        || negotiated
                            .contains(ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES);
                    if let Ok(formats) = fl.get_formats(long_names)
                        && let Some(file_fmt) = find_file_list_format(&formats)
                    {
                        self.remote_file_list_format_id = Some(file_fmt.id);
                    }
                }
                ClipboardPdu::FormatDataResponse(ref resp) => {
                    let req_fmt = self.pending_format_request.take();
                    if req_fmt.is_some()
                        && req_fmt == self.remote_file_list_format_id
                        && !resp.is_error()
                    {
                        if !self.shared.allows_remote_to_local_files() {
                            return self.forward_synthetic_format_data_error();
                        }
                        if let Ok(raw_list) = resp.to_file_list() {
                            let limits = self.shared.file_transfer_limits();
                            match validate_remote_file_descriptors(&raw_list.files, &limits) {
                                Ok(validated) => {
                                    self.shared.set_raw_validated_remote_files(validated);
                                }
                                Err(err) => {
                                    self.shared.reject_remote_file_batch(format!(
                                        "Blocked unsafe remote file list: {err}"
                                    ));
                                    return self.forward_synthetic_format_data_error();
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.inner.process(payload)
    }
}

impl SvcClientProcessor for ValidatingCliprdrClient {}

fn find_file_list_format(formats: &[ClipboardFormat]) -> Option<&ClipboardFormat> {
    formats.iter().find(|fmt| {
        fmt.name
            .as_ref()
            .is_some_and(|n| n.value() == ClipboardFormatName::FILE_LIST.value())
    })
}

fn select_remote_format(
    formats: &[ClipboardFormat],
    allow_text: bool,
    allow_image: bool,
) -> Option<(PendingRemoteFormat, ClipboardFormatId)> {
    if allow_text
        && let Some(fmt) = formats
            .iter()
            .find(|f| f.id == ClipboardFormatId::CF_UNICODETEXT)
    {
        return Some((PendingRemoteFormat::Text, fmt.id));
    }
    if allow_image {
        if let Some(fmt) = formats.iter().find(|f| {
            f.name
                .as_ref()
                .is_some_and(|n| n.value().eq_ignore_ascii_case(FORMAT_NAME_PNG))
        }) {
            return Some((PendingRemoteFormat::ImagePng, fmt.id));
        }
        if let Some(fmt) = formats.iter().find(|f| f.id == ClipboardFormatId::CF_DIB) {
            return Some((PendingRemoteFormat::ImageDib, fmt.id));
        }
        if let Some(fmt) = formats.iter().find(|f| f.id == ClipboardFormatId::CF_DIBV5) {
            return Some((PendingRemoteFormat::ImageDibV5, fmt.id));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder as _, Rgba, RgbaImage};
    use ironrdp::cliprdr::pdu::{
        Capabilities, ClipboardFileAttributes, ClipboardProtocolVersion, FormatList,
        FormatListResponse, PackedFileList,
    };
    use ironrdp::core::IntoOwned as _;
    use uuid::Uuid;

    use super::*;
    use crate::rdp_clipboard::bridge::{MockClipboardBridge, RdpClipboardBridge};
    use crate::rdp_clipboard::path_guard::collect_local_file_descriptors;

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.put_pixel(x, y, Rgba([(x * 40) as u8, (y * 60) as u8, 128, 255]));
            }
        }
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(img.as_raw(), w, h, ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    fn encode_pdu(pdu: ClipboardPdu<'_>) -> Vec<u8> {
        encode_vec(&pdu).unwrap()
    }

    fn decode_svc_messages(msgs: Vec<SvcMessage>) -> Vec<ClipboardPdu<'static>> {
        msgs.into_iter()
            .map(|m| {
                let bytes = m.encode_unframed_pdu().unwrap();
                ironrdp::core::decode::<ClipboardPdu<'_>>(&bytes)
                    .unwrap()
                    .to_owned_pdu()
            })
            .collect()
    }

    trait IntoOwnedPdu {
        fn to_owned_pdu(self) -> ClipboardPdu<'static>;
    }

    impl IntoOwnedPdu for ClipboardPdu<'_> {
        fn to_owned_pdu(self) -> ClipboardPdu<'static> {
            match self {
                ClipboardPdu::MonitorReady => ClipboardPdu::MonitorReady,
                ClipboardPdu::FormatList(v) => ClipboardPdu::FormatList(v.into_owned()),
                ClipboardPdu::FormatListResponse(v) => ClipboardPdu::FormatListResponse(v),
                ClipboardPdu::FormatDataRequest(v) => ClipboardPdu::FormatDataRequest(v),
                ClipboardPdu::FormatDataResponse(v) => {
                    ClipboardPdu::FormatDataResponse(v.into_owned())
                }
                ClipboardPdu::TemporaryDirectory(v) => {
                    ClipboardPdu::TemporaryDirectory(v.into_owned())
                }
                ClipboardPdu::Capabilities(v) => ClipboardPdu::Capabilities(v),
                ClipboardPdu::FileContentsRequest(v) => ClipboardPdu::FileContentsRequest(v),
                ClipboardPdu::FileContentsResponse(v) => {
                    ClipboardPdu::FileContentsResponse(v.into_owned())
                }
                ClipboardPdu::LockData(v) => ClipboardPdu::LockData(v),
                ClipboardPdu::UnlockData(v) => ClipboardPdu::UnlockData(v),
            }
        }
    }

    fn setup_ready_client(
        mode: RdpClipboardMode,
    ) -> (
        ValidatingCliprdrClient,
        Arc<ClipboardSharedState>,
        Arc<MockClipboardBridge>,
        mpsc::Receiver<DesktopClipboardEvent>,
    ) {
        setup_ready_client_with_policy(
            ResolvedRdpClipboardPolicy::default().with_modes(mode, RdpClipboardFileMode::Disabled),
            ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES,
        )
    }

    fn setup_ready_client_with_policy(
        policy: ResolvedRdpClipboardPolicy,
        server_caps_flags: ClipboardGeneralCapabilityFlags,
    ) -> (
        ValidatingCliprdrClient,
        Arc<ClipboardSharedState>,
        Arc<MockClipboardBridge>,
        mpsc::Receiver<DesktopClipboardEvent>,
    ) {
        let (event_tx, event_rx) = mpsc::channel(128);
        let bridge = MockClipboardBridge::new();
        let channel_registered = policy.clipboard_mode != RdpClipboardMode::Disabled;
        let shared = ClipboardSharedState::new(
            policy,
            channel_registered,
            bridge.temporary_directory(),
            event_tx,
        );
        let inner = CliprdrClient::new(Box::new(PipitCliprdrBackend::new(Arc::clone(&shared))));
        let mut client = ValidatingCliprdrClient::new(inner, Arc::clone(&shared));

        let server_caps = Capabilities::new(ClipboardProtocolVersion::V2, server_caps_flags);
        client
            .process(&encode_pdu(ClipboardPdu::Capabilities(server_caps)))
            .unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::MonitorReady))
            .unwrap();

        let actions = shared.drain_actions();
        assert!(matches!(actions[0], BackendAction::RequestLocalFormatList));

        let init_formats = shared
            .prepare_local_snapshot_advertisement(None, true)
            .unwrap();
        let init_msgs: Vec<SvcMessage> = client.initiate_copy(&init_formats).unwrap().into();
        let init_pdus = decode_svc_messages(init_msgs);
        assert!(matches!(init_pdus[0], ClipboardPdu::Capabilities(_)));
        assert!(matches!(init_pdus[1], ClipboardPdu::TemporaryDirectory(_)));
        assert!(matches!(init_pdus[2], ClipboardPdu::FormatList(_)));

        client
            .process(&encode_pdu(ClipboardPdu::FormatListResponse(
                FormatListResponse::Ok,
            )))
            .unwrap();
        assert!(shared.is_ready());
        (client, shared, bridge, event_rx)
    }

    fn full_file_caps() -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES | DEFAULT_FILE_CLIPRDR_CAPABILITIES
    }

    #[tokio::test]
    async fn full_local_to_remote_and_remote_to_local_text_cycle_with_echo_suppression() {
        let (mut client, shared, bridge, mut event_rx) =
            setup_ready_client(RdpClipboardMode::Bidirectional);

        let ev = event_rx.recv().await.unwrap();
        assert!(matches!(
            ev,
            DesktopClipboardEvent::StatusChanged(status)
                if status.channel_state == DesktopClipboardChannelState::Ready
        ));

        // 1. Local -> Remote text (CJK + multiline).
        bridge.set_local_text("第一行\nsecond line");
        let snap = bridge.read_snapshot().await.unwrap();
        let fmts = shared
            .prepare_local_snapshot_advertisement(snap, false)
            .unwrap();
        assert_eq!(fmts[0].id, ClipboardFormatId::CF_UNICODETEXT);
        let msgs: Vec<SvcMessage> = client.initiate_copy(&fmts).unwrap().into();
        assert!(matches!(
            decode_svc_messages(msgs)[0],
            ClipboardPdu::FormatList(_)
        ));

        client
            .process(&encode_pdu(ClipboardPdu::FormatDataRequest(
                FormatDataRequest {
                    format: ClipboardFormatId::CF_UNICODETEXT,
                },
            )))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::SubmitFormatData(resp) => {
                assert!(!resp.is_error());
                let text = decode_cf_unicodetext(resp.data(), 1024).unwrap();
                assert_eq!(text, "第一行\nsecond line");
                let sent: Vec<SvcMessage> = client.submit_format_data(resp).unwrap().into();
                assert!(matches!(
                    decode_svc_messages(sent)[0],
                    ClipboardPdu::FormatDataResponse(_)
                ));
            }
            other => panic!("expected SubmitFormatData, got {other:?}"),
        }

        // 2. Remote -> Local text.
        let remote_formats = [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];
        let fl = FormatList::new_unicode(&remote_formats, true).unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::InitiatePaste(id) => {
                assert_eq!(id, ClipboardFormatId::CF_UNICODETEXT);
                let paste_msgs: Vec<SvcMessage> = client.initiate_paste(id).unwrap().into();
                assert!(matches!(
                    decode_svc_messages(paste_msgs)[0],
                    ClipboardPdu::FormatDataRequest(_)
                ));
            }
            other => panic!("expected InitiatePaste, got {other:?}"),
        }

        let remote_utf16 = encode_cf_unicodetext("远端文本\nline2", 1024).unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FormatDataResponse(
                FormatDataResponse::new_data(remote_utf16),
            )))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::WriteRemoteText(text) => {
                assert_eq!(text, "远端文本\nline2");
                let seq = bridge.write_text(text).await.unwrap();
                shared.record_remote_write_sequence(seq);
            }
            other => panic!("expected WriteRemoteText, got {other:?}"),
        }
        assert_eq!(bridge.written_texts(), vec!["远端文本\nline2".to_string()]);

        let echo_snap = bridge.read_snapshot().await.unwrap();
        assert!(
            shared
                .prepare_local_snapshot_advertisement(echo_snap, false)
                .is_none()
        );
    }

    #[tokio::test]
    async fn full_local_and_remote_image_cycle_png_and_dib() {
        let (mut client, shared, bridge, _event_rx) =
            setup_ready_client(RdpClipboardMode::Bidirectional);

        let png = make_png(6, 4);
        bridge.set_local_image_png(png.clone());
        let snap = bridge.read_snapshot().await.unwrap();
        let fmts = shared
            .prepare_local_snapshot_advertisement(snap, false)
            .unwrap();
        assert_eq!(fmts.len(), 2);

        client
            .process(&encode_pdu(ClipboardPdu::FormatDataRequest(
                FormatDataRequest {
                    format: ClipboardFormatId::new(LOCAL_FORMAT_ID_PNG),
                },
            )))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::SubmitFormatData(resp) => {
                assert!(!resp.is_error());
                assert_eq!(resp.data(), png.as_slice());
            }
            other => panic!("expected PNG SubmitFormatData, got {other:?}"),
        }

        client
            .process(&encode_pdu(ClipboardPdu::FormatDataRequest(
                FormatDataRequest {
                    format: ClipboardFormatId::CF_DIB,
                },
            )))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::SubmitFormatData(resp) => {
                assert!(!resp.is_error());
                assert_eq!(
                    u32::from_le_bytes([
                        resp.data()[0],
                        resp.data()[1],
                        resp.data()[2],
                        resp.data()[3]
                    ]),
                    40
                );
            }
            other => panic!("expected DIB SubmitFormatData, got {other:?}"),
        }

        let remote_dib = png_to_dib(&png, 1024 * 1024).unwrap();
        let fl = FormatList::new_unicode(&[ClipboardFormat::new(ClipboardFormatId::CF_DIB)], true)
            .unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::InitiatePaste(id) => {
                assert_eq!(id, ClipboardFormatId::CF_DIB);
                let _ = client.initiate_paste(id).unwrap();
            }
            other => panic!("expected InitiatePaste, got {other:?}"),
        }
        client
            .process(&encode_pdu(ClipboardPdu::FormatDataResponse(
                FormatDataResponse::new_data(remote_dib),
            )))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::WriteRemoteImagePng(out_png) => {
                assert!(out_png.starts_with(b"\x89PNG"));
                let seq = bridge.write_image_png(out_png).await.unwrap();
                shared.record_remote_write_sequence(seq);
            }
            other => panic!("expected WriteRemoteImagePng, got {other:?}"),
        }
        assert_eq!(bridge.written_images().len(), 1);
    }

    #[tokio::test]
    async fn local_to_remote_only_blocks_remote_copy_and_runtime_downgrade_drops_inflight() {
        let (mut l2r_client, l2r_shared, l2r_bridge, _rx) =
            setup_ready_client(RdpClipboardMode::LocalToRemoteOnly);

        let fl = FormatList::new_unicode(
            &[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)],
            true,
        )
        .unwrap();
        l2r_client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
            .unwrap();
        assert!(l2r_shared.drain_actions().is_empty());
        assert!(l2r_bridge.written_texts().is_empty());

        let (mut bi_client, bi_shared, bi_bridge, _rx2) =
            setup_ready_client(RdpClipboardMode::Bidirectional);
        bi_bridge.set_local_text("local-secret");
        let snap = bi_bridge.read_snapshot().await.unwrap();
        assert!(
            bi_shared
                .prepare_local_snapshot_advertisement(snap, false)
                .is_some()
        );

        let fl2 = FormatList::new_unicode(
            &[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)],
            true,
        )
        .unwrap();
        bi_client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl2)))
            .unwrap();
        match bi_shared.drain_actions().pop().unwrap() {
            BackendAction::InitiatePaste(id) => {
                let _ = bi_client.initiate_paste(id).unwrap();
            }
            other => panic!("expected InitiatePaste, got {other:?}"),
        }

        let clear = bi_shared
            .update_policy(RdpClipboardMode::Disabled, RdpClipboardFileMode::Disabled)
            .unwrap();
        assert!(clear);

        let payload = encode_cf_unicodetext("remote-should-drop", 1024).unwrap();
        bi_client
            .process(&encode_pdu(ClipboardPdu::FormatDataResponse(
                FormatDataResponse::new_data(payload),
            )))
            .unwrap();
        assert!(bi_shared.drain_actions().is_empty());
        assert!(bi_bridge.written_texts().is_empty());

        bi_client
            .process(&encode_pdu(ClipboardPdu::FormatDataRequest(
                FormatDataRequest {
                    format: ClipboardFormatId::CF_UNICODETEXT,
                },
            )))
            .unwrap();
        match bi_shared.drain_actions().pop().unwrap() {
            BackendAction::SubmitFormatData(resp) => assert!(resp.is_error()),
            other => panic!("expected error SubmitFormatData, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn local_to_remote_delayed_file_copy_supports_multi_chunk_nested_folder_and_lock() {
        let tmp = std::env::temp_dir().join(format!("pipit-l2r-test-{}", Uuid::new_v4()));
        let folder = tmp.join("bundle");
        let sub = folder.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let big_payload: Vec<u8> = (0..(FILE_CONTENTS_CHUNK_SIZE as usize + 500))
            .map(|i| (i % 251) as u8)
            .collect();
        fs::write(folder.join("big.bin"), &big_payload).unwrap();
        fs::write(sub.join("note.txt"), b"nested hello").unwrap();

        let policy = ResolvedRdpClipboardPolicy::default().with_modes(
            RdpClipboardMode::Bidirectional,
            RdpClipboardFileMode::Bidirectional,
        );
        let (mut client, shared, bridge, mut event_rx) =
            setup_ready_client_with_policy(policy, full_file_caps());

        let entries =
            collect_local_file_descriptors(&[folder.clone()], &shared.file_transfer_limits())
                .unwrap();
        assert_eq!(entries.len(), 4); // bundle, bundle\big.bin, bundle\sub, bundle\sub\note.txt

        // Copying sends only FormatList; zero ReadLocalFileChunk actions before remote requests them.
        let descriptors = shared
            .prepare_local_files_advertisement(Some(1), entries, false)
            .unwrap();
        let msgs: Vec<SvcMessage> = client.initiate_file_copy(descriptors).unwrap().into();
        let pdus = decode_svc_messages(msgs);
        assert!(matches!(pdus[0], ClipboardPdu::FormatList(_)));
        assert!(shared.drain_actions().is_empty());

        // Remote locks clipDataId=7, then local clipboard gets overwritten with text!
        client
            .process(&encode_pdu(ClipboardPdu::LockData(LockDataId(7))))
            .unwrap();
        bridge.set_local_text("overwritten locally");
        let text_snap = bridge.read_snapshot().await.unwrap();
        let _ = shared.prepare_local_snapshot_advertisement(text_snap, false);

        // Remote requests SIZE for bundle\big.bin (index 1) using lock 7.
        client
            .process(&encode_pdu(ClipboardPdu::FileContentsRequest(
                FileContentsRequest {
                    stream_id: 1,
                    index: 1,
                    flags: FileContentsFlags::SIZE,
                    position: 0,
                    requested_size: 8,
                    data_id: Some(7),
                },
            )))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::SubmitFileContents(resp) => {
                assert_eq!(resp.data_as_size().unwrap(), big_payload.len() as u64);
            }
            other => panic!("expected SIZE response, got {other:?}"),
        }

        // Remote requests two RANGE chunks from the locked snapshot (must succeed despite overwrite!).
        let mut received = Vec::new();
        for (stream_id, offset, req_len) in [
            (2_u32, 0_u64, FILE_CONTENTS_CHUNK_SIZE),
            (3_u32, u64::from(FILE_CONTENTS_CHUNK_SIZE), 500_u32),
        ] {
            client
                .process(&encode_pdu(ClipboardPdu::FileContentsRequest(
                    FileContentsRequest {
                        stream_id,
                        index: 1,
                        flags: FileContentsFlags::RANGE,
                        position: offset,
                        requested_size: req_len,
                        data_id: Some(7),
                    },
                )))
                .unwrap();
            match shared.drain_actions().pop().unwrap() {
                BackendAction::ReadLocalFileChunk {
                    stream_id,
                    snapshot_id,
                    file_index,
                    file_name,
                    path,
                    offset,
                    length,
                    expected_size,
                } => {
                    let mut f = File::open(&path).unwrap();
                    f.seek(SeekFrom::Start(offset)).unwrap();
                    let mut buf = vec![0_u8; length as usize];
                    let n = f.read(&mut buf).unwrap();
                    buf.truncate(n);
                    received.extend_from_slice(&buf);
                    let resp = shared.complete_local_file_chunk(
                        stream_id,
                        snapshot_id,
                        file_index,
                        file_name,
                        offset,
                        expected_size,
                        Ok(buf),
                    );
                    assert!(!resp.is_error());
                    let _ = client.submit_file_contents(resp).unwrap();
                }
                other => panic!("expected ReadLocalFileChunk, got {other:?}"),
            }
        }
        assert_eq!(received, big_payload);

        // Unlock releases snapshot.
        client
            .process(&encode_pdu(ClipboardPdu::UnlockData(LockDataId(7))))
            .unwrap();
        assert!(shared.inner.lock().locked_local_files.is_empty());

        let mut saw_in_progress = false;
        while let Ok(ev) = event_rx.try_recv() {
            if matches!(
                ev,
                DesktopClipboardEvent::TransferUpdated(s)
                    if s.direction == DesktopClipboardDirection::LocalToRemote
                        && s.phase == DesktopClipboardTransferPhase::InProgress
            ) {
                saw_in_progress = true;
            }
        }
        assert!(saw_in_progress);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn remote_to_local_stages_nested_folder_suppresses_echo_and_cleans_up_on_purge() {
        let staging_base = std::env::temp_dir().join(format!("pipit-r2l-stage-{}", Uuid::new_v4()));
        fs::create_dir_all(&staging_base).unwrap();

        let policy = ResolvedRdpClipboardPolicy::default().with_modes(
            RdpClipboardMode::Bidirectional,
            RdpClipboardFileMode::Bidirectional,
        );
        let (mut client, shared, bridge, mut event_rx) =
            setup_ready_client_with_policy(policy, full_file_caps());
        shared.set_staging_base(staging_base.clone());

        let file_fmt_id = ClipboardFormatId::new(0xC055);
        let fl = FormatList::new_unicode(
            &[ClipboardFormat::new(file_fmt_id).with_name(ClipboardFormatName::FILE_LIST)],
            true,
        )
        .unwrap();
        let out = client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
            .unwrap();
        let out_pdus = decode_svc_messages(out);
        assert!(matches!(
            out_pdus[0],
            ClipboardPdu::FormatListResponse(FormatListResponse::Ok)
        ));
        assert!(matches!(out_pdus[1], ClipboardPdu::LockData(LockDataId(1))));

        // Drain InitiatePaste for FileGroupDescriptorW.
        match shared.drain_actions().pop().unwrap() {
            BackendAction::InitiatePaste(id) => {
                assert_eq!(id, file_fmt_id);
                let _ = client.initiate_paste(id).unwrap();
            }
            other => panic!("expected InitiatePaste, got {other:?}"),
        }

        let big_bytes: Vec<u8> = (0..(FILE_CONTENTS_CHUNK_SIZE as usize + 123))
            .map(|i| ((i * 7) % 256) as u8)
            .collect();
        let list = PackedFileList {
            files: vec![
                FileDescriptor::new("proj").with_attributes(ClipboardFileAttributes::DIRECTORY),
                FileDescriptor::new("proj\\big.dat").with_file_size(big_bytes.len() as u64),
                FileDescriptor::new("proj\\sub")
                    .with_attributes(ClipboardFileAttributes::DIRECTORY),
                FileDescriptor::new("proj\\sub\\hi.txt").with_file_size(5),
                FileDescriptor::new("solo.txt").with_file_size(4),
            ],
        };
        let list_resp = OwnedFormatDataResponse::new_file_list(&list).unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FormatDataResponse(list_resp)))
            .unwrap();

        // Serve chunks sequentially as requested.
        let file_contents: HashMap<i32, &[u8]> = HashMap::from([
            (1, big_bytes.as_slice()),
            (3, b"hello".as_slice()),
            (4, b"1234".as_slice()),
        ]);

        let mut written_top_levels = None;
        for _ in 0..16 {
            let actions = shared.drain_actions();
            if actions.is_empty() {
                break;
            }
            for action in actions {
                match action {
                    BackendAction::RequestFileContents(req) => {
                        assert_eq!(req.data_id, Some(1));
                        let _ = client.request_file_contents(req.clone()).unwrap();
                        let src = file_contents[&req.index];
                        let start = req.position as usize;
                        let end = (start + req.requested_size as usize).min(src.len());
                        client
                            .process(&encode_pdu(ClipboardPdu::FileContentsResponse(
                                FileContentsResponse::new_data_response(
                                    req.stream_id,
                                    src[start..end].to_vec(),
                                ),
                            )))
                            .unwrap();
                    }
                    BackendAction::WriteRemoteFileChunk {
                        transfer_id,
                        mut file,
                        chunk,
                        is_file_done,
                    } => {
                        file.write_all(&chunk).unwrap();
                        if is_file_done {
                            file.flush().unwrap();
                            shared.complete_remote_file_chunk(transfer_id, Ok(None));
                        } else {
                            shared.complete_remote_file_chunk(transfer_id, Ok(Some(file)));
                        }
                    }
                    BackendAction::WriteRemoteFiles(paths) => {
                        let seq = bridge.write_files(paths.clone()).await.unwrap();
                        shared.record_remote_write_sequence(seq);
                        written_top_levels = Some(paths);
                    }
                    other => panic!("unexpected action: {other:?}"),
                }
            }
        }

        let top_levels = written_top_levels.expect("expected WriteRemoteFiles");
        assert_eq!(top_levels.len(), 2);
        assert_eq!(top_levels[0].file_name().unwrap(), "proj");
        assert_eq!(top_levels[1].file_name().unwrap(), "solo.txt");
        assert_eq!(fs::read(top_levels[0].join("big.dat")).unwrap(), big_bytes);
        assert_eq!(
            fs::read(top_levels[0].join("sub/hi.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(fs::read(&top_levels[1]).unwrap(), b"1234");

        // Echo suppression must ignore the staged files we just wrote to the local clipboard!
        assert!(!shared.should_scan_local_files(None, &top_levels, false));

        // Verify Completed event was emitted.
        let mut saw_completed = false;
        while let Ok(ev) = event_rx.try_recv() {
            if matches!(
                ev,
                DesktopClipboardEvent::TransferUpdated(s)
                    if s.direction == DesktopClipboardDirection::RemoteToLocal
                        && s.phase == DesktopClipboardTransferPhase::Completed
                        && s.completed_files == 3
            ) {
                saw_completed = true;
            }
        }
        assert!(saw_completed);

        // Purging removes the staging root completely.
        let stage_root = shared.staging_root().unwrap();
        assert!(stage_root.exists());
        shared.purge_staging();
        assert!(!stage_root.exists());
        let _ = fs::remove_dir_all(&staging_base);
    }

    #[tokio::test]
    async fn local_to_remote_only_blocks_remote_file_list() {
        let policy = ResolvedRdpClipboardPolicy::default().with_modes(
            RdpClipboardMode::LocalToRemoteOnly,
            RdpClipboardFileMode::Bidirectional,
        );
        let (mut client, shared, bridge, _rx) =
            setup_ready_client_with_policy(policy, full_file_caps());

        let fl = FormatList::new_unicode(
            &[ClipboardFormat::new(ClipboardFormatId::new(0xC055))
                .with_name(ClipboardFormatName::FILE_LIST)],
            true,
        )
        .unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
            .unwrap();
        assert!(shared.drain_actions().is_empty());
        assert!(bridge.written_files().is_empty());
    }

    #[tokio::test]
    async fn malicious_raw_file_paths_and_oversize_batches_are_rejected_without_disk_writes() {
        let staging_base = std::env::temp_dir().join(format!("pipit-sec-stage-{}", Uuid::new_v4()));
        fs::create_dir_all(&staging_base).unwrap();

        for (bad_name, custom_policy) in [
            (
                "..\\..\\outside.txt",
                ResolvedRdpClipboardPolicy::default().with_modes(
                    RdpClipboardMode::Bidirectional,
                    RdpClipboardFileMode::Bidirectional,
                ),
            ),
            (
                "/etc/passwd",
                ResolvedRdpClipboardPolicy::default().with_modes(
                    RdpClipboardMode::Bidirectional,
                    RdpClipboardFileMode::Bidirectional,
                ),
            ),
            (
                "ok.txt",
                ResolvedRdpClipboardPolicy {
                    max_file_total_bytes: 5,
                    ..ResolvedRdpClipboardPolicy::default().with_modes(
                        RdpClipboardMode::Bidirectional,
                        RdpClipboardFileMode::Bidirectional,
                    )
                },
            ),
        ] {
            let (mut client, shared, bridge, mut event_rx) =
                setup_ready_client_with_policy(custom_policy, full_file_caps());
            shared.set_staging_base(staging_base.clone());

            let fl = FormatList::new_unicode(
                &[ClipboardFormat::new(ClipboardFormatId::new(0xC055))
                    .with_name(ClipboardFormatName::FILE_LIST)],
                true,
            )
            .unwrap();
            client
                .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
                .unwrap();
            match shared.drain_actions().pop().unwrap() {
                BackendAction::InitiatePaste(id) => {
                    let _ = client.initiate_paste(id).unwrap();
                }
                other => panic!("expected InitiatePaste, got {other:?}"),
            }

            let list = PackedFileList {
                files: vec![FileDescriptor::new(bad_name).with_file_size(10)],
            };
            let list_resp = OwnedFormatDataResponse::new_file_list(&list).unwrap();
            client
                .process(&encode_pdu(ClipboardPdu::FormatDataResponse(list_resp)))
                .unwrap();

            assert!(shared.drain_actions().is_empty());
            assert!(shared.staging_root().is_none());
            assert!(bridge.written_files().is_empty());

            let mut saw_error = false;
            let mut saw_failed = false;
            while let Ok(ev) = event_rx.try_recv() {
                match ev {
                    DesktopClipboardEvent::Notice {
                        severity: DesktopClipboardNoticeSeverity::Error,
                        ..
                    } => saw_error = true,
                    DesktopClipboardEvent::TransferUpdated(s)
                        if s.phase == DesktopClipboardTransferPhase::Failed =>
                    {
                        saw_failed = true
                    }
                    _ => {}
                }
            }
            assert!(
                saw_error && saw_failed,
                "missing error/failed events for {bad_name}"
            );
        }

        // Verify staging_base stayed completely empty.
        assert_eq!(fs::read_dir(&staging_base).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&staging_base);
    }

    #[tokio::test]
    async fn mid_transfer_cancel_stops_requests_purges_partial_files_and_emits_cancelled() {
        let staging_base =
            std::env::temp_dir().join(format!("pipit-cancel-stage-{}", Uuid::new_v4()));
        fs::create_dir_all(&staging_base).unwrap();

        let policy = ResolvedRdpClipboardPolicy::default().with_modes(
            RdpClipboardMode::Bidirectional,
            RdpClipboardFileMode::Bidirectional,
        );
        let (mut client, shared, bridge, mut event_rx) =
            setup_ready_client_with_policy(policy, full_file_caps());
        shared.set_staging_base(staging_base.clone());

        let fl = FormatList::new_unicode(
            &[ClipboardFormat::new(ClipboardFormatId::new(0xC055))
                .with_name(ClipboardFormatName::FILE_LIST)],
            true,
        )
        .unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FormatList(fl)))
            .unwrap();
        match shared.drain_actions().pop().unwrap() {
            BackendAction::InitiatePaste(id) => {
                let _ = client.initiate_paste(id).unwrap();
            }
            other => panic!("expected InitiatePaste, got {other:?}"),
        }

        let total_size = u64::from(FILE_CONTENTS_CHUNK_SIZE) * 2;
        let list = PackedFileList {
            files: vec![FileDescriptor::new("large.bin").with_file_size(total_size)],
        };
        client
            .process(&encode_pdu(ClipboardPdu::FormatDataResponse(
                OwnedFormatDataResponse::new_file_list(&list).unwrap(),
            )))
            .unwrap();

        // Receive first chunk request & send chunk 1.
        let req = match shared.drain_actions().pop().unwrap() {
            BackendAction::RequestFileContents(r) => r,
            other => panic!("expected RequestFileContents, got {other:?}"),
        };
        let _ = client.request_file_contents(req.clone()).unwrap();
        client
            .process(&encode_pdu(ClipboardPdu::FileContentsResponse(
                FileContentsResponse::new_data_response(
                    req.stream_id,
                    vec![0xAB; FILE_CONTENTS_CHUNK_SIZE as usize],
                ),
            )))
            .unwrap();
        let (transfer_id, mut file, chunk) = match shared.drain_actions().pop().unwrap() {
            BackendAction::WriteRemoteFileChunk {
                transfer_id,
                file,
                chunk,
                ..
            } => (transfer_id, file, chunk),
            other => panic!("expected WriteRemoteFileChunk, got {other:?}"),
        };
        file.write_all(&chunk).unwrap();
        let stage_root = shared.staging_root().unwrap();
        assert!(stage_root.join("batch-1/large.bin").exists());

        // Cancel BEFORE complete_remote_file_chunk arrives!
        shared.cancel_transfer();
        assert!(!stage_root.join("batch-1").exists());

        // Late chunk completion MUST be ignored with no further RequestFileContents.
        shared.complete_remote_file_chunk(transfer_id, Ok(Some(file)));
        assert!(shared.drain_actions().is_empty());
        assert!(bridge.written_files().is_empty());

        let mut saw_cancelled = false;
        while let Ok(ev) = event_rx.try_recv() {
            if matches!(
                ev,
                DesktopClipboardEvent::TransferUpdated(s)
                    if s.phase == DesktopClipboardTransferPhase::Cancelled
            ) {
                saw_cancelled = true;
            }
        }
        assert!(saw_cancelled);
        shared.purge_staging();
        let _ = fs::remove_dir_all(&staging_base);
    }
}
