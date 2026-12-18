//! Same-user, same-login-session Windows named-pipe identity and instance coordination.

use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;

use sha2::{Digest as _, Sha256};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use uuid::Uuid;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree, WAIT_ABANDONED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenSessionId, TokenUser,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, ReleaseMutex,
    WaitForSingleObject,
};

use crate::HandoffError;

#[derive(Clone, PartialEq, Eq)]
pub struct LoginIdentity {
    sid: String,
    session_id: u32,
}

impl LoginIdentity {
    pub fn current() -> Result<Self, HandoffError> {
        // GetCurrentProcess returns a pseudo-handle that must not be closed.
        let process = unsafe { GetCurrentProcess() };
        identity_of(process)
    }
}

#[derive(Clone)]
pub struct Endpoint {
    pub pipe_name: String,
    pub main_path: PathBuf,
    identity: LoginIdentity,
    instance_mutex: String,
    launch_mutex: String,
}

impl Endpoint {
    pub fn new(main_path: &Path, installation_id: Uuid) -> Result<Self, HandoffError> {
        if installation_id.is_nil() {
            return Err(HandoffError::Binding);
        }
        crate::binding::ensure_plain_path(main_path)?;
        let main_path = fs::canonicalize(main_path).map_err(|_| HandoffError::Binding)?;
        let identity = LoginIdentity::current()?;
        let mut hash = Sha256::new();
        hash.update(identity.sid.as_bytes());
        hash.update(identity.session_id.to_le_bytes());
        hash.update(installation_id.as_bytes());
        for unit in main_path.as_os_str().encode_wide() {
            hash.update(unit.to_le_bytes());
        }
        let key = hex::encode(hash.finalize());
        Ok(Self {
            pipe_name: format!("\\\\.\\pipe\\PipitTerm-tools-{key}"),
            main_path,
            identity,
            instance_mutex: format!("Local\\PipitTerm-workbench-{key}"),
            launch_mutex: format!("Local\\PipitTerm-launch-{key}"),
        })
    }

    /// The first pipe is created while the instance mutex is held; failure is closed.
    pub fn create_server(&self, first: bool) -> Result<NamedPipeServer, HandoffError> {
        let security = LocalSecurity::new(&self.identity)?;
        let mut attributes = security.attributes();
        // The descriptor and SECURITY_ATTRIBUTES remain live until CreateNamedPipe returns.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                // Leave room for the next listener and rejected excess clients.
                .max_instances(64)
                .in_buffer_size(16 * 1024)
                .out_buffer_size(16 * 1024)
                .create_with_security_attributes_raw(
                    &self.pipe_name,
                    (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
                )
        }
        .map_err(|_| HandoffError::Identity)
    }

    pub fn open_client(&self) -> Result<NamedPipeClient, HandoffError> {
        // Tokio sets SECURITY_IDENTIFICATION | SECURITY_SQOS_PRESENT by default,
        // preventing a hostile pipe server from impersonating the caller.
        ClientOptions::new()
            .open(&self.pipe_name)
            .map_err(|_| HandoffError::Unavailable)
    }

    pub fn acquire_instance(&self) -> Result<Option<InstanceMutex>, HandoffError> {
        acquire_mutex(&self.instance_mutex, &self.identity, Duration::ZERO)
    }

    pub fn acquire_launch(&self, timeout: Duration) -> Result<InstanceMutex, HandoffError> {
        acquire_mutex(&self.launch_mutex, &self.identity, timeout)?.ok_or(HandoffError::Timeout)
    }

    pub fn verify_server(&self, pipe: &NamedPipeClient) -> Result<PeerProcess, HandoffError> {
        let mut process_id = 0;
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut process_id) } == 0 {
            return Err(HandoffError::Identity);
        }
        let peer = open_peer(process_id, &self.identity)?;
        if !same_path(&peer.path, &self.main_path) {
            return Err(HandoffError::Identity);
        }
        Ok(peer)
    }

    pub fn verify_client(&self, pipe: &NamedPipeServer) -> Result<PeerProcess, HandoffError> {
        let mut process_id = 0;
        if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut process_id) } == 0 {
            return Err(HandoffError::Identity);
        }
        open_peer(process_id, &self.identity)
    }
}

pub fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Protect a newly created plugin/staging directory and inherited child files.
/// This only changes the supplied directory after proving it contains no reparse points.
pub fn apply_private_directory_acl(path: &Path) -> Result<(), HandoffError> {
    crate::binding::ensure_plain_path(path)?;
    if !path.is_dir() {
        return Err(HandoffError::Binding);
    }
    let identity = LoginIdentity::current()?;
    let sddl = wide(&format!("D:P(A;OICI;FA;;;{})", identity.sid));
    let mut descriptor = ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(HandoffError::Identity);
    }
    let security = LocalSecurity { descriptor };
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = ptr::null_mut();
    if unsafe {
        GetSecurityDescriptorDacl(security.descriptor, &mut present, &mut dacl, &mut defaulted)
    } == 0
        || present == 0
        || dacl.is_null()
    {
        return Err(HandoffError::Identity);
    }
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe {
        SetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null_mut(),
        )
    } != 0
    {
        return Err(HandoffError::Identity);
    }
    Ok(())
}

pub struct PeerProcess {
    _process: OwnedHandle,
    pub path: PathBuf,
}

/// Mutex ownership belongs to its creating Windows thread; keep this on that thread.
pub struct InstanceMutex {
    handle: OwnedHandle,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for InstanceMutex {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.handle.0);
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

// Process/token handles can be inspected and closed from any Windows thread.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

struct LocalSecurity {
    descriptor: *mut c_void,
}

impl LocalSecurity {
    fn new(identity: &LoginIdentity) -> Result<Self, HandoffError> {
        let sddl = wide(&format!("D:P(A;;GA;;;{})", identity.sid));
        let mut descriptor = ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(HandoffError::Identity);
        }
        Ok(Self { descriptor })
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        }
    }
}

impl Drop for LocalSecurity {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.descriptor);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn acquire_mutex(
    name: &str,
    identity: &LoginIdentity,
    timeout: Duration,
) -> Result<Option<InstanceMutex>, HandoffError> {
    let security = LocalSecurity::new(identity)?;
    let attributes = security.attributes();
    let name = wide(name);
    let handle = unsafe { CreateMutexW(&attributes, 1, name.as_ptr()) };
    if handle.is_null() {
        return Err(HandoffError::Identity);
    }
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let handle = OwnedHandle(handle);
    if already_exists {
        let wait = unsafe {
            WaitForSingleObject(
                handle.0,
                timeout.as_millis().min(u32::MAX as u128 - 1) as u32,
            )
        };
        match wait {
            WAIT_OBJECT_0 | WAIT_ABANDONED => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(HandoffError::Identity),
        }
    }
    Ok(Some(InstanceMutex {
        handle,
        _thread_bound: std::marker::PhantomData,
    }))
}

fn identity_of(process: HANDLE) -> Result<LoginIdentity, HandoffError> {
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(HandoffError::Identity);
    }
    let token = OwnedHandle(token);
    let mut required = 0;
    unsafe {
        GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut required);
    }
    if required == 0 || required > 16 * 1024 {
        return Err(HandoffError::Identity);
    }
    // Word-sized backing guarantees TOKEN_USER alignment, unlike Vec<u8>.
    let mut buffer = vec![0usize; (required as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return Err(HandoffError::Identity);
    }
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut sid_text = ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_text) } == 0 {
        return Err(HandoffError::Identity);
    }
    let mut length = 0;
    while length < 256 && unsafe { *sid_text.add(length) } != 0 {
        length += 1;
    }
    let sid = if length < 256 {
        String::from_utf16(unsafe { std::slice::from_raw_parts(sid_text, length) }).ok()
    } else {
        None
    };
    unsafe {
        LocalFree(sid_text.cast());
    }
    let sid = sid.ok_or(HandoffError::Identity)?;
    let mut session_id = 0u32;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenSessionId,
            (&mut session_id as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
            &mut required,
        )
    } == 0
    {
        return Err(HandoffError::Identity);
    }
    Ok(LoginIdentity { sid, session_id })
}

fn open_peer(process_id: u32, expected: &LoginIdentity) -> Result<PeerProcess, HandoffError> {
    if process_id == 0 {
        return Err(HandoffError::Identity);
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return Err(HandoffError::Identity);
    }
    let process = OwnedHandle(process);
    if identity_of(process.0)? != *expected {
        return Err(HandoffError::Identity);
    }
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut length) } == 0
        || length == 0
    {
        return Err(HandoffError::Identity);
    }
    buffer.truncate(length as usize);
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer));
    let path = fs::canonicalize(path).map_err(|_| HandoffError::Identity)?;
    Ok(PeerProcess {
        _process: process,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn protected_pipe_checks_real_process_identity_and_wrong_path() {
        let app = std::env::current_exe().unwrap();
        let endpoint = Endpoint::new(&app, Uuid::new_v4()).unwrap();
        let server = endpoint.create_server(true).unwrap();
        let accepting = tokio::spawn(async move {
            server.connect().await.unwrap();
            server
        });
        let client = loop {
            match ClientOptions::new().open(&endpoint.pipe_name) {
                Ok(client) => break client,
                Err(error) if error.raw_os_error() == Some(231) => tokio::task::yield_now().await,
                Err(error) => panic!("pipe open failed: {error}"),
            }
        };
        let server = accepting.await.unwrap();
        assert!(endpoint.verify_server(&client).is_ok());
        assert!(endpoint.verify_client(&server).is_ok());
        let mut forged = endpoint.clone();
        forged.main_path = std::env::temp_dir().join("not-the-workbench.exe");
        assert!(matches!(
            forged.verify_server(&client),
            Err(HandoffError::Identity)
        ));
    }

    #[test]
    fn endpoint_separates_installations_and_login_identity() {
        let app = std::env::current_exe().unwrap();
        let first = Endpoint::new(&app, Uuid::new_v4()).unwrap();
        let second = Endpoint::new(&app, Uuid::new_v4()).unwrap();
        assert_ne!(first.pipe_name, second.pipe_name);
        let identity = LoginIdentity::current().unwrap();
        let mut other = identity.clone();
        other.session_id = other.session_id.wrapping_add(1);
        assert!(
            open_peer(
                unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() },
                &other
            )
            .is_err()
        );
        other = identity;
        other.sid = "S-1-5-18".into();
        assert!(
            open_peer(
                unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() },
                &other
            )
            .is_err()
        );
    }

    #[test]
    fn plugin_staging_dacl_contains_only_the_current_user_and_inherits_to_children() {
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
        };
        let directory = tempfile::tempdir().unwrap();
        apply_private_directory_acl(directory.path()).unwrap();
        let path: Vec<u16> = directory
            .path()
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut descriptor = ptr::null_mut();
        assert_eq!(
            unsafe {
                GetNamedSecurityInfoW(
                    path.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut descriptor,
                )
            },
            0
        );
        let security = LocalSecurity { descriptor };
        let mut encoded = ptr::null_mut();
        assert_ne!(
            unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    security.descriptor,
                    1,
                    DACL_SECURITY_INFORMATION,
                    &mut encoded,
                    ptr::null_mut(),
                )
            },
            0
        );
        let mut length = 0;
        while length < 4096 && unsafe { *encoded.add(length) } != 0 {
            length += 1;
        }
        assert!(length < 4096);
        let text =
            String::from_utf16(unsafe { std::slice::from_raw_parts(encoded, length) }).unwrap();
        unsafe {
            LocalFree(encoded.cast());
        }
        assert!(text.starts_with("D:P"));
        assert!(text.contains("OICI"));
        assert!(text.contains(&LoginIdentity::current().unwrap().sid));
        assert_eq!(text.matches("(A;").count(), 1);
    }

    #[test]
    fn cold_launch_mutex_serializes_callers_and_releases_for_the_next_launch() {
        let endpoint = Endpoint::new(&std::env::current_exe().unwrap(), Uuid::new_v4()).unwrap();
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
        let next =
            std::thread::spawn(move || endpoint.acquire_launch(Duration::from_millis(20)).is_ok())
                .join()
                .unwrap();
        assert!(next);
    }

    #[test]
    fn multi_thread_runtime_block_on_keeps_the_launch_mutex_on_its_owner_thread() {
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        let owner = unsafe { GetCurrentThreadId() };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let endpoint = Endpoint::new(&std::env::current_exe().unwrap(), Uuid::new_v4()).unwrap();
        runtime.block_on(async {
            let launch = endpoint.acquire_launch(Duration::ZERO).unwrap();
            let worker = tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(2)).await;
                unsafe { GetCurrentThreadId() }
            });
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                tokio::task::yield_now().await;
                assert_eq!(unsafe { GetCurrentThreadId() }, owner);
            }
            assert_ne!(worker.await.unwrap(), owner);
            drop(launch);
        });
        let next =
            std::thread::spawn(move || endpoint.acquire_launch(Duration::from_millis(20)).is_ok())
                .join()
                .unwrap();
        assert!(next);
    }
}
