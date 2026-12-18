//! Same-user macOS Unix-domain-socket identity and instance coordination.

use std::ffi::{CString, OsString, c_char, c_void};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use tokio::net::{UnixListener, UnixStream};

use crate::{APP_EXECUTABLE_NAME, HandoffError};

const APP_BUNDLE_ID: &str = "com.pipit.tty";
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const CF_URL_POSIX_PATH_STYLE: i32 = 0;

type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type CFURLRef = *const c_void;
type CFIndex = isize;
type Boolean = u8;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        value: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetLength(value: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        value: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> Boolean;
    fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, index: CFIndex) -> *const c_void;
    fn CFURLCopyFileSystemPath(url: CFURLRef, style: i32) -> CFStringRef;
    fn CFRelease(value: *const c_void);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSCopyApplicationURLsForBundleIdentifier(
        bundle_identifier: CFStringRef,
        error: *mut *const c_void,
    ) -> CFArrayRef;
}

#[derive(Clone, PartialEq, Eq)]
pub struct LoginIdentity {
    uid: u32,
}

impl LoginIdentity {
    pub fn current() -> Result<Self, HandoffError> {
        let uid = unsafe { libc::geteuid() };
        if uid == u32::MAX {
            return Err(HandoffError::Identity);
        }
        Ok(Self { uid })
    }
}

#[derive(Clone)]
pub struct Endpoint {
    pub socket_path: PathBuf,
    pub main_path: PathBuf,
    identity: LoginIdentity,
    instance_lock_path: PathBuf,
    launch_lock_path: PathBuf,
}

impl Endpoint {
    pub fn new(main_path: &Path) -> Result<Self, HandoffError> {
        crate::ensure_plain_path(main_path)?;
        let main_path = fs::canonicalize(main_path).map_err(|_| HandoffError::Unavailable)?;
        let identity = LoginIdentity::current()?;
        let runtime_directory = private_runtime_directory(identity.uid)?;
        let mut hash = Sha256::new();
        hash.update(identity.uid.to_le_bytes());
        hash.update(main_path.as_os_str().as_bytes());
        let key = hex::encode(&hash.finalize()[..16]);
        Ok(Self {
            socket_path: runtime_directory.join(format!("p-{key}.sock")),
            main_path,
            identity,
            instance_lock_path: runtime_directory.join(format!("i-{key}.lock")),
            launch_lock_path: runtime_directory.join(format!("l-{key}.lock")),
        })
    }

    pub fn create_server(&self, _first: bool) -> Result<UnixListener, HandoffError> {
        crate::ensure_plain_path(&self.socket_path)?;
        match fs::symlink_metadata(&self.socket_path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink()
                    || !metadata.file_type().is_socket()
                    || metadata.uid() != self.identity.uid
                {
                    return Err(HandoffError::Identity);
                }
                fs::remove_file(&self.socket_path).map_err(|_| HandoffError::Unavailable)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(HandoffError::Unavailable),
        }
        let listener =
            UnixListener::bind(&self.socket_path).map_err(|_| HandoffError::Unavailable)?;
        fs::set_permissions(
            &self.socket_path,
            fs::Permissions::from_mode(0o600),
        )
        .map_err(|_| HandoffError::Unavailable)?;
        Ok(listener)
    }

    pub async fn open_client(&self) -> Result<UnixStream, HandoffError> {
        UnixStream::connect(&self.socket_path)
            .await
            .map_err(|_| HandoffError::Unavailable)
    }

    pub fn acquire_instance(&self) -> Result<Option<InstanceLock>, HandoffError> {
        try_acquire_lock(&self.instance_lock_path, self.identity.uid)
    }

    pub fn acquire_launch(&self, timeout: Duration) -> Result<InstanceLock, HandoffError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(lock) = try_acquire_lock(&self.launch_lock_path, self.identity.uid)? {
                return Ok(lock);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(HandoffError::Timeout);
            }
            std::thread::sleep(
                Duration::from_millis(10).min(deadline.saturating_duration_since(now)),
            );
        }
    }

    pub fn verify_server(&self, stream: &UnixStream) -> Result<PeerProcess, HandoffError> {
        let peer = self.peer_process(stream)?;
        if !same_path(&peer.path, &self.main_path) {
            return Err(HandoffError::Identity);
        }
        Ok(peer)
    }

    pub fn verify_client(&self, stream: &UnixStream) -> Result<PeerProcess, HandoffError> {
        self.peer_process(stream)
    }

    fn peer_process(&self, stream: &UnixStream) -> Result<PeerProcess, HandoffError> {
        let credentials = stream.peer_cred().map_err(|_| HandoffError::Identity)?;
        if credentials.uid() != self.identity.uid {
            return Err(HandoffError::Identity);
        }
        let pid = credentials.pid().ok_or(HandoffError::Identity)?;
        Ok(PeerProcess {
            path: process_path(pid)?,
        })
    }
}

pub fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[derive(Debug)]
pub struct PeerProcess {
    pub path: PathBuf,
}

/// Ownership is process-scoped on Unix; closing the descriptor releases it.
pub struct InstanceLock {
    _file: File,
}

pub fn discover_main_executable() -> Result<PathBuf, HandoffError> {
    let mut candidates = launch_services_app_paths()
        .into_iter()
        .map(|app| app.join("Contents").join("MacOS").join(APP_EXECUTABLE_NAME))
        .collect::<Vec<_>>();
    candidates.push(
        PathBuf::from("/Applications/Pipit Term.app/Contents/MacOS")
            .join(APP_EXECUTABLE_NAME),
    );
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            PathBuf::from(home)
                .join("Applications/Pipit Term.app/Contents/MacOS")
                .join(APP_EXECUTABLE_NAME),
        );
    }
    for candidate in candidates {
        if candidate.is_file() {
            crate::ensure_plain_path(&candidate)?;
            if let Ok(canonical) = fs::canonicalize(candidate) {
                return Ok(canonical);
            }
        }
    }
    Err(HandoffError::Unavailable)
}

fn private_runtime_directory(uid: u32) -> Result<PathBuf, HandoffError> {
    let base = fs::canonicalize("/tmp").map_err(|_| HandoffError::Unavailable)?;
    let directory = base.join(format!("pipit-term-{uid}"));
    match fs::symlink_metadata(&directory) {
        Ok(metadata) => {
            validate_runtime_directory(&metadata, uid)?;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                .map_err(|_| HandoffError::Unavailable)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(HandoffError::Unavailable),
            }
            let metadata =
                fs::symlink_metadata(&directory).map_err(|_| HandoffError::Unavailable)?;
            validate_runtime_directory(&metadata, uid)?;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                .map_err(|_| HandoffError::Unavailable)?;
        }
        Err(_) => return Err(HandoffError::Unavailable),
    }
    Ok(directory)
}

fn validate_runtime_directory(metadata: &fs::Metadata, uid: u32) -> Result<(), HandoffError> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() || metadata.uid() != uid {
        return Err(HandoffError::Identity);
    }
    Ok(())
}

fn try_acquire_lock(path: &Path, uid: u32) -> Result<Option<InstanceLock>, HandoffError> {
    crate::ensure_plain_path(path)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let file = options.open(path).map_err(|_| HandoffError::Unavailable)?;
    let metadata = file.metadata().map_err(|_| HandoffError::Unavailable)?;
    if !metadata.is_file() || metadata.uid() != uid {
        return Err(HandoffError::Identity);
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| HandoffError::Unavailable)?;
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(Some(InstanceLock { _file: file }));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(HandoffError::Unavailable)
    }
}

fn process_path(pid: libc::pid_t) -> Result<PathBuf, HandoffError> {
    if pid <= 0 {
        return Err(HandoffError::Identity);
    }
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = unsafe {
        libc::proc_pidpath(
            pid,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
        )
    };
    if length <= 0 {
        return Err(HandoffError::Identity);
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(length as usize)
        .min(length as usize);
    if end == 0 {
        return Err(HandoffError::Identity);
    }
    let path = PathBuf::from(OsString::from_vec(buffer[..end].to_vec()));
    fs::canonicalize(path).map_err(|_| HandoffError::Identity)
}

fn launch_services_app_paths() -> Vec<PathBuf> {
    let bundle = cf_string(APP_BUNDLE_ID);
    if bundle.is_null() {
        return Vec::new();
    }
    let mut error = ptr::null();
    let urls = unsafe { LSCopyApplicationURLsForBundleIdentifier(bundle, &mut error) };
    unsafe {
        CFRelease(bundle);
        if !error.is_null() {
            CFRelease(error);
        }
    }
    if urls.is_null() {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(urls) };
    let mut paths = Vec::new();
    for index in 0..count.max(0).min(16) {
        let url = unsafe { CFArrayGetValueAtIndex(urls, index) } as CFURLRef;
        if url.is_null() {
            continue;
        }
        let path_string = unsafe { CFURLCopyFileSystemPath(url, CF_URL_POSIX_PATH_STYLE) };
        if path_string.is_null() {
            continue;
        }
        if let Some(path) = cf_string_to_string(path_string) {
            paths.push(PathBuf::from(path));
        }
        unsafe {
            CFRelease(path_string);
        }
    }
    unsafe {
        CFRelease(urls);
    }
    paths
}

fn cf_string(value: &str) -> CFStringRef {
    let Ok(value) = CString::new(value) else {
        return ptr::null();
    };
    unsafe {
        CFStringCreateWithCString(
            ptr::null(),
            value.as_ptr(),
            CF_STRING_ENCODING_UTF8,
        )
    }
}

fn cf_string_to_string(value: CFStringRef) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let length = unsafe { CFStringGetLength(value) };
    let maximum =
        unsafe { CFStringGetMaximumSizeForEncoding(length, CF_STRING_ENCODING_UTF8) };
    if maximum < 0 || maximum > 64 * 1024 {
        return None;
    }
    let mut buffer = vec![0u8; maximum as usize + 1];
    if unsafe {
        CFStringGetCString(
            value,
            buffer.as_mut_ptr().cast::<c_char>(),
            buffer.len() as CFIndex,
            CF_STRING_ENCODING_UTF8,
        )
    } == 0
    {
        return None;
    }
    let length = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..length].to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn endpoint_verifies_real_server_path_and_separates_installations() {
        let app = std::env::current_exe().unwrap();
        let endpoint = Endpoint::new(&app).unwrap();
        let _listener = endpoint.create_server(true).unwrap();
        let _client = endpoint.open_client().await.unwrap();
        assert!(endpoint.verify_server(&_client).is_ok());

        let directory = tempfile::tempdir().unwrap();
        let other = fs::canonicalize(directory.path()).unwrap().join("other");
        fs::write(&other, b"fixture").unwrap();
        let forged = Endpoint::new(&other).unwrap();
        assert_eq!(
            forged.verify_server(&_client).unwrap_err(),
            HandoffError::Identity
        );
        assert_ne!(endpoint.socket_path, forged.socket_path);
        let same = Endpoint::new(&app).unwrap();
        assert_eq!(endpoint.socket_path, same.socket_path);
    }

    #[test]
    fn cold_launch_lock_serializes_callers_and_releases_for_the_next_launch() {
        let directory = tempfile::tempdir().unwrap();
        let app = fs::canonicalize(directory.path())
            .unwrap()
            .join("pipit-term");
        fs::write(&app, b"fixture").unwrap();
        let endpoint = Endpoint::new(&app).unwrap();
        let first = endpoint.acquire_launch(Duration::ZERO).unwrap();
        let contender = endpoint.clone();
        let blocked = std::thread::spawn(move || {
            matches!(
                contender.acquire_launch(Duration::from_millis(20)),
                Err(HandoffError::Timeout)
            )
        })
        .join()
        .unwrap();
        assert!(blocked);
        drop(first);
        let next = std::thread::spawn(move || {
            endpoint.acquire_launch(Duration::from_millis(20)).is_ok()
        })
        .join()
        .unwrap();
        assert!(next);
    }

    #[test]
    fn runtime_directory_is_private_to_the_current_user() {
        let identity = LoginIdentity::current().unwrap();
        let directory = private_runtime_directory(identity.uid).unwrap();
        let metadata = fs::symlink_metadata(&directory).unwrap();
        validate_runtime_directory(&metadata, identity.uid).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn installed_app_discovery_finds_the_standard_bundle_when_present() {
        let standard =
            PathBuf::from("/Applications/Pipit Term.app/Contents/MacOS/pipit-term");
        if standard.is_file() {
            assert_eq!(
                discover_main_executable().unwrap(),
                fs::canonicalize(standard).unwrap()
            );
        }
    }
}
