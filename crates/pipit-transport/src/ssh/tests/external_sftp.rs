//! Local protocol fixtures for tool SFTP sessions, without a system SFTP binary.
//! These are simulated endpoints and do not claim real bastion compatibility.

use russh_sftp::protocol::{File, FileAttributes, Handle, Name, Status, StatusCode};

use super::*;
use crate::SftpService;

#[cfg(target_os = "macos")]
pub(super) async fn run_scp_fixture(
    mut channel: Channel<Msg>,
    writer: russh::server::Handle,
    command: &[u8],
) {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let command = String::from_utf8(command.to_vec()).unwrap();
    let compatibility = r#"
stat() {
    follow=
    [ "$1" = -L ] && follow=-L
    for path do :; done
    values=$(/usr/bin/stat $follow -f '%p %z %m' "$path") || return 1
    set -- $values
    printf '%x %s %s\n' "$((0$1))" "$2" "$3"
}
mv() {
    case "$1" in
        -nT) shift; [ "$1" = -- ] && shift; [ ! -e "$2" ] && [ ! -L "$2" ] || return 0; command /bin/mv -n "$@";;
        -fT) shift; command /bin/mv -f "$@";;
        *) return 1;;
    esac
}
ln() {
    [ "$1" = -T ] || return 1
    shift
    [ "$1" = -- ] && shift
    [ ! -d "$2" ] || return 1
    command /bin/ln "$@"
}
scp() {
    if [ "$1" = -f ]; then
        case "$2" in
            *bad-header*) printf 'C0600 200000 ../outside\n'; return 0;;
            *bad-exit*) command /usr/bin/scp "$@"; return 23;;
            *truncated*) dd bs=1 count=1 >/dev/null 2>&1; printf 'C0600 200000 data\n'; dd bs=1 count=1 >/dev/null 2>&1; printf short; return 1;;
        esac
    fi
    command /usr/bin/scp "$@"
}
"#;
    let mut process = tokio::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{compatibility}\n{command}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::spawn(async move {
        let mut input = process.stdin.take().unwrap();
        let mut output = process.stdout.take().unwrap();
        let mut errors = process.stderr.take().unwrap();
        let mut stderr = Vec::new();
        let id = channel.id();
        let feed = async {
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } => {
                        if input.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            drop(input);
        };
        let drain = async {
            let mut buffer = vec![0; 32768];
            loop {
                let count = output.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                if writer.data(id, buffer[..count].into()).await.is_err() {
                    break;
                }
            }
        };
        let bridge = async {
            tokio::pin!(feed, drain);
            tokio::select! {
                _ = &mut feed => drain.await,
                _ = &mut drain => {}
            }
        };
        let _ = tokio::join!(bridge, errors.read_to_end(&mut stderr));
        let status = process.wait().await.unwrap();
        if !stderr.is_empty() {
            let _ = writer.extended_data(id, 1, stderr.as_slice().into()).await;
        }
        let _ = writer
            .exit_status_request(id, status.code().unwrap_or(1) as u32)
            .await;
        let _ = writer.eof(id).await;
        let _ = writer.close(id).await;
    });
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn scp_fallback_lists_and_transfers_using_the_authenticated_connection() {
    use crate::{ConflictPolicy, TransferCopy, TransferError, TransferOutcome};
    use std::sync::atomic::AtomicU64;
    let (port, state) = spawn_mock_server(None).await;
    state.sftp_enabled.store(true, Ordering::Relaxed);
    state.scp_enabled.store(true, Ordering::Relaxed);
    let config = password_target(port, "secret-pass");
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let options = handshake_options(
        config,
        Arc::new(MemoryHostKeyStore::default()),
        Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
    );
    let connection = SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {}))
        .await
        .unwrap();
    let service = timeout(Duration::from_secs(10), SftpService::from_ssh(&connection))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(service.protocol_label(), "SCP");
    let root = tempfile::tempdir().unwrap();
    let remote = root.path().join("remote");
    std::fs::create_dir(&remote).unwrap();
    let remote = remote.to_str().unwrap();
    let source = root.path().join("source");
    let payload: Vec<u8> = (0..200_000).map(|index| (index % 251) as u8).collect();
    std::fs::write(&source, &payload).unwrap();
    let target = format!("{remote}/中文 'quotes;$(echo nope).bin");
    let mut options = TransferCopy::new(
        Arc::new(AtomicU64::new(0)),
        CancellationToken::new(),
        ConflictPolicy::Ask,
    );
    service.upload(&source, &target, &options).await.unwrap();
    assert_eq!(
        options.progress.load(Ordering::Relaxed),
        payload.len() as u64
    );
    let entries = service.list_dir(remote).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, target);
    assert_eq!(entries[0].size, payload.len() as u64);
    assert!(matches!(
        service.upload(&source, &target, &options).await,
        Err(TransferError::Conflict)
    ));
    options.conflict = ConflictPolicy::KeepBoth;
    assert!(
        matches!(service.upload(&source, &target, &options).await.unwrap(), TransferOutcome::Committed { destination, .. } if destination != target)
    );
    options.conflict = ConflictPolicy::Overwrite;
    service.upload(&source, &target, &options).await.unwrap();
    let destination = root.path().join("download");
    options.progress.store(0, Ordering::Relaxed);
    service
        .download(&target, &destination, &options)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    assert_eq!(
        options.progress.load(Ordering::Relaxed),
        payload.len() as u64
    );
    std::fs::write(&destination, b"preserve").unwrap();
    options.conflict = ConflictPolicy::Ask;
    assert!(matches!(
        service.download(&target, &destination, &options).await,
        Err(TransferError::Conflict)
    ));
    options.conflict = ConflictPolicy::Skip;
    assert!(matches!(
        service
            .download(&target, &destination, &options)
            .await
            .unwrap(),
        TransferOutcome::Skipped
    ));
    assert_eq!(std::fs::read(&destination).unwrap(), b"preserve");
    options.conflict = ConflictPolicy::Overwrite;
    for suffix in ["bad-header", "bad-exit", "truncated"] {
        let source = format!("{remote}/{suffix}");
        std::fs::write(&source, &payload).unwrap();
        assert!(
            service
                .download(&source, &destination, &options)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"preserve");
    }
    assert!(!root.path().join("outside").exists());
    let link = format!("{remote}/symlink");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let linked = root.path().join("linked");
    service.download(&link, &linked, &options).await.unwrap();
    assert_eq!(std::fs::read(linked).unwrap(), payload);
    options.cancel.cancel();
    assert!(matches!(
        service
            .download(&target, &root.path().join("cancelled"), &options)
            .await,
        Err(TransferError::Cancelled)
    ));
    assert!(!root.path().join("cancelled").exists());
    assert!(matches!(
        service
            .upload(&source, &format!("{remote}/cancelled-upload"), &options)
            .await,
        Err(TransferError::Cancelled)
    ));
    assert!(!std::fs::read_dir(remote).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".pipit-")
    }));
    assert!(!std::fs::read_dir(root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".pipit-")
    }));
    let options = TransferCopy::new(
        Arc::new(AtomicU64::new(0)),
        CancellationToken::new(),
        ConflictPolicy::Ask,
    );
    let folder = root.path().join("folder");
    std::fs::create_dir_all(folder.join("nested")).unwrap();
    std::fs::write(folder.join("nested/file.txt"), b"hello").unwrap();
    let remote_folder = format!("{remote}/folder");
    let total = AtomicU64::new(0);
    service
        .upload_directory(&folder, &remote_folder, &options, &total)
        .await
        .unwrap();
    assert_eq!(total.load(Ordering::Relaxed), 5);
    let downloaded_folder = root.path().join("folder-copy");
    service
        .download_directory(&remote_folder, &downloaded_folder, &options, &total)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(downloaded_folder.join("nested/file.txt")).unwrap(),
        b"hello"
    );
    let mut overwrite = options.clone();
    overwrite.conflict = ConflictPolicy::Overwrite;
    assert!(matches!(
        service
            .upload_directory(&folder, &remote_folder, &overwrite, &total)
            .await,
        Err(TransferError::Unsupported(_))
    ));
    assert_eq!(
        std::fs::read(format!("{remote_folder}/nested/file.txt")).unwrap(),
        b"hello"
    );
    overwrite.conflict = ConflictPolicy::KeepBoth;
    assert!(
        matches!(service.upload_directory(&folder, &remote_folder, &overwrite, &total).await.unwrap(), TransferOutcome::Committed { destination, .. } if destination != remote_folder)
    );
    std::fs::write(root.path().join("not-a-folder"), b"preserved").unwrap();
    overwrite.conflict = ConflictPolicy::Overwrite;
    assert!(
        service
            .download_directory(
                &remote_folder,
                &root.path().join("not-a-folder"),
                &overwrite,
                &total
            )
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(root.path().join("not-a-folder")).unwrap(),
        b"preserved"
    );
    assert!(
        service
            .download_directory(remote, &root.path().join("refused-links"), &options, &total)
            .await
            .is_err()
    );
    assert!(!root.path().join("refused-links").exists());
    service
        .create_file(&format!("{remote}/new-file"))
        .await
        .unwrap();
    assert!(
        service
            .create_file(&format!("{remote}/new-file"))
            .await
            .is_err()
    );
    service
        .rename(&format!("{remote}/new-file"), &format!("{remote}/renamed"))
        .await
        .unwrap();
    service
        .remove_file(&format!("{remote}/renamed"))
        .await
        .unwrap();
    let text = service
        .read_text(&format!("{remote_folder}/nested/file.txt"))
        .await
        .unwrap();
    assert_eq!(text.text, "hello");
    assert_eq!(state.auth_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.pty_requests.load(Ordering::SeqCst), 0);
    assert_eq!(state.shell_requests.load(Ordering::SeqCst), 0);
    connection.disconnect_route().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn scp_fallback_handles_a_stalled_sftp_subsystem() {
    let (port, state) = spawn_mock_server(None).await;
    state.sftp_enabled.store(true, Ordering::Relaxed);
    state.sftp_stalled.store(true, Ordering::Relaxed);
    state.scp_enabled.store(true, Ordering::Relaxed);
    let config = password_target(port, "secret-pass");
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let options = handshake_options(
        config,
        Arc::new(MemoryHostKeyStore::default()),
        Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
    );
    let connection = SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {}))
        .await
        .unwrap();
    let service = timeout(Duration::from_secs(7), SftpService::from_ssh(&connection))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(service.protocol_label(), "SCP");
    assert_eq!(state.auth_attempts.load(Ordering::SeqCst), 1);
    connection.disconnect_route().await;
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires an explicitly selected SSH host, trusted known_hosts entry, and interactive password"]
async fn scp_real_host_readonly_probe() {
    use std::io::{BufRead, Write};
    use std::sync::atomic::AtomicU64;
    let host = std::env::var("PIPIT_SCP_TEST_HOST").expect("set PIPIT_SCP_TEST_HOST");
    let user = std::env::var("PIPIT_SCP_TEST_USER").unwrap_or_else(|_| "root".into());
    let mut terminal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .unwrap();
    write!(terminal, "SSH password (hidden): ").unwrap();
    terminal.flush().unwrap();
    let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
    assert_eq!(
        unsafe {
            libc::tcgetattr(
                std::os::fd::AsRawFd::as_raw_fd(&terminal),
                original.as_mut_ptr(),
            )
        },
        0
    );
    let original = unsafe { original.assume_init() };
    let mut hidden = original;
    hidden.c_lflag &= !libc::ECHO;
    assert_eq!(
        unsafe {
            libc::tcsetattr(
                std::os::fd::AsRawFd::as_raw_fd(&terminal),
                libc::TCSANOW,
                &hidden,
            )
        },
        0
    );
    let mut password = String::new();
    let read = std::io::BufReader::new(&terminal).read_line(&mut password);
    unsafe {
        libc::tcsetattr(
            std::os::fd::AsRawFd::as_raw_fd(&terminal),
            libc::TCSANOW,
            &original,
        );
    }
    writeln!(terminal).unwrap();
    read.unwrap();
    let mut config = SshHostConfig::new(&host, 22, &user);
    config.auth = AuthMethod::Password {
        password: SecretText::new(password.trim_end_matches(['\r', '\n'])),
    };
    use zeroize::Zeroize;
    password.zeroize();
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let mut options = handshake_options(
        config,
        Arc::new(MemoryHostKeyStore::default()),
        Arc::new(|_| Box::pin(async { HostKeyDecision::Reject })),
    );
    options.check_openssh_known_hosts = true;
    let connection = SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {}))
        .await
        .unwrap();
    let service = SftpService::from_ssh(&connection).await.unwrap();
    assert_eq!(service.protocol_label(), "SCP");
    assert!(service.realpath(".").await.unwrap().starts_with('/'));
    let entries = service.list_dir("/").await.unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == "etc" && entry.is_dir)
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("os-release");
    service
        .download_file(
            "/etc/os-release",
            &path,
            Arc::new(AtomicU64::new(0)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let contents = std::fs::read_to_string(path).unwrap();
    assert!(contents.contains("ImmortalWrt"));
    let absent = connection.exec_stdout("if [ ! -e /usr/lib/sftp-server ] && [ ! -e /usr/libexec/sftp-server ] && ! apk info -e openssh-sftp-server >/dev/null 2>&1; then printf absent; fi").await.unwrap();
    assert_eq!(absent, "absent");
    println!(
        "Read-only probe passed: SCP selected, {} root entries, /etc/os-release downloaded ({} bytes), SFTP server absent",
        entries.len(),
        contents.len()
    );
    connection.disconnect_route().await;
}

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
    assert_eq!(sftp.protocol_label(), "SFTP");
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

#[tokio::test]
async fn sftp_falls_back_to_installed_server_when_subsystem_stalls() {
    let (port, state) = spawn_mock_server(None).await;
    state.sftp_enabled.store(true, Ordering::Relaxed);
    state.sftp_stalled.store(true, Ordering::Relaxed);
    state.sftp_exec_enabled.store(true, Ordering::Relaxed);
    let config = password_target(port, "secret-pass");
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let options = handshake_options(
        config,
        Arc::new(MemoryHostKeyStore::default()),
        Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
    );
    let connection = SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {}))
        .await
        .unwrap();
    let sftp = timeout(Duration::from_secs(7), SftpService::from_ssh(&connection))
        .await
        .expect("fallback must finish promptly")
        .unwrap();
    assert_eq!(sftp.list_dir("/").await.unwrap().len(), 2);
    assert_eq!(state.auth_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.exec_requests.load(Ordering::SeqCst), 1);
    assert_eq!(state.pty_requests.load(Ordering::SeqCst), 0);
    assert_eq!(state.shell_requests.load(Ordering::SeqCst), 0);
    drop(sftp);
    connection.disconnect_route().await;
}

#[tokio::test]
async fn sftp_reports_both_protocol_failures() {
    let (port, state) = spawn_mock_server(None).await;
    state.sftp_enabled.store(true, Ordering::Relaxed);
    state.sftp_stalled.store(true, Ordering::Relaxed);
    state.reject_exec.store(true, Ordering::Relaxed);
    let config = password_target(port, "secret-pass");
    let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
    let options = handshake_options(
        config,
        Arc::new(MemoryHostKeyStore::default()),
        Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
    );
    let connection = SshTransport::connect_handle(options, route, &SshAttempt::new(|_| {}))
        .await
        .unwrap();
    let result = timeout(Duration::from_secs(7), SftpService::from_ssh(&connection))
        .await
        .unwrap();
    let error = result.err().expect("SFTP must fail").to_string();
    assert!(error.contains("SFTP unavailable"));
    assert!(error.contains("server exec"));
    assert!(error.contains("SCP unavailable"));
    assert_eq!(state.auth_attempts.load(Ordering::SeqCst), 1);
    connection.disconnect_route().await;
}
