//! Session-scoped output recording. Disk I/O runs on a bounded background worker.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use parking_lot::Mutex;
use pipit_core::command_history::RecordingAnchor;
use pipit_core::session_history::ConnectionAttempt;
use pipit_core::{SessionId, TerminalSize};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{SessionRecorder, default_recordings_dir};

static QUOTA_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedSegment {
    pub id: Uuid,
    pub file_name: String,
    pub start_offset_ms: u64,
    pub end_offset_ms: Option<u64>,
    pub missing_initial_state: bool,
    pub incomplete: bool,
    pub reason: Option<String>,
    #[serde(skip)]
    pub missing: bool,
}

impl RecordedSegment {
    pub fn path(&self, directory: &Path) -> Option<PathBuf> {
        let file = Path::new(&self.file_name);
        if file.components().count() != 1
            || file.extension()?.to_str()? != "cast"
            || Uuid::parse_str(file.file_stem()?.to_str()?).ok()? != self.id
        {
            return None;
        }
        Some(directory.join(file))
    }

    pub fn contains(&self, offset_ms: u64) -> bool {
        offset_ms >= self.start_offset_ms && self.end_offset_ms.is_none_or(|end| offset_ms <= end)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecordingIndex {
    pub version: u32,
    pub attempt: ConnectionAttempt,
    pub session: SessionId,
    pub host_id: Option<Uuid>,
    pub title: String,
    pub protocol: String,
    pub start_ms: u64,
    pub destination_fingerprint: Option<String>,
    pub segments: Vec<RecordedSegment>,
}

impl SessionRecordingIndex {
    pub fn is_partial(&self) -> bool {
        self.segments
            .iter()
            .any(|segment| segment.incomplete || segment.missing_initial_state)
            || self.segments.windows(2).any(|pair| {
                pair[0]
                    .end_offset_ms
                    .is_none_or(|end| end < pair[1].start_offset_ms)
            })
    }
}

struct Active {
    id: Uuid,
    path: PathBuf,
    start: Instant,
}

#[derive(Default)]
struct Shared {
    index: Option<SessionRecordingIndex>,
    origin: Option<Instant>,
    active: Option<Active>,
    last_error: Option<String>,
    directory: Option<PathBuf>,
    max_total_bytes: u64,
}

enum Job {
    Start {
        id: Uuid,
        path: PathBuf,
        size: TerminalSize,
        index: Option<SessionRecordingIndex>,
    },
    Output(Uuid, f64, Vec<u8>),
    Resize(Uuid, f64, TerminalSize),
    Stop(
        Uuid,
        u64,
        Option<String>,
        Option<SessionRecordingIndex>,
        PathBuf,
    ),
    Flush(oneshot::Sender<()>),
}

pub struct RecordingCoordinator {
    shared: Arc<Mutex<Shared>>,
    sender: mpsc::SyncSender<Job>,
}

impl RecordingCoordinator {
    pub fn new() -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            max_total_bytes: 2 * 1024 * 1024 * 1024,
            ..Shared::default()
        }));
        let (sender, receiver) = mpsc::sync_channel(256);
        let state = shared.clone();
        std::thread::Builder::new()
            .name("pipit-recording".into())
            .spawn(move || {
                const QUOTA_REFRESH_INTERVAL: std::time::Duration =
                    std::time::Duration::from_secs(2);
                const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
                let mut current: Option<(Uuid, SessionRecorder)> = None;
                let mut worker_index: Option<(SessionRecordingIndex, PathBuf)> = None;
                let mut cached_other_bytes: u64 = 0;
                let mut last_quota_scan: Option<Instant> = None;
                let mut last_flush = Instant::now();
                while let Ok(job) = receiver.recv() {
                    let result = match job {
                        Job::Start {
                            id,
                            path,
                            size,
                            index,
                        } => {
                            if let Some((_, old)) = current.take() {
                                let _ = old.finish();
                            }
                            let root = path.parent().unwrap_or_else(|| Path::new(".")).to_owned();
                            worker_index = index.map(|index| (index, root.clone()));
                            let persisted = worker_index
                                .as_ref()
                                .map_or(Ok(()), |(index, root)| persist_owned_index(index, root));
                            persisted
                                .and_then(|_| {
                                    let _guard = QUOTA_WRITE
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let used = managed_recording_size(&root)?;
                                    if used >= state.lock().max_total_bytes {
                                        return Err(std::io::Error::other(
                                            "Managed recording capacity reached",
                                        ));
                                    }
                                    let recorder = SessionRecorder::start(path, size, None)?;
                                    cached_other_bytes = used;
                                    last_quota_scan = Some(Instant::now());
                                    last_flush = Instant::now();
                                    current = Some((id, recorder));
                                    Ok(())
                                })
                                .map_err(|error| (id, error))
                        }
                        Job::Output(id, time, bytes) => current
                            .as_mut()
                            .filter(|(active, _)| *active == id)
                            .map_or(Ok(()), |(_, recorder)| {
                                if last_quota_scan
                                    .is_none_or(|t| t.elapsed() >= QUOTA_REFRESH_INTERVAL)
                                {
                                    let _guard = QUOTA_WRITE
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let root =
                                        recorder.path().parent().unwrap_or_else(|| Path::new("."));
                                    let used = managed_recording_size(root)
                                        .map_err(|error| (id, error))?;
                                    let own = fs::metadata(recorder.path())
                                        .map_or(0, |metadata| metadata.len());
                                    cached_other_bytes = used.saturating_sub(own);
                                    last_quota_scan = Some(Instant::now());
                                }
                                let allowed = state
                                    .lock()
                                    .max_total_bytes
                                    .saturating_sub(cached_other_bytes);
                                recorder.set_byte_limit(allowed);
                                recorder
                                    .record_output_at(&bytes, time)
                                    .and_then(|_| {
                                        if last_flush.elapsed() >= FLUSH_INTERVAL {
                                            last_flush = Instant::now();
                                            recorder.flush()
                                        } else {
                                            Ok(())
                                        }
                                    })
                                    .map_err(|error| (id, error))
                            }),
                        Job::Resize(id, time, size) => current
                            .as_mut()
                            .filter(|(active, _)| *active == id)
                            .map_or(Ok(()), |(_, recorder)| {
                                if last_quota_scan
                                    .is_none_or(|t| t.elapsed() >= QUOTA_REFRESH_INTERVAL)
                                {
                                    let _guard = QUOTA_WRITE
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let root =
                                        recorder.path().parent().unwrap_or_else(|| Path::new("."));
                                    let used = managed_recording_size(root)
                                        .map_err(|error| (id, error))?;
                                    let own = fs::metadata(recorder.path())
                                        .map_or(0, |metadata| metadata.len());
                                    cached_other_bytes = used.saturating_sub(own);
                                    last_quota_scan = Some(Instant::now());
                                }
                                recorder.set_byte_limit(
                                    state
                                        .lock()
                                        .max_total_bytes
                                        .saturating_sub(cached_other_bytes),
                                );
                                recorder
                                    .record_resize_at(size, time)
                                    .and_then(|_| {
                                        if last_flush.elapsed() >= FLUSH_INTERVAL {
                                            last_flush = Instant::now();
                                            recorder.flush()
                                        } else {
                                            Ok(())
                                        }
                                    })
                                    .map_err(|error| (id, error))
                            }),
                        Job::Stop(id, end, reason, mut index, root) => {
                            let result =
                                if current.as_ref().is_some_and(|(active, _)| *active == id) {
                                    current
                                        .take()
                                        .unwrap()
                                        .1
                                        .finish()
                                        .map(|_| ())
                                        .map_err(|error| (id, error))
                                } else {
                                    Ok(())
                                };
                            finish_segment(&state, id, end, reason);
                            if let Some(index) = index.as_mut() {
                                if let Err((_, error)) = &result {
                                    if let Some(segment) =
                                        index.segments.iter_mut().find(|segment| segment.id == id)
                                    {
                                        segment.incomplete = true;
                                        segment.reason = Some(error.to_string());
                                    }
                                }
                            }
                            worker_index = index.map(|index| (index, root));
                            let persisted = worker_index
                                .as_ref()
                                .map_or(Ok(()), |(index, root)| persist_owned_index(index, root))
                                .map_err(|error| (id, error));
                            result.and(persisted)
                        }
                        Job::Flush(sender) => {
                            if let Some((_, recorder)) = current.as_mut() {
                                let _ = recorder.flush();
                                last_flush = Instant::now();
                            }
                            let _ = sender.send(());
                            Ok(())
                        }
                    };
                    if let Err((id, error)) = result {
                        let (end, belongs_to_current) = {
                            let mut shared = state.lock();
                            if shared.active.as_ref().is_some_and(|active| active.id == id) {
                                shared.active.take();
                            }
                            let belongs = shared.index.as_ref().is_some_and(|index| {
                                index.segments.iter().any(|segment| segment.id == id)
                            });
                            if belongs {
                                shared.last_error = Some(error.to_string());
                            }
                            (
                                shared.origin.map_or(0, |origin| millis(origin.elapsed())),
                                belongs,
                            )
                        };
                        finish_segment(&state, id, end, Some(error.to_string()));
                        if current.as_ref().is_some_and(|(active, _)| *active == id) {
                            let (_, recorder) = current.take().unwrap();
                            let _ = recorder.finish();
                        }
                        if let Some((index, root)) = worker_index.as_mut() {
                            if let Some(segment) =
                                index.segments.iter_mut().find(|segment| segment.id == id)
                            {
                                let duration = segment
                                    .path(root)
                                    .and_then(|path| crate::RecordingPlayer::load(&path).ok())
                                    .map_or(0., |player| player.duration_secs());
                                segment.end_offset_ms =
                                    Some(segment.end_offset_ms.unwrap_or_else(|| {
                                        segment
                                            .start_offset_ms
                                            .saturating_add((duration * 1000.) as u64)
                                    }));
                                segment.incomplete = true;
                                segment.reason = Some(error.to_string());
                            }
                            if let Err(failure) = persist_owned_index(index, root) {
                                if belongs_to_current {
                                    state.lock().last_error =
                                        Some(format!("Recording index: {failure}"));
                                }
                            }
                        }
                        if belongs_to_current {
                            persist_index(&state);
                        }
                    }
                    // A full queue closes the visible state immediately. Finish the readable prefix.
                    if current.as_ref().is_some_and(|(id, _)| {
                        let shared = state.lock();
                        shared.last_error.is_some()
                            && shared.active.as_ref().is_none_or(|active| active.id != *id)
                    }) {
                        let (id, recorder) = current.take().unwrap();
                        let _ = recorder.finish();
                        let (end, reason) = {
                            let shared = state.lock();
                            (
                                shared.origin.map_or(0, |origin| millis(origin.elapsed())),
                                shared.last_error.clone(),
                            )
                        };
                        finish_segment(&state, id, end, reason);
                        persist_index(&state);
                    }
                }
                if let Some((id, recorder)) = current {
                    let _ = recorder.finish();
                    let end = state
                        .lock()
                        .origin
                        .map_or(0, |origin| millis(origin.elapsed()));
                    finish_segment(&state, id, end, Some("Session closed".into()));
                    persist_index(&state);
                }
            })
            .expect("recording worker");
        Self { shared, sender }
    }

    pub fn bind(&self, index: SessionRecordingIndex, elapsed_ms: u64) {
        if self
            .shared
            .lock()
            .index
            .as_ref()
            .is_some_and(|previous| previous.attempt == index.attempt)
        {
            return;
        }
        self.stop(Some("Connection attempt ended".into()));
        let mut shared = self.shared.lock();
        shared.index = Some(index);
        shared.origin = Instant::now().checked_sub(std::time::Duration::from_millis(elapsed_ms));
        shared.last_error = None;
    }

    pub fn start(
        &self,
        path: PathBuf,
        size: TerminalSize,
        initially_empty: bool,
    ) -> std::io::Result<()> {
        let mut shared = self.shared.lock();
        if shared.active.is_some() {
            return Ok(());
        }
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| Uuid::parse_str(stem).ok())
            .unwrap_or_else(Uuid::new_v4);
        let offset = shared.origin.map_or(0, |origin| millis(origin.elapsed()));
        shared.directory = path.parent().map(Path::to_owned);
        if let Some(index) = shared.index.as_mut() {
            if index.segments.len() >= 256 {
                return Err(std::io::Error::other("Recording segment limit reached"));
            }
            index.segments.push(RecordedSegment {
                id,
                file_name: path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into(),
                start_offset_ms: offset,
                end_offset_ms: None,
                missing_initial_state: !initially_empty,
                incomplete: true,
                reason: Some("Recording in progress or interrupted".into()),
                missing: false,
            });
        }
        shared.active = Some(Active {
            id,
            path: path.clone(),
            start: Instant::now(),
        });
        shared.last_error = None;
        let index = shared.index.clone();
        if self
            .sender
            .try_send(Job::Start {
                id,
                path,
                size,
                index,
            })
            .is_err()
        {
            shared.active.take();
            if let Some(index) = shared.index.as_mut()
                && index
                    .segments
                    .last()
                    .is_some_and(|segment| segment.id == id)
            {
                index.segments.pop();
            }
            shared.last_error = Some("Recording queue is full".into());
            return Err(std::io::Error::other("Recording queue is full"));
        }
        Ok(())
    }

    pub fn record_output(&self, bytes: &[u8]) {
        let mut shared = self.shared.lock();
        let Some(active) = &shared.active else {
            return;
        };
        if self
            .sender
            .try_send(Job::Output(
                active.id,
                active.start.elapsed().as_secs_f64(),
                bytes.to_vec(),
            ))
            .is_err()
        {
            shared.active.take();
            shared.last_error = Some("Recording truncated: background queue is full".into());
        }
    }

    pub fn record_resize(&self, size: TerminalSize) {
        let mut shared = self.shared.lock();
        let Some(active) = &shared.active else {
            return;
        };
        if self
            .sender
            .try_send(Job::Resize(
                active.id,
                active.start.elapsed().as_secs_f64(),
                size,
            ))
            .is_err()
        {
            shared.active.take();
            shared.last_error = Some("Recording truncated: background queue is full".into());
        }
    }

    pub fn stop(&self, reason: Option<String>) -> Option<PathBuf> {
        let mut shared = self.shared.lock();
        let active = shared.active.take()?;
        let end = shared.origin.map_or(0, |origin| millis(origin.elapsed()));
        if let Some(segment) = shared.index.as_mut().and_then(|index| {
            index
                .segments
                .iter_mut()
                .find(|segment| segment.id == active.id)
        }) {
            segment.end_offset_ms = Some(end.max(segment.start_offset_ms));
            segment.incomplete = reason.is_some();
            segment.reason = reason.clone();
        }
        let index = shared.index.clone();
        let root = active
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_owned();
        if self
            .sender
            .try_send(Job::Stop(active.id, end, reason, index, root))
            .is_err()
        {
            shared.last_error = Some("Recording truncated: background queue is full".into());
        }
        Some(active.path)
    }

    pub fn flush(&self) -> std::io::Result<oneshot::Receiver<()>> {
        let (sender, receiver) = oneshot::channel();
        self.sender
            .try_send(Job::Flush(sender))
            .map_err(|_| std::io::Error::other("Recording queue is full"))?;
        Ok(receiver)
    }

    pub fn is_recording(&self) -> bool {
        self.shared.lock().active.is_some()
    }
    pub fn set_capacity(&self, max_total_bytes: u64) {
        self.shared.lock().max_total_bytes =
            max_total_bytes.clamp(64 * 1024 * 1024, 64 * 1024 * 1024 * 1024);
    }
    pub fn last_error(&self) -> Option<String> {
        self.shared.lock().last_error.clone()
    }
    pub fn index(&self) -> Option<SessionRecordingIndex> {
        self.shared.lock().index.clone()
    }
    pub fn forget(&self, attempt: ConnectionAttempt) {
        let mut shared = self.shared.lock();
        if shared
            .index
            .as_ref()
            .is_some_and(|index| index.attempt == attempt)
        {
            shared.index = None;
        }
    }
    pub fn anchor(&self) -> Option<RecordingAnchor> {
        self.shared
            .lock()
            .active
            .as_ref()
            .map(|active| RecordingAnchor {
                segment_id: active.id,
                offset_ms: millis(active.start.elapsed()),
            })
    }
}

impl Default for RecordingCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

fn millis(duration: std::time::Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

fn finish_segment(state: &Mutex<Shared>, id: Uuid, end: u64, reason: Option<String>) {
    let mut shared = state.lock();
    if let Some(segment) = shared
        .index
        .as_mut()
        .and_then(|index| index.segments.iter_mut().find(|segment| segment.id == id))
    {
        segment.end_offset_ms = Some(end.max(segment.start_offset_ms));
        segment.incomplete = reason.is_some();
        segment.reason = reason;
    }
}

fn persist_index(state: &Mutex<Shared>) {
    let Some(index) = state.lock().index.clone() else {
        return;
    };
    let root = state
        .lock()
        .directory
        .clone()
        .unwrap_or_else(default_recordings_dir);
    let result = persist_owned_index(&index, &root);
    if let Err(error) = result {
        state.lock().last_error = Some(format!("Recording index: {error}"));
    }
}
fn persist_owned_index(index: &SessionRecordingIndex, root: &Path) -> std::io::Result<()> {
    (|| {
        let directory = root.join("managed");
        fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        }
        let path = directory.join(format!("{}.json", index.attempt.id));
        let temporary = directory.join(format!("{}.part", Uuid::new_v4()));
        let result = (|| {
            use std::io::Write;
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&serde_json::to_vec(&index)?)?;
            file.sync_all()?;
            fs::rename(&temporary, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    })()
}

pub fn load_recording_indexes(directory: &Path) -> std::io::Result<Vec<SessionRecordingIndex>> {
    let managed = directory.join("managed");
    if !managed.exists() {
        return Ok(Vec::new());
    }
    let mut indexes = Vec::new();
    for entry in fs::read_dir(managed)?.take(10_000) {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json")
            || fs::metadata(&path)?.len() > 256 * 1024
        {
            continue;
        }
        let Ok(mut index) = serde_json::from_slice::<SessionRecordingIndex>(&fs::read(path)?)
        else {
            continue;
        };
        for segment in &mut index.segments {
            segment.missing = segment.path(directory).is_none_or(|path| !path.is_file());
        }
        if index.version == 1
            && index.segments.len() <= 256
            && index
                .segments
                .iter()
                .all(|segment| segment.path(directory).is_some())
        {
            indexes.push(index);
        }
    }
    indexes.sort_by_key(|index| (index.start_ms, index.attempt.id));
    Ok(indexes)
}

pub fn delete_recording_index(
    directory: &Path,
    index: &SessionRecordingIndex,
) -> std::io::Result<()> {
    for segment in &index.segments {
        let path = segment
            .path(directory)
            .ok_or_else(|| std::io::Error::other("Invalid recording path"))?;
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    match fs::remove_file(
        directory
            .join("managed")
            .join(format!("{}.json", index.attempt.id)),
    ) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn managed_recording_size(directory: &Path) -> std::io::Result<u64> {
    let mut size = 0u64;
    for index in load_recording_indexes(directory)? {
        for segment in index.segments {
            if let Some(path) = segment.path(directory) {
                if let Ok(metadata) = fs::metadata(path) {
                    size = size.saturating_add(metadata.len());
                }
            }
        }
    }
    Ok(size)
}

/// Expire only managed, finished attempts. Standalone legacy recordings are never selected.
pub fn cleanup_managed_recordings(
    directory: &Path,
    now_ms: u64,
    retention_days: u32,
    max_bytes: u64,
) -> std::io::Result<Vec<Uuid>> {
    let mut indexes = load_recording_indexes(directory)?;
    indexes.sort_by_key(|index| (index.start_ms, index.attempt.id));
    let mut total = managed_recording_size(directory)?;
    let mut removed = Vec::new();
    for index in indexes {
        if index
            .segments
            .iter()
            .any(|segment| segment.end_offset_ms.is_none())
        {
            continue;
        }
        let expired = retention_days > 0
            && index.start_ms < now_ms.saturating_sub(u64::from(retention_days) * 86_400_000);
        if !expired && total <= max_bytes {
            continue;
        }
        let size = index
            .segments
            .iter()
            .filter_map(|segment| segment.path(directory))
            .filter_map(|path| fs::metadata(path).ok())
            .map(|metadata| metadata.len())
            .sum::<u64>();
        delete_recording_index(directory, &index)?;
        total = total.saturating_sub(size);
        removed.extend(index.segments.iter().map(|segment| segment.id));
    }
    Ok(removed)
}

pub fn recover_interrupted_recordings(
    directory: &Path,
    live_attempts: &std::collections::HashSet<Uuid>,
) -> std::io::Result<()> {
    for mut index in load_recording_indexes(directory)? {
        if live_attempts.contains(&index.attempt.id) {
            continue;
        }
        let mut changed = false;
        for segment in &mut index.segments {
            if segment.end_offset_ms.is_some() {
                continue;
            }
            let duration = segment
                .path(directory)
                .and_then(|path| crate::RecordingPlayer::load(&path).ok())
                .map_or(0., |player| player.duration_secs());
            segment.end_offset_ms = Some(
                segment
                    .start_offset_ms
                    .saturating_add((duration * 1000.) as u64),
            );
            segment.incomplete = true;
            segment.reason = Some("Recording interrupted before normal completion".into());
            changed = true;
        }
        if changed {
            persist_owned_index(&index, directory)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn index(attempt: ConnectionAttempt, session: SessionId) -> SessionRecordingIndex {
        SessionRecordingIndex {
            version: 1,
            attempt,
            session,
            host_id: Some(Uuid::new_v4()),
            title: "fixture".into(),
            protocol: "SSH".into(),
            start_ms: 1,
            destination_fingerprint: None,
            segments: Vec::new(),
        }
    }
    #[tokio::test]
    async fn rapid_stop_and_rebind_keep_attempt_indexes_and_output_independent() {
        let directory = tempfile::tempdir().unwrap();
        let recorder = RecordingCoordinator::new();
        let session = SessionId::new();
        let first = ConnectionAttempt {
            id: Uuid::new_v4(),
            generation: 1,
        };
        let second = ConnectionAttempt {
            id: Uuid::new_v4(),
            generation: 2,
        };
        let first_segment = Uuid::new_v4();
        let second_segment = Uuid::new_v4();
        recorder.bind(index(first, session), 0);
        recorder
            .start(
                directory.path().join(format!("{first_segment}.cast")),
                TerminalSize::new(40, 4),
                true,
            )
            .unwrap();
        recorder.record_output(b"OLD ATTEMPT\r\n");
        recorder.bind(index(second, session), 0);
        recorder
            .start(
                directory.path().join(format!("{second_segment}.cast")),
                TerminalSize::new(40, 4),
                true,
            )
            .unwrap();
        recorder.record_output(b"NEW ATTEMPT\r\n");
        recorder.stop(None);
        recorder.flush().unwrap().await.unwrap();
        let indexes = load_recording_indexes(directory.path()).unwrap();
        assert_eq!(indexes.len(), 2);
        let old = indexes.iter().find(|index| index.attempt == first).unwrap();
        let new = indexes
            .iter()
            .find(|index| index.attempt == second)
            .unwrap();
        assert_eq!(old.segments.len(), 1);
        assert_eq!(old.segments[0].id, first_segment);
        assert!(old.segments[0].incomplete);
        assert!(old.segments[0].end_offset_ms.is_some());
        assert_eq!(new.segments.len(), 1);
        assert_eq!(new.segments[0].id, second_segment);
        assert!(!new.segments[0].incomplete);
        for (index, own, other) in [
            (old, "OLD ATTEMPT", "NEW ATTEMPT"),
            (new, "NEW ATTEMPT", "OLD ATTEMPT"),
        ] {
            let player =
                crate::RecordingPlayer::load(&index.segments[0].path(directory.path()).unwrap())
                    .unwrap();
            let text = player.scrub_to(player.duration_secs()).recent_text(20);
            assert!(text.contains(own));
            assert!(!text.contains(other));
        }
    }
    #[tokio::test]
    async fn index_write_failure_stops_capture_and_remains_visible() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("managed"),
            b"cannot create index directory",
        )
        .unwrap();
        let recorder = RecordingCoordinator::new();
        let attempt = ConnectionAttempt {
            id: Uuid::new_v4(),
            generation: 1,
        };
        recorder.bind(index(attempt, SessionId::new()), 0);
        let path = directory.path().join(format!("{}.cast", Uuid::new_v4()));
        recorder
            .start(path.clone(), TerminalSize::default(), true)
            .unwrap();
        recorder.record_output(b"UNINDEXED\r\n");
        recorder.flush().unwrap().await.unwrap();
        assert!(!recorder.is_recording());
        assert!(recorder.last_error().is_some());
        assert!(!path.exists());
        assert!(recorder.index().unwrap().segments[0].incomplete);
    }
    #[tokio::test]
    async fn total_capacity_stops_new_segments_and_cleanup_ignores_legacy_files() {
        let directory = tempfile::tempdir().unwrap();
        let old_id = Uuid::new_v4();
        let path = directory.path().join(format!("{old_id}.cast"));
        SessionRecorder::start(path.clone(), TerminalSize::default(), None)
            .unwrap()
            .finish()
            .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        let old_attempt = ConnectionAttempt {
            id: Uuid::new_v4(),
            generation: 1,
        };
        let mut old = index(old_attempt, SessionId::new());
        old.segments.push(RecordedSegment {
            id: old_id,
            file_name: format!("{old_id}.cast"),
            start_offset_ms: 0,
            end_offset_ms: Some(10),
            missing_initial_state: false,
            incomplete: false,
            reason: None,
            missing: false,
        });
        persist_owned_index(&old, directory.path()).unwrap();
        let legacy = directory.path().join("legacy.cast");
        fs::write(&legacy, b"standalone").unwrap();
        let recorder = RecordingCoordinator::new();
        recorder.set_capacity(64 * 1024 * 1024);
        recorder.bind(
            index(
                ConnectionAttempt {
                    id: Uuid::new_v4(),
                    generation: 1,
                },
                SessionId::new(),
            ),
            0,
        );
        let new = directory.path().join(format!("{}.cast", Uuid::new_v4()));
        recorder
            .start(new.clone(), TerminalSize::default(), true)
            .unwrap();
        recorder.flush().unwrap().await.unwrap();
        assert!(!recorder.is_recording());
        assert!(recorder.last_error().unwrap().contains("capacity"));
        assert!(!new.exists());
        let removed =
            cleanup_managed_recordings(directory.path(), 100 * 86_400_000, 30, 64 * 1024 * 1024)
                .unwrap();
        assert!(removed.contains(&old_id));
        assert!(!path.exists());
        assert!(legacy.exists());
    }
    #[tokio::test]
    async fn interrupted_segments_recover_and_cleanup_leaves_standalone_files() {
        let directory = tempfile::tempdir().unwrap();
        let attempt = ConnectionAttempt {
            id: Uuid::new_v4(),
            generation: 1,
        };
        let recorder = RecordingCoordinator::new();
        recorder.bind(
            SessionRecordingIndex {
                version: 1,
                attempt,
                session: SessionId::new(),
                host_id: Some(Uuid::new_v4()),
                title: "fixture".into(),
                protocol: "SSH".into(),
                start_ms: 1,
                destination_fingerprint: None,
                segments: Vec::new(),
            },
            0,
        );
        let first = Uuid::new_v4();
        recorder
            .start(
                directory.path().join(format!("{first}.cast")),
                TerminalSize::default(),
                true,
            )
            .unwrap();
        recorder.record_output(b"FIRST\r\n");
        recorder.stop(None);
        recorder.flush().unwrap().await.unwrap();
        let second = Uuid::new_v4();
        recorder
            .start(
                directory.path().join(format!("{second}.cast")),
                TerminalSize::default(),
                false,
            )
            .unwrap();
        recorder.record_output(b"SECOND\r\n");
        recorder.flush().unwrap().await.unwrap();
        let indexes = load_recording_indexes(directory.path()).unwrap();
        assert_eq!(indexes.len(), 1);
        assert_eq!(indexes[0].segments.len(), 2);
        assert!(indexes[0].is_partial());
        recover_interrupted_recordings(directory.path(), &std::collections::HashSet::new())
            .unwrap();
        let recovered = load_recording_indexes(directory.path()).unwrap();
        assert!(recovered[0].segments[1].incomplete);
        assert!(recovered[0].segments[1].end_offset_ms.is_some());
        recorder.stop(Some("interrupted".into()));
        recorder.flush().unwrap().await.unwrap();
        let standalone = directory.path().join("legacy.cast");
        fs::write(&standalone, b"standalone").unwrap();
        let removed = cleanup_managed_recordings(
            directory.path(),
            180 * 86_400_000,
            30,
            2 * 1024 * 1024 * 1024,
        )
        .unwrap();
        assert_eq!(removed.len(), 2);
        assert!(standalone.exists());
    }
    #[test]
    fn coverage_and_paths_never_guess_a_segment_or_claim_a_gap_is_complete() {
        let id = Uuid::new_v4();
        let mut segment = RecordedSegment {
            id,
            file_name: format!("{id}.cast"),
            start_offset_ms: 100,
            end_offset_ms: Some(200),
            missing_initial_state: true,
            incomplete: false,
            reason: None,
            missing: false,
        };
        assert!(!segment.contains(99));
        assert!(segment.contains(150));
        assert!(!segment.contains(201));
        assert!(segment.path(Path::new("/tmp")).is_some());
        segment.file_name = format!("../{id}.cast");
        assert!(segment.path(Path::new("/tmp")).is_none());
    }
}
