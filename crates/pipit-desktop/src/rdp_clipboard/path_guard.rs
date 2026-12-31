//! Path safety guards, symlink confinement, descriptor enumeration, and streaming byte
//! budgets for `CLIPRDR` delayed-rendering file transfers.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ironrdp::cliprdr::pdu::{ClipboardFileAttributes, FileDescriptor};
use pipit_core::ResolvedRdpClipboardPolicy;
use thiserror::Error;

/// Default chunk size for `FileContentsRequest(RANGE)` transfers (1 MiB).
pub const FILE_CONTENTS_CHUNK_SIZE: u32 = 1024 * 1024;

/// Maximum UTF-16 code units allowed in a wire `CLIPRDR_FILEDESCRIPTOR.cFileName` excluding NUL
/// (matches `ironrdp-cliprdr`'s validation limit so indices stay aligned).
pub const MAX_WIRE_FILENAME_CHARS: usize = 259;

/// Seconds between Windows FILETIME epoch (`1601-01-01`) and Unix epoch (`1970-01-01`).
const WINDOWS_TO_UNIX_EPOCH_SECS: u64 = 11_644_473_600;

const WINDOWS_RESERVED_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Batch count and cumulative byte limits enforced on both remote and local file transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileTransferLimits {
    pub max_file_count: usize,
    pub max_file_total_bytes: u64,
}

impl From<&ResolvedRdpClipboardPolicy> for FileTransferLimits {
    fn from(policy: &ResolvedRdpClipboardPolicy) -> Self {
        Self {
            max_file_count: policy.max_file_count,
            max_file_total_bytes: policy.max_file_total_bytes,
        }
    }
}

impl Default for FileTransferLimits {
    fn default() -> Self {
        Self::from(&ResolvedRdpClipboardPolicy::default())
    }
}

/// Validated, normalized relative path containing only safe non-empty segments.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeRelativePath {
    components: Vec<String>,
}

impl SafeRelativePath {
    pub fn as_components(&self) -> &[String] {
        &self.components
    }

    pub fn top_level_component(&self) -> &str {
        self.components.first().map(String::as_str).unwrap_or("")
    }

    pub fn file_name(&self) -> &str {
        self.components.last().map(String::as_str).unwrap_or("")
    }

    pub fn parent_windows_path(&self) -> Option<String> {
        if self.components.len() <= 1 {
            None
        } else {
            Some(self.components[..self.components.len() - 1].join("\\"))
        }
    }

    pub fn to_windows_path(&self) -> String {
        self.components.join("\\")
    }

    pub fn to_relative_path_buf(&self) -> PathBuf {
        let mut path = PathBuf::new();
        for comp in &self.components {
            path.push(comp);
        }
        path
    }

    /// Lower-cased normalized key for case-insensitive duplicate collision detection
    /// (protects macOS APFS and Windows NTFS filesystems).
    pub fn normalized_key(&self) -> String {
        self.components
            .iter()
            .map(|c| c.to_lowercase())
            .collect::<Vec<_>>()
            .join("/")
    }
}

/// Validated remote `FileGroupDescriptorW` entry ready for staging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRemoteFileEntry {
    pub index: usize,
    pub relative_path: SafeRelativePath,
    pub is_directory: bool,
    pub declared_size: Option<u64>,
    pub last_write_time: Option<u64>,
}

/// Enumerated local file or directory ready to advertise over `CLIPRDR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFileEntry {
    pub index: usize,
    pub source_path: PathBuf,
    pub relative_path: SafeRelativePath,
    pub is_directory: bool,
    pub file_size: u64,
    pub descriptor: FileDescriptor,
}

/// Security and resource-limit errors raised during file list validation or streaming.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FileSafetyError {
    #[error("file path is empty")]
    EmptyPath,

    #[error("absolute path is not allowed: {path:?}")]
    AbsolutePath { path: String },

    #[error("drive letter or NTFS alternate data stream prefix is not allowed: {path:?}")]
    DriveOrAdsPrefix { path: String },

    #[error("NUL or control character is not allowed in path: {path:?}")]
    ControlCharacter { path: String },

    #[error("invalid path component {component:?} in {path:?}")]
    InvalidComponent { path: String, component: String },

    #[error("Windows reserved device name {component:?} is not allowed in {path:?}")]
    ReservedDeviceName { path: String, component: String },

    #[error("duplicate file path in batch (case-insensitive collision): {path:?}")]
    DuplicatePath { path: String },

    #[error("file path exceeds CLIPRDR limit ({char_len} > {max_chars} chars): {path:?}")]
    PathTooLong {
        path: String,
        char_len: usize,
        max_chars: usize,
    },

    #[error("file batch exceeds maximum file count ({count} > {limit})")]
    TooManyFiles { count: usize, limit: usize },

    #[error("file batch exceeds maximum total size ({total_bytes} bytes > {limit_bytes} bytes)")]
    TotalSizeExceeded { total_bytes: u64, limit_bytes: u64 },

    #[error("cumulative file size overflowed u64")]
    SizeOverflow,

    #[error(
        "file {file_index} streamed more bytes than declared ({actual_bytes} bytes > {declared_bytes} bytes)"
    )]
    FileSizeExceeded {
        file_index: usize,
        actual_bytes: u64,
        declared_bytes: u64,
    },

    #[error("symlink {path:?} escapes selected root directory (target: {target:?})")]
    SymlinkEscape { path: String, target: String },

    #[error("broken or cyclic symlink {path:?}: {reason}")]
    BrokenOrCyclicSymlink { path: String, reason: String },

    #[error("selected local path does not exist: {path:?}")]
    MissingLocalRoot { path: String },

    #[error("filesystem error inspecting {path:?}: {message}")]
    Io { path: String, message: String },
}

/// Byte-accounting guard enforced on every incoming remote file chunk.
#[derive(Debug, Clone)]
pub struct StreamingByteBudget {
    max_total_bytes: u64,
    total_written: u64,
    current_file_index: usize,
    current_file_declared: Option<u64>,
    current_file_written: u64,
}

impl StreamingByteBudget {
    pub fn new(max_total_bytes: u64) -> Self {
        Self {
            max_total_bytes,
            total_written: 0,
            current_file_index: 0,
            current_file_declared: None,
            current_file_written: 0,
        }
    }

    pub fn begin_file(
        &mut self,
        file_index: usize,
        declared_size: Option<u64>,
    ) -> Result<(), FileSafetyError> {
        if let Some(size) = declared_size {
            let projected_total = self
                .total_written
                .checked_add(size)
                .ok_or(FileSafetyError::SizeOverflow)?;
            if projected_total > self.max_total_bytes {
                return Err(FileSafetyError::TotalSizeExceeded {
                    total_bytes: projected_total,
                    limit_bytes: self.max_total_bytes,
                });
            }
        }
        self.current_file_index = file_index;
        self.current_file_declared = declared_size;
        self.current_file_written = 0;
        Ok(())
    }

    pub fn record_chunk(&mut self, chunk_len: u64) -> Result<(), FileSafetyError> {
        let next_file_written = self
            .current_file_written
            .checked_add(chunk_len)
            .ok_or(FileSafetyError::SizeOverflow)?;
        if let Some(declared) = self.current_file_declared
            && next_file_written > declared
        {
            return Err(FileSafetyError::FileSizeExceeded {
                file_index: self.current_file_index,
                actual_bytes: next_file_written,
                declared_bytes: declared,
            });
        }
        let next_total_written = self
            .total_written
            .checked_add(chunk_len)
            .ok_or(FileSafetyError::SizeOverflow)?;
        if next_total_written > self.max_total_bytes {
            return Err(FileSafetyError::TotalSizeExceeded {
                total_bytes: next_total_written,
                limit_bytes: self.max_total_bytes,
            });
        }
        self.current_file_written = next_file_written;
        self.total_written = next_total_written;
        Ok(())
    }

    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    pub fn current_file_written(&self) -> u64 {
        self.current_file_written
    }
}

/// Validate a batch of remote `FileDescriptor` entries against path traversal, device names,
/// duplicate case-insensitive paths, count caps, and cumulative declared byte limits.
pub fn validate_remote_file_descriptors(
    descriptors: &[FileDescriptor],
    limits: &FileTransferLimits,
) -> Result<Vec<ValidatedRemoteFileEntry>, FileSafetyError> {
    if descriptors.len() > limits.max_file_count {
        return Err(FileSafetyError::TooManyFiles {
            count: descriptors.len(),
            limit: limits.max_file_count,
        });
    }

    let mut seen_keys = HashSet::with_capacity(descriptors.len());
    let mut total_declared_bytes: u64 = 0;
    let mut validated = Vec::with_capacity(descriptors.len());

    for (index, desc) in descriptors.iter().enumerate() {
        let relative_path = validate_descriptor_path(desc.relative_path.as_deref(), &desc.name)?;
        let key = relative_path.normalized_key();
        if !seen_keys.insert(key) {
            return Err(FileSafetyError::DuplicatePath {
                path: relative_path.to_windows_path(),
            });
        }

        let is_directory = desc
            .attributes
            .is_some_and(|attrs| attrs.contains(ClipboardFileAttributes::DIRECTORY));

        if !is_directory && let Some(size) = desc.file_size {
            total_declared_bytes = total_declared_bytes
                .checked_add(size)
                .ok_or(FileSafetyError::SizeOverflow)?;
            if total_declared_bytes > limits.max_file_total_bytes {
                return Err(FileSafetyError::TotalSizeExceeded {
                    total_bytes: total_declared_bytes,
                    limit_bytes: limits.max_file_total_bytes,
                });
            }
        }

        validated.push(ValidatedRemoteFileEntry {
            index,
            relative_path,
            is_directory,
            declared_size: if is_directory {
                Some(0)
            } else {
                desc.file_size
            },
            last_write_time: desc.last_write_time,
        });
    }

    Ok(validated)
}

/// Recursively enumerate local files and directories using `symlink_metadata()` without reading
/// any file payload bytes.
///
/// Symlinks pointing outside their selected canonical root (or broken/cyclic symlinks) are
/// rejected immediately. File count and cumulative byte limits short-circuit traversal.
pub fn collect_local_file_descriptors(
    roots: &[PathBuf],
    limits: &FileTransferLimits,
) -> Result<Vec<LocalFileEntry>, FileSafetyError> {
    if roots.is_empty() {
        return Ok(Vec::new());
    }

    let mut walker = LocalTreeWalker {
        limits: *limits,
        entries: Vec::new(),
        seen_keys: HashSet::new(),
        total_bytes: 0,
    };

    for root in roots {
        let link_meta = fs::symlink_metadata(root).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                FileSafetyError::MissingLocalRoot {
                    path: root.display().to_string(),
                }
            } else {
                FileSafetyError::Io {
                    path: root.display().to_string(),
                    message: err.to_string(),
                }
            }
        })?;

        let root_name = root.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
            FileSafetyError::InvalidComponent {
                path: root.display().to_string(),
                component: root.display().to_string(),
            }
        })?;
        validate_single_component(root_name, &root.display().to_string())?;

        // Canonicalize the selected root once to establish the confinement boundary for any
        // symlinks encountered inside the tree.
        let canonical_root =
            fs::canonicalize(root).map_err(|err| FileSafetyError::BrokenOrCyclicSymlink {
                path: root.display().to_string(),
                reason: err.to_string(),
            })?;
        let effective_meta = if link_meta.file_type().is_symlink() {
            fs::metadata(&canonical_root).map_err(|err| FileSafetyError::BrokenOrCyclicSymlink {
                path: root.display().to_string(),
                reason: err.to_string(),
            })?
        } else {
            link_meta
        };

        let mut active_dirs = HashSet::new();
        let components = vec![root_name.to_string()];
        walker.visit_node(
            root,
            &canonical_root,
            &canonical_root,
            &effective_meta,
            components,
            &mut active_dirs,
        )?;
    }

    Ok(walker.entries)
}

struct LocalTreeWalker {
    limits: FileTransferLimits,
    entries: Vec<LocalFileEntry>,
    seen_keys: HashSet<String>,
    total_bytes: u64,
}

impl LocalTreeWalker {
    fn visit_node(
        &mut self,
        display_path: &Path,
        source_path: &Path,
        canonical_root: &Path,
        meta: &fs::Metadata,
        components: Vec<String>,
        active_dirs: &mut HashSet<PathBuf>,
    ) -> Result<(), FileSafetyError> {
        if self.entries.len() >= self.limits.max_file_count {
            return Err(FileSafetyError::TooManyFiles {
                count: self.entries.len() + 1,
                limit: self.limits.max_file_count,
            });
        }

        let rel = build_safe_relative_path(components)?;
        let key = rel.normalized_key();
        if !self.seen_keys.insert(key) {
            return Err(FileSafetyError::DuplicatePath {
                path: rel.to_windows_path(),
            });
        }

        let last_write_time = system_time_to_filetime(meta.modified().ok());
        let index = self.entries.len();

        if meta.is_dir() {
            let mut desc = FileDescriptor::new(rel.file_name())
                .with_attributes(ClipboardFileAttributes::DIRECTORY);
            if let Some(parent) = rel.parent_windows_path() {
                desc = desc.with_relative_path(parent);
            }
            if let Some(ft) = last_write_time {
                desc = desc.with_last_write_time(ft);
            }

            let canonical_dir = if source_path == canonical_root {
                canonical_root.to_path_buf()
            } else {
                fs::canonicalize(source_path).map_err(|err| {
                    FileSafetyError::BrokenOrCyclicSymlink {
                        path: display_path.display().to_string(),
                        reason: err.to_string(),
                    }
                })?
            };
            if !canonical_dir.starts_with(canonical_root) {
                return Err(FileSafetyError::SymlinkEscape {
                    path: display_path.display().to_string(),
                    target: canonical_dir.display().to_string(),
                });
            }
            if !active_dirs.insert(canonical_dir.clone()) {
                return Err(FileSafetyError::BrokenOrCyclicSymlink {
                    path: display_path.display().to_string(),
                    reason: "directory symlink cycle detected".to_string(),
                });
            }

            self.entries.push(LocalFileEntry {
                index,
                source_path: canonical_dir.clone(),
                relative_path: rel.clone(),
                is_directory: true,
                file_size: 0,
                descriptor: desc,
            });

            let read_dir = fs::read_dir(&canonical_dir).map_err(|err| FileSafetyError::Io {
                path: display_path.display().to_string(),
                message: err.to_string(),
            })?;
            let mut children = Vec::new();
            for item in read_dir {
                let item = item.map_err(|err| FileSafetyError::Io {
                    path: display_path.display().to_string(),
                    message: err.to_string(),
                })?;
                children.push(item.path());
            }
            // Deterministic traversal order across filesystems.
            children.sort();

            for child_path in children {
                let child_name =
                    child_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| FileSafetyError::InvalidComponent {
                            path: child_path.display().to_string(),
                            component: child_path.display().to_string(),
                        })?;
                validate_single_component(child_name, &child_path.display().to_string())?;

                let child_link_meta =
                    fs::symlink_metadata(&child_path).map_err(|err| FileSafetyError::Io {
                        path: child_path.display().to_string(),
                        message: err.to_string(),
                    })?;

                let (resolved_path, resolved_meta) = if child_link_meta.file_type().is_symlink() {
                    let target = fs::canonicalize(&child_path).map_err(|err| {
                        FileSafetyError::BrokenOrCyclicSymlink {
                            path: child_path.display().to_string(),
                            reason: err.to_string(),
                        }
                    })?;
                    if !target.starts_with(canonical_root) {
                        return Err(FileSafetyError::SymlinkEscape {
                            path: child_path.display().to_string(),
                            target: target.display().to_string(),
                        });
                    }
                    let target_meta = fs::metadata(&target).map_err(|err| {
                        FileSafetyError::BrokenOrCyclicSymlink {
                            path: child_path.display().to_string(),
                            reason: err.to_string(),
                        }
                    })?;
                    (target, target_meta)
                } else {
                    (child_path.clone(), child_link_meta)
                };

                let mut next_components = rel.components.clone();
                next_components.push(child_name.to_string());
                self.visit_node(
                    &child_path,
                    &resolved_path,
                    canonical_root,
                    &resolved_meta,
                    next_components,
                    active_dirs,
                )?;
            }

            active_dirs.remove(&canonical_dir);
            Ok(())
        } else if meta.is_file() {
            let file_size = meta.len();
            self.total_bytes = self
                .total_bytes
                .checked_add(file_size)
                .ok_or(FileSafetyError::SizeOverflow)?;
            if self.total_bytes > self.limits.max_file_total_bytes {
                return Err(FileSafetyError::TotalSizeExceeded {
                    total_bytes: self.total_bytes,
                    limit_bytes: self.limits.max_file_total_bytes,
                });
            }

            let mut desc = FileDescriptor::new(rel.file_name())
                .with_attributes(ClipboardFileAttributes::ARCHIVE)
                .with_file_size(file_size);
            if let Some(parent) = rel.parent_windows_path() {
                desc = desc.with_relative_path(parent);
            }
            if let Some(ft) = last_write_time {
                desc = desc.with_last_write_time(ft);
            }

            self.entries.push(LocalFileEntry {
                index,
                source_path: source_path.to_path_buf(),
                relative_path: rel,
                is_directory: false,
                file_size,
                descriptor: desc,
            });
            Ok(())
        } else {
            Err(FileSafetyError::InvalidComponent {
                path: display_path.display().to_string(),
                component: rel.file_name().to_string(),
            })
        }
    }
}

fn validate_descriptor_path(
    relative_path: Option<&str>,
    name: &str,
) -> Result<SafeRelativePath, FileSafetyError> {
    let mut components = Vec::new();
    let display_path = match relative_path {
        Some(rel) if !rel.is_empty() => format!("{rel}\\{name}"),
        _ => name.to_string(),
    };

    if let Some(rel) = relative_path
        && !rel.is_empty()
    {
        validate_path_fragment(rel, &display_path, &mut components)?;
    }

    if name.is_empty() {
        return Err(FileSafetyError::EmptyPath);
    }
    validate_path_fragment(name, &display_path, &mut components)?;

    if components.is_empty() {
        return Err(FileSafetyError::EmptyPath);
    }

    build_safe_relative_path(components)
}

fn validate_path_fragment(
    fragment: &str,
    full_display: &str,
    out_components: &mut Vec<String>,
) -> Result<(), FileSafetyError> {
    if fragment.is_empty() {
        return Err(FileSafetyError::EmptyPath);
    }
    if fragment.chars().any(is_control_or_nul) {
        return Err(FileSafetyError::ControlCharacter {
            path: full_display.to_string(),
        });
    }
    if fragment.starts_with('/') || fragment.starts_with('\\') {
        return Err(FileSafetyError::AbsolutePath {
            path: full_display.to_string(),
        });
    }
    if fragment.contains(':') {
        return Err(FileSafetyError::DriveOrAdsPrefix {
            path: full_display.to_string(),
        });
    }

    for segment in fragment.split(['\\', '/']) {
        validate_single_component(segment, full_display)?;
        out_components.push(segment.to_string());
    }
    Ok(())
}

fn validate_single_component(segment: &str, full_display: &str) -> Result<(), FileSafetyError> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err(FileSafetyError::InvalidComponent {
            path: full_display.to_string(),
            component: segment.to_string(),
        });
    }
    if segment.chars().any(is_control_or_nul) {
        return Err(FileSafetyError::ControlCharacter {
            path: full_display.to_string(),
        });
    }
    if segment.contains(':') || segment.contains('/') || segment.contains('\\') {
        return Err(FileSafetyError::DriveOrAdsPrefix {
            path: full_display.to_string(),
        });
    }
    if is_reserved_windows_device_name(segment) {
        return Err(FileSafetyError::ReservedDeviceName {
            path: full_display.to_string(),
            component: segment.to_string(),
        });
    }
    Ok(())
}

fn build_safe_relative_path(components: Vec<String>) -> Result<SafeRelativePath, FileSafetyError> {
    if components.is_empty() {
        return Err(FileSafetyError::EmptyPath);
    }
    let rel = SafeRelativePath { components };
    let wire = rel.to_windows_path();
    let char_len = wire.encode_utf16().count();
    if char_len > MAX_WIRE_FILENAME_CHARS {
        return Err(FileSafetyError::PathTooLong {
            path: wire,
            char_len,
            max_chars: MAX_WIRE_FILENAME_CHARS,
        });
    }
    Ok(rel)
}

fn is_control_or_nul(ch: char) -> bool {
    let code = ch as u32;
    code < 0x20 || code == 0x7F
}

fn is_reserved_windows_device_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    WINDOWS_RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

fn system_time_to_filetime(time: Option<SystemTime>) -> Option<u64> {
    let dur = time?.duration_since(UNIX_EPOCH).ok()?;
    let ticks = dur
        .as_secs()
        .checked_add(WINDOWS_TO_UNIX_EPOCH_SECS)?
        .checked_mul(10_000_000)?
        .checked_add(u64::from(dur.subsec_nanos()) / 100)?;
    Some(ticks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_limits() -> FileTransferLimits {
        FileTransferLimits {
            max_file_count: 100,
            max_file_total_bytes: 10 * 1024 * 1024,
        }
    }

    fn desc_with_name(name: &str, size: Option<u64>) -> FileDescriptor {
        let mut d = FileDescriptor::new(name);
        if let Some(s) = size {
            d = d.with_file_size(s);
        }
        d
    }

    #[test]
    fn rejects_traversal_absolute_drive_ads_control_and_device_names() {
        let limits = default_limits();
        let bad_names = [
            "",
            ".",
            "..",
            "..\\..\\outside.txt",
            "dir\\..\\secret.txt",
            "dir/./file.txt",
            "dir\\\\file.txt",
            "/etc/passwd",
            "\\Windows\\System32\\cmd.exe",
            "\\\\server\\share\\file.txt",
            "C:\\Windows\\win.ini",
            "a:stream",
            "foo.txt:Zone.Identifier",
            "foo\0bar.txt",
            "bad\nname.txt",
            "bad\x1fname.txt",
            "bad\x7fname.txt",
            "CON",
            "con.txt",
            "PRN",
            "AUX.log",
            "nul.txt",
            "COM1",
            "com9.bin",
            "LPT1",
            "lpt9.dat",
            "dir\\CON.txt",
            "CON ",
        ];
        for name in bad_names {
            let res = validate_remote_file_descriptors(&[desc_with_name(name, Some(1))], &limits);
            assert!(
                res.is_err(),
                "expected {name:?} to be rejected, got {res:?}"
            );
        }

        // Also inspect relative_path field explicitly.
        let bad_rel = FileDescriptor::new("ok.txt").with_relative_path("..\\escape");
        assert!(validate_remote_file_descriptors(&[bad_rel], &limits).is_err());

        let bad_rel_ads = FileDescriptor::new("ok.txt").with_relative_path("C:\\Temp");
        assert!(validate_remote_file_descriptors(&[bad_rel_ads], &limits).is_err());
    }

    #[test]
    fn accepts_valid_nested_paths_and_rejects_case_insensitive_duplicates() {
        let limits = default_limits();
        let valid = [
            FileDescriptor::new("folder").with_attributes(ClipboardFileAttributes::DIRECTORY),
            FileDescriptor::new("readme.md")
                .with_relative_path("folder")
                .with_file_size(42),
            FileDescriptor::new("notes.txt")
                .with_relative_path("folder\\sub")
                .with_file_size(100),
            desc_with_name("console.log", Some(12)), // prefix matches CON, must NOT be rejected
            desc_with_name("top.bin", Some(5)),
        ];
        let parsed = validate_remote_file_descriptors(&valid, &limits).unwrap();
        assert_eq!(parsed.len(), 5);
        assert!(parsed[0].is_directory);
        assert_eq!(
            parsed[2].relative_path.to_windows_path(),
            "folder\\sub\\notes.txt"
        );
        assert_eq!(parsed[2].relative_path.top_level_component(), "folder");

        // Case-insensitive duplicate collision must fail.
        let dupes = [
            desc_with_name("Folder\\Report.txt", Some(1)),
            desc_with_name("folder\\report.TXT", Some(1)),
        ];
        assert!(matches!(
            validate_remote_file_descriptors(&dupes, &limits),
            Err(FileSafetyError::DuplicatePath { .. })
        ));
    }

    #[test]
    fn enforces_count_total_size_overflow_and_wire_length_caps() {
        let count_limits = FileTransferLimits {
            max_file_count: 2,
            max_file_total_bytes: 100,
        };
        let three = [
            desc_with_name("a.txt", Some(1)),
            desc_with_name("b.txt", Some(1)),
            desc_with_name("c.txt", Some(1)),
        ];
        assert!(matches!(
            validate_remote_file_descriptors(&three, &count_limits),
            Err(FileSafetyError::TooManyFiles { count: 3, limit: 2 })
        ));

        let oversize = [
            desc_with_name("a.txt", Some(60)),
            desc_with_name("b.txt", Some(41)),
        ];
        assert!(matches!(
            validate_remote_file_descriptors(&oversize, &count_limits),
            Err(FileSafetyError::TotalSizeExceeded {
                total_bytes: 101,
                limit_bytes: 100
            })
        ));

        let overflow = [
            desc_with_name("a.txt", Some(u64::MAX)),
            desc_with_name("b.txt", Some(1)),
        ];
        assert!(matches!(
            validate_remote_file_descriptors(
                &overflow,
                &FileTransferLimits {
                    max_file_count: 10,
                    max_file_total_bytes: u64::MAX,
                }
            ),
            Err(FileSafetyError::SizeOverflow)
        ));

        let long_name = format!("{}.txt", "a".repeat(260));
        assert!(matches!(
            validate_remote_file_descriptors(
                &[desc_with_name(&long_name, Some(1))],
                &default_limits()
            ),
            Err(FileSafetyError::PathTooLong { .. })
        ));
    }

    #[test]
    fn streaming_byte_budget_enforces_declared_and_total_caps() {
        let mut budget = StreamingByteBudget::new(100);
        budget.begin_file(0, Some(60)).unwrap();
        budget.record_chunk(40).unwrap();
        assert_eq!(budget.current_file_written(), 40);
        assert!(matches!(
            budget.record_chunk(21),
            Err(FileSafetyError::FileSizeExceeded {
                file_index: 0,
                actual_bytes: 61,
                declared_bytes: 60
            })
        ));

        // File 1 claims unknown size; streaming past total cap must abort.
        budget.begin_file(1, None).unwrap();
        budget.record_chunk(50).unwrap();
        assert!(matches!(
            budget.record_chunk(11),
            Err(FileSafetyError::TotalSizeExceeded {
                total_bytes: 101,
                limit_bytes: 100
            })
        ));
    }

    #[test]
    fn collect_local_tree_builds_windows_relative_paths_and_enforces_caps() {
        let tmp = std::env::temp_dir().join(format!("pipit-path-guard-{}", uuid::Uuid::new_v4()));
        let sub = tmp.join("project").join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(tmp.join("project").join("a.txt"), b"hello").unwrap();
        fs::write(sub.join("b.bin"), b"1234567").unwrap();

        let entries = collect_local_file_descriptors(
            &[tmp.join("project")],
            &FileTransferLimits {
                max_file_count: 10,
                max_file_total_bytes: 100,
            },
        )
        .unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries[0].is_directory);
        assert_eq!(entries[0].descriptor.name, "project");
        assert_eq!(entries[1].relative_path.to_windows_path(), "project\\a.txt");
        assert_eq!(entries[1].file_size, 5);
        assert!(entries[1].descriptor.last_write_time.is_some());
        assert_eq!(
            entries[3].relative_path.to_windows_path(),
            "project\\sub\\b.bin"
        );
        assert_eq!(entries[3].file_size, 7);

        // Size cap short-circuits cleanly.
        let err = collect_local_file_descriptors(
            &[tmp.join("project")],
            &FileTransferLimits {
                max_file_count: 10,
                max_file_total_bytes: 10,
            },
        )
        .unwrap_err();
        assert!(matches!(err, FileSafetyError::TotalSizeExceeded { .. }));

        // Count cap short-circuits cleanly.
        let err = collect_local_file_descriptors(
            &[tmp.join("project")],
            &FileTransferLimits {
                max_file_count: 2,
                max_file_total_bytes: 100,
            },
        )
        .unwrap_err();
        assert!(matches!(err, FileSafetyError::TooManyFiles { .. }));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn collect_local_rejects_outbound_and_broken_symlinks() {
        use std::os::unix::fs::symlink;

        let base =
            std::env::temp_dir().join(format!("pipit-symlink-test-{}", uuid::Uuid::new_v4()));
        let root = base.join("root");
        let outside = base.join("outside.txt");
        fs::create_dir_all(&root).unwrap();
        fs::write(&outside, b"secret").unwrap();
        symlink(&outside, root.join("escape.txt")).unwrap();

        let err = collect_local_file_descriptors(&[root.clone()], &default_limits()).unwrap_err();
        assert!(matches!(err, FileSafetyError::SymlinkEscape { .. }));

        fs::remove_file(root.join("escape.txt")).unwrap();
        symlink(root.join("nonexistent"), root.join("broken.txt")).unwrap();
        let err = collect_local_file_descriptors(&[root.clone()], &default_limits()).unwrap_err();
        assert!(matches!(err, FileSafetyError::BrokenOrCyclicSymlink { .. }));

        // In-tree symlink to a regular file inside root is allowed.
        fs::remove_file(root.join("broken.txt")).unwrap();
        fs::write(root.join("real.txt"), b"ok").unwrap();
        symlink(root.join("real.txt"), root.join("alias.txt")).unwrap();
        let ok_entries =
            collect_local_file_descriptors(&[root.clone()], &default_limits()).unwrap();
        assert_eq!(ok_entries.len(), 3);

        let _ = fs::remove_dir_all(&base);
    }
}
