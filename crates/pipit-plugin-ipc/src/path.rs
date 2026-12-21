use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::HandoffError;

pub fn ensure_plain_path(path: &Path) -> Result<(), HandoffError> {
    if !path.is_absolute() {
        return Err(HandoffError::Unavailable);
    }
    for component in path.components() {
        match component {
            Component::ParentDir | Component::CurDir => return Err(HandoffError::Unavailable),
            Component::Normal(name) if name.to_string_lossy().contains(':') => {
                return Err(HandoffError::Unavailable);
            }
            _ => {}
        }
    }
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        match component {
            // A Windows drive/extended prefix is not an openable path until RootDir.
            Component::Prefix(_) => continue,
            _ => {}
        }
        let metadata = match fs::symlink_metadata(&cursor) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(HandoffError::Unavailable),
        };
        if metadata.file_type().is_symlink() {
            return Err(HandoffError::Unavailable);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0
            {
                return Err(HandoffError::Unavailable);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path_with_segments(base: &Path, segments: &[&str]) -> PathBuf {
        let mut raw = base.as_os_str().to_os_string();
        for segment in segments {
            raw.push(std::path::MAIN_SEPARATOR_STR);
            raw.push(segment);
        }
        PathBuf::from(raw)
    }

    #[test]
    fn plain_paths_reject_ads_and_parent_traversal_before_file_access() {
        let root = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(root.path()).unwrap().join("putty");
        fs::create_dir(&directory).unwrap();
        let executable = directory.join("pipit-putty.exe");
        fs::write(&executable, b"fixture").unwrap();
        assert!(ensure_plain_path(&directory.join("pipit-putty.exe:hidden")).is_err());
        assert!(
            ensure_plain_path(&path_with_segments(
                &directory,
                &["..", "putty", "pipit-putty.exe"]
            ))
            .is_err()
        );
        assert!(
            ensure_plain_path(&path_with_segments(
                &directory,
                &["missing", "..", "putty", "pipit-putty.exe"]
            ))
            .is_err()
        );
    }
}
