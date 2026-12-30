use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateOutcome {
    pub version: String,
    pub success: bool,
    pub message: String,
}

pub(crate) fn create_root(root: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn lock(root: &Path) -> Result<File, Error> {
    create_root(root)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("update.lock"))?;
    file.try_lock().map_err(|_| Error::Busy)?;
    Ok(file)
}

pub(crate) fn maintenance_file() -> Result<File, Error> {
    let root = dirs::data_local_dir()
        .ok_or(Error::Installation)?
        .join("PipitTerm");
    create_root(&root)?;
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("update-maintenance.lock"))?)
}

pub(crate) fn write(root: &Path, name: &str, bytes: &[u8]) -> Result<(), Error> {
    create_root(root)?;
    let mut temporary = tempfile::NamedTempFile::new_in(root)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(root.join(name))
        .map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn store(
    root: &Path,
    directory: tempfile::TempDir,
    version: &Version,
) -> Result<PathBuf, Error> {
    let _lock = lock(root)?;
    let name = directory
        .path()
        .file_name()
        .ok_or(Error::Installation)?
        .to_owned();
    write(
        root,
        "pending.json",
        &serde_json::to_vec(&(name.to_string_lossy(), version.to_string()))
            .map_err(|_| Error::Installation)?,
    )?;
    let path = directory.keep();
    let _ = std::fs::remove_file(root.join("attempt.json"));
    let _ = prune(root, &path);
    Ok(path.canonicalize()?)
}

fn prune(root: &Path, current: &Path) -> Result<(), Error> {
    let root = root.canonicalize()?;
    let current = current.canonicalize()?;
    let mut previous = Vec::new();
    for entry in std::fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !entry.file_type()?.is_dir()
            || !(name.starts_with("download-") || name.starts_with("helper-"))
        {
            continue;
        }
        let path = entry.path().canonicalize()?;
        if path == current || path.parent() != Some(root.as_path()) {
            continue;
        }
        previous.push((entry.metadata()?.modified()?, path));
    }
    previous.sort_by(|first, second| second.0.cmp(&first.0));
    for (_, path) in previous.into_iter().skip(2) {
        let _ = std::fs::remove_dir_all(path);
    }
    Ok(())
}

pub(crate) fn pending_directory(root: &Path) -> Result<Option<PathBuf>, Error> {
    let bytes = match std::fs::read(root.join("pending.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if bytes.len() > 4096 {
        return Err(Error::Installation);
    }
    let (name, version): (String, Version) =
        serde_json::from_slice(&bytes).map_err(|_| Error::Installation)?;
    let _ = version;
    if !name.starts_with("download-")
        || Path::new(&name).components().count() != 1
        || name.contains(['/', '\\', ':'])
    {
        return Err(Error::Installation);
    }
    let directory = root.join(name).canonicalize()?;
    if directory.parent() != Some(root.canonicalize()?.as_path()) {
        return Err(Error::Installation);
    }
    Ok(Some(directory))
}

pub(crate) fn clear_pending(root: &Path) -> Result<(), Error> {
    match std::fs::remove_file(root.join("pending.json")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn outcome(root: &Path) -> Result<Option<UpdateOutcome>, Error> {
    match std::fs::read(root.join("outcome.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| Error::Installation),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn record(root: &Path, outcome: UpdateOutcome) -> Result<(), Error> {
    write(
        root,
        "outcome.json",
        &serde_json::to_vec(&outcome).map_err(|_| Error::Installation)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_cache_survives_owner_drop_and_rejects_directory_escape() {
        let root = tempfile::tempdir().unwrap();
        let directory = tempfile::Builder::new()
            .prefix("download-")
            .tempdir_in(root.path())
            .unwrap();
        std::fs::write(directory.path().join("package"), b"fixture").unwrap();
        let stored = store(root.path(), directory, &Version::new(1, 2, 3)).unwrap();
        assert_eq!(pending_directory(root.path()).unwrap(), Some(stored));
        write(
            root.path(),
            "pending.json",
            br#"["download-../outside","1.2.3"]"#,
        )
        .unwrap();
        assert!(pending_directory(root.path()).is_err());
    }

    #[test]
    fn updater_lock_excludes_concurrent_installation() {
        let root = tempfile::tempdir().unwrap();
        let first = lock(root.path()).unwrap();
        assert!(matches!(lock(root.path()), Err(Error::Busy)));
        drop(first);
        let shared = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.path().join("update.lock"))
            .unwrap();
        shared.lock_shared().unwrap();
        assert!(matches!(lock(root.path()), Err(Error::Busy)));
        drop(shared);
        assert!(lock(root.path()).is_ok());
    }
}
