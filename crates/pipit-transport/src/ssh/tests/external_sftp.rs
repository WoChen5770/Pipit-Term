//! Local protocol fixtures for tool SFTP sessions, without a system SFTP binary.
//! These are simulated endpoints and do not claim real bastion compatibility.

use russh_sftp::protocol::{File, FileAttributes, Handle, Name, Status, StatusCode};

use super::*;
use crate::SftpService;

pub(super) struct SftpOnly {
    state: MockServerState,
    directory_read: bool,
}

impl SftpOnly {
    pub(super) fn new(state: MockServerState) -> Self {
        Self {
            state,
            directory_read: false,
        }
    }
}

impl Drop for SftpOnly {
    fn drop(&mut self) {
        self.state.sftp_session_ends.fetch_add(1, Ordering::SeqCst);
    }
}

impl russh_sftp::server::Handler for SftpOnly {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        // All operations other than version exchange and directory listing are
        // rejected, including opening, reading, writing, and modifying files.
        self.state
            .sftp_file_operations
            .fetch_add(1, Ordering::SeqCst);
        StatusCode::OpUnsupported
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        if path != "/" {
            return Err(StatusCode::NoSuchFile);
        }
        self.directory_read = false;
        Ok(Handle {
            id,
            handle: "fixture-directory".into(),
        })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        if handle != "fixture-directory" {
            return Err(StatusCode::NoSuchFile);
        }
        if self.directory_read {
            return Err(StatusCode::Eof);
        }
        self.directory_read = true;
        let mut directory = FileAttributes::dummy();
        directory.permissions = Some(0o040755);
        let mut regular = FileAttributes::dummy();
        regular.permissions = Some(0o100644);
        regular.size = Some(12);
        Ok(Name {
            id,
            files: vec![
                File::new("readme.txt", regular),
                File::new("documents", directory),
            ],
        })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        if handle != "fixture-directory" {
            return Err(StatusCode::NoSuchFile);
        }
        self.state
            .sftp_directory_closes
            .fetch_add(1, Ordering::SeqCst);
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        })
    }
}

fn assert_no_shell_commands_or_transfers(state: &MockServerState) {
    assert_eq!(
        state.pty_requests.load(Ordering::SeqCst),
        0,
        "No PTY may be requested"
    );
    assert_eq!(
        state.shell_requests.load(Ordering::SeqCst),
        0,
        "No shell may be requested"
    );
    assert_eq!(
        state.exec_requests.load(Ordering::SeqCst),
        0,
        "No remote command may be executed"
    );
    assert_eq!(
        state.sftp_file_operations.load(Ordering::SeqCst),
        0,
        "No automatic file transfer may occur"
    );
}

#[tokio::test]
async fn external_tool_sftp_only_endpoint_connects_lists_and_closes_without_a_shell() {
    let (port, state) = spawn_mock_server(None).await;
    state.sftp_enabled.store(true, Ordering::Relaxed);
    state.sftp_only.store(true, Ordering::Relaxed);
    let mut config = password_target(port, "secret-pass");
    config.auto_reconnect = false;
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let accept: HostKeyChallengeCallback =
        Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce }));
    let options = handshake_options(config, Arc::new(MemoryHostKeyStore::default()), accept);
    let connection = timeout(
        Duration::from_secs(5),
        SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {})),
    )
    .await
    .expect("The local SFTP-only endpoint must connect")
    .expect("One-use authentication succeeds without a shell");
    assert_eq!(state.auth_attempts.load(Ordering::SeqCst), 1);
    assert_no_shell_commands_or_transfers(&state);

    let sftp = timeout(Duration::from_secs(3), SftpService::from_ssh(&connection))
        .await
        .expect("The SFTP subsystem must initialize")
        .expect("The endpoint only allows SFTP");
    let entries = timeout(Duration::from_secs(3), sftp.list_dir("/"))
        .await
        .expect("Directory listing must finish")
        .expect("The fixture directory can be listed");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "documents");
    assert!(entries[0].is_dir);
    assert_eq!(entries[1].name, "readme.txt");
    assert_eq!(entries[1].path, "/readme.txt");
    assert_eq!(entries[1].size, 12);
    assert_eq!(state.sftp_subsystems.load(Ordering::SeqCst), 1);
    assert_eq!(state.sftp_directory_closes.load(Ordering::SeqCst), 1);
    assert_no_shell_commands_or_transfers(&state);

    drop(sftp);
    connection.disconnect_route().await;
    drop(connection);
    timeout(Duration::from_secs(3), async {
        while state.sftp_session_ends.load(Ordering::SeqCst) != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Closing the file session must release the SFTP subsystem");
    assert_eq!(
        state.auth_attempts.load(Ordering::SeqCst),
        1,
        "The session must not reconnect"
    );
    assert_no_shell_commands_or_transfers(&state);
}

#[tokio::test]
async fn external_tool_sftp_only_endpoint_rejects_changed_fingerprint_before_authentication() {
    let (port, state) = spawn_mock_server(None).await;
    state.sftp_enabled.store(true, Ordering::Relaxed);
    state.sftp_only.store(true, Ordering::Relaxed);
    let store = Arc::new(MemoryHostKeyStore::default());
    store
        .save(
            "127.0.0.1",
            port,
            StoredHostKey {
                key_type: "ssh-ed25519".into(),
                public_key_base64: "AAAABOGUSKEY==".into(),
                fingerprint_sha256: "SHA256:fixture-mismatch".into(),
            },
        )
        .unwrap();
    let challenges = Arc::new(AtomicUsize::new(0));
    let challenges_cb = Arc::clone(&challenges);
    let reject: HostKeyChallengeCallback = Arc::new(move |challenge| {
        assert!(matches!(challenge, HostKeyChallenge::Mismatch { .. }));
        challenges_cb.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { HostKeyDecision::Reject })
    });
    let config = password_target(port, "secret-pass");
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let result = timeout(
        Duration::from_secs(5),
        SshTransport::connect_handle(
            handshake_options(config, store, reject),
            route,
            &SshAttempt::new(|_| {}),
        ),
    )
    .await
    .expect("A rejected fingerprint must finish promptly");
    assert!(result.is_err());
    assert_eq!(challenges.load(Ordering::SeqCst), 1);
    assert_eq!(state.auth_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(state.sftp_subsystems.load(Ordering::SeqCst), 0);
    assert_no_shell_commands_or_transfers(&state);
}
