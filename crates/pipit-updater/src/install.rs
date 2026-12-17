use std::ffi::OsString;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(any(windows, target_os = "macos"))]
use std::process::{Command, Stdio};

use crate::Error;

const HELPER_FLAG: &str = "--pipit-install-update";

/// Handle the updater's private subprocess before the desktop UI starts.
pub fn apply_update_helper() -> Option<Result<(), Error>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(HELPER_FLAG)) {
        return None;
    }
    Some(helper(args.collect()))
}

pub(super) fn start(directory: tempfile::TempDir) -> Result<(), Error> {
    launch(directory)
}

#[cfg(target_os = "macos")]
fn launch(directory: tempfile::TempDir) -> Result<(), Error> {
    let installed = current_application(&std::env::current_exe()?)?;
    let helper = directory.path().join("pipit-update-helper");
    std::fs::copy(std::env::current_exe()?, &helper)?;
    let path = directory.path().to_path_buf();
    Command::new(helper)
        .arg(HELPER_FLAG)
        .arg(std::process::id().to_string())
        .arg(&path)
        .arg(installed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _ = directory.keep();
    Ok(())
}

#[cfg(target_os = "macos")]
fn helper(args: Vec<OsString>) -> Result<(), Error> {
    let [parent, path, installed] = args.as_slice() else {
        return Err(Error::Installation);
    };
    let parent: i32 = parent
        .to_str()
        .and_then(|s| s.parse().ok())
        .filter(|pid| *pid > 1)
        .ok_or(Error::Installation)?;
    let path = Path::new(path).canonicalize()?;
    let exe = std::env::current_exe()?.canonicalize()?;
    if exe.parent() != Some(path.as_path())
        || exe.file_name().and_then(|s| s.to_str()) != Some("pipit-update-helper")
        || !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("pipit-update-"))
    {
        return Err(Error::Installation);
    }
    if path.parent() != Some(std::env::temp_dir().canonicalize()?.as_path()) {
        return Err(Error::Installation);
    }
    let temporary = InstallDirectory(path);
    let installed = Path::new(installed).canonicalize()?;
    if installed.extension().and_then(|s| s.to_str()) != Some("app") || !valid_app(&installed, None)
    {
        return Err(Error::UnsupportedInstallation);
    }
    let result = crate::Updater::configured()
        .and_then(|updater| updater.verify_pending(&temporary.0))
        .and_then(|version| install_dmg(&temporary.0, &installed, &version, parent));
    if result.is_err() && !process_exists(parent) {
        let _ = Command::new("/usr/bin/open").arg(&installed).status();
    }
    result
}

#[cfg(target_os = "macos")]
struct InstallDirectory(std::path::PathBuf);

#[cfg(target_os = "macos")]
impl Drop for InstallDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "macos")]
fn current_application(exe: &Path) -> Result<std::path::PathBuf, Error> {
    let installed = exe
        .canonicalize()?
        .ancestors()
        .nth(3)
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("app"))
        .ok_or(Error::UnsupportedInstallation)?
        .to_path_buf();
    if valid_app(&installed, None) {
        Ok(installed)
    } else {
        Err(Error::UnsupportedInstallation)
    }
}

#[cfg(target_os = "macos")]
fn process_exists(pid: i32) -> bool {
    // Signal 0 only checks that the parent process is still alive.
    if unsafe { libc::kill(pid, 0) == 0 } {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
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
fn install_dmg(
    path: &Path,
    installed: &Path,
    version: &semver::Version,
    parent: i32,
) -> Result<(), Error> {
    let mount = path.join("volume");
    std::fs::create_dir(&mount)?;
    let dmg = path.join("update.dmg");
    std::fs::rename(path.join("package"), &dmg)?;
    let status = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-readonly", "-nobrowse", "-noautoopen", "-mountpoint"])
        .arg(&mount)
        .arg(dmg)
        .status()?;
    if !status.success() {
        return Err(Error::Installation);
    }
    struct MountedVolume<'a>(&'a Path);
    impl Drop for MountedVolume<'_> {
        fn drop(&mut self) {
            let detached = Command::new("/usr/bin/hdiutil")
                .arg("detach")
                .arg(self.0)
                .status()
                .is_ok_and(|status| status.success());
            if !detached {
                let _ = Command::new("/usr/bin/hdiutil")
                    .args(["detach", "-force"])
                    .arg(self.0)
                    .status();
            }
        }
    }
    let mounted = MountedVolume(&mount);

    let candidate = mount.join("Pipit Term.app");
    let staging = tempfile::Builder::new()
        .prefix(".pipit-replace-")
        .tempdir_in(installed.parent().ok_or(Error::UnsupportedInstallation)?);
    let prepare = staging.and_then(|staging| {
        let status = Command::new("/usr/bin/ditto")
            .arg(&candidate)
            .arg(staging.path().join("Pipit Term.app"))
            .status()?;
        if status.success() {
            Ok(staging)
        } else {
            Err(std::io::Error::other(
                "could not stage the application bundle",
            ))
        }
    });
    drop(mounted);
    let staging = prepare?;
    let candidate = staging.path().join("Pipit Term.app");
    if !valid_app(&candidate, Some(version))
        || !Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&candidate)
            .status()?
            .success()
    {
        return Err(Error::Installation);
    }

    for _ in 0..120 {
        if !process_exists(parent) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if process_exists(parent) {
        return Err(Error::Installation);
    }

    // Both directories live on the installation volume. The old app remains
    // at the original path if the kernel cannot exchange them.
    exchange_bundles(&candidate, installed)?;
    let start = Command::new("/usr/bin/open").arg(installed).status();
    if !start.is_ok_and(|status| status.success()) {
        exchange_bundles(&candidate, installed)?;
        return Err(Error::Installation);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn exchange_bundles(a: &Path, b: &Path) -> Result<(), Error> {
    use std::os::unix::ffi::OsStrExt;
    let a = std::ffi::CString::new(a.as_os_str().as_bytes()).map_err(|_| Error::Installation)?;
    let b = std::ffi::CString::new(b.as_os_str().as_bytes()).map_err(|_| Error::Installation)?;
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().into())
    }
}

#[cfg(windows)]
fn launch(directory: tempfile::TempDir) -> Result<(), Error> {
    // The signed Windows artifact is the Inno Setup installer with the same
    // AppId as the currently installed application. It owns replacement.
    let installer = directory.path().join("Pipit-Term-Setup.exe");
    std::fs::rename(directory.path().join("package"), &installer)?;
    Command::new(installer)
        .arg("/NORESTART")
        .stdin(Stdio::null())
        .spawn()?;
    let _ = directory.keep();
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn helper(_args: Vec<OsString>) -> Result<(), Error> {
    Err(Error::UnsupportedInstallation)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn launch(_directory: tempfile::TempDir) -> Result<(), Error> {
    Err(Error::UnsupportedInstallation)
}
