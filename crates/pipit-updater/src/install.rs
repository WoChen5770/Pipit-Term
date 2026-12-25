use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::{Error, Updater, cache};

const HELPER_FLAG: &str = "--pipit-install-update";
const UPDATED_FLAG: &str = "--pipit-updated";
#[cfg(any(windows, test))]
const FILES: [&str; 6] = [
    "pipit-term.exe",
    "pipit-mcp.exe",
    "README.txt",
    "README.md",
    "LICENSE",
    "LICENSE-MIT",
];

pub fn apply_update_helper() -> Option<Result<(), Error>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(HELPER_FLAG)) {
        return None;
    }
    Some(helper(args.collect()))
}

pub(crate) fn cache_root(installed: &Path) -> Result<PathBuf, Error> {
    let installed = installed.canonicalize()?;
    let identity = hex::encode(Sha256::digest(installed.as_os_str().as_encoded_bytes()));
    Ok(dirs::cache_dir()
        .ok_or(Error::UnsupportedInstallation)?
        .join("pipit")
        .join("updates")
        .join(&identity[..24]))
}

pub fn install_on_startup() -> Result<bool, Error> {
    if cfg!(debug_assertions) || std::env::args_os().any(|arg| arg == UPDATED_FLAG) {
        return Ok(false);
    }
    let root = cache_root(&std::env::current_exe()?)?;
    if !root.join("pending.json").exists() {
        return Ok(false);
    }
    if root.join("attempt.json").exists() {
        let lock = match cache::lock(&root) {
            Ok(lock) => lock,
            Err(Error::Busy) => return Ok(true),
            Err(error) => return Err(error),
        };
        let phase = std::fs::read_to_string(root.join("phase")).unwrap_or_default();
        drop(lock);
        if matches!(phase.as_str(), "applying" | "starting") {
            if let Some(directory) = cache::pending_directory(&root)? {
                launch(&directory, true)?;
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if let Some(pending) = Updater::configured()?.restore_pending()? {
        pending.install()?;
        return Ok(true);
    }
    Ok(false)
}

pub fn acknowledge_startup() -> Result<(), Error> {
    if !std::env::args_os().any(|arg| arg == UPDATED_FLAG) {
        return Ok(());
    }
    cache::write(
        &cache_root(&std::env::current_exe()?)?,
        "healthy",
        crate::build_version().as_bytes(),
    )
}

pub(crate) fn start(directory: &Path) -> Result<(), Error> {
    launch(directory, false)
}

fn launch(directory: &Path, recovery: bool) -> Result<(), Error> {
    if !cfg!(any(windows, target_os = "macos")) {
        return Err(Error::UnsupportedInstallation);
    }
    let installed = std::env::current_exe()?.canonicalize()?;
    let root = cache_root(&installed)?;
    let _lock = cache::lock(&root)?;
    let directory = directory.canonicalize()?;
    if directory.parent() != Some(root.canonicalize()?.as_path()) {
        return Err(Error::Installation);
    }
    let version = Updater::configured()?.verify_saved_package(&directory, !recovery)?;
    let helper_directory = tempfile::Builder::new()
        .prefix("helper-")
        .tempdir_in(&root)?;
    let helper = helper_directory.path().join(if cfg!(windows) {
        "pipit-update-helper.exe"
    } else {
        "pipit-update-helper"
    });
    std::fs::copy(&installed, &helper)?;
    if !recovery {
        let _ = std::fs::remove_file(root.join("healthy"));
    }
    cache::write(&root, "attempt.json", version.to_string().as_bytes())?;
    let mut command = Command::new(helper);
    command
        .arg(HELPER_FLAG)
        .arg(std::process::id().to_string())
        .arg(&directory)
        .arg(&installed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if recovery {
        command.arg("recover");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    if let Err(error) = command.spawn() {
        let _ = std::fs::remove_file(root.join("attempt.json"));
        return Err(error.into());
    }
    let _ = helper_directory.keep();
    Ok(())
}

fn helper(args: Vec<OsString>) -> Result<(), Error> {
    let recovery = args.len() == 4 && args.last().is_some_and(|arg| arg == "recover");
    let args = if recovery {
        &args[..3]
    } else {
        args.as_slice()
    };
    let [parent, directory, installed] = args else {
        return Err(Error::Installation);
    };
    let parent: u32 = parent
        .to_str()
        .and_then(|value| value.parse().ok())
        .filter(|pid| *pid > 1)
        .ok_or(Error::Installation)?;
    let installed = Path::new(installed).canonicalize()?;
    let root = cache_root(&installed)?.canonicalize()?;
    let directory = Path::new(directory).canonicalize()?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let helper_directory = executable.parent().ok_or(Error::Installation)?;
    if helper_directory.parent() != Some(root.as_path())
        || !helper_directory
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.starts_with("helper-"))
        || directory.parent() != Some(root.as_path())
        || cache::pending_directory(&root)?.as_deref() != Some(directory.as_path())
    {
        return Err(Error::Installation);
    }
    let _lock = cache::lock(&root)?;
    let updater = Updater::configured_for(&installed)?;
    let version = updater.verify_saved_package(&directory, !recovery)?;
    let mut parent_exited = false;
    let mut child_running = false;
    let mut _data_lock = None;
    let result = (|| {
        wait_for_parent(parent)?;
        parent_exited = true;
        let maintenance = cache::maintenance_file()?;
        maintenance
            .try_lock()
            .map_err(|_| Error::ApplicationInUse)?;
        _data_lock = Some(maintenance);
        if recovery {
            if std::fs::read_to_string(root.join("healthy"))
                .is_ok_and(|value| value == version.to_string())
            {
                cache::clear_pending(&root)?;
                cache::write(&root, "phase", b"confirmed")?;
                let _ = Command::new(&installed).spawn();
                return Ok(());
            }
            platform_rollback(&directory, &installed)?;
            if std::fs::read_to_string(root.join("phase")).is_ok_and(|phase| phase == "starting") {
                restore_data(&directory)?;
            }
            return Err(Error::Installation);
        }
        updater.verify_pending(&directory)?;
        backup_data(&directory)?;
        cache::write(&root, "phase", b"applying")?;
        platform_install(&directory, &installed, &version)?;
        cache::write(&root, "phase", b"starting")?;
        let mut child = match Command::new(&installed).arg(UPDATED_FLAG).spawn() {
            Ok(child) => child,
            Err(error) => {
                platform_rollback(&directory, &installed)?;
                return Err(error.into());
            }
        };
        child_running = true;
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if std::fs::read_to_string(root.join("healthy"))
                .is_ok_and(|value| value == version.to_string())
            {
                cache::clear_pending(&root)?;
                cache::write(&root, "phase", b"confirmed")?;
                return Ok(());
            }
            if child.try_wait()?.is_some() {
                child_running = false;
                platform_rollback(&directory, &installed)?;
                restore_data(&directory)?;
                return Err(Error::Installation);
            }
            if Instant::now() >= deadline {
                cache::clear_pending(&root)?;
                return Err(Error::Installation);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    })();
    cache::record(
        &root,
        cache::UpdateOutcome {
            version: version.to_string(),
            success: result.is_ok(),
            message: match &result {
                Ok(()) => "Update installed successfully.".into(),
                Err(error) => format!("{error} Backup and installer logs: {}", directory.display()),
            },
        },
    )?;
    if let Err(error) = &result {
        cache::write(&root, "phase", b"failed")?;
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("update.log"))?;
        writeln!(log, "v{version}: {error}")?;
        if parent_exited && !child_running {
            let _ = Command::new(&installed).spawn();
        }
    }
    result
}

fn backup_data(directory: &Path) -> Result<(), Error> {
    let (vault, settings) = data_paths()?;
    backup_data_at(directory, &vault, &settings)
}

fn data_paths() -> Result<(PathBuf, PathBuf), Error> {
    let vault = dirs::data_local_dir()
        .ok_or(Error::Installation)?
        .join("PipitTTY")
        .join("vault.db");
    let settings = dirs::config_dir()
        .ok_or(Error::Installation)?
        .join("pipit")
        .join("settings.json");
    Ok((vault, settings))
}

fn backup_data_at(directory: &Path, vault: &Path, settings: &Path) -> Result<(), Error> {
    let backup = directory.join("data-backup");
    std::fs::create_dir_all(&backup)?;
    if vault.exists() {
        check_space(directory, std::fs::metadata(vault)?.len().saturating_mul(2))?;
        let source = rusqlite::Connection::open_with_flags(
            &vault,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|_| Error::Installation)?;
        source
            .busy_timeout(Duration::from_secs(5))
            .map_err(|_| Error::Installation)?;
        let mut destination =
            rusqlite::Connection::open(backup.join("vault.db")).map_err(|_| Error::Installation)?;
        rusqlite::backup::Backup::new(&source, &mut destination)
            .and_then(|backup| backup.run_to_completion(128, Duration::from_millis(10), None))
            .map_err(|_| Error::Installation)?;
    }
    if settings.exists() {
        std::fs::copy(settings, backup.join("settings.json"))?;
    }
    Ok(())
}

fn restore_data(directory: &Path) -> Result<(), Error> {
    let (vault, settings) = data_paths()?;
    restore_data_at(directory, &vault, &settings)
}

fn restore_data_at(directory: &Path, vault: &Path, settings: &Path) -> Result<(), Error> {
    let backup = directory.join("data-backup");
    if backup.join("vault.db").exists() {
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", vault.display()));
        }
        std::fs::copy(backup.join("vault.db"), vault)?;
    }
    if backup.join("settings.json").exists() {
        std::fs::copy(backup.join("settings.json"), settings)?;
    }
    Ok(())
}

#[cfg(windows)]
fn wait_for_parent(parent: u32) -> Result<(), Error> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, parent) };
    if handle.is_null() {
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            Ok(())
        } else {
            Err(Error::Installation)
        };
    }
    let result = unsafe { WaitForSingleObject(handle, 60_000) };
    unsafe { CloseHandle(handle) };
    if result == WAIT_OBJECT_0 {
        Ok(())
    } else {
        Err(Error::Installation)
    }
}

#[cfg(target_os = "macos")]
fn wait_for_parent(parent: u32) -> Result<(), Error> {
    let deadline = Instant::now() + Duration::from_secs(60);
    while unsafe { libc::kill(parent as i32, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    {
        if Instant::now() >= deadline {
            return Err(Error::Installation);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn wait_for_parent(_: u32) -> Result<(), Error> {
    Err(Error::UnsupportedInstallation)
}

#[cfg(windows)]
pub(crate) fn check_space(path: &Path, required: u64) -> Result<(), Error> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    if available < required {
        Err(Error::DiskSpace)
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn check_space(path: &Path, required: u64) -> Result<(), Error> {
    use std::os::unix::ffi::OsStrExt;
    let path =
        std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::Installation)?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stats = unsafe { stats.assume_init() };
    if (stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64) < required {
        Err(Error::DiskSpace)
    } else {
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn check_space(_: &Path, _: u64) -> Result<(), Error> {
    Ok(())
}

#[cfg(windows)]
fn platform_install(directory: &Path, installed: &Path, _: &semver::Version) -> Result<(), Error> {
    let target = installed.parent().ok_or(Error::Installation)?;
    let backup = directory.join("program-backup");
    std::fs::create_dir_all(&backup)?;
    for name in FILES {
        if target.join(name).exists() {
            std::fs::copy(target.join(name), backup.join(name))?;
        }
    }
    let result = (|| {
        if target.join("unins000.exe").is_file() {
            let installer = directory.join("Pipit-Term-Setup.exe");
            std::fs::copy(directory.join("package"), &installer)?;
            let mut command = Command::new(installer);
            command
                .args([
                    "/VERYSILENT",
                    "/SUPPRESSMSGBOXES",
                    "/NORESTART",
                    "/SP-",
                    "/NOCLOSEAPPLICATIONS",
                    "/NORESTARTAPPLICATIONS",
                ])
                .arg(format!("/DIR={}", installer_path(target)))
                .arg(format!(
                    "/LOG={}",
                    installer_path(&directory.join("installer.log"))
                ));
            if let Ok(scope) = std::fs::read_to_string(target.join(".pipit-install-scope")) {
                command.arg(if scope.trim() == "machine" {
                    "/ALLUSERS"
                } else {
                    "/CURRENTUSER"
                });
            }
            if command.status()?.success() {
                Ok(())
            } else {
                Err(Error::Installation)
            }
        } else {
            install_portable(directory, target)
        }
    })();
    if result.is_err() {
        platform_rollback(directory, installed)?;
    }
    result
}

#[cfg(windows)]
fn installer_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    if let Some(path) = path.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{path}")
    } else {
        path.strip_prefix("\\\\?\\").unwrap_or(&path).to_owned()
    }
}

#[cfg(any(windows, test))]
fn install_portable(directory: &Path, target: &Path) -> Result<(), Error> {
    let stage = directory.join("extracted");
    std::fs::create_dir_all(&stage)?;
    let mut archive = zip::ZipArchive::new(std::fs::File::open(directory.join("package"))?)
        .map_err(|_| Error::Installation)?;
    let mut seen = std::collections::HashSet::new();
    let mut size = 0u64;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|_| Error::Installation)?;
        let name = entry.name().to_owned();
        if !FILES.contains(&name.as_str())
            || !seen.insert(name.clone())
            || entry.is_symlink()
            || entry.is_dir()
        {
            return Err(Error::Installation);
        }
        size = size.saturating_add(entry.size());
        if size > crate::MAX_PACKAGE.saturating_mul(2) {
            return Err(Error::Installation);
        }
        check_space(target, size.saturating_mul(2))?;
        let mut output = std::fs::File::create(stage.join(name))?;
        std::io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
    }
    if !seen.contains("pipit-term.exe") || !seen.contains("pipit-mcp.exe") {
        return Err(Error::Installation);
    }
    for name in seen {
        let temporary = target.join(format!(".{name}.update"));
        std::fs::copy(stage.join(&name), &temporary)?;
        std::fs::rename(temporary, target.join(name))?;
    }
    Ok(())
}

#[cfg(windows)]
fn platform_rollback(directory: &Path, installed: &Path) -> Result<(), Error> {
    let target = installed.parent().ok_or(Error::Installation)?;
    for name in FILES {
        let backup = directory.join("program-backup").join(name);
        if backup.exists() {
            std::fs::copy(backup, target.join(name))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn application(executable: &Path) -> Result<PathBuf, Error> {
    let bundle = executable
        .ancestors()
        .nth(3)
        .filter(|path| path.extension() == Some(OsStr::new("app")))
        .ok_or(Error::UnsupportedInstallation)?;
    if valid_app(bundle, None) {
        Ok(bundle.to_owned())
    } else {
        Err(Error::UnsupportedInstallation)
    }
}

#[cfg(target_os = "macos")]
fn valid_app(bundle: &Path, version: Option<&semver::Version>) -> bool {
    let Ok(info) = plist::Value::from_file(bundle.join("Contents/Info.plist")) else {
        return false;
    };
    let Some(info) = info.as_dictionary() else {
        return false;
    };
    info.get("CFBundleIdentifier")
        .and_then(plist::Value::as_string)
        == Some("com.pipit.tty")
        && info
            .get("CFBundleExecutable")
            .and_then(plist::Value::as_string)
            == Some("pipit-term")
        && version.is_none_or(|version| {
            info.get("CFBundleShortVersionString")
                .and_then(plist::Value::as_string)
                .and_then(|value| semver::Version::parse(value).ok())
                .as_ref()
                == Some(version)
        })
}

#[cfg(target_os = "macos")]
fn platform_install(
    directory: &Path,
    installed: &Path,
    version: &semver::Version,
) -> Result<(), Error> {
    let installed = application(installed)?;
    let mount = directory.join("volume");
    std::fs::create_dir_all(&mount)?;
    let dmg = directory.join("update.dmg");
    std::fs::copy(directory.join("package"), &dmg)?;
    if !Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-readonly",
            "-nobrowse",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(dmg)
        .status()?
        .success()
    {
        return Err(Error::Installation);
    }
    let parent = installed.parent().ok_or(Error::Installation)?;
    let prepare = (|| {
        check_space(
            parent,
            std::fs::metadata(directory.join("package"))?
                .len()
                .saturating_mul(4),
        )?;
        let staging = tempfile::Builder::new()
            .prefix(".pipit-replace-")
            .tempdir_in(parent)?;
        let candidate = staging.path().join("Pipit Term.app");
        if !Command::new("/usr/bin/ditto")
            .arg(mount.join("Pipit Term.app"))
            .arg(&candidate)
            .status()?
            .success()
        {
            return Err(Error::Installation);
        }
        if !valid_app(&candidate, Some(version))
            || !Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&candidate)
                .status()?
                .success()
        {
            return Err(Error::Installation);
        }
        Ok(staging)
    })();
    if !Command::new("/usr/bin/hdiutil")
        .arg("detach")
        .arg(&mount)
        .status()
        .is_ok_and(|status| status.success())
    {
        let _ = Command::new("/usr/bin/hdiutil")
            .args(["detach", "-force"])
            .arg(&mount)
            .status();
    }
    let staging = prepare?;
    let candidate = staging.path().join("Pipit Term.app");
    cache::write(
        directory,
        "bundle-backup",
        candidate.as_os_str().as_encoded_bytes(),
    )?;
    exchange_bundles(&candidate, &installed)?;
    let _ = staging.keep();
    Ok(())
}

#[cfg(target_os = "macos")]
fn platform_rollback(directory: &Path, installed: &Path) -> Result<(), Error> {
    let candidate = std::fs::read_to_string(directory.join("bundle-backup"))?;
    let version = Updater::configured_for(installed)?.verify_saved_package(directory, false)?;
    let installed = application(installed)?;
    if !valid_app(&installed, Some(&version)) {
        return Ok(());
    }
    let candidate = Path::new(&candidate).canonicalize()?;
    if candidate.parent().and_then(Path::parent) != installed.parent() {
        return Err(Error::Installation);
    }
    exchange_bundles(&candidate, &installed)
}

#[cfg(target_os = "macos")]
fn exchange_bundles(first: &Path, second: &Path) -> Result<(), Error> {
    use std::os::unix::ffi::OsStrExt;
    let first =
        std::ffi::CString::new(first.as_os_str().as_bytes()).map_err(|_| Error::Installation)?;
    let second =
        std::ffi::CString::new(second.as_os_str().as_bytes()).map_err(|_| Error::Installation)?;
    if unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            first.as_ptr(),
            libc::AT_FDCWD,
            second.as_ptr(),
            libc::RENAME_SWAP,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().into())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_install(_: &Path, _: &Path, _: &semver::Version) -> Result<(), Error> {
    Err(Error::UnsupportedInstallation)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_rollback(_: &Path, _: &Path) -> Result<(), Error> {
    Err(Error::UnsupportedInstallation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_backup_captures_wal_and_restores_failed_startup_changes() {
        let directory = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let vault = data.path().join("vault.db");
        let settings = data.path().join("settings.json");
        let connection = rusqlite::Connection::open(&vault).unwrap();
        connection.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE fixture (value TEXT); INSERT INTO fixture VALUES ('original');").unwrap();
        std::fs::write(&settings, b"original settings").unwrap();
        backup_data_at(directory.path(), &vault, &settings).unwrap();
        connection
            .execute("UPDATE fixture SET value = 'migrated'", [])
            .unwrap();
        std::fs::write(&settings, b"new settings").unwrap();
        drop(connection);
        restore_data_at(directory.path(), &vault, &settings).unwrap();
        let restored = rusqlite::Connection::open(vault).unwrap();
        assert_eq!(
            restored
                .query_row("SELECT value FROM fixture", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "original"
        );
        assert_eq!(std::fs::read(settings).unwrap(), b"original settings");
    }

    #[test]
    fn portable_rejects_unexpected_files_before_replacing_executables() {
        for name in [
            "../outside.exe",
            "plugins/tool.exe",
            "pipit-term.exe",
            "README.txt",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let target = tempfile::tempdir().unwrap();
            std::fs::write(target.path().join("pipit-term.exe"), b"old").unwrap();
            let mut archive = zip::ZipWriter::new(
                std::fs::File::create(directory.path().join("package")).unwrap(),
            );
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"new").unwrap();
            archive.finish().unwrap();
            assert!(install_portable(directory.path(), target.path()).is_err());
            assert_eq!(
                std::fs::read(target.path().join("pipit-term.exe")).unwrap(),
                b"old"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn portable_update_and_rollback_preserve_unrelated_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = tempfile::Builder::new()
            .prefix("pipit update with spaces ")
            .tempdir()
            .unwrap();
        for name in ["pipit-term.exe", "pipit-mcp.exe", "unrelated.txt"] {
            std::fs::write(target.path().join(name), b"old").unwrap();
        }
        let mut archive =
            zip::ZipWriter::new(std::fs::File::create(directory.path().join("package")).unwrap());
        for name in ["pipit-term.exe", "pipit-mcp.exe"] {
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"new").unwrap();
        }
        archive.finish().unwrap();
        let installed = target.path().join("pipit-term.exe");
        platform_install(directory.path(), &installed, &semver::Version::new(1, 2, 3)).unwrap();
        assert_eq!(std::fs::read(&installed).unwrap(), b"new");
        assert_eq!(
            std::fs::read(target.path().join("unrelated.txt")).unwrap(),
            b"old"
        );
        platform_rollback(directory.path(), &installed).unwrap();
        assert_eq!(std::fs::read(installed).unwrap(), b"old");
        assert_eq!(
            std::fs::read(target.path().join("pipit-mcp.exe")).unwrap(),
            b"old"
        );
    }
}
