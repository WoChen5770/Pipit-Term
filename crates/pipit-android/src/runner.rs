use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use pipit_core::{AdbSettings, CoreResult};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{error, io_error};

pub(super) fn resolve(settings: &AdbSettings) -> PathBuf {
    if let Some(path) = &settings.program {
        return path.clone();
    }
    if let Some(path) = std::env::var_os("PIPIT_ADB") {
        return PathBuf::from(path);
    }
    let binary = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .map(|directory| directory.join(binary))
                .collect()
        })
        .unwrap_or_default();
    for variable in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = std::env::var_os(variable) {
            candidates.push(PathBuf::from(root).join("platform-tools").join(binary));
        }
    }
    if let Some(home) = dirs::home_dir() {
        for directory in [
            "Library/Android/sdk",
            "Android/Sdk",
            "AppData/Local/Android/Sdk",
        ] {
            candidates.push(home.join(directory).join("platform-tools").join(binary));
        }
    }
    candidates.extend(["/opt/homebrew/bin/adb", "/usr/local/bin/adb"].map(PathBuf::from));
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(binary))
}

async fn read_bounded(reader: impl AsyncRead + Unpin, limit: usize) -> CoreResult<Vec<u8>> {
    let mut output = Vec::new();
    reader
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut output)
        .await
        .map_err(io_error)?;
    if output.len() > limit {
        return Err(error("ADB response exceeds the supported size"));
    }
    Ok(output)
}

pub(super) async fn run(
    command: &mut Command,
    limit: usize,
    timeout: Duration,
    cancel: &CancellationToken,
    input: Option<&[u8]>,
) -> CoreResult<Vec<u8>> {
    if cancel.is_cancelled() {
        return Err(error("ADB operation canceled"));
    }
    let mut child = command
        .kill_on_drop(true)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|cause| match cause.kind() {
            std::io::ErrorKind::NotFound => {
                error("ADB tool not found. Select adb from Android SDK Platform-Tools.")
            }
            std::io::ErrorKind::PermissionDenied => {
                error("ADB tool is not executable. Check the selected path and permissions.")
            }
            _ => io_error(cause),
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| error("ADB output is unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| error("ADB error output is unavailable"))?;
    let mut stdin = child.stdin.take();
    let operation = async {
        let send_input = async {
            if let (Some(input), Some(stdin)) = (input, stdin.as_mut()) {
                stdin.write_all(input).await.map_err(io_error)?;
                stdin.write_all(b"\n").await.map_err(io_error)?;
                stdin.shutdown().await.map_err(io_error)?;
            }
            Ok::<(), pipit_core::CoreError>(())
        };
        let (_, mut output, mut errors) = tokio::try_join!(
            send_input,
            read_bounded(stdout, limit),
            read_bounded(stderr, 64 * 1024)
        )?;
        if let Some(input) = input {
            redact_input(&mut output, input);
            redact_input(&mut errors, input);
        }
        let status = child.wait().await.map_err(io_error)?;
        if !status.success() {
            let detail = String::from_utf8_lossy(&errors);
            let detail: String = detail
                .chars()
                .filter(|character| !character.is_control() || *character == ' ')
                .take(500)
                .collect();
            let message = if input.is_some() {
                "ADB pairing failed. Check the pairing address and code.".to_owned()
            } else if detail.trim().is_empty() {
                "ADB command failed. Check the device and authorization.".to_owned()
            } else {
                format!("ADB command failed: {}", detail.trim())
            };
            return Err(error(&message));
        }
        Ok(output)
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(error("ADB operation canceled")),
        result = tokio::time::timeout(timeout, operation) => result.unwrap_or_else(|_| Err(error("ADB command timed out"))),
    };
    if result.is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    result
}

fn redact_input(output: &mut [u8], input: &[u8]) {
    if input.is_empty() {
        return;
    }
    let mut offset = 0;
    while offset + input.len() <= output.len() {
        if output[offset..offset + input.len()] == *input {
            output[offset..offset + input.len()].fill(b'*');
            offset += input.len();
        } else {
            offset += 1;
        }
    }
}
