//! Windows Win32 clipboard bridge (`CF_HDROP`, `CF_UNICODETEXT`, registered `"PNG"`, `CF_DIB`).
//!
//! Uses `GetClipboardSequenceNumber` polling on a dedicated background thread and executes
//! blocking Win32 clipboard calls inside `tokio::task::spawn_blocking`.

use std::mem::size_of;
use std::os::windows::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL, POINT};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};

use crate::rdp_clipboard::bridge::{
    BridgeError, BridgeFuture, ClipboardChangeNotification, ClipboardWatcherGuard,
    LocalClipboardPayload, LocalClipboardSnapshot, RdpClipboardBridge,
};
use crate::rdp_clipboard::formats::{
    FORMAT_NAME_PNG, decode_cf_unicodetext, dib_to_png, encode_cf_unicodetext, png_to_dib,
};

const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_WIN_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_WIN_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_WIN_DROP_FILE_COUNT: u32 = 10_000;

#[derive(Debug, Default)]
pub struct WindowsClipboardBridge;

impl WindowsClipboardBridge {
    pub fn new() -> Self {
        Self
    }
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open_with_retry() -> Result<Self, BridgeError> {
        for _ in 0..6 {
            // SAFETY: null HWND opens the clipboard for the current task.
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Err(BridgeError::Unavailable(
            "Win32 OpenClipboard failed after retries".to_string(),
        ))
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: only constructed when OpenClipboard succeeded.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn png_format_id() -> u32 {
    let mut name: Vec<u16> = FORMAT_NAME_PNG.encode_utf16().collect();
    name.push(0);
    // SAFETY: `name` is NUL-terminated UTF-16.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

fn read_handle_bytes(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
    // SAFETY: caller holds `ClipboardGuard`.
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    let hmem = handle as HGLOBAL;
    // SAFETY: valid clipboard global memory handle while clipboard is open.
    let size = unsafe { GlobalSize(hmem) };
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(hmem) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, size) };
    let out = slice.to_vec();
    unsafe {
        let _ = GlobalUnlock(hmem);
    }
    Some(out)
}

fn set_clipboard_bytes(format: u32, data: &[u8]) -> Result<(), BridgeError> {
    // SAFETY: allocating moveable memory for SetClipboardData transfer.
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len()) };
    if hmem.is_null() {
        return Err(BridgeError::Io("Win32 GlobalAlloc failed".to_string()));
    }
    let ptr = unsafe { GlobalLock(hmem) } as *mut u8;
    if ptr.is_null() {
        unsafe {
            let _ = GlobalFree(hmem);
        }
        return Err(BridgeError::Io("Win32 GlobalLock failed".to_string()));
    }
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = GlobalUnlock(hmem);
    }
    // SAFETY: on success OS takes ownership of `hmem`; on failure we must free it.
    let res = unsafe { SetClipboardData(format, hmem) };
    if res.is_null() {
        unsafe {
            let _ = GlobalFree(hmem);
        }
        return Err(BridgeError::Io("Win32 SetClipboardData failed".to_string()));
    }
    Ok(())
}

fn read_drop_files() -> Option<Vec<PathBuf>> {
    // SAFETY: caller holds `ClipboardGuard`.
    let handle = unsafe { GetClipboardData(u32::from(CF_HDROP)) };
    if handle.is_null() {
        return None;
    }
    let hdrop = handle as HDROP;
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0) };
    if count == 0 || count > MAX_WIN_DROP_FILE_COUNT {
        return None;
    }
    let mut paths = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, idx, ptr::null_mut(), 0) };
        if len == 0 {
            continue;
        }
        let mut buf = vec![0_u16; (len as usize) + 1];
        let copied = unsafe { DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as u32) };
        if copied > 0 {
            paths.push(PathBuf::from(String::from_utf16_lossy(
                &buf[..copied as usize],
            )));
        }
    }
    (!paths.is_empty()).then_some(paths)
}

fn encode_dropfiles_buffer(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };
    let mut buf = Vec::with_capacity(size_of::<DROPFILES>() + 128);
    // SAFETY: `DROPFILES` is a plain C-layout struct containing only integer fields.
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            &header as *const DROPFILES as *const u8,
            size_of::<DROPFILES>(),
        )
    };
    buf.extend_from_slice(header_bytes);
    for path in paths {
        for unit in path.as_os_str().encode_wide() {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        buf.extend_from_slice(&0_u16.to_le_bytes());
    }
    // Extra NUL terminator marking the end of the double-NUL-terminated file list.
    buf.extend_from_slice(&0_u16.to_le_bytes());
    buf
}

fn read_snapshot_blocking() -> Result<Option<LocalClipboardSnapshot>, BridgeError> {
    let _guard = ClipboardGuard::open_with_retry()?;
    let seq = unsafe { GetClipboardSequenceNumber() } as u64;
    let png_fmt = png_format_id();

    // Detect CF_HDROP before plain text so copying files in Explorer yields file paths.
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP)) } != 0
        && let Some(paths) = read_drop_files()
    {
        return Ok(Some(LocalClipboardSnapshot {
            sequence: Some(seq),
            payload: LocalClipboardPayload::Files(paths),
        }));
    }

    if unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT)) } != 0
        && let Some(raw) = read_handle_bytes(u32::from(CF_UNICODETEXT), MAX_WIN_TEXT_BYTES * 2 + 4)
        && let Ok(text) = decode_cf_unicodetext(&raw, MAX_WIN_TEXT_BYTES)
    {
        return Ok(Some(LocalClipboardSnapshot {
            sequence: Some(seq),
            payload: LocalClipboardPayload::Text(text),
        }));
    }

    if png_fmt != 0
        && unsafe { IsClipboardFormatAvailable(png_fmt) } != 0
        && let Some(png) = read_handle_bytes(png_fmt, MAX_WIN_IMAGE_BYTES)
    {
        return Ok(Some(LocalClipboardSnapshot {
            sequence: Some(seq),
            payload: LocalClipboardPayload::ImagePng(png),
        }));
    }

    if unsafe { IsClipboardFormatAvailable(u32::from(CF_DIB)) } != 0
        && let Some(dib) = read_handle_bytes(u32::from(CF_DIB), MAX_WIN_IMAGE_BYTES)
        && let Ok(png) = dib_to_png(&dib, MAX_WIN_IMAGE_BYTES, MAX_WIN_IMAGE_BYTES)
    {
        return Ok(Some(LocalClipboardSnapshot {
            sequence: Some(seq),
            payload: LocalClipboardPayload::ImagePng(png),
        }));
    }

    Ok(None)
}

impl RdpClipboardBridge for WindowsClipboardBridge {
    fn current_sequence(&self) -> Option<u64> {
        Some(unsafe { GetClipboardSequenceNumber() } as u64)
    }

    fn read_snapshot(&self) -> BridgeFuture<'_, Option<LocalClipboardSnapshot>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(read_snapshot_blocking)
                .await
                .map_err(|e| BridgeError::Io(format!("Windows clipboard task failed: {e}")))?
        })
    }

    fn write_text(&self, text: String) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let encoded = encode_cf_unicodetext(&text, MAX_WIN_TEXT_BYTES)
                    .map_err(|e| BridgeError::Io(e.to_string()))?;
                let _guard = ClipboardGuard::open_with_retry()?;
                if unsafe { EmptyClipboard() } == 0 {
                    return Err(BridgeError::Io("Win32 EmptyClipboard failed".to_string()));
                }
                set_clipboard_bytes(u32::from(CF_UNICODETEXT), &encoded)?;
                Ok(Some(unsafe { GetClipboardSequenceNumber() } as u64))
            })
            .await
            .map_err(|e| BridgeError::Io(format!("Windows clipboard task failed: {e}")))?
        })
    }

    fn write_image_png(&self, png_bytes: Vec<u8>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let dib = png_to_dib(&png_bytes, MAX_WIN_IMAGE_BYTES)
                    .map_err(|e| BridgeError::Io(e.to_string()))?;
                let png_fmt = png_format_id();
                let _guard = ClipboardGuard::open_with_retry()?;
                if unsafe { EmptyClipboard() } == 0 {
                    return Err(BridgeError::Io("Win32 EmptyClipboard failed".to_string()));
                }
                if png_fmt != 0 {
                    let _ = set_clipboard_bytes(png_fmt, &png_bytes);
                }
                set_clipboard_bytes(u32::from(CF_DIB), &dib)?;
                Ok(Some(unsafe { GetClipboardSequenceNumber() } as u64))
            })
            .await
            .map_err(|e| BridgeError::Io(format!("Windows clipboard task failed: {e}")))?
        })
    }

    fn write_files(&self, paths: Vec<PathBuf>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _guard = ClipboardGuard::open_with_retry()?;
                if unsafe { EmptyClipboard() } == 0 {
                    return Err(BridgeError::Io("Win32 EmptyClipboard failed".to_string()));
                }
                if !paths.is_empty() {
                    let buf = encode_dropfiles_buffer(&paths);
                    set_clipboard_bytes(u32::from(CF_HDROP), &buf)?;
                }
                Ok(Some(unsafe { GetClipboardSequenceNumber() } as u64))
            })
            .await
            .map_err(|e| BridgeError::Io(format!("Windows clipboard task failed: {e}")))?
        })
    }

    fn start_watcher(
        &self,
        tx: mpsc::Sender<ClipboardChangeNotification>,
    ) -> Option<ClipboardWatcherGuard> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("rdp-clip-win-watch".to_string())
            .spawn(move || {
                let png_fmt = png_format_id();
                let mut last_seq = unsafe { GetClipboardSequenceNumber() } as u64;
                while !stop_clone.load(Ordering::Acquire) {
                    std::thread::sleep(WATCH_POLL_INTERVAL);
                    let seq = unsafe { GetClipboardSequenceNumber() } as u64;
                    if seq != last_seq {
                        last_seq = seq;
                        let has_text =
                            unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT)) } != 0;
                        let has_image = (png_fmt != 0
                            && unsafe { IsClipboardFormatAvailable(png_fmt) } != 0)
                            || unsafe { IsClipboardFormatAvailable(u32::from(CF_DIB)) } != 0;
                        let has_files =
                            unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP)) } != 0;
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
            })
            .ok()?;
        Some(ClipboardWatcherGuard::new(stop, Some(handle)))
    }
}
