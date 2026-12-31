//! macOS `NSPasteboard` clipboard bridge (UTF-8 text, PNG/TIFF images, and `NSURL` file lists).
//!
//! AppKit requires `NSPasteboard` access on the main thread. Every call checks
//! `NSThread::isMainThread_class()`:
//! - On the main thread, executes immediately inside an `autoreleasepool`.
//! - Off the main thread, dispatches asynchronously via `DispatchQueue::main().exec_async`
//!   and awaits completion through a bounded channel with a timeout, so Tokio workers and
//!   headless unit tests without an active RunLoop never deadlock.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString, NSThread, NSURL};
use tokio::sync::{mpsc, oneshot};

use crate::rdp_clipboard::bridge::{
    BridgeError, BridgeFuture, ClipboardChangeNotification, ClipboardWatcherGuard,
    LocalClipboardPayload, LocalClipboardSnapshot, RdpClipboardBridge,
};
use crate::rdp_clipboard::formats::tiff_to_png;

const MAIN_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_TIFF_CONVERSION_BYTES: usize = 64 * 1024 * 1024;
const LEGACY_FILENAMES_PBOARD_TYPE: &str = "NSFilenamesPboardType";

#[derive(Debug, Default)]
pub struct MacOsClipboardBridge;

impl MacOsClipboardBridge {
    pub fn new() -> Self {
        Self
    }
}

enum RawMacClipboard {
    Text(String),
    Png(Vec<u8>),
    Tiff(Vec<u8>),
    Files(Vec<PathBuf>),
}

async fn on_main_async<T, F>(f: F) -> Result<T, BridgeError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if NSThread::isMainThread_class() {
        return Ok(autoreleasepool(|_| f()));
    }
    let (tx, rx) = oneshot::channel();
    DispatchQueue::main().exec_async(move || {
        let result = autoreleasepool(|_| f());
        let _ = tx.send(result);
    });
    match tokio::time::timeout(MAIN_QUEUE_TIMEOUT, rx).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err(BridgeError::Unavailable(
            "macOS main-queue clipboard dispatch dropped".to_string(),
        )),
        Err(_) => Err(BridgeError::Timeout(
            "macOS main-queue clipboard dispatch timed out".to_string(),
        )),
    }
}

fn on_main_sync_timeout<T, F>(timeout: Duration, f: F) -> Result<T, BridgeError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if NSThread::isMainThread_class() {
        return Ok(autoreleasepool(|_| f()));
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        let result = autoreleasepool(|_| f());
        let _ = tx.send(result);
    });
    rx.recv_timeout(timeout)
        .map_err(|_| BridgeError::Timeout("macOS main-queue clipboard poll timed out".to_string()))
}

fn pasteboard_sequence() -> u64 {
    let pb = NSPasteboard::generalPasteboard();
    pb.changeCount().max(0) as u64
}

fn pasteboard_types_summary() -> (u64, bool, bool, bool) {
    let pb = NSPasteboard::generalPasteboard();
    let seq = pb.changeCount().max(0) as u64;
    let Some(types) = pb.types() else {
        return (seq, false, false, false);
    };
    let mut has_text = false;
    let mut has_image = false;
    let mut has_files = false;
    // SAFETY: `NSPasteboardType` is a type alias for `NSString`.
    let text_name = unsafe { NSPasteboardTypeString }.to_string();
    let png_name = unsafe { NSPasteboardTypePNG }.to_string();
    let tiff_name = unsafe { NSPasteboardTypeTIFF }.to_string();
    let file_url_name = unsafe { NSPasteboardTypeFileURL }.to_string();
    for entry in types.iter() {
        let name = entry.to_string();
        if name == text_name {
            has_text = true;
        } else if name == png_name || name == tiff_name {
            has_image = true;
        } else if name == file_url_name || name == LEGACY_FILENAMES_PBOARD_TYPE {
            has_files = true;
        }
    }
    (seq, has_text, has_image, has_files)
}

fn read_pasteboard_file_paths(pb: &NSPasteboard) -> Vec<PathBuf> {
    let file_url_type = unsafe { NSPasteboardTypeFileURL };
    let Some(items) = pb.pasteboardItems() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for item in items.iter() {
        let Some(url_str) = item.stringForType(file_url_type) else {
            continue;
        };
        let Some(url) = NSURL::URLWithString(&url_str) else {
            continue;
        };
        if !url.isFileURL() {
            continue;
        }
        // Resolve Finder file-reference URLs (`file:///.file/id=...`) to POSIX paths.
        let resolved = url.filePathURL().unwrap_or(url);
        if let Some(ns_path) = resolved.path() {
            let path = PathBuf::from(ns_path.to_string());
            if !path.as_os_str().is_empty() {
                paths.push(path);
            }
        }
    }
    paths
}

fn read_pasteboard_raw() -> (u64, Option<RawMacClipboard>) {
    let pb = NSPasteboard::generalPasteboard();
    let seq = pb.changeCount().max(0) as u64;
    let Some(types) = pb.types() else {
        return (seq, None);
    };
    let text_type = unsafe { NSPasteboardTypeString };
    let png_type = unsafe { NSPasteboardTypePNG };
    let tiff_type = unsafe { NSPasteboardTypeTIFF };
    let file_url_type = unsafe { NSPasteboardTypeFileURL };

    let text_name = text_type.to_string();
    let png_name = png_type.to_string();
    let tiff_name = tiff_type.to_string();
    let file_url_name = file_url_type.to_string();

    let mut has_text = false;
    let mut has_png = false;
    let mut has_tiff = false;
    let mut has_files = false;
    for entry in types.iter() {
        let name = entry.to_string();
        if name == text_name {
            has_text = true;
        } else if name == png_name {
            has_png = true;
        } else if name == tiff_name {
            has_tiff = true;
        } else if name == file_url_name || name == LEGACY_FILENAMES_PBOARD_TYPE {
            has_files = true;
        }
    }

    // Check file URLs BEFORE plain text so copying files in Finder produces file paths
    // instead of the bare filename string.
    if has_files {
        let paths = read_pasteboard_file_paths(&pb);
        if !paths.is_empty() {
            return (seq, Some(RawMacClipboard::Files(paths)));
        }
        return (seq, None);
    }
    if has_text && let Some(ns_str) = pb.stringForType(text_type) {
        return (seq, Some(RawMacClipboard::Text(ns_str.to_string())));
    }
    if has_png && let Some(data) = pb.dataForType(png_type) {
        return (seq, Some(RawMacClipboard::Png(data.to_vec())));
    }
    if has_tiff && let Some(data) = pb.dataForType(tiff_type) {
        return (seq, Some(RawMacClipboard::Tiff(data.to_vec())));
    }
    (seq, None)
}

impl RdpClipboardBridge for MacOsClipboardBridge {
    fn current_sequence(&self) -> Option<u64> {
        if NSThread::isMainThread_class() {
            Some(autoreleasepool(|_| pasteboard_sequence()))
        } else {
            on_main_sync_timeout(Duration::from_millis(200), pasteboard_sequence).ok()
        }
    }

    fn read_snapshot(&self) -> BridgeFuture<'_, Option<LocalClipboardSnapshot>> {
        Box::pin(async move {
            let (seq, raw) = on_main_async(read_pasteboard_raw).await?;
            match raw {
                None => Ok(None),
                Some(RawMacClipboard::Files(paths)) => Ok(Some(LocalClipboardSnapshot {
                    sequence: Some(seq),
                    payload: LocalClipboardPayload::Files(paths),
                })),
                Some(RawMacClipboard::Text(text)) => Ok(Some(LocalClipboardSnapshot {
                    sequence: Some(seq),
                    payload: LocalClipboardPayload::Text(text),
                })),
                Some(RawMacClipboard::Png(bytes)) => Ok(Some(LocalClipboardSnapshot {
                    sequence: Some(seq),
                    payload: LocalClipboardPayload::ImagePng(bytes),
                })),
                Some(RawMacClipboard::Tiff(tiff_bytes)) => {
                    let png = tokio::task::spawn_blocking(move || {
                        tiff_to_png(
                            &tiff_bytes,
                            MAX_TIFF_CONVERSION_BYTES,
                            MAX_TIFF_CONVERSION_BYTES,
                        )
                    })
                    .await
                    .map_err(|e| BridgeError::Io(format!("TIFF conversion task failed: {e}")))?
                    .map_err(|e| BridgeError::Io(format!("TIFF conversion failed: {e}")))?;
                    Ok(Some(LocalClipboardSnapshot {
                        sequence: Some(seq),
                        payload: LocalClipboardPayload::ImagePng(png),
                    }))
                }
            }
        })
    }

    fn write_text(&self, text: String) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            let seq = on_main_async(move || {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                let ns_str = NSString::from_str(&text);
                let ok = pb.setString_forType(&ns_str, unsafe { NSPasteboardTypeString });
                let seq = pb.changeCount().max(0) as u64;
                if ok { Ok(seq) } else { Err(()) }
            })
            .await?
            .map_err(|_| BridgeError::Io("NSPasteboard setString_forType failed".to_string()))?;
            Ok(Some(seq))
        })
    }

    fn write_image_png(&self, png_bytes: Vec<u8>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            let seq = on_main_async(move || {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                let ns_data = NSData::with_bytes(&png_bytes);
                let ok = pb.setData_forType(Some(&ns_data), unsafe { NSPasteboardTypePNG });
                let seq = pb.changeCount().max(0) as u64;
                if ok { Ok(seq) } else { Err(()) }
            })
            .await?
            .map_err(|_| BridgeError::Io("NSPasteboard setData_forType failed".to_string()))?;
            Ok(Some(seq))
        })
    }

    fn write_files(&self, paths: Vec<PathBuf>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            let seq = on_main_async(move || {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                if paths.is_empty() {
                    return Ok(pb.changeCount().max(0) as u64);
                }
                let mut objects = Vec::with_capacity(paths.len());
                for path in &paths {
                    let ns_path = NSString::from_str(&path.to_string_lossy());
                    let is_dir = path.is_dir();
                    let url = NSURL::fileURLWithPath_isDirectory(&ns_path, is_dir);
                    objects.push(ProtocolObject::from_retained(url)
                        as objc2::rc::Retained<ProtocolObject<dyn NSPasteboardWriting>>);
                }
                let array = NSArray::from_retained_slice(&objects);
                let ok = pb.writeObjects(&array);
                let seq = pb.changeCount().max(0) as u64;
                if ok { Ok(seq) } else { Err(()) }
            })
            .await?
            .map_err(|_| {
                BridgeError::Io("NSPasteboard writeObjects for file URLs failed".to_string())
            })?;
            Ok(Some(seq))
        })
    }

    fn start_watcher(
        &self,
        tx: mpsc::Sender<ClipboardChangeNotification>,
    ) -> Option<ClipboardWatcherGuard> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("rdp-clip-macos-watch".to_string())
            .spawn(move || {
                let mut last_seq: Option<u64> = None;
                while !stop_clone.load(Ordering::Acquire) {
                    if let Ok((seq, has_text, has_image, has_files)) =
                        on_main_sync_timeout(MAIN_QUEUE_TIMEOUT, pasteboard_types_summary)
                    {
                        if last_seq.is_none() {
                            last_seq = Some(seq);
                        } else if last_seq != Some(seq) {
                            last_seq = Some(seq);
                            if tx
                                .try_send(ClipboardChangeNotification {
                                    sequence: Some(seq),
                                    has_text,
                                    has_image,
                                    has_files,
                                })
                                .is_err()
                                && tx.is_closed()
                            {
                                break;
                            }
                        }
                    }
                    std::thread::sleep(WATCH_POLL_INTERVAL);
                }
            })
            .ok()?;
        Some(ClipboardWatcherGuard::new(stop, Some(handle)))
    }
}
