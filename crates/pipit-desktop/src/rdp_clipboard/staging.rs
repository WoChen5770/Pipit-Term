//! Ephemeral session-scoped staging directory (`0700` on Unix) for remote-to-local clipboard
//! file transfers, with automatic batch overwrite, cancellation, drop, and orphaned-PID cleanup.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Once;

use parking_lot::Mutex;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::rdp_clipboard::path_guard::SafeRelativePath;

/// Directory name prefix used for all ephemeral RDP clipboard staging roots.
pub const STAGING_DIR_PREFIX: &str = "pipit-rdp-clip-";

static ORPHAN_CLEANUP_ONCE: Once = Once::new();

/// Return the default base temporary directory (`$XDG_RUNTIME_DIR` when available and writable
/// on Linux, otherwise `std::env::temp_dir()`).
pub fn default_staging_base_dir() -> PathBuf {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            let candidate = PathBuf::from(dir);
            if !candidate.as_os_str().is_empty() && candidate.is_dir() {
                return candidate;
            }
        }
    }
    std::env::temp_dir()
}

/// Run orphan staging directory cleanup at most once per process startup.
pub fn cleanup_orphaned_staging_dirs_once() {
    ORPHAN_CLEANUP_ONCE.call_once(|| {
        let removed = cleanup_orphaned_staging_dirs();
        if removed > 0 {
            debug!(
                removed,
                "Cleaned up orphaned RDP clipboard staging directories"
            );
        }
    });
}

/// Remove `pipit-rdp-clip-<pid>-*` directories belonging to dead PIDs under the default base dir.
pub fn cleanup_orphaned_staging_dirs() -> usize {
    cleanup_orphaned_staging_dirs_in(&default_staging_base_dir())
}

/// Remove `pipit-rdp-clip-<pid>-*` directories belonging to dead PIDs inside `base`.
/// Never removes directories belonging to the current process (`std::process::id()`).
pub fn cleanup_orphaned_staging_dirs_in(base: &Path) -> usize {
    let Ok(read_dir) = fs::read_dir(base) else {
        return 0;
    };
    let my_pid = std::process::id();
    let mut removed = 0;

    for entry in read_dir.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let Some(pid) = parse_staging_dir_pid(name_str) else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Never follow or delete symlinks pretending to be staging directories.
        if !file_type.is_dir() || file_type.is_symlink() {
            continue;
        }
        if is_pid_definitely_dead(pid) {
            let path = entry.path();
            if fs::remove_dir_all(&path).is_ok() {
                removed += 1;
            } else {
                warn!(path = %path.display(), "Failed removing orphaned RDP staging directory");
            }
        }
    }
    removed
}

fn parse_staging_dir_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(STAGING_DIR_PREFIX)?;
    let (pid_str, uuid_part) = rest.split_once('-')?;
    if uuid_part.is_empty() {
        return None;
    }
    let pid: u32 = pid_str.parse().ok()?;
    if pid == 0 { None } else { Some(pid) }
}

#[cfg(unix)]
fn is_pid_definitely_dead(pid: u32) -> bool {
    let Ok(pid_i32) = i32::try_from(pid) else {
        return false;
    };
    if pid_i32 <= 0 {
        return false;
    }
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: signal 0 performs only existence/permission checks and delivers no signal.
    let rc = unsafe { kill(pid_i32, 0) };
    if rc == 0 {
        return false;
    }
    // EPERM means the process exists under another user; treat anything else (ESRCH) as dead.
    io::Error::last_os_error().kind() != io::ErrorKind::PermissionDenied
}

#[cfg(not(unix))]
fn is_pid_definitely_dead(_pid: u32) -> bool {
    false
}

/// Unique per-session staging directory (`<base>/pipit-rdp-clip-<pid>-<uuid>/`) enforcing
/// owner-only (`0700`) permissions on Unix and automatic cleanup on `Drop`.
#[derive(Debug)]
pub struct StagingSessionDir {
    root: PathBuf,
    active_batches: Mutex<HashSet<u64>>,
}

impl StagingSessionDir {
    pub fn new() -> io::Result<Self> {
        Self::in_base(&default_staging_base_dir())
    }

    pub fn in_base(base: &Path) -> io::Result<Self> {
        let dir_name = format!(
            "{}{}-{}",
            STAGING_DIR_PREFIX,
            std::process::id(),
            Uuid::new_v4()
        );
        let root = base.join(dir_name);
        create_private_dir(&root)?;
        Ok(Self {
            root,
            active_batches: Mutex::new(HashSet::new()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn batch_dir(&self, batch_id: u64) -> PathBuf {
        self.root.join(format!("batch-{batch_id}"))
    }

    pub fn create_batch(&self, batch_id: u64) -> io::Result<PathBuf> {
        if !self.root.exists() {
            create_private_dir(&self.root)?;
        }
        let batch_path = self.batch_dir(batch_id);
        if batch_path.exists() {
            let _ = fs::remove_dir_all(&batch_path);
        }
        create_private_dir(&batch_path)?;
        self.active_batches.lock().insert(batch_id);
        Ok(batch_path)
    }

    pub fn create_safe_dir(
        &self,
        batch_root: &Path,
        rel: &SafeRelativePath,
    ) -> io::Result<PathBuf> {
        self.ensure_batch_within_root(batch_root)?;
        ensure_safe_dir_chain(batch_root, rel.as_components())
    }

    pub fn create_safe_file(
        &self,
        batch_root: &Path,
        rel: &SafeRelativePath,
    ) -> io::Result<(PathBuf, File)> {
        self.ensure_batch_within_root(batch_root)?;
        let comps = rel.as_components();
        if comps.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot create staged file with empty path",
            ));
        }
        let parent = ensure_safe_dir_chain(batch_root, &comps[..comps.len() - 1])?;
        let file_path = parent.join(&comps[comps.len() - 1]);
        if !file_path.starts_with(batch_root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "staged file path escaped batch root",
            ));
        }
        if let Ok(meta) = fs::symlink_metadata(&file_path)
            && meta.file_type().is_symlink()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to overwrite symlink in staging directory",
            ));
        }

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let file = opts.open(&file_path)?;
        Ok((file_path, file))
    }

    pub fn purge_batch(&self, batch_id: u64) {
        self.active_batches.lock().remove(&batch_id);
        let path = self.batch_dir(batch_id);
        if path.exists()
            && let Err(err) = fs::remove_dir_all(&path)
        {
            warn!(path = %path.display(), error = %err, "Failed purging RDP staging batch");
        }
    }

    pub fn purge_all(&self) {
        self.active_batches.lock().clear();
        if self.root.exists()
            && let Err(err) = fs::remove_dir_all(&self.root)
        {
            warn!(path = %self.root.display(), error = %err, "Failed purging RDP staging session dir");
        }
    }

    fn ensure_batch_within_root(&self, batch_root: &Path) -> io::Result<()> {
        if !batch_root.starts_with(&self.root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "batch root is outside staging session directory",
            ));
        }
        if fs::symlink_metadata(batch_root)?.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "staging batch root must not be a symlink",
            ));
        }
        Ok(())
    }
}

impl Drop for StagingSessionDir {
    fn drop(&mut self) {
        self.purge_all();
    }
}

fn ensure_safe_dir_chain(batch_root: &Path, components: &[String]) -> io::Result<PathBuf> {
    let mut cur = batch_root.to_path_buf();
    for seg in components {
        let seg_path = Path::new(seg);
        let mut iter = seg_path.components();
        match (iter.next(), iter.next()) {
            (Some(Component::Normal(_)), None) => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsafe staging path component: {seg:?}"),
                ));
            }
        }
        cur.push(seg);
        if !cur.starts_with(batch_root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "staging directory escaped batch root",
            ));
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "existing staging path component is a symlink or non-directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                create_private_dir(&cur)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(cur)
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use ironrdp::cliprdr::pdu::FileDescriptor;

    use super::*;
    use crate::rdp_clipboard::path_guard::{FileTransferLimits, validate_remote_file_descriptors};

    fn safe_rel(path: &str) -> SafeRelativePath {
        validate_remote_file_descriptors(
            &[FileDescriptor::new(path).with_file_size(1)],
            &FileTransferLimits::default(),
        )
        .unwrap()
        .remove(0)
        .relative_path
    }

    #[test]
    fn staging_creates_safe_files_purges_batches_and_cleans_up_on_drop() {
        let base = std::env::temp_dir().join(format!("pipit-staging-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();

        let root_path = {
            let staging = StagingSessionDir::in_base(&base).unwrap();
            let root = staging.root().to_path_buf();

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o700);
            }

            let batch1 = staging.create_batch(1).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = fs::metadata(&batch1).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o700);
            }

            let (file_path, mut file) = staging
                .create_safe_file(&batch1, &safe_rel("sub\\nested\\hello.txt"))
                .unwrap();
            file.write_all(b"world").unwrap();
            drop(file);
            assert_eq!(fs::read(&file_path).unwrap(), b"world");

            // Refuses create_new overwrite of existing file.
            assert!(
                staging
                    .create_safe_file(&batch1, &safe_rel("sub\\nested\\hello.txt"))
                    .is_err()
            );

            // purge_batch removes batch 1 only.
            let batch2 = staging.create_batch(2).unwrap();
            staging.purge_batch(1);
            assert!(!batch1.exists());
            assert!(batch2.exists());

            root
        };

        // Drop cleans up the entire session directory.
        assert!(!root_path.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_orphans_removes_dead_pid_dirs_and_preserves_current_pid() {
        let base = std::env::temp_dir().join(format!("pipit-orphan-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();

        let my_dir = base.join(format!(
            "{STAGING_DIR_PREFIX}{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        let dead_dir = base.join(format!("{STAGING_DIR_PREFIX}99999999-{}", Uuid::new_v4()));
        let unrelated_dir = base.join("keep-me");
        fs::create_dir_all(&my_dir).unwrap();
        fs::create_dir_all(&dead_dir).unwrap();
        fs::create_dir_all(&unrelated_dir).unwrap();

        // Only run dead-PID assertion when 99999999 is actually absent.
        if is_pid_definitely_dead(99_999_999) {
            let removed = cleanup_orphaned_staging_dirs_in(&base);
            assert_eq!(removed, 1);
            assert!(!dead_dir.exists());
        }
        assert!(my_dir.exists());
        assert!(unrelated_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn create_safe_file_rejects_symlink_parent() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("pipit-staging-sym-{}", Uuid::new_v4()));
        let outside = base.join("outside");
        fs::create_dir_all(&outside).unwrap();

        let staging = StagingSessionDir::in_base(&base).unwrap();
        let batch = staging.create_batch(1).unwrap();
        symlink(&outside, batch.join("link")).unwrap();

        assert!(
            staging
                .create_safe_file(&batch, &safe_rel("link\\pwn.txt"))
                .is_err()
        );
        assert!(!outside.join("pwn.txt").exists());
        drop(staging);
        let _ = fs::remove_dir_all(&base);
    }
}
