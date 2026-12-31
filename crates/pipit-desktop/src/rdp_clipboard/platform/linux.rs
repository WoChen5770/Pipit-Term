//! Linux clipboard bridge supporting Wayland (`wl-paste`/`wl-copy`) and X11 (`xclip`/`xsel`).
//!
//! Uses standard subprocess tools instead of extra C system libraries so PipitTerm builds
//! cleanly on minimal Linux environments. Polling tracks SHA-256 fingerprints because X11/Wayland
//! CLI tools do not expose a global clipboard sequence counter.

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::rdp_clipboard::bridge::{
    BridgeError, BridgeFuture, ClipboardChangeNotification, ClipboardWatcherGuard,
    LocalClipboardPayload, LocalClipboardSnapshot, RdpClipboardBridge,
};
use crate::rdp_clipboard::formats::{PayloadKind, compute_payload_fingerprint};
use crate::rdp_clipboard::platform::{format_uri_list, parse_uri_list};

const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(400);
const MAX_LINUX_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_LINUX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_LINUX_URI_LIST_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinuxBackendKind {
    Wayland,
    Xclip,
    Xsel,
}

#[derive(Debug, Default)]
pub struct LinuxClipboardBridge;

impl LinuxClipboardBridge {
    pub fn new() -> Self {
        Self
    }
}

fn detect_backend() -> Option<LinuxBackendKind> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && tool_exists("wl-paste")
        && tool_exists("wl-copy")
    {
        return Some(LinuxBackendKind::Wayland);
    }
    if std::env::var_os("DISPLAY").is_some() {
        if tool_exists("xclip") {
            return Some(LinuxBackendKind::Xclip);
        }
        if tool_exists("xsel") {
            return Some(LinuxBackendKind::Xsel);
        }
    }
    None
}

fn tool_exists(bin: &str) -> bool {
    Command::new("which")
        .arg(bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_read_bounded(program: &str, args: &[&str], max_bytes: usize) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let mut buf = Vec::new();
    let read_res = stdout
        .by_ref()
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf);
    let status = child.wait().ok()?;
    if read_res.is_err() || !status.success() || buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

fn run_write(program: &str, args: &[&str], data: &[u8]) -> Result<(), BridgeError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| BridgeError::Unavailable(format!("failed to launch {program}: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(data)
            .map_err(|e| BridgeError::Io(format!("failed writing to {program}: {e}")))?;
    }
    let status = child
        .wait()
        .map_err(|e| BridgeError::Io(format!("failed waiting on {program}: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(BridgeError::Io(format!("{program} exited with {status}")))
    }
}

fn read_snapshot_blocking() -> Result<Option<LocalClipboardSnapshot>, BridgeError> {
    let Some(backend) = detect_backend() else {
        return Ok(None);
    };
    let payload = match backend {
        LinuxBackendKind::Wayland => {
            let types = run_read_bounded("wl-paste", &["--list-types"], 64 * 1024)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            if types.lines().any(|l| l.trim() == "text/uri-list") {
                run_read_bounded(
                    "wl-paste",
                    &["--type", "text/uri-list"],
                    MAX_LINUX_URI_LIST_BYTES,
                )
                .map(|b| parse_uri_list(&String::from_utf8_lossy(&b)))
                .filter(|paths| !paths.is_empty())
                .map(LocalClipboardPayload::Files)
            } else if types
                .lines()
                .any(|l| l.trim().starts_with("text/plain") || l.trim() == "UTF8_STRING")
            {
                run_read_bounded(
                    "wl-paste",
                    &["--no-newline", "--type", "text/plain;charset=utf-8"],
                    MAX_LINUX_TEXT_BYTES,
                )
                .or_else(|| run_read_bounded("wl-paste", &["--no-newline"], MAX_LINUX_TEXT_BYTES))
                .and_then(|b| String::from_utf8(b).ok())
                .map(LocalClipboardPayload::Text)
            } else if types.lines().any(|l| l.trim() == "image/png") {
                run_read_bounded("wl-paste", &["--type", "image/png"], MAX_LINUX_IMAGE_BYTES)
                    .map(LocalClipboardPayload::ImagePng)
            } else {
                None
            }
        }
        LinuxBackendKind::Xclip => {
            let targets = run_read_bounded(
                "xclip",
                &["-selection", "clipboard", "-t", "TARGETS", "-o"],
                64 * 1024,
            )
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
            if targets.lines().any(|l| l.trim() == "text/uri-list") {
                run_read_bounded(
                    "xclip",
                    &["-selection", "clipboard", "-t", "text/uri-list", "-o"],
                    MAX_LINUX_URI_LIST_BYTES,
                )
                .map(|b| parse_uri_list(&String::from_utf8_lossy(&b)))
                .filter(|paths| !paths.is_empty())
                .map(LocalClipboardPayload::Files)
            } else if targets
                .lines()
                .any(|l| l.trim() == "UTF8_STRING" || l.trim().starts_with("text/plain"))
            {
                run_read_bounded(
                    "xclip",
                    &["-selection", "clipboard", "-o"],
                    MAX_LINUX_TEXT_BYTES,
                )
                .and_then(|b| String::from_utf8(b).ok())
                .map(LocalClipboardPayload::Text)
            } else if targets.lines().any(|l| l.trim() == "image/png") {
                run_read_bounded(
                    "xclip",
                    &["-selection", "clipboard", "-t", "image/png", "-o"],
                    MAX_LINUX_IMAGE_BYTES,
                )
                .map(LocalClipboardPayload::ImagePng)
            } else {
                None
            }
        }
        LinuxBackendKind::Xsel => {
            run_read_bounded("xsel", &["--clipboard", "--output"], MAX_LINUX_TEXT_BYTES)
                .and_then(|b| String::from_utf8(b).ok())
                .map(LocalClipboardPayload::Text)
        }
    };
    Ok(payload.map(|payload| LocalClipboardSnapshot {
        sequence: None,
        payload,
    }))
}

impl RdpClipboardBridge for LinuxClipboardBridge {
    fn read_snapshot(&self) -> BridgeFuture<'_, Option<LocalClipboardSnapshot>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(read_snapshot_blocking)
                .await
                .map_err(|e| BridgeError::Io(format!("Linux clipboard task failed: {e}")))?
        })
    }

    fn write_text(&self, text: String) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let backend = detect_backend().ok_or_else(|| {
                    BridgeError::Unavailable(
                        "no Linux clipboard utility found (wl-copy/xclip/xsel)".to_string(),
                    )
                })?;
                match backend {
                    LinuxBackendKind::Wayland => {
                        run_write(
                            "wl-copy",
                            &["--type", "text/plain;charset=utf-8"],
                            text.as_bytes(),
                        )?;
                    }
                    LinuxBackendKind::Xclip => {
                        run_write(
                            "xclip",
                            &["-selection", "clipboard", "-in"],
                            text.as_bytes(),
                        )?;
                    }
                    LinuxBackendKind::Xsel => {
                        run_write("xsel", &["--clipboard", "--input"], text.as_bytes())?;
                    }
                }
                Ok(None)
            })
            .await
            .map_err(|e| BridgeError::Io(format!("Linux clipboard task failed: {e}")))?
        })
    }

    fn write_image_png(&self, png_bytes: Vec<u8>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let backend = detect_backend().ok_or_else(|| {
                    BridgeError::Unavailable(
                        "no Linux clipboard utility found (wl-copy/xclip)".to_string(),
                    )
                })?;
                match backend {
                    LinuxBackendKind::Wayland => {
                        run_write("wl-copy", &["--type", "image/png"], &png_bytes)?;
                    }
                    LinuxBackendKind::Xclip => {
                        run_write(
                            "xclip",
                            &["-selection", "clipboard", "-t", "image/png", "-in"],
                            &png_bytes,
                        )?;
                    }
                    LinuxBackendKind::Xsel => {
                        return Err(BridgeError::Unsupported(
                            "xsel does not support image/png clipboard writes".to_string(),
                        ));
                    }
                }
                Ok(None)
            })
            .await
            .map_err(|e| BridgeError::Io(format!("Linux clipboard task failed: {e}")))?
        })
    }

    fn write_files(&self, paths: Vec<PathBuf>) -> BridgeFuture<'_, Option<u64>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let backend = detect_backend().ok_or_else(|| {
                    BridgeError::Unavailable(
                        "no Linux clipboard utility found (wl-copy/xclip)".to_string(),
                    )
                })?;
                let uri_list = format_uri_list(&paths);
                match backend {
                    LinuxBackendKind::Wayland => {
                        run_write("wl-copy", &["--type", "text/uri-list"], uri_list.as_bytes())?;
                    }
                    LinuxBackendKind::Xclip => {
                        run_write(
                            "xclip",
                            &["-selection", "clipboard", "-t", "text/uri-list", "-in"],
                            uri_list.as_bytes(),
                        )?;
                    }
                    LinuxBackendKind::Xsel => {
                        return Err(BridgeError::Unsupported(
                            "xsel does not support text/uri-list clipboard writes".to_string(),
                        ));
                    }
                }
                Ok(None)
            })
            .await
            .map_err(|e| BridgeError::Io(format!("Linux clipboard task failed: {e}")))?
        })
    }

    fn start_watcher(
        &self,
        tx: mpsc::Sender<ClipboardChangeNotification>,
    ) -> Option<ClipboardWatcherGuard> {
        detect_backend()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("rdp-clip-linux-watch".to_string())
            .spawn(move || {
                let mut last_digest: Option<[u8; 32]> = None;
                while !stop_clone.load(Ordering::Acquire) {
                    if let Ok(snapshot) = read_snapshot_blocking() {
                        let (digest, has_text, has_image, has_files) = match snapshot {
                            Some(LocalClipboardSnapshot {
                                payload: LocalClipboardPayload::Text(ref t),
                                ..
                            }) => (
                                Some(compute_payload_fingerprint(PayloadKind::Text, t.as_bytes())),
                                true,
                                false,
                                false,
                            ),
                            Some(LocalClipboardSnapshot {
                                payload: LocalClipboardPayload::ImagePng(ref png),
                                ..
                            }) => (
                                Some(compute_payload_fingerprint(PayloadKind::ImagePng, png)),
                                false,
                                true,
                                false,
                            ),
                            Some(LocalClipboardSnapshot {
                                payload: LocalClipboardPayload::Files(ref paths),
                                ..
                            }) => {
                                let encoded = format_uri_list(paths);
                                (
                                    Some(compute_payload_fingerprint(
                                        PayloadKind::Files,
                                        encoded.as_bytes(),
                                    )),
                                    false,
                                    false,
                                    true,
                                )
                            }
                            None => (None, false, false, false),
                        };
                        if digest != last_digest {
                            last_digest = digest;
                            if tx
                                .try_send(ClipboardChangeNotification {
                                    sequence: None,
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
