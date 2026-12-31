//! Platform-agnostic clipboard bridge trait and deterministic in-memory mock for tests.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;
use thiserror::Error;
use tokio::sync::mpsc;

/// Boxed future returned by [`RdpClipboardBridge`] methods so the trait stays object-safe.
pub type BridgeFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, BridgeError>> + Send + 'a>>;

/// Errors returned by OS clipboard bridges.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum BridgeError {
    #[error("clipboard operation unsupported: {0}")]
    Unsupported(String),

    #[error("clipboard unavailable: {0}")]
    Unavailable(String),

    #[error("clipboard operation timed out: {0}")]
    Timeout(String),

    #[error("clipboard I/O error: {0}")]
    Io(String),
}

/// Snapshot payload read from the local OS clipboard.
///
/// `Files` is defined here so Phase 2 delayed-rendering file copy/paste plugs into the same
/// bridge contract without changing Phase 1 callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalClipboardPayload {
    Text(String),
    ImagePng(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// Content received from the remote desktop intended to be written to the local OS clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteClipboardContent {
    Text(String),
    ImagePng(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// Local clipboard contents paired with an optional monotonic OS sequence number (macOS
/// `changeCount`, Windows `GetClipboardSequenceNumber`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalClipboardSnapshot {
    pub sequence: Option<u64>,
    pub payload: LocalClipboardPayload,
}

/// Lightweight notification sent when the local OS clipboard changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardChangeNotification {
    pub sequence: Option<u64>,
    pub has_text: bool,
    pub has_image: bool,
    pub has_files: bool,
}

/// RAII handle keeping an OS clipboard watcher alive. Dropping it stops background monitoring.
pub struct ClipboardWatcherGuard {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl ClipboardWatcherGuard {
    pub fn new(
        stop_flag: Arc<AtomicBool>,
        join_handle: Option<std::thread::JoinHandle<()>>,
    ) -> Self {
        Self {
            stop_flag,
            join_handle,
        }
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
    }
}

impl Drop for ClipboardWatcherGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        // Never block the caller (which may be a Tokio worker or UI thread) on thread join.
        let _ = self.join_handle.take();
    }
}

impl fmt::Debug for ClipboardWatcherGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardWatcherGuard")
            .field("stopped", &self.stop_flag.load(Ordering::Acquire))
            .finish()
    }
}

/// UI-agnostic interface to the local OS clipboard (or an in-memory mock in tests).
///
/// All methods MUST be non-blocking with respect to the Tokio runtime (dispatch blocking OS
/// work to `spawn_blocking`, a dedicated thread, or non-blocking main-queue dispatch with a
/// bounded timeout).
pub trait RdpClipboardBridge: Send + Sync + fmt::Debug {
    /// Current OS clipboard sequence number, if supported by the platform.
    fn current_sequence(&self) -> Option<u64> {
        None
    }

    /// Read the current local clipboard snapshot (text, PNG image, or file list).
    fn read_snapshot(&self) -> BridgeFuture<'_, Option<LocalClipboardSnapshot>>;

    /// Write UTF-8 text to the local OS clipboard, returning the resulting OS sequence number
    /// when available so the caller can suppress echo notifications.
    fn write_text(&self, text: String) -> BridgeFuture<'_, Option<u64>>;

    /// Write PNG image bytes to the local OS clipboard, returning the resulting OS sequence
    /// number when available.
    fn write_image_png(&self, png_bytes: Vec<u8>) -> BridgeFuture<'_, Option<u64>>;

    /// Expose staged local file paths on the OS clipboard (implemented in Phase 2).
    fn write_files(&self, _paths: Vec<PathBuf>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async {
            Err(BridgeError::Unsupported(
                "file clipboard write is not yet implemented on this platform".to_string(),
            ))
        })
    }

    /// Start monitoring local clipboard changes only while an RDP session has clipboard enabled.
    fn start_watcher(
        &self,
        _tx: mpsc::Sender<ClipboardChangeNotification>,
    ) -> Option<ClipboardWatcherGuard> {
        None
    }

    /// Session-scoped temporary directory advertised in `CLIPRDR_TEMP_DIRECTORY`.
    /// Phase 2 overrides this with a `0700` session staging directory.
    fn temporary_directory(&self) -> PathBuf {
        std::env::temp_dir()
    }
}

/// Instantiate the default platform clipboard bridge for the current OS.
pub fn default_platform_bridge() -> Arc<dyn RdpClipboardBridge> {
    crate::rdp_clipboard::platform::create_default_bridge()
}

// ---------------------------------------------------------------------------
// Deterministic in-memory mock bridge for unit & protocol integration tests
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct MockClipboardInner {
    local: Option<LocalClipboardPayload>,
    written_texts: Vec<String>,
    written_images: Vec<Vec<u8>>,
    written_files: Vec<Vec<PathBuf>>,
    watcher_tx: Option<mpsc::Sender<ClipboardChangeNotification>>,
    temp_dir: Option<PathBuf>,
}

/// Deterministic in-memory [`RdpClipboardBridge`] for unit and backend integration tests.
#[derive(Debug, Default)]
pub struct MockClipboardBridge {
    sequence: AtomicU64,
    inner: Mutex<MockClipboardInner>,
}

impl MockClipboardBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_temp_dir(temp_dir: PathBuf) -> Arc<Self> {
        let bridge = Self::new();
        bridge.inner.lock().temp_dir = Some(temp_dir);
        bridge
    }

    pub fn set_local_text(&self, text: impl Into<String>) -> u64 {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.local = Some(LocalClipboardPayload::Text(text.into()));
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: true,
                has_image: false,
                has_files: false,
            });
        }
        seq
    }

    pub fn set_local_image_png(&self, png_bytes: Vec<u8>) -> u64 {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.local = Some(LocalClipboardPayload::ImagePng(png_bytes));
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: false,
                has_image: true,
                has_files: false,
            });
        }
        seq
    }

    pub fn set_local_files(&self, paths: Vec<PathBuf>) -> u64 {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.local = Some(LocalClipboardPayload::Files(paths));
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: false,
                has_image: false,
                has_files: true,
            });
        }
        seq
    }

    pub fn clear_local(&self) -> u64 {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.local = None;
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: false,
                has_image: false,
                has_files: false,
            });
        }
        seq
    }

    pub fn emit_change(&self, notification: ClipboardChangeNotification) {
        if let Some(tx) = self.inner.lock().watcher_tx.clone() {
            let _ = tx.try_send(notification);
        }
    }

    pub fn written_texts(&self) -> Vec<String> {
        self.inner.lock().written_texts.clone()
    }

    pub fn written_images(&self) -> Vec<Vec<u8>> {
        self.inner.lock().written_images.clone()
    }

    pub fn written_files(&self) -> Vec<Vec<PathBuf>> {
        self.inner.lock().written_files.clone()
    }
}

impl RdpClipboardBridge for MockClipboardBridge {
    fn current_sequence(&self) -> Option<u64> {
        Some(self.sequence.load(Ordering::Acquire))
    }

    fn read_snapshot(&self) -> BridgeFuture<'_, Option<LocalClipboardSnapshot>> {
        let seq = self.sequence.load(Ordering::Acquire);
        let payload = self.inner.lock().local.clone();
        Box::pin(async move {
            Ok(payload.map(|payload| LocalClipboardSnapshot {
                sequence: Some(seq),
                payload,
            }))
        })
    }

    fn write_text(&self, text: String) -> BridgeFuture<'_, Option<u64>> {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.written_texts.push(text.clone());
            inner.local = Some(LocalClipboardPayload::Text(text));
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: true,
                has_image: false,
                has_files: false,
            });
        }
        Box::pin(async move { Ok(Some(seq)) })
    }

    fn write_image_png(&self, png_bytes: Vec<u8>) -> BridgeFuture<'_, Option<u64>> {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.written_images.push(png_bytes.clone());
            inner.local = Some(LocalClipboardPayload::ImagePng(png_bytes));
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: false,
                has_image: true,
                has_files: false,
            });
        }
        Box::pin(async move { Ok(Some(seq)) })
    }

    fn write_files(&self, paths: Vec<PathBuf>) -> BridgeFuture<'_, Option<u64>> {
        let seq = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let tx = {
            let mut inner = self.inner.lock();
            inner.written_files.push(paths.clone());
            inner.local = Some(LocalClipboardPayload::Files(paths));
            inner.watcher_tx.clone()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ClipboardChangeNotification {
                sequence: Some(seq),
                has_text: false,
                has_image: false,
                has_files: true,
            });
        }
        Box::pin(async move { Ok(Some(seq)) })
    }

    fn start_watcher(
        &self,
        tx: mpsc::Sender<ClipboardChangeNotification>,
    ) -> Option<ClipboardWatcherGuard> {
        self.inner.lock().watcher_tx = Some(tx);
        Some(ClipboardWatcherGuard::new(
            Arc::new(AtomicBool::new(false)),
            None,
        ))
    }

    fn temporary_directory(&self) -> PathBuf {
        self.inner
            .lock()
            .temp_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir)
    }
}
