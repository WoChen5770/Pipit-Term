//! Platform-agnostic streaming tar archive planning, encoding, safe extraction,
//! and remote capability probing helpers for accelerated directory transfers.

use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use flate2::Compression as FlateCompression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use pipit_core::DirectoryArchiveMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Files strictly smaller than this threshold are eligible for batched streaming tar.
pub const ARCHIVE_SMALL_FILE_THRESHOLD: u64 = 2 * 1024 * 1024;
/// Minimum small-file count required to auto-trigger streaming archive in `Auto` mode.
pub const ARCHIVE_AUTO_TRIGGER_COUNT: usize = 20;
/// Maximum number of files packed into a single resumable tar batch.
pub const ARCHIVE_BATCH_MAX_FILES: usize = 150;
/// Maximum uncompressed bytes packed into a single resumable tar batch.
pub const ARCHIVE_BATCH_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Sentinel emitted on stdout when a remote tar extract exits cleanly.
pub const EXTRACT_OK_SENTINEL: &str = "__PIPIT_TAR_OK__";

const COMPRESSED_EXTENSIONS: &[&str] = &[
    "zip", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "7z", "rar", "jpg", "jpeg",
    "png", "webp", "gif", "heic", "heif", "avif", "mp4", "mkv", "mov", "avi", "webm", "mp3", "aac",
    "flac", "ogg", "opus", "m4a", "jar", "war", "whl", "dmg", "iso", "pkg", "deb", "rpm", "apk",
    "ipa", "pdf", "woff", "woff2",
];

/// Compression codec selected for a streaming tar batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveCompression {
    None,
    Gzip,
    Zstd,
}

impl ArchiveCompression {
    pub fn tar_extract_flags(self) -> &'static str {
        match self {
            Self::Zstd => "--zstd",
            Self::Gzip => "-z",
            Self::None => "",
        }
    }

    pub fn tar_create_flags(self) -> &'static str {
        match self {
            Self::Zstd => "--zstd",
            Self::Gzip => "-z",
            Self::None => "",
        }
    }
}

/// Cached capabilities probed once per authenticated SSH connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteArchiveCapabilities {
    pub available: bool,
    pub compression: ArchiveCompression,
    pub tar_supports_files_from: bool,
    pub tar_supports_null: bool,
    pub has_find: bool,
    pub has_rm: bool,
}

impl Default for RemoteArchiveCapabilities {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl RemoteArchiveCapabilities {
    pub const fn unavailable() -> Self {
        Self {
            available: false,
            compression: ArchiveCompression::None,
            tar_supports_files_from: false,
            tar_supports_null: false,
            has_find: false,
            has_rm: false,
        }
    }

    pub fn probe_command() -> &'static str {
        concat!(
            "if command -v tar >/dev/null 2>&1; then ",
            "echo TAR=1; ",
            "(command -v zstd >/dev/null 2>&1 && printf '' | tar --zstd -cf /dev/null -T /dev/null >/dev/null 2>&1) && echo ZSTD=1 || echo ZSTD=0; ",
            "(tar -z -cf /dev/null -T /dev/null >/dev/null 2>&1 || command -v gzip >/dev/null 2>&1) && echo GZIP=1 || echo GZIP=0; ",
            "tar -cf /dev/null -T /dev/null >/dev/null 2>&1 && echo TFLAG=1 || echo TFLAG=0; ",
            "tar -cf /dev/null --null -T /dev/null >/dev/null 2>&1 && echo NULLFLAG=1 || echo NULLFLAG=0; ",
            "else echo TAR=0; fi; ",
            "command -v find >/dev/null 2>&1 && echo FIND=1 || echo FIND=0; ",
            "command -v rm >/dev/null 2>&1 && echo RM=1 || echo RM=0"
        )
    }

    pub fn parse_probe_output(stdout: &str) -> Self {
        let mut has_tar = false;
        let mut has_zstd = false;
        let mut has_gzip = false;
        let mut tflag = false;
        let mut nullflag = false;
        let mut has_find = false;
        let mut has_rm = false;

        for line in stdout.lines() {
            match line.trim() {
                "TAR=1" => has_tar = true,
                "ZSTD=1" => has_zstd = true,
                "GZIP=1" => has_gzip = true,
                "TFLAG=1" => tflag = true,
                "NULLFLAG=1" => nullflag = true,
                "FIND=1" => has_find = true,
                "RM=1" => has_rm = true,
                _ => {}
            }
        }

        let compression = if has_zstd {
            ArchiveCompression::Zstd
        } else if has_gzip {
            ArchiveCompression::Gzip
        } else {
            ArchiveCompression::None
        };

        Self {
            available: has_tar,
            compression,
            tar_supports_files_from: has_tar && tflag,
            tar_supports_null: has_tar && tflag && nullflag,
            has_find,
            has_rm,
        }
    }

    pub fn can_upload_archive(&self) -> bool {
        self.available
    }

    pub fn can_download_archive(&self) -> bool {
        self.available && self.tar_supports_files_from
    }
}

/// Strictly POSIX single-quote escapes an arbitrary string for remote shell commands.
pub fn shell_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Command for streaming remote tar extraction into an isolated staging directory.
/// Emits `EXTRACT_OK_SENTINEL` on stdout only when `tar` exits with status 0.
pub fn extract_command(staging: &str, compression: ArchiveCompression) -> String {
    let flags = compression.tar_extract_flags();
    let staging_q = shell_quote(staging);
    if flags.is_empty() {
        format!("tar -xf - -C {staging_q} 2>&1 && printf '\\n{EXTRACT_OK_SENTINEL}\\n'")
    } else {
        format!("tar {flags} -xf - -C {staging_q} 2>&1 && printf '\\n{EXTRACT_OK_SENTINEL}\\n'")
    }
}

/// Command for streaming remote tar creation reading relative paths from stdin.
pub fn create_command(
    remote_dir: &str,
    compression: ArchiveCompression,
    null_delimited: bool,
) -> String {
    let flags = compression.tar_create_flags();
    let dir_q = shell_quote(remote_dir);
    let list_flag = if null_delimited {
        "--null -T -"
    } else {
        "-T -"
    };
    if flags.is_empty() {
        format!("tar -cf - -C {dir_q} {list_flag}")
    } else {
        format!("tar {flags} -cf - -C {dir_q} {list_flag}")
    }
}

/// Command to remove a staging directory quickly when remote `exec` is available.
pub fn rm_rf_command(path: &str) -> String {
    format!("rm -rf -- {}", shell_quote(path))
}

/// Command to stream a remote directory manifest (type, size, mtime, relative path).
pub fn find_manifest_command(remote_dir: &str) -> String {
    let dir_q = shell_quote(remote_dir);
    format!(
        "cd {dir_q} && find . -mindepth 1 \\( -type d -printf 'D\\t0\\t0\\t%p\\0' -o -type f -printf 'F\\t%s\\t%T@\\t%p\\0' -o -printf 'O\\t0\\t0\\t%p\\0' \\)"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteManifestItem {
    Directory {
        relative: String,
    },
    File {
        relative: String,
        size: u64,
        mtime_secs: i64,
        mtime_nanos: u32,
    },
}

/// Parse the NUL-delimited output produced by `find_manifest_command`.
pub fn parse_remote_find_manifest(bytes: &[u8]) -> Result<Vec<RemoteManifestItem>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for raw in bytes.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(raw)
            .map_err(|_| "remote folder contains non-UTF-8 path".to_string())?;
        let mut parts = line.splitn(4, '\t');
        let kind = parts.next().unwrap_or_default();
        let size_str = parts.next().unwrap_or_default();
        let mtime_str = parts.next().unwrap_or_default();
        let raw_rel = parts.next().unwrap_or_default();
        let stripped = raw_rel.strip_prefix("./").unwrap_or(raw_rel);
        let safe_rel = validate_archive_entry_path(Path::new(stripped))?;
        let relative = path_to_slash_string(&safe_rel)?;

        match kind {
            "D" => items.push(RemoteManifestItem::Directory { relative }),
            "F" => {
                let size = size_str
                    .parse::<u64>()
                    .map_err(|_| format!("invalid remote file size for {relative}"))?;
                let (mtime_secs, mtime_nanos) = parse_mtime_epoch(mtime_str);
                items.push(RemoteManifestItem::File {
                    relative,
                    size,
                    mtime_secs,
                    mtime_nanos,
                });
            }
            _ => {
                return Err(format!(
                    "folder download cannot include links or special files: {relative}"
                ));
            }
        }
    }
    Ok(items)
}

fn parse_mtime_epoch(value: &str) -> (i64, u32) {
    let mut parts = value.splitn(2, '.');
    let secs = parts
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let nanos = parts
        .next()
        .map(|frac| {
            let mut digits = frac
                .chars()
                .take(9)
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>();
            while digits.len() < 9 {
                digits.push('0');
            }
            digits.parse::<u32>().unwrap_or(0)
        })
        .unwrap_or(0);
    (secs, nanos)
}

/// Returns true for macOS AppleDouble sidecar metadata files (`._*`).
pub fn is_apple_double_path(relative: &str) -> bool {
    relative
        .rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with("._") && name.len() > 2)
}

/// Returns true when the filename extension corresponds to an already compressed format.
pub fn is_already_compressed_name(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    COMPRESSED_EXTENSIONS.contains(&ext_lower.as_str())
}

/// Strictly validates a relative archive entry path to prevent Zip Slip / Tar Slip.
pub fn validate_archive_entry_path(raw: &Path) -> Result<PathBuf, String> {
    let raw_str = raw
        .to_str()
        .ok_or_else(|| "archive entry path is not valid UTF-8".to_string())?;
    if raw_str.is_empty() || raw_str.contains('\0') || raw_str.contains('\\') {
        return Err(format!("unsafe archive entry path: {raw_str}"));
    }
    if raw.is_absolute() || raw_str.starts_with('/') {
        return Err(format!("archive entry must be relative: {raw_str}"));
    }
    let mut normalized = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let s = part
                    .to_str()
                    .ok_or_else(|| "archive entry component is not valid UTF-8".to_string())?;
                if s.is_empty() || s == "." || s == ".." || s.contains(['/', '\\', '\0']) {
                    return Err(format!("unsafe archive entry component: {s}"));
                }
                #[cfg(windows)]
                {
                    if crate::sftp::safe_download_name(s).is_none() {
                        return Err(format!("unsafe Windows filename in archive: {s}"));
                    }
                }
                normalized.push(s);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("archive entry escapes destination: {raw_str}"));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(format!("empty archive entry path: {raw_str}"));
    }
    Ok(normalized)
}

pub fn path_to_slash_string(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(p) => {
                let s = p
                    .to_str()
                    .ok_or_else(|| "path contains invalid UTF-8".to_string())?;
                parts.push(s);
            }
            Component::CurDir => {}
            _ => return Err("unexpected non-relative path component".into()),
        }
    }
    Ok(parts.join("/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub relative: String,
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
}

#[derive(Debug, Clone)]
pub struct ArchiveBatch {
    pub files: Vec<PlannedFile>,
    pub total_bytes: u64,
    pub skip_compression: bool,
}

#[derive(Debug, Clone)]
pub struct DirectoryPlan {
    pub use_archive: bool,
    pub small_batches: Vec<ArchiveBatch>,
    pub large_files: Vec<PlannedFile>,
    pub small_batch_plan_hash: String,
    pub total_bytes: u64,
}

impl DirectoryPlan {
    pub fn should_compress_batch(
        &self,
        batch: &ArchiveBatch,
        base: ArchiveCompression,
    ) -> ArchiveCompression {
        if batch.skip_compression {
            ArchiveCompression::None
        } else {
            base
        }
    }
}

/// Splits directory files into resumable small-file batches and large files, and computes
/// whether streaming archive acceleration should trigger under `mode`.
pub fn plan_directory_transfer(files: &[PlannedFile], mode: DirectoryArchiveMode) -> DirectoryPlan {
    let mut small_files = Vec::new();
    let mut large_files = Vec::new();
    let mut total_bytes = 0u64;

    for file in files {
        total_bytes = total_bytes.saturating_add(file.size);
        if file.size < ARCHIVE_SMALL_FILE_THRESHOLD {
            small_files.push(file.clone());
        } else {
            large_files.push(file.clone());
        }
    }

    small_files.sort_by(|a, b| a.relative.cmp(&b.relative));
    large_files.sort_by(|a, b| a.relative.cmp(&b.relative));

    let use_archive = match mode {
        DirectoryArchiveMode::Never => false,
        DirectoryArchiveMode::Always => !small_files.is_empty(),
        DirectoryArchiveMode::Auto => small_files.len() >= ARCHIVE_AUTO_TRIGGER_COUNT,
    };

    let mut hasher = Sha256::new();
    for file in &small_files {
        hasher.update(file.relative.as_bytes());
        hasher.update(b"\0");
        hasher.update(file.size.to_le_bytes());
        hasher.update(file.mtime_secs.to_le_bytes());
        hasher.update(file.mtime_nanos.to_le_bytes());
        hasher.update(b"\n");
    }
    let small_batch_plan_hash = hex::encode(hasher.finalize());

    let mut small_batches = Vec::new();
    let mut current_files = Vec::new();
    let mut current_bytes = 0u64;
    let mut current_compressed_bytes = 0u64;

    let flush_batch = |batches: &mut Vec<ArchiveBatch>,
                       files: &mut Vec<PlannedFile>,
                       bytes: &mut u64,
                       compressed_bytes: &mut u64| {
        if files.is_empty() {
            return;
        }
        let total = *bytes;
        let skip_compression =
            total > 0 && (*compressed_bytes).saturating_mul(100) >= total.saturating_mul(80);
        batches.push(ArchiveBatch {
            files: std::mem::take(files),
            total_bytes: total,
            skip_compression,
        });
        *bytes = 0;
        *compressed_bytes = 0;
    };

    for file in small_files {
        let exceeds_count = current_files.len() >= ARCHIVE_BATCH_MAX_FILES;
        let exceeds_bytes = !current_files.is_empty()
            && current_bytes.saturating_add(file.size) > ARCHIVE_BATCH_MAX_BYTES;
        if exceeds_count || exceeds_bytes {
            flush_batch(
                &mut small_batches,
                &mut current_files,
                &mut current_bytes,
                &mut current_compressed_bytes,
            );
        }
        current_bytes = current_bytes.saturating_add(file.size);
        if is_already_compressed_name(&file.relative) {
            current_compressed_bytes = current_compressed_bytes.saturating_add(file.size);
        }
        current_files.push(file);
    }
    flush_batch(
        &mut small_batches,
        &mut current_files,
        &mut current_bytes,
        &mut current_compressed_bytes,
    );

    DirectoryPlan {
        use_archive,
        small_batches,
        large_files,
        small_batch_plan_hash,
        total_bytes,
    }
}

/// Synchronous writer adapter forwarding compressed tar chunks to an async Tokio channel.
pub struct ChannelSyncWriter {
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    cancelled: std::sync::Arc<AtomicBool>,
    buffer: Vec<u8>,
}

impl ChannelSyncWriter {
    pub fn new(
        tx: tokio::sync::mpsc::Sender<Vec<u8>>,
        cancelled: std::sync::Arc<AtomicBool>,
    ) -> Self {
        Self {
            tx,
            cancelled,
            buffer: Vec::with_capacity(64 * 1024),
        }
    }

    fn flush_buffer(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transfer cancelled",
            ));
        }
        let chunk = std::mem::replace(&mut self.buffer, Vec::with_capacity(64 * 1024));
        self.tx
            .blocking_send(chunk)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "archive stream closed"))
    }
}

impl Write for ChannelSyncWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transfer cancelled",
            ));
        }
        self.buffer.extend_from_slice(buf);
        if self.buffer.len() >= 64 * 1024 {
            self.flush_buffer()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buffer()
    }
}

/// Synchronous reader adapter consuming byte chunks streamed from an async Tokio channel.
pub struct ChannelSyncReader {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    current: Vec<u8>,
    pos: usize,
    cancelled: std::sync::Arc<AtomicBool>,
}

impl ChannelSyncReader {
    pub fn new(
        rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
        cancelled: std::sync::Arc<AtomicBool>,
    ) -> Self {
        Self {
            rx,
            current: Vec::new(),
            pos: 0,
            cancelled,
        }
    }
}

impl Read for ChannelSyncReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transfer cancelled",
            ));
        }
        if self.pos >= self.current.len() {
            match self.rx.blocking_recv() {
                Some(chunk) => {
                    self.current = chunk;
                    self.pos = 0;
                }
                None => return Ok(0),
            }
        }
        let available = &self.current[self.pos..];
        let to_copy = available.len().min(buf.len());
        buf[..to_copy].copy_from_slice(&available[..to_copy]);
        self.pos += to_copy;
        Ok(to_copy)
    }
}

/// Encodes a batch of local regular files into a deterministic, xattr-free tar stream.
pub fn encode_tar_batch_blocking(
    local_root: &Path,
    files: &[PlannedFile],
    compression: ArchiveCompression,
    writer: ChannelSyncWriter,
    progress: &AtomicU64,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    match compression {
        ArchiveCompression::None => {
            write_tar_entries(local_root, files, writer, progress, cancelled)
        }
        ArchiveCompression::Gzip => {
            let mut encoder = GzEncoder::new(writer, FlateCompression::fast());
            write_tar_entries(local_root, files, &mut encoder, progress, cancelled)?;
            let mut inner = encoder.finish()?;
            inner.flush()
        }
        ArchiveCompression::Zstd => {
            let mut encoder = zstd::Encoder::new(writer, 1)?;
            write_tar_entries(local_root, files, &mut encoder, progress, cancelled)?;
            let mut inner = encoder.finish()?;
            inner.flush()
        }
    }
}

fn write_tar_entries<W: Write>(
    local_root: &Path,
    files: &[PlannedFile],
    mut sink: W,
    progress: &AtomicU64,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    {
        let mut builder = tar::Builder::new(&mut sink);
        builder.mode(tar::HeaderMode::Deterministic);
        builder.follow_symlinks(false);

        for item in files {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "transfer cancelled",
                ));
            }
            let safe_rel = validate_archive_entry_path(Path::new(&item.relative))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let full_path = local_root.join(&safe_rel);
            let meta = std::fs::symlink_metadata(&full_path)?;
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("source is not a regular file: {}", full_path.display()),
                ));
            }
            if meta.len() != item.size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("source file size changed: {}", item.relative),
                ));
            }
            let mut header = tar::Header::new_gnu();
            header.set_size(meta.len());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                header.set_mode(meta.permissions().mode() & 0o777);
            }
            #[cfg(not(unix))]
            header.set_mode(0o644);
            header.set_mtime(item.mtime_secs.max(0) as u64);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();

            let file = std::fs::File::open(&full_path)?;
            let mut tracked = ProgressReader {
                inner: file,
                progress,
                cancelled,
            };
            builder.append_data(&mut header, &safe_rel, &mut tracked)?;
        }
        builder.finish()?;
    }
    sink.flush()
}

struct ProgressReader<'a, R> {
    inner: R,
    progress: &'a AtomicU64,
    cancelled: &'a AtomicBool,
}

impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transfer cancelled",
            ));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.progress.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(n)
    }
}

/// Decodes a streaming tar batch safely into `staging_dir`, rejecting traversal entries,
/// absolute paths, symlinks, hardlinks, and special files.
pub fn decode_tar_batch_blocking(
    staging_dir: &Path,
    compression: ArchiveCompression,
    reader: ChannelSyncReader,
    progress: &AtomicU64,
    cancelled: &AtomicBool,
) -> io::Result<usize> {
    match compression {
        ArchiveCompression::None => read_tar_entries(staging_dir, reader, progress, cancelled),
        ArchiveCompression::Gzip => {
            let decoder = GzDecoder::new(reader);
            read_tar_entries(staging_dir, decoder, progress, cancelled)
        }
        ArchiveCompression::Zstd => {
            let decoder = zstd::Decoder::new(reader)?;
            read_tar_entries(staging_dir, decoder, progress, cancelled)
        }
    }
}

fn read_tar_entries<R: Read>(
    staging_dir: &Path,
    source: R,
    progress: &AtomicU64,
    cancelled: &AtomicBool,
) -> io::Result<usize> {
    let mut archive = tar::Archive::new(source);
    archive.set_preserve_permissions(false);
    archive.set_preserve_mtime(true);
    archive.set_unpack_xattrs(false);

    let mut extracted_files = 0usize;
    let mut buffer = vec![0u8; 64 * 1024];

    for entry_result in archive.entries()? {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "transfer cancelled",
            ));
        }
        let mut entry = entry_result?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry.path()?.into_owned();
        let safe_rel = validate_archive_entry_path(&raw_path)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let target = staging_dir.join(&safe_rel);

        if !target.starts_with(staging_dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "archive entry escapes staging directory: {}",
                    safe_rel.display()
                ),
            ));
        }

        if entry_type.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if !entry_type.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "archive contains disallowed entry type: {}",
                    safe_rel.display()
                ),
            ));
        }

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&target)?;
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "transfer cancelled",
                ));
            }
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            out.write_all(&buffer[..n])?;
            progress.fetch_add(n as u64, Ordering::Relaxed);
        }
        out.flush()?;
        extracted_files += 1;
    }
    Ok(extracted_files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn shell_quote_escapes_single_quotes_safely() {
        assert_eq!(shell_quote("/tmp/simple"), "'/tmp/simple'");
        assert_eq!(shell_quote("/tmp/it's here"), "'/tmp/it'\\''s here'");
        assert_eq!(shell_quote("a;rm -rf /"), "'a;rm -rf /'");
    }

    #[test]
    fn parse_probe_output_selects_best_compression_and_flags() {
        let full = "TAR=1\nZSTD=1\nGZIP=1\nTFLAG=1\nNULLFLAG=1\nFIND=1\nRM=1\n";
        let caps = RemoteArchiveCapabilities::parse_probe_output(full);
        assert!(caps.available);
        assert_eq!(caps.compression, ArchiveCompression::Zstd);
        assert!(caps.can_upload_archive());
        assert!(caps.can_download_archive());
        assert!(caps.tar_supports_null);
        assert!(caps.has_find);
        assert!(caps.has_rm);

        let gzip_only = "TAR=1\nZSTD=0\nGZIP=1\nTFLAG=1\nNULLFLAG=0\nFIND=0\nRM=1\n";
        let caps = RemoteArchiveCapabilities::parse_probe_output(gzip_only);
        assert_eq!(caps.compression, ArchiveCompression::Gzip);
        assert!(caps.can_download_archive());
        assert!(!caps.tar_supports_null);

        let no_tar = "TAR=0\nFIND=1\nRM=1\n";
        let caps = RemoteArchiveCapabilities::parse_probe_output(no_tar);
        assert!(!caps.available);
        assert!(!caps.can_upload_archive());
        assert!(!caps.can_download_archive());
    }

    #[test]
    fn validate_archive_entry_path_blocks_traversal_and_absolute_paths() {
        assert!(validate_archive_entry_path(Path::new("../escape.txt")).is_err());
        assert!(validate_archive_entry_path(Path::new("dir/../../escape.txt")).is_err());
        assert!(validate_archive_entry_path(Path::new("/etc/passwd")).is_err());
        assert!(validate_archive_entry_path(Path::new("a\\b.txt")).is_err());
        assert!(validate_archive_entry_path(Path::new("")).is_err());
        assert_eq!(
            validate_archive_entry_path(Path::new("./src/main.rs")).unwrap(),
            PathBuf::from("src/main.rs")
        );
    }

    #[test]
    fn directory_plan_splits_batches_and_auto_triggers_correctly() {
        let mut files = Vec::new();
        for i in 0..25 {
            files.push(PlannedFile {
                relative: format!("src/file_{i:02}.rs"),
                size: 1024,
                mtime_secs: 100,
                mtime_nanos: 0,
            });
        }
        files.push(PlannedFile {
            relative: "assets/big.bin".into(),
            size: ARCHIVE_SMALL_FILE_THRESHOLD,
            mtime_secs: 100,
            mtime_nanos: 0,
        });

        let auto_plan = plan_directory_transfer(&files, DirectoryArchiveMode::Auto);
        assert!(auto_plan.use_archive);
        assert_eq!(auto_plan.large_files.len(), 1);
        assert_eq!(auto_plan.small_batches.len(), 1);
        assert!(!auto_plan.small_batches[0].skip_compression);

        let never_plan = plan_directory_transfer(&files, DirectoryArchiveMode::Never);
        assert!(!never_plan.use_archive);

        // Fewer than threshold: Auto stays off, Always turns on.
        let few = &files[..5];
        assert!(!plan_directory_transfer(few, DirectoryArchiveMode::Auto).use_archive);
        assert!(plan_directory_transfer(few, DirectoryArchiveMode::Always).use_archive);

        // Already-compressed batch skips compression automatically.
        let compressed = vec![
            PlannedFile {
                relative: "img/a.jpg".into(),
                size: 500_000,
                mtime_secs: 1,
                mtime_nanos: 0,
            },
            PlannedFile {
                relative: "img/b.zip".into(),
                size: 500_000,
                mtime_secs: 1,
                mtime_nanos: 0,
            },
        ];
        let plan = plan_directory_transfer(&compressed, DirectoryArchiveMode::Always);
        assert!(plan.small_batches[0].skip_compression);
        assert_eq!(
            plan.should_compress_batch(&plan.small_batches[0], ArchiveCompression::Zstd),
            ArchiveCompression::None
        );
    }

    #[test]
    fn encode_and_decode_tar_batch_roundtrip_and_rejects_symlinks() {
        let src = tempdir().unwrap();
        let dst = tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("nested")).unwrap();
        std::fs::write(src.path().join("nested/hello.txt"), b"hello archive!").unwrap();

        let files = vec![PlannedFile {
            relative: "nested/hello.txt".into(),
            size: 14,
            mtime_secs: 100,
            mtime_nanos: 0,
        }];

        for codec in [
            ArchiveCompression::None,
            ArchiveCompression::Gzip,
            ArchiveCompression::Zstd,
        ] {
            let out_dir = dst.path().join(format!("{codec:?}"));
            std::fs::create_dir_all(&out_dir).unwrap();
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            let cancel = std::sync::Arc::new(AtomicBool::new(false));
            let enc_progress = AtomicU64::new(0);
            let dec_progress = AtomicU64::new(0);

            let src_path = src.path().to_path_buf();
            let files_clone = files.clone();
            let cancel_enc = cancel.clone();
            let t = std::thread::spawn(move || {
                encode_tar_batch_blocking(
                    &src_path,
                    &files_clone,
                    codec,
                    ChannelSyncWriter::new(tx, cancel_enc.clone()),
                    &enc_progress,
                    &cancel_enc,
                )
            });

            let count = decode_tar_batch_blocking(
                &out_dir,
                codec,
                ChannelSyncReader::new(rx, cancel.clone()),
                &dec_progress,
                &cancel,
            )
            .unwrap();
            t.join().unwrap().unwrap();
            assert_eq!(count, 1);
            assert_eq!(
                std::fs::read(out_dir.join("nested/hello.txt")).unwrap(),
                b"hello archive!"
            );
        }

        // Craft a malicious tar stream containing a path traversal entry and confirm rejection.
        let mut malicious = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut malicious);
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o644);
            header.set_cksum();
            let mut path_bytes = [0u8; 100];
            let evil = b"../evil.txt";
            path_bytes[..evil.len()].copy_from_slice(evil);
            header.as_gnu_mut().unwrap().name = path_bytes;
            header.set_cksum();
            builder.append(&header, &b"boom"[..]).unwrap();
            builder.finish().unwrap();
        }
        let evil_root = tempdir().unwrap();
        let stage = evil_root.path().join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.blocking_send(malicious).unwrap();
        drop(tx);
        let err = decode_tar_batch_blocking(
            &stage,
            ArchiveCompression::None,
            ChannelSyncReader::new(rx, std::sync::Arc::new(AtomicBool::new(false))),
            &AtomicU64::new(0),
            &AtomicBool::new(false),
        );
        assert!(err.is_err());
        assert!(!evil_root.path().join("evil.txt").exists());
    }

    #[test]
    fn apple_double_detection_matches_sidecars_only() {
        assert!(is_apple_double_path("._foo.txt"));
        assert!(is_apple_double_path("dir/sub/._bar"));
        assert!(!is_apple_double_path("dir/foo.txt"));
        assert!(!is_apple_double_path("._"));
        assert!(!is_apple_double_path(".gitignore"));
    }

    #[test]
    fn parse_find_manifest_handles_files_dirs_and_rejects_links() {
        let data = b"D\t0\t0\t./sub\0F\t42\t1700000000.5\t./sub/a.txt\0";
        let items = parse_remote_find_manifest(data).unwrap();
        assert_eq!(items.len(), 2);
        assert!(
            matches!(&items[0], RemoteManifestItem::Directory { relative } if relative == "sub")
        );
        assert!(matches!(
            &items[1],
            RemoteManifestItem::File { relative, size: 42, mtime_secs: 1700000000, mtime_nanos: 500_000_000 }
            if relative == "sub/a.txt"
        ));

        let bad = b"O\t0\t0\t./link\0";
        assert!(parse_remote_find_manifest(bad).is_err());
    }
}
