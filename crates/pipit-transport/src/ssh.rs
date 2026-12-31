use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use pipit_core::{
    AuthMethod, AuthPromptKind, AuthPromptRequest, AuthPromptResponse, CoreError, CoreResult,
    HostKeyChallenge, HostKeyDecision, SshFileTransferProtocol, SshHostConfig, TerminalSize,
    TerminalTransport, TransportOutput,
};
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyBase64, decode_secret_key, ssh_key};
use russh::{ChannelMsg, Disconnect, MethodKind};
use sha2::{Digest, Sha256};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{Mutex as TokioMutex, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, trace};
use zeroize::Zeroizing;

use crate::ssh_route::{SshAttempt, SshFailure, SshRoute, SshStage, inline_jump};

const SSH_OUTPUT_CAPACITY: usize = 64;
const SSH_CMD_CAPACITY: usize = 256;
const SFTP_SERVER_COMMAND: &str = "for server in /usr/lib/sftp-server /usr/lib/openssh/sftp-server /usr/libexec/sftp-server /usr/lib/ssh/sftp-server /opt/libexec/sftp-server; do if [ -x \"$server\" ]; then exec \"$server\"; fi; done; exit 127";

/// Known host key entry returned by `HostKeyStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredHostKey {
    pub key_type: String,
    pub public_key_base64: String,
    pub fingerprint_sha256: String,
}

/// Persistence interface for `known_hosts` verification (implemented over `pipit-vault` in `pipit-ui`
/// and in-memory for tests).
pub trait HostKeyStore: Send + Sync {
    fn lookup(&self, host: &str, port: u16) -> Option<StoredHostKey>;
    fn save(&self, host: &str, port: u16, key: StoredHostKey) -> CoreResult<()>;
}

/// Async UI callback invoked when an unknown or mismatched SSH host key is encountered.
pub type HostKeyChallengeCallback = Arc<
    dyn Fn(HostKeyChallenge) -> Pin<Box<dyn Future<Output = HostKeyDecision> + Send>> + Send + Sync,
>;

/// Async UI callback invoked when interactive password or private-key passphrase is needed.
pub type AuthPromptCallback = Arc<
    dyn Fn(AuthPromptRequest) -> Pin<Box<dyn Future<Output = Option<AuthPromptResponse>> + Send>>
        + Send
        + Sync,
>;

type X11State = Arc<parking_lot::Mutex<Option<Arc<crate::x11::X11Forward>>>>;

#[derive(Clone)]
pub(crate) struct RemoteForwardTarget {
    pub bind_host: String,
    pub bind_port: u16,
    pub local_host: String,
    pub local_port: u16,
    pub cancel: CancellationToken,
    pub active_connections: Arc<std::sync::atomic::AtomicUsize>,
    pub bytes_tx: Arc<std::sync::atomic::AtomicU64>,
    pub bytes_rx: Arc<std::sync::atomic::AtomicU64>,
    pub slots: Arc<tokio::sync::Semaphore>,
}

type RemoteForwardState = Arc<parking_lot::Mutex<Vec<RemoteForwardTarget>>>;

/// Shareable handle to an authenticated `russh::client::Handle` designed for multi-channel reuse
/// (interactive shell in Wave 2; SFTP / port forwarding / exec in Waves 3–4).
#[derive(Clone)]
pub struct SshConnectionHandle {
    inner: Arc<TokioMutex<client::Handle<SshClientHandler>>>,
    jump_connections: Vec<SshConnectionHandle>,
    x11: X11State,
    remote_forwards: RemoteForwardState,
    archive_caps: Arc<tokio::sync::OnceCell<crate::sftp::archive::RemoteArchiveCapabilities>>,
    file_transfer_protocol: Arc<parking_lot::Mutex<Option<SshFileTransferProtocol>>>,
}

/// Derive the OpenSSH public representation without sending the private credential.
pub fn ssh_public_key_for_auth(auth: &AuthMethod) -> CoreResult<String> {
    let key = match auth {
        AuthMethod::PrivateKey {
            private_key_pem,
            passphrase,
        } => decode_secret_key(
            private_key_pem.expose(),
            passphrase.as_ref().map(|secret| secret.expose()),
        ),
        AuthMethod::PrivateKeyFile { path, passphrase } => {
            let path = expand_tilde_path(path);
            russh::keys::load_secret_key(path, passphrase.as_ref().map(|secret| secret.expose()))
        }
        _ => {
            return Err(CoreError::Unsupported(
                "select a reusable SSH private key".into(),
            ));
        }
    }
    .map_err(|_| {
        CoreError::Transport(
            "could not read the selected SSH key; check its path and passphrase".into(),
        )
    })?;
    let key = key.public_key();
    Ok(format!(
        "{} {}",
        key.algorithm().as_str(),
        key.public_key_base64()
    ))
}

fn expand_tilde_path(path: &str) -> std::path::PathBuf {
    if let Some(suffix) = path.strip_prefix("~/") {
        dirs::home_dir()
            .map(|directory| directory.join(suffix))
            .unwrap_or_else(|| path.into())
    } else {
        path.into()
    }
}

impl SshConnectionHandle {
    fn new(
        handle: client::Handle<SshClientHandler>,
        x11: X11State,
        remote_forwards: RemoteForwardState,
        file_transfer_protocol: Option<SshFileTransferProtocol>,
    ) -> Self {
        Self {
            inner: Arc::new(TokioMutex::new(handle)),
            jump_connections: Vec::new(),
            x11,
            remote_forwards,
            archive_caps: Arc::new(tokio::sync::OnceCell::new()),
            file_transfer_protocol: Arc::new(parking_lot::Mutex::new(file_transfer_protocol)),
        }
    }

    pub fn file_transfer_protocol(&self) -> Option<SshFileTransferProtocol> {
        *self.file_transfer_protocol.lock()
    }

    pub fn set_file_transfer_protocol(&self, protocol: Option<SshFileTransferProtocol>) {
        *self.file_transfer_protocol.lock() = protocol;
    }

    pub(crate) fn register_remote_forward(&self, target: RemoteForwardTarget) {
        let mut guard = self.remote_forwards.lock();
        guard.retain(|existing| {
            !(existing.bind_host == target.bind_host && existing.bind_port == target.bind_port)
        });
        guard.push(target);
    }

    pub(crate) fn unregister_remote_forward(&self, bind_host: &str, bind_port: u16) {
        self.remote_forwards.lock().retain(|existing| {
            !(existing.bind_host == bind_host && existing.bind_port == bind_port)
        });
    }

    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub async fn open_session_channel(&self) -> CoreResult<russh::Channel<client::Msg>> {
        self.inner
            .lock()
            .await
            .channel_open_session()
            .await
            .map_err(|e| CoreError::Transport(format!("failed to open SSH session channel: {e}")))
    }

    /// Open a multiplexed `"sftp"` subsystem channel on this authenticated connection.
    pub async fn open_sftp_channel(&self) -> CoreResult<russh::Channel<client::Msg>> {
        let mut channel = self.open_session_channel().await?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| CoreError::Transport(format!("SFTP subsystem request failed: {e}")))?;
        await_channel_request(&mut channel, "SFTP subsystem", None, false).await?;
        Ok(channel)
    }

    pub(crate) async fn open_sftp_exec_channel(&self) -> CoreResult<russh::Channel<client::Msg>> {
        let mut channel = self.open_session_channel().await?;
        channel
            .exec(true, SFTP_SERVER_COMMAND)
            .await
            .map_err(|error| {
                CoreError::Transport(format!("SFTP server exec request failed: {error}"))
            })?;
        await_channel_request(&mut channel, "SFTP server exec", None, false).await?;
        Ok(channel)
    }

    /// Open a `direct-tcpip` forwarding channel (used by `-L`, `-D` SOCKS5, and `ProxyJump`).
    pub async fn open_direct_tcpip(
        &self,
        target_host: &str,
        target_port: u16,
        originator_host: &str,
        originator_port: u16,
    ) -> CoreResult<russh::Channel<client::Msg>> {
        self.inner
            .lock()
            .await
            .channel_open_direct_tcpip(
                target_host,
                u32::from(target_port),
                originator_host,
                u32::from(originator_port),
            )
            .await
            .map_err(|e| CoreError::Transport(format!("direct-tcpip open failed: {e}")))
    }

    /// Request a remote TCP/IP forward (`-R`).
    pub async fn request_tcpip_forward(&self, bind_host: &str, bind_port: u16) -> CoreResult<u32> {
        self.inner
            .lock()
            .await
            .tcpip_forward(bind_host, u32::from(bind_port))
            .await
            .map_err(|e| CoreError::Transport(format!("tcpip_forward failed: {e}")))
    }

    /// Cancel a previously requested remote TCP/IP forward (`-R`).
    pub async fn cancel_tcpip_forward(&self, bind_host: &str, bind_port: u16) -> CoreResult<()> {
        self.inner
            .lock()
            .await
            .cancel_tcpip_forward(bind_host, u32::from(bind_port))
            .await
            .map_err(|e| CoreError::Transport(format!("cancel_tcpip_forward failed: {e}")))
    }

    /// Execute a single non-PTY command over a multiplexed SSH channel and return its stdout.
    pub async fn exec_stdout(&self, command: &str) -> CoreResult<String> {
        self.exec_stdout_capped(command, 16 * 1024 * 1024).await
    }

    /// Open a multiplexed SSH exec channel for streaming stdin/stdout/stderr operations.
    pub async fn open_exec_channel(
        &self,
        command: &str,
    ) -> CoreResult<russh::Channel<client::Msg>> {
        let channel = tokio::time::timeout(Duration::from_secs(15), self.open_session_channel())
            .await
            .map_err(|_| CoreError::Transport("SSH exec channel open timed out".into()))??;
        tokio::time::timeout(Duration::from_secs(15), channel.exec(true, command))
            .await
            .map_err(|_| CoreError::Transport("SSH exec request timed out".into()))?
            .map_err(|e| CoreError::Transport(format!("SSH exec failed: {e}")))?;
        Ok(channel)
    }

    /// Probe and cache remote streaming tar archive capabilities once per SSH session.
    pub async fn probe_archive_capabilities(
        &self,
    ) -> crate::sftp::archive::RemoteArchiveCapabilities {
        use crate::sftp::archive::RemoteArchiveCapabilities;
        *self
            .archive_caps
            .get_or_init(|| async {
                let probe = tokio::time::timeout(
                    Duration::from_secs(6),
                    self.exec_stdout_capped(RemoteArchiveCapabilities::probe_command(), 16 * 1024),
                )
                .await;
                match probe {
                    Ok(Ok(stdout)) => RemoteArchiveCapabilities::parse_probe_output(&stdout),
                    Ok(Err(error)) => {
                        tracing::debug!("remote archive capability probe unavailable: {error}");
                        RemoteArchiveCapabilities::unavailable()
                    }
                    Err(_) => {
                        tracing::debug!("remote archive capability probe timed out");
                        RemoteArchiveCapabilities::unavailable()
                    }
                }
            })
            .await
    }

    /// Execute a command and collect raw stdout bytes (up to `max_bytes`) with exit status check.
    pub async fn exec_raw_stdout_checked(
        &self,
        command: &str,
        max_bytes: usize,
        cancel: &CancellationToken,
    ) -> CoreResult<Vec<u8>> {
        let mut channel = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Transport("transfer cancelled".into())),
            ch = self.open_exec_channel(command) => ch?,
        };
        let mut buf = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_status: Option<u32> = None;
        loop {
            let msg = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = channel.close().await;
                    return Err(CoreError::Transport("transfer cancelled".into()));
                }
                msg = channel.wait() => msg,
            };
            let Some(msg) = msg else { break };
            match msg {
                ChannelMsg::Data { data } => {
                    if buf.len().saturating_add(data.len()) > max_bytes {
                        let _ = channel.close().await;
                        return Err(CoreError::Transport(
                            "SSH command output exceeded the expected size".into(),
                        ));
                    }
                    buf.extend_from_slice(&data);
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    if stderr.len() < 4096 {
                        let take = (4096 - stderr.len()).min(data.len());
                        stderr.extend_from_slice(&data[..take]);
                    }
                }
                ChannelMsg::ExitStatus { exit_status: code } => exit_status = Some(code),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        if exit_status.unwrap_or(0) != 0 {
            let err_msg = String::from_utf8_lossy(&stderr).trim().to_owned();
            return Err(CoreError::Transport(format!(
                "remote command exited with {}: {}",
                exit_status.unwrap_or(1),
                err_msg
            )));
        }
        Ok(buf)
    }

    /// Execute a remote command that is expected to exit cleanly with status 0 (e.g. `rm -rf`).
    pub async fn exec_status(&self, command: &str, timeout: Duration) -> CoreResult<()> {
        let mut channel = tokio::time::timeout(timeout, self.open_exec_channel(command))
            .await
            .map_err(|_| CoreError::Transport("SSH exec timed out".into()))??;
        let mut exit_status: Option<u32> = None;
        let mut stderr = Vec::new();
        let waited = tokio::time::timeout(timeout, async {
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::ExitStatus { exit_status: code } => exit_status = Some(code),
                    ChannelMsg::ExtendedData { data, .. } => {
                        if stderr.len() < 1024 {
                            let take = (1024 - stderr.len()).min(data.len());
                            stderr.extend_from_slice(&data[..take]);
                        }
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
        })
        .await;
        if waited.is_err() {
            let _ = channel.close().await;
            return Err(CoreError::Transport("remote command timed out".into()));
        }
        match exit_status {
            Some(0) | None => Ok(()),
            Some(code) => Err(CoreError::Transport(format!(
                "remote command failed ({code}): {}",
                String::from_utf8_lossy(&stderr).trim()
            ))),
        }
    }

    /// Streams archive bytes from `rx` into a remote `tar -xf -` exec channel concurrently with
    /// reading combined stdout/stderr so the SSH channel never deadlocks. Returns `Ok(())` only
    /// when `EXTRACT_OK_SENTINEL` is observed on the remote output stream.
    pub async fn exec_stream_upload(
        &self,
        command: &str,
        mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> CoreResult<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let channel = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Transport("transfer cancelled".into())),
            ch = self.open_exec_channel(command) => ch?,
        };
        let (mut reader, mut writer) = tokio::io::split(channel.into_stream());
        let cancel_read = cancel.clone();
        let read_task = tokio::spawn(async move {
            let mut out = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let read = tokio::select! {
                    biased;
                    _ = cancel_read.cancelled() => return Err(CoreError::Transport("transfer cancelled".into())),
                    r = reader.read(&mut buf) => r,
                };
                match read {
                    Ok(0) => break,
                    Ok(n) => {
                        if out.len() < 16 * 1024 {
                            let take = (16 * 1024 - out.len()).min(n);
                            out.extend_from_slice(&buf[..take]);
                        } else {
                            // Keep tail window so the final OK sentinel is never truncated.
                            let keep = 8 * 1024;
                            let start = out.len().saturating_sub(keep);
                            out.drain(..start);
                            let take = (8 * 1024).min(n);
                            out.extend_from_slice(&buf[..take]);
                        }
                    }
                    Err(error) => {
                        return Err(CoreError::Transport(format!(
                            "remote archive output read failed: {error}"
                        )));
                    }
                }
            }
            Ok(String::from_utf8_lossy(&out).into_owned())
        });

        let mut write_error: Option<CoreError> = None;
        while let Some(chunk) = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                write_error = Some(CoreError::Transport("transfer cancelled".into()));
                None
            }
            chunk = rx.recv() => chunk,
        } {
            let written = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "transfer cancelled")),
                w = writer.write_all(&chunk) => w,
            };
            if let Err(error) = written {
                write_error = Some(CoreError::Transport(format!(
                    "remote archive write failed: {error}"
                )));
                break;
            }
        }
        let _ = writer.shutdown().await;
        drop(writer);
        let output = read_task
            .await
            .map_err(|e| CoreError::Transport(format!("archive reader task failed: {e}")))??;
        if let Some(error) = write_error {
            return Err(error);
        }
        if !output.contains(crate::sftp::archive::EXTRACT_OK_SENTINEL) {
            let detail = output.trim();
            return Err(CoreError::Transport(if detail.is_empty() {
                "remote tar extraction exited without confirmation".into()
            } else {
                format!("remote tar extraction failed: {detail}")
            }));
        }
        Ok(())
    }

    /// Sends a file list over stdin to a remote `tar -cf - -T -` exec channel and streams
    /// stdout chunks into `tx`, verifying the remote exit status is 0.
    pub async fn exec_stream_download(
        &self,
        command: &str,
        stdin_payload: Vec<u8>,
        tx: tokio::sync::mpsc::Sender<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> CoreResult<()> {
        let mut channel = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Transport("transfer cancelled".into())),
            ch = self.open_exec_channel(command) => ch?,
        };
        let send_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CoreError::Transport("transfer cancelled".into())),
            r = async {
                channel.data(stdin_payload.as_slice()).await?;
                channel.eof().await
            } => r,
        };
        if let Err(error) = send_res {
            let _ = channel.close().await;
            return Err(CoreError::Transport(format!(
                "send remote archive file list failed: {error}"
            )));
        }

        let mut exit_status: Option<u32> = None;
        let mut stderr = Vec::new();
        loop {
            let msg = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = channel.close().await;
                    return Err(CoreError::Transport("transfer cancelled".into()));
                }
                msg = channel.wait() => msg,
            };
            let Some(msg) = msg else { break };
            match msg {
                ChannelMsg::Data { data } => {
                    let chunk = data.to_vec();
                    let sent = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            let _ = channel.close().await;
                            return Err(CoreError::Transport("transfer cancelled".into()));
                        }
                        s = tx.send(chunk) => s,
                    };
                    if sent.is_err() {
                        let _ = channel.close().await;
                        return Err(CoreError::Transport("local archive decoder stopped".into()));
                    }
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    if stderr.len() < 4096 {
                        let take = (4096 - stderr.len()).min(data.len());
                        stderr.extend_from_slice(&data[..take]);
                    }
                }
                ChannelMsg::ExitStatus { exit_status: code } => exit_status = Some(code),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        drop(tx);
        if exit_status.unwrap_or(0) != 0 {
            let detail = String::from_utf8_lossy(&stderr).trim().to_owned();
            return Err(CoreError::Transport(format!(
                "remote tar creation exited with {}: {}",
                exit_status.unwrap_or(1),
                detail
            )));
        }
        Ok(())
    }

    pub async fn exec_stdout_capped(&self, command: &str, max_bytes: usize) -> CoreResult<String> {
        let mut channel =
            tokio::time::timeout(Duration::from_secs(30), self.open_session_channel())
                .await
                .map_err(|_| CoreError::Transport("SSH exec channel open timed out".into()))??;
        tokio::time::timeout(Duration::from_secs(30), channel.exec(true, command))
            .await
            .map_err(|_| CoreError::Transport("SSH exec request timed out".into()))?
            .map_err(|e| CoreError::Transport(format!("SSH exec failed: {e}")))?;

        let mut buf = Vec::new();
        let read_result = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        if buf.len().saturating_add(data.len()) > max_bytes {
                            let _ = channel.close().await;
                            return Err(CoreError::Transport(
                                "SSH command output exceeded the expected size".into(),
                            ));
                        }
                        buf.extend_from_slice(&data);
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            Ok(())
        })
        .await;
        match read_result {
            Ok(Ok(())) => Ok(String::from_utf8_lossy(&buf).into_owned()),
            Ok(Err(err)) => Err(err),
            Err(_) => {
                let _ = channel.close().await;
                Err(CoreError::Transport("SSH command timed out".into()))
            }
        }
    }

    pub async fn disconnect(&self) {
        let _ = self
            .inner
            .lock()
            .await
            .disconnect(Disconnect::ByApplication, "closed by user", "en")
            .await;
    }

    pub async fn disconnect_route(&self) {
        self.disconnect().await;
        for hop in self.jump_connections.iter().rev() {
            hop.disconnect().await;
        }
    }
}

/// `russh::client::Handler` enforcing strict pre-auth host-key verification.
pub struct SshClientHandler {
    host: String,
    port: u16,
    host_key_store: Arc<dyn HostKeyStore>,
    challenge_cb: HostKeyChallengeCallback,
    check_openssh_known_hosts: bool,
    test_only: bool,
    cancellation: CancellationToken,
    x11: X11State,
    remote_forwards: RemoteForwardState,
}

fn remote_forward_matches(
    target: &RemoteForwardTarget,
    connected_address: &str,
    connected_port: u16,
) -> bool {
    if target.bind_port != connected_port {
        return false;
    }
    target.bind_host == connected_address
        || target.bind_host.is_empty()
        || matches!(target.bind_host.as_str(), "0.0.0.0" | "::" | "*")
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn server_channel_open_x11(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let forward = self.x11.lock().clone();
        if let Some(forward) = forward {
            forward.open(channel);
        } else {
            let _ = channel.close().await;
        }
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let target = u16::try_from(connected_port).ok().and_then(|port| {
            self.remote_forwards
                .lock()
                .iter()
                .find(|entry| remote_forward_matches(entry, connected_address, port))
                .cloned()
        });
        let Some(target) = target else {
            let _ = channel.close().await;
            return Ok(());
        };
        tokio::spawn(async move {
            let Ok(_permit) = Arc::clone(&target.slots).try_acquire_owned() else {
                let _ = channel.close().await;
                return;
            };
            target.active_connections.fetch_add(1, Ordering::Relaxed);
            let relay = async {
                if let Ok(Ok(mut local)) = tokio::time::timeout(
                    Duration::from_secs(15),
                    tokio::net::TcpStream::connect((target.local_host.as_str(), target.local_port)),
                )
                .await
                {
                    let mut ch_stream = channel.into_stream();
                    if let Ok((sent, recvd)) =
                        tokio::io::copy_bidirectional(&mut local, &mut ch_stream).await
                    {
                        target.bytes_tx.fetch_add(sent, Ordering::Relaxed);
                        target.bytes_rx.fetch_add(recvd, Ordering::Relaxed);
                    }
                } else {
                    let _ = channel.close().await;
                }
            };
            tokio::select! {
                _ = target.cancel.cancelled() => {}
                _ = relay => {}
            }
            target.active_connections.fetch_sub(1, Ordering::Relaxed);
        });
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &ssh_key::PublicKey,
    ) -> Result<bool, Self::Error> {
        let pubkey_b64 = server_public_key.public_key_base64();
        let key_type = server_public_key.algorithm().as_str().to_string();
        let fingerprint_sha256 = compute_sha256_fingerprint(&pubkey_b64);

        // 1. Check Pipit Vault known_hosts first, then optional read-only ~/.ssh/known_hosts.
        let vault_key = self.host_key_store.lookup(&self.host, self.port);
        let expected_vault_pin = vault_key.is_some();
        let stored = vault_key.or_else(|| {
            if self.check_openssh_known_hosts {
                lookup_openssh_known_hosts(&self.host, self.port, &key_type, &pubkey_b64)
            } else {
                None
            }
        });

        let challenge = match stored {
            Some(ref known) if known.public_key_base64 == pubkey_b64 => {
                debug!(host = %self.host, port = self.port, "SSH host key verified");
                return Ok(true);
            }
            Some(ref known) => HostKeyChallenge::Mismatch {
                host: self.host.clone(),
                port: self.port,
                key_type: key_type.clone(),
                expected_vault_pin,
                expected_fingerprint: known.fingerprint_sha256.clone(),
                received_fingerprint: fingerprint_sha256.clone(),
                public_key_base64: pubkey_b64.clone(),
            },
            None => HostKeyChallenge::Unknown {
                host: self.host.clone(),
                port: self.port,
                key_type: key_type.clone(),
                fingerprint_sha256: fingerprint_sha256.clone(),
                public_key_base64: pubkey_b64.clone(),
            },
        };

        // 2. Pause handshake BEFORE any credentials are sent and ask UI/caller.
        let decision = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Ok(false),
            decision = (self.challenge_cb)(challenge) => decision,
        };
        if self.cancellation.is_cancelled() {
            return Ok(false);
        }
        match decision {
            HostKeyDecision::TrustAndSave => {
                if self.test_only {
                    return Ok(true);
                }
                Ok(self
                    .host_key_store
                    .save(
                        &self.host,
                        self.port,
                        StoredHostKey {
                            key_type,
                            public_key_base64: pubkey_b64,
                            fingerprint_sha256,
                        },
                    )
                    .is_ok())
            }
            HostKeyDecision::TrustOnce => Ok(true),
            HostKeyDecision::Reject => Ok(false),
        }
    }
}

enum SshCommand {
    Write(Vec<u8>),
    Resize(TerminalSize),
}

/// Options for establishing an `SshTransport`.
pub struct SshConnectOptions {
    pub config: SshHostConfig,
    pub initial_size: TerminalSize,
    pub host_key_store: Arc<dyn HostKeyStore>,
    pub host_key_cb: HostKeyChallengeCallback,
    pub auth_prompt_cb: Option<AuthPromptCallback>,
    pub check_openssh_known_hosts: bool,
    pub shell_integration: bool,
}

/// Pure-Rust SSH2 backend (`russh`) implementing Wave 1's `TerminalTransport`.
pub struct SshTransport {
    connection: SshConnectionHandle,
    cmd_tx: mpsc::Sender<SshCommand>,
    output_rx: StdMutex<Option<mpsc::Receiver<TransportOutput>>>,
    closed: Arc<AtomicBool>,
    close_signal: CancellationToken,
}

impl SshTransport {
    /// Connect, verify host key, authenticate, allocate PTY, and open an interactive shell.
    pub async fn connect(opts: SshConnectOptions, tokio_handle: &TokioHandle) -> CoreResult<Self> {
        let route = SshRoute::resolve(opts.config.clone(), inline_jump)?;
        Self::connect_on_route(opts, route, &SshAttempt::new(|_| {}), tokio_handle)
            .await
            .map_err(|error| CoreError::Transport(error.to_string()))
    }

    pub async fn connect_on_route(
        opts: SshConnectOptions,
        route: SshRoute,
        attempt: &SshAttempt,
        tokio_handle: &TokioHandle,
    ) -> Result<Self, SshFailure> {
        let total_hops = route.endpoints.len();
        let connection = authenticate_route(&opts, route, attempt, false).await?;
        let command = opts
            .shell_integration
            .then(crate::shell_integration::ssh_shell_command);
        let (channel, notice, initial_output) = attempt
            .run(
                total_hops,
                total_hops,
                SshStage::OpenChannel,
                Self::interactive_channel(
                    &connection,
                    opts.initial_size,
                    command.as_deref(),
                    true,
                    opts.config.forward_x11,
                ),
            )
            .await?;
        Ok(Self::from_channel(
            connection,
            channel,
            tokio_handle,
            opts.config.forward_x11,
            notice,
            initial_output,
        ))
    }

    /// Open a separate interactive command channel on an authenticated SSH connection.
    pub async fn open_command_pty(
        connection: SshConnectionHandle,
        size: TerminalSize,
        command: &str,
        tokio_handle: &TokioHandle,
    ) -> CoreResult<Self> {
        let (channel, _, initial_output) = tokio::time::timeout(
            Duration::from_secs(12),
            Self::interactive_channel(&connection, size, Some(command), false, false),
        )
        .await
        .map_err(|_| CoreError::Transport("Opening SSH command terminal timed out".into()))??;
        Ok(Self::from_channel(
            connection,
            channel,
            tokio_handle,
            false,
            None,
            initial_output,
        ))
    }

    async fn interactive_channel(
        connection: &SshConnectionHandle,
        size: TerminalSize,
        command: Option<&str>,
        allow_shell_fallback: bool,
        forward_x11: bool,
    ) -> CoreResult<(
        russh::Channel<client::Msg>,
        Option<&'static str>,
        Vec<Bytes>,
    )> {
        let mut channel = connection.open_session_channel().await?;
        let mut initial_output = Vec::new();
        channel
            .request_pty(
                true,
                "xterm-256color",
                u32::from(size.cols.max(1)),
                u32::from(size.rows.max(1)),
                u32::from(size.cols.saturating_mul(size.cell_width)),
                u32::from(size.rows.saturating_mul(size.cell_height)),
                &[],
            )
            .await
            .map_err(|error| CoreError::Transport(format!("PTY request failed: {error}")))?;
        await_channel_request(
            &mut channel,
            "PTY allocation",
            Some(&mut initial_output),
            false,
        )
        .await?;
        let mut notice = None;
        if forward_x11 {
            match crate::x11::X11Forward::discover().await {
                Ok(forward) => {
                    *connection.x11.lock() = Some(forward.clone());
                    let accepted = forward.request(&channel).await.is_ok()
                        && await_channel_request(
                            &mut channel,
                            "X11 forwarding",
                            Some(&mut initial_output),
                            false,
                        )
                        .await
                        .is_ok();
                    if !accepted {
                        forward.stop();
                        connection.x11.lock().take();
                        notice = Some("The SSH server declined X11 forwarding.");
                    }
                }
                Err(message) => notice = Some(message),
            }
        }
        match command {
            Some(command) => {
                let exec_result = async {
                    channel.exec(true, command).await.map_err(|error| {
                        CoreError::Transport(format!("exec request failed: {error}"))
                    })?;
                    await_channel_request(
                        &mut channel,
                        "shell command",
                        Some(&mut initial_output),
                        true,
                    )
                    .await
                }
                .await;
                if let Err(err) = exec_result {
                    if allow_shell_fallback {
                        debug!(
                            "SSH shell integration exec rejected ({err}); falling back to interactive shell"
                        );
                        channel.request_shell(true).await.map_err(|error| {
                            CoreError::Transport(format!("shell request failed: {error}"))
                        })?;
                        await_channel_request(
                            &mut channel,
                            "interactive shell",
                            Some(&mut initial_output),
                            true,
                        )
                        .await?;
                    } else {
                        return Err(err);
                    }
                }
            }
            None => {
                channel.request_shell(true).await.map_err(|error| {
                    CoreError::Transport(format!("shell request failed: {error}"))
                })?;
                await_channel_request(
                    &mut channel,
                    "interactive shell",
                    Some(&mut initial_output),
                    true,
                )
                .await?;
            }
        }
        Ok((channel, notice, initial_output))
    }

    fn from_channel(
        connection: SshConnectionHandle,
        channel: russh::Channel<client::Msg>,
        tokio_handle: &TokioHandle,
        forward_x11: bool,
        notice: Option<&'static str>,
        initial_output: Vec<Bytes>,
    ) -> Self {
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<SshCommand>(SSH_CMD_CAPACITY);
        let (output_tx, output_rx) = mpsc::channel::<TransportOutput>(SSH_OUTPUT_CAPACITY);
        let closed = Arc::new(AtomicBool::new(false));
        let task_closed = Arc::clone(&closed);
        let shell_connection = connection.clone();
        let close_signal = CancellationToken::new();
        let stop_shell = close_signal.clone();

        tokio_handle.spawn(async move {
            let connection = shell_connection;
            let mut channel = channel;
            let mut exit_code: Option<i32> = None;
            if let Some(notice) = notice {
                let _ = output_tx.try_send(TransportOutput::Data(Bytes::from(format!("\r\n{notice}\r\n"))));
            }
            for chunk in initial_output {
                if output_tx.send(TransportOutput::Data(chunk)).await.is_err() {
                    break;
                }
            }

            let pump = async {
              loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(SshCommand::Write(data)) => {
                                if let Err(err) = channel.data(&data[..]).await {
                                    debug!("SSH channel write error: {err}");
                                    break;
                                }
                            }
                            Some(SshCommand::Resize(new_size)) => {
                                let _ = channel.window_change(
                                    u32::from(new_size.cols.max(1)),
                                    u32::from(new_size.rows.max(1)),
                                    u32::from(new_size.cols.saturating_mul(new_size.cell_width)),
                                    u32::from(new_size.rows.saturating_mul(new_size.cell_height)),
                                ).await;
                            }
                            None => break,
                        }
                    }
                    msg = channel.wait() => {
                        match msg {
                            Some(ChannelMsg::Data { data }) => {
                                if output_tx.send(TransportOutput::Data(Bytes::copy_from_slice(&data))).await.is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::ExtendedData { data, .. }) => {
                                if output_tx.send(TransportOutput::Data(Bytes::copy_from_slice(&data))).await.is_err() {
                                    break;
                                }
                            }
                            Some(ChannelMsg::ExitStatus { exit_status }) => {
                                exit_code = Some(exit_status as i32);
                            }
                            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                                trace!("SSH channel closed");
                                break;
                            }
                            _ => {}
                        }
                    }
                }
              }
            };
            tokio::select! {
                _ = stop_shell.cancelled() => {}
                _ = pump => {}
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                let _ = channel.eof().await;
                let _ = channel.close().await;
            }).await;

            if forward_x11 && let Some(forward) = connection.x11.lock().take() {
                forward.stop();
            }
            task_closed.store(true, Ordering::Release);
            tokio::select! {
                _ = stop_shell.cancelled() => {}
                _ = output_tx.send(TransportOutput::Exited(exit_code)) => {}
            }
        });

        Self {
            connection,
            cmd_tx,
            output_rx: StdMutex::new(Some(output_rx)),
            closed,
            close_signal,
        }
    }

    /// Verify the connection route without requesting a PTY or shell and without saving trust.
    pub async fn test_connection(
        opts: SshConnectOptions,
        route: SshRoute,
        attempt: &SshAttempt,
    ) -> Result<(), SshFailure> {
        let connection = authenticate_route(&opts, route, attempt, true).await?;
        let _ = tokio::time::timeout(Duration::from_secs(2), connection.disconnect_route()).await;
        Ok(())
    }

    /// Authenticate along a resolved SSH route and return the multi-channel handle
    /// without opening an interactive PTY/shell (for background MCP/SFTP/RemoteOps pools).
    pub async fn connect_handle(
        opts: SshConnectOptions,
        route: SshRoute,
        attempt: &SshAttempt,
    ) -> Result<SshConnectionHandle, SshFailure> {
        authenticate_route(&opts, route, attempt, false).await
    }

    /// Access the underlying multi-channel `SshConnectionHandle` (for Wave 3 SFTP / Wave 4 Monitor).
    pub fn connection_handle(&self) -> SshConnectionHandle {
        self.connection.clone()
    }
}

async fn await_channel_request(
    channel: &mut russh::Channel<client::Msg>,
    request: &str,
    mut buffered: Option<&mut Vec<Bytes>>,
    accept_early_data: bool,
) -> CoreResult<()> {
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Success => return Ok(()),
            ChannelMsg::Failure => {
                return Err(CoreError::Transport(format!(
                    "SSH server rejected {request}"
                )));
            }
            ChannelMsg::Eof | ChannelMsg::Close => {
                return Err(CoreError::Transport(format!(
                    "SSH channel closed while waiting for {request}"
                )));
            }
            ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                if let Some(output) = buffered.as_deref_mut() {
                    output.push(Bytes::copy_from_slice(&data));
                }
                if accept_early_data {
                    return Ok(());
                }
            }
            // Servers may send asynchronous channel notifications (e.g. WindowAdjusted,
            // XonXoff) before replying with ChannelMsg::Success.
            _ => {}
        }
    }
    Err(CoreError::Transport(format!(
        "SSH channel ended before {request} succeeded"
    )))
}

pub(crate) async fn authenticate_route(
    opts: &SshConnectOptions,
    route: SshRoute,
    attempt: &SshAttempt,
    test_only: bool,
) -> Result<SshConnectionHandle, SshFailure> {
    let total_hops = route.endpoints.len();
    let mut hops: Vec<SshConnectionHandle> = Vec::with_capacity(total_hops);
    for (index, endpoint) in route.endpoints.into_iter().enumerate() {
        let hop = index + 1;
        let preferred =
            crate::preferred_ssh_algorithms(&endpoint.algorithms, endpoint.legacy_algorithms)
                .expect("the SSH route validated these algorithms");
        let config = Arc::new(client::Config {
            preferred,
            inactivity_timeout: Some(Duration::from_secs(3600)),
            keepalive_interval: (endpoint.keepalive_secs != 0)
                .then(|| Duration::from_secs(endpoint.keepalive_secs.max(5))),
            keepalive_max: 3,
            ..client::Config::default()
        });
        let x11 = X11State::default();
        let remote_forwards = RemoteForwardState::default();
        let handler = SshClientHandler {
            host: endpoint.hostname.clone(),
            port: endpoint.port,
            host_key_store: opts.host_key_store.clone(),
            challenge_cb: opts.host_key_cb.clone(),
            check_openssh_known_hosts: opts.check_openssh_known_hosts,
            test_only,
            cancellation: attempt.cancellation(),
            x11: x11.clone(),
            remote_forwards: remote_forwards.clone(),
        };
        let mut handle = if let Some(parent) = hops.last() {
            let channel = attempt
                .run(
                    hop,
                    total_hops,
                    SshStage::Forward,
                    parent.open_direct_tcpip(&endpoint.hostname, endpoint.port, "127.0.0.1", 0),
                )
                .await?;
            attempt
                .run(
                    hop,
                    total_hops,
                    SshStage::VerifyHost,
                    client::connect_stream(config, channel.into_stream(), handler),
                )
                .await?
        } else {
            let stream = attempt
                .run(
                    hop,
                    total_hops,
                    SshStage::Dial,
                    crate::tunnel::dial_tcp_with_proxy(
                        &endpoint.hostname,
                        endpoint.port,
                        route.proxy.as_ref(),
                    ),
                )
                .await?;
            attempt
                .run(
                    hop,
                    total_hops,
                    SshStage::VerifyHost,
                    client::connect_stream(config, stream, handler),
                )
                .await?
        };
        attempt
            .run(
                hop,
                total_hops,
                SshStage::Authenticate,
                authenticate(&mut handle, &endpoint, opts.auth_prompt_cb.as_ref()),
            )
            .await?;
        hops.push(SshConnectionHandle::new(
            handle,
            x11,
            remote_forwards,
            endpoint.file_transfer_protocol,
        ));
    }
    let mut connection = hops.pop().expect("SSH route has a destination");
    connection.jump_connections = hops;
    Ok(connection)
}

impl TerminalTransport for SshTransport {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        self.cmd_tx
            .try_send(SshCommand::Write(data.to_vec()))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    CoreError::Transport("SSH input queue is full".to_string())
                }
                mpsc::error::TrySendError::Closed(_) => CoreError::TransportClosed,
            })
    }

    fn write_stream<'a>(&'a self, data: &'a [u8]) -> pipit_core::transport::StreamWrite<'a> {
        Box::pin(async move {
            if self.closed.load(Ordering::Acquire) {
                return Err(CoreError::TransportClosed);
            }
            self.cmd_tx
                .send(SshCommand::Write(data.to_vec()))
                .await
                .map_err(|_| CoreError::TransportClosed)
        })
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        if size.cols == 0 || size.rows == 0 {
            return Err(CoreError::InvalidDimensions {
                cols: size.cols,
                rows: size.rows,
            });
        }
        self.cmd_tx
            .try_send(SshCommand::Resize(size))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    CoreError::Transport("SSH resize queue is full".to_string())
                }
                mpsc::error::TrySendError::Closed(_) => CoreError::TransportClosed,
            })
    }

    fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
        self.output_rx.lock().ok()?.take()
    }

    fn close(&self) -> CoreResult<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.close_signal.cancel();
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "SSH"
    }
}

impl Drop for SshTransport {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

// ---------------------------------------------------------------------------
// Authentication Pipeline (Password / Private Key / macOS SSH Agent / Prompt)
// ---------------------------------------------------------------------------

async fn authenticate(
    handle: &mut client::Handle<SshClientHandler>,
    cfg: &SshHostConfig,
    prompt_cb: Option<&AuthPromptCallback>,
) -> CoreResult<()> {
    let user = cfg.username.as_str();
    let result = match &cfg.auth {
        AuthMethod::Password { password } => handle
            .authenticate_password(user, password.expose())
            .await
            .map_err(|e| CoreError::Transport(format!("SSH password auth error: {e}")))?,
        AuthMethod::PrivateKey {
            private_key_pem,
            passphrase,
        } => {
            authenticate_private_key_pem(
                handle,
                cfg,
                private_key_pem.expose(),
                passphrase.as_ref().map(|p| p.expose()),
                prompt_cb,
            )
            .await?
        }
        AuthMethod::PrivateKeyFile { path, passphrase } => {
            let expanded = expand_tilde_path(path);
            let metadata = tokio::fs::metadata(&expanded)
                .await
                .map_err(|e| CoreError::Transport(format!("read key file {path}: {e}")))?;
            if metadata.len() > 256 * 1024 {
                return Err(CoreError::Transport(format!(
                    "private key file {path} exceeds 256 KiB limit"
                )));
            }
            let pem = Zeroizing::new(
                tokio::fs::read_to_string(&expanded)
                    .await
                    .map_err(|e| CoreError::Transport(format!("read key file {path}: {e}")))?,
            );
            authenticate_private_key_pem(
                handle,
                cfg,
                pem.as_str(),
                passphrase.as_ref().map(|p| p.expose()),
                prompt_cb,
            )
            .await?
        }
        AuthMethod::Agent => {
            if let Some(result) = try_authenticate_agent(handle, user, cfg.totp.is_some()).await? {
                result
            } else {
                return authenticate_interactively(handle, cfg, prompt_cb).await;
            }
        }
        AuthMethod::Prompt => {
            return authenticate_interactively(handle, cfg, prompt_cb).await;
        }
        AuthMethod::CredentialRef { .. } => {
            return Err(CoreError::Transport(
                "CredentialRef must be resolved by VaultService before connecting".to_string(),
            ));
        }
    };
    finish_authentication(handle, cfg, result, prompt_cb).await
}

async fn authenticate_interactively(
    handle: &mut client::Handle<SshClientHandler>,
    cfg: &SshHostConfig,
    prompt_cb: Option<&AuthPromptCallback>,
) -> CoreResult<()> {
    let mut availability = handle
        .authenticate_none(&cfg.username)
        .await
        .map_err(|error| CoreError::Transport(error.to_string()))?;
    if matches!(&availability, AuthResult::Failure { remaining_methods } if remaining_methods.contains(&MethodKind::Password))
        && let Some(prompt) = prompt_cb
    {
        availability = authenticate_via_prompt(handle, cfg, prompt).await?;
    }
    finish_authentication(handle, cfg, availability, prompt_cb).await
}

async fn finish_authentication(
    handle: &mut client::Handle<SshClientHandler>,
    cfg: &SshHostConfig,
    result: AuthResult,
    prompt_cb: Option<&AuthPromptCallback>,
) -> CoreResult<()> {
    match result {
        AuthResult::Success => Ok(()),
        AuthResult::Failure { remaining_methods }
            if remaining_methods.contains(&MethodKind::KeyboardInteractive)
                && (cfg.totp.is_some() || prompt_cb.is_some()) =>
        {
            authenticate_keyboard_interactive(handle, cfg, prompt_cb).await
        }
        _ => Err(CoreError::Transport("SSH authentication rejected".into())),
    }
}

async fn authenticate_keyboard_interactive(
    handle: &mut client::Handle<SshClientHandler>,
    cfg: &SshHostConfig,
    prompt_cb: Option<&AuthPromptCallback>,
) -> CoreResult<()> {
    let mut reply = handle
        .authenticate_keyboard_interactive_start(&cfg.username, None)
        .await
        .map_err(|error| CoreError::Transport(error.to_string()))?;
    let mut supplied_otp = false;
    let mut supplied_password = false;
    for _ in 0..8 {
        let prompts = match reply {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => break,
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } if prompts.len() <= 12 => {
                prompts
            }
            _ => break,
        };
        let mut responses = Vec::with_capacity(prompts.len());
        for prompt in prompts {
            let message: String = prompt
                .prompt
                .chars()
                .filter(|ch| !ch.is_control())
                .take(256)
                .collect();
            if message.trim().is_empty() {
                responses.push(String::new());
            } else if !prompt.echo
                && !supplied_otp
                && let Some(totp) = &cfg.totp
                && is_otp_challenge(&message)
            {
                responses.push(crate::generate_totp_code(totp)?);
                supplied_otp = true;
            } else if !prompt.echo
                && !supplied_password
                && message
                    .trim()
                    .trim_end_matches(':')
                    .eq_ignore_ascii_case("password")
                && let AuthMethod::Password { password } = &cfg.auth
            {
                responses.push(password.expose().to_owned());
                supplied_password = true;
            } else {
                let callback = prompt_cb.ok_or_else(|| {
                    CoreError::Transport("Keyboard-interactive prompt requires confirmation".into())
                })?;
                let response = callback(AuthPromptRequest {
                    host: cfg.hostname.clone(),
                    port: cfg.port,
                    username: cfg.username.clone(),
                    kind: AuthPromptKind::KeyboardInteractive,
                    message: Some(message),
                })
                .await
                .ok_or_else(|| {
                    CoreError::Transport("Keyboard-interactive authentication cancelled".into())
                })?;
                responses.push(response.secret.expose().to_owned());
            }
        }
        reply = handle
            .authenticate_keyboard_interactive_respond(responses)
            .await
            .map_err(|error| CoreError::Transport(error.to_string()))?;
    }
    if matches!(reply, KeyboardInteractiveAuthResponse::Success) {
        return Ok(());
    }
    Err(CoreError::Transport(
        "SSH keyboard-interactive authentication rejected".into(),
    ))
}

fn is_otp_challenge(message: &str) -> bool {
    let normalized = message.trim().trim_end_matches(':').to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "otp"
            | "totp"
            | "passcode"
            | "verification code"
            | "one-time password"
            | "one-time code"
            | "authentication code"
    )
}

async fn authenticate_private_key_pem(
    handle: &mut client::Handle<SshClientHandler>,
    cfg: &SshHostConfig,
    pem: &str,
    passphrase: Option<&str>,
    prompt_cb: Option<&AuthPromptCallback>,
) -> CoreResult<AuthResult> {
    let key = match decode_secret_key(pem, passphrase) {
        Ok(k) => k,
        Err(_) if passphrase.is_none() => {
            let cb = prompt_cb.ok_or_else(|| {
                CoreError::Transport("encrypted private key requires passphrase".to_string())
            })?;
            let resp = (cb)(AuthPromptRequest {
                host: cfg.hostname.clone(),
                port: cfg.port,
                username: cfg.username.clone(),
                kind: AuthPromptKind::KeyPassphrase,
                message: Some("Enter passphrase for SSH private key".to_string()),
            })
            .await
            .ok_or_else(|| CoreError::Transport("passphrase prompt cancelled".to_string()))?;
            decode_secret_key(pem, Some(resp.secret.expose()))
                .map_err(|e| CoreError::Transport(format!("failed to decrypt private key: {e}")))?
        }
        Err(e) => {
            return Err(CoreError::Transport(format!(
                "failed to decode private key: {e}"
            )));
        }
    };

    let hash_alg = match key.algorithm() {
        ssh_key::Algorithm::Rsa { .. } => handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
            .or(Some(HashAlg::Sha512)),
        _ => None,
    };

    let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
    handle
        .authenticate_publickey(&cfg.username, key_with_alg)
        .await
        .map_err(|e| CoreError::Transport(format!("SSH publickey auth error: {e}")))
}

async fn try_authenticate_agent(
    handle: &mut client::Handle<SshClientHandler>,
    user: &str,
    totp_configured: bool,
) -> CoreResult<Option<AuthResult>> {
    #[cfg(unix)]
    {
        let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_env().await else {
            return Ok(None);
        };
        let Ok(identities) = agent.request_identities().await else {
            return Ok(None);
        };
        let rsa_hash = handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
            .or(Some(HashAlg::Sha512));

        for pubkey in identities {
            let hash_alg = match pubkey.algorithm() {
                ssh_key::Algorithm::Rsa { .. } => rsa_hash,
                _ => None,
            };
            if let Ok(result) = handle
                .authenticate_publickey_with(user, pubkey, hash_alg, &mut agent)
                .await
                && (result.success() || (totp_configured && offers_keyboard_interactive(&result)))
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }
    #[cfg(windows)]
    {
        const WINDOWS_SSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";
        let Ok(mut agent) =
            russh::keys::agent::client::AgentClient::connect_named_pipe(WINDOWS_SSH_AGENT_PIPE)
                .await
        else {
            return Ok(None);
        };
        let Ok(identities) = agent.request_identities().await else {
            return Ok(None);
        };
        let rsa_hash = handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
            .or(Some(HashAlg::Sha512));

        for pubkey in identities {
            let hash_alg = match pubkey.algorithm() {
                ssh_key::Algorithm::Rsa { .. } => rsa_hash,
                _ => None,
            };
            if let Ok(result) = handle
                .authenticate_publickey_with(user, pubkey, hash_alg, &mut agent)
                .await
                && (result.success() || (totp_configured && offers_keyboard_interactive(&result)))
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (handle, user, totp_configured);
        Ok(None)
    }
}

fn offers_keyboard_interactive(result: &AuthResult) -> bool {
    matches!(result, AuthResult::Failure { remaining_methods } if remaining_methods.contains(&MethodKind::KeyboardInteractive))
}

async fn authenticate_via_prompt(
    handle: &mut client::Handle<SshClientHandler>,
    cfg: &SshHostConfig,
    cb: &AuthPromptCallback,
) -> CoreResult<AuthResult> {
    let resp = (cb)(AuthPromptRequest {
        host: cfg.hostname.clone(),
        port: cfg.port,
        username: cfg.username.clone(),
        kind: AuthPromptKind::Password,
        message: Some(format!(
            "Password for {}@{}:{}",
            cfg.username, cfg.hostname, cfg.port
        )),
    })
    .await
    .ok_or_else(|| CoreError::Transport("authentication cancelled".to_string()))?;

    handle
        .authenticate_password(&cfg.username, resp.secret.expose())
        .await
        .map_err(|e| CoreError::Transport(format!("SSH password auth error: {e}")))
}

/// Compute OpenSSH-standard `SHA256:...` fingerprint from a base64-encoded public key blob.
pub fn compute_sha256_fingerprint(public_key_base64: &str) -> String {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(public_key_base64)
        .unwrap_or_else(|_| public_key_base64.as_bytes().to_vec());
    let digest = Sha256::digest(&raw);
    let b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest);
    format!("SHA256:{b64}")
}

/// Optional read-only lookup of standard `~/.ssh/known_hosts` for plaintext (non-hashed) host entries.
///
/// Scans all matching entries for `(host, port)` so hosts with multiple key types (e.g. both
/// `ssh-rsa` and `ssh-ed25519` lines) do not trigger false-positive MITM mismatches.
fn lookup_openssh_known_hosts(
    host: &str,
    port: u16,
    expected_key_type: &str,
    expected_pubkey_b64: &str,
) -> Option<StoredHostKey> {
    let path = dirs::home_dir()?.join(".ssh").join("known_hosts");
    let content = std::fs::read_to_string(path).ok()?;
    let bracketed = format!("[{host}]:{port}");

    let mut same_type_fallback: Option<StoredHostKey> = None;
    let mut first_host_fallback: Option<StoredHostKey> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('@') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hosts_field) = parts.next() else {
            continue;
        };
        let Some(key_type) = parts.next() else {
            continue;
        };
        let Some(pubkey_b64) = parts.next() else {
            continue;
        };

        let matches = hosts_field.split(',').any(|entry| {
            if port == 22 {
                entry == host || entry == bracketed
            } else {
                entry == bracketed
            }
        });
        if !matches {
            continue;
        }

        let candidate = StoredHostKey {
            key_type: key_type.to_string(),
            public_key_base64: pubkey_b64.to_string(),
            fingerprint_sha256: compute_sha256_fingerprint(pubkey_b64),
        };
        if pubkey_b64 == expected_pubkey_b64 {
            return Some(candidate);
        }
        if key_type == expected_key_type && same_type_fallback.is_none() {
            same_type_fallback = Some(candidate);
        } else if first_host_fallback.is_none() {
            first_host_fallback = Some(candidate);
        }
    }
    same_type_fallback.or(first_host_fallback)
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    mod external_sftp;

    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::atomic::AtomicUsize;

    use parking_lot::Mutex;
    use pipit_core::SecretText;
    use russh::keys::{Algorithm, PrivateKey, ssh_key::LineEnding};
    use russh::server::{self, Auth, Msg, Server as _, Session};
    use russh::{Channel, ChannelId};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    use super::*;

    #[derive(Default)]
    struct MemoryHostKeyStore {
        entries: Mutex<HashMap<(String, u16), StoredHostKey>>,
    }

    impl HostKeyStore for MemoryHostKeyStore {
        fn lookup(&self, host: &str, port: u16) -> Option<StoredHostKey> {
            self.entries.lock().get(&(host.to_string(), port)).cloned()
        }

        fn save(&self, host: &str, port: u16, key: StoredHostKey) -> CoreResult<()> {
            self.entries.lock().insert((host.to_string(), port), key);
            Ok(())
        }
    }

    #[derive(Clone)]
    struct MockServerState {
        expected_password: String,
        expected_pubkey_b64: Option<String>,
        auth_attempts: Arc<AtomicUsize>,
        last_window_size: Arc<Mutex<Option<(u32, u32)>>>,
        forward_to_port: Option<u16>,
        shell_requests: Arc<AtomicUsize>,
        pty_requests: Arc<AtomicUsize>,
        exec_requests: Arc<AtomicUsize>,
        #[cfg(target_os = "macos")]
        scp_enabled: Arc<AtomicBool>,
        keyboard_interactive: Arc<AtomicBool>,
        send_async_channel_notices: Arc<AtomicBool>,
        reject_exec: Arc<AtomicBool>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_enabled: Arc<AtomicBool>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_stalled: Arc<AtomicBool>,
        #[cfg(target_os = "macos")]
        real_exec_enabled: Arc<AtomicBool>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_exec_enabled: Arc<AtomicBool>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_readonly: Arc<AtomicBool>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_only: Arc<AtomicBool>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_upload: Arc<Mutex<Option<external_sftp::UploadFixture>>>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_subsystems: Arc<AtomicUsize>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_directory_closes: Arc<AtomicUsize>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_file_operations: Arc<AtomicUsize>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        sftp_session_ends: Arc<AtomicUsize>,
    }

    struct MockSshServer {
        state: MockServerState,
    }

    impl server::Server for MockSshServer {
        type Handler = MockServerHandler;

        fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
            MockServerHandler {
                state: self.state.clone(),
                forwarded_channels: std::collections::HashSet::new(),
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                subsystem_channels: HashMap::new(),
            }
        }
    }

    struct MockServerHandler {
        state: MockServerState,
        forwarded_channels: std::collections::HashSet<ChannelId>,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        subsystem_channels: HashMap<ChannelId, Channel<Msg>>,
    }

    impl server::Handler for MockServerHandler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            self.state.auth_attempts.fetch_add(1, Ordering::SeqCst);
            if self.state.keyboard_interactive.load(Ordering::Relaxed) {
                return Ok(Auth::Reject {
                    proceed_with_methods: Some([MethodKind::KeyboardInteractive].as_slice().into()),
                });
            }
            if user == "tester" && password == self.state.expected_password {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                })
            }
        }

        async fn auth_keyboard_interactive<'a>(
            &'a mut self,
            user: &str,
            _: &str,
            response: Option<server::Response<'a>>,
        ) -> Result<Auth, Self::Error> {
            if !self.state.keyboard_interactive.load(Ordering::Relaxed) || user != "tester" {
                return Ok(Auth::Reject {
                    proceed_with_methods: None,
                });
            }
            if let Some(mut response) = response {
                let expected = crate::generate_totp_code(&fixture_otp()).unwrap();
                let code_ok = response
                    .next()
                    .is_some_and(|code| code.as_ref() == expected.as_bytes());
                let answer_ok = response
                    .next()
                    .is_some_and(|answer| answer.as_ref() == b"fixture-confirmation");
                return Ok(if code_ok && answer_ok && response.next().is_none() {
                    Auth::Accept
                } else {
                    Auth::Reject {
                        proceed_with_methods: None,
                    }
                });
            }
            Ok(Auth::Partial {
                name: "Fixture keyboard-interactive".into(),
                instructions: "".into(),
                prompts: vec![
                    ("Verification code:".into(), false),
                    ("Security answer:".into(), false),
                ]
                .into(),
            })
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            public_key: &ssh_key::PublicKey,
        ) -> Result<Auth, Self::Error> {
            self.state.auth_attempts.fetch_add(1, Ordering::SeqCst);
            if user == "tester"
                && self.state.expected_pubkey_b64.as_deref()
                    == Some(public_key.public_key_base64().as_str())
            {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                })
            }
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<Msg>,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if self.state.sftp_enabled.load(Ordering::Relaxed) {
                self.subsystem_channels.insert(channel.id(), channel);
                return Ok(true);
            }
            drop(channel);
            Ok(true)
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        async fn subsystem_request(
            &mut self,
            channel: ChannelId,
            name: &str,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            use std::process::Stdio;
            use tokio::process::Command;

            let Some(ssh_channel) = self
                .subsystem_channels
                .remove(&channel)
                .filter(|_| name == "sftp")
            else {
                session.channel_failure(channel)?;
                return Ok(());
            };
            #[cfg(target_os = "macos")]
            if self.state.scp_enabled.load(Ordering::Relaxed)
                && !self.state.sftp_stalled.load(Ordering::Relaxed)
            {
                session.channel_failure(channel)?;
                return Ok(());
            }
            if self.state.sftp_upload.lock().is_some() {
                self.state.sftp_subsystems.fetch_add(1, Ordering::SeqCst);
                self.forwarded_channels.insert(channel);
                session.channel_success(channel)?;
                russh_sftp::server::run(
                    ssh_channel.into_stream(),
                    external_sftp::UploadServer::new(self.state.clone()),
                )
                .await;
                return Ok(());
            }
            if self.state.sftp_only.load(Ordering::Relaxed) {
                self.state.sftp_subsystems.fetch_add(1, Ordering::SeqCst);
                self.forwarded_channels.insert(channel);
                session.channel_success(channel)?;
                russh_sftp::server::run(
                    ssh_channel.into_stream(),
                    external_sftp::SftpOnly::new(self.state.clone()),
                )
                .await;
                return Ok(());
            }
            if self.state.sftp_stalled.load(Ordering::Relaxed) {
                self.subsystem_channels.insert(channel, ssh_channel);
                session.channel_success(channel)?;
                return Ok(());
            }
            let program = std::env::var_os("PIPIT_TEST_SFTP_SERVER")
                .unwrap_or_else(|| "/usr/libexec/sftp-server".into());
            let mut command = Command::new(program);
            if self.state.sftp_readonly.load(Ordering::Relaxed) {
                command.arg("-R");
            }
            let mut process = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            let mut pipes = tokio::io::join(
                process.stdout.take().unwrap(),
                process.stdin.take().unwrap(),
            );
            self.forwarded_channels.insert(channel);
            session.channel_success(channel)?;
            tokio::spawn(async move {
                let mut stream = ssh_channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut pipes, &mut stream).await;
                drop(pipes);
                let _ = process.wait().await;
            });
            Ok(())
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host_to_connect: &str,
            port_to_connect: u32,
            _originator_address: &str,
            _originator_port: u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            let Some(port) = self.state.forward_to_port else {
                return Ok(false);
            };
            if host_to_connect != "127.0.0.1" || port_to_connect != u32::from(port) {
                return Ok(false);
            }
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
            self.forwarded_channels.insert(channel.id());
            tokio::spawn(async move {
                let mut forwarded = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut forwarded).await;
            });
            Ok(true)
        }

        async fn pty_request(
            &mut self,
            channel: ChannelId,
            _term: &str,
            col_width: u32,
            row_height: u32,
            _pix_width: u32,
            _pix_height: u32,
            _modes: &[(russh::Pty, u32)],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.state.pty_requests.fetch_add(1, Ordering::SeqCst);
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if self.state.sftp_only.load(Ordering::Relaxed) {
                session.channel_failure(channel)?;
                return Ok(());
            }
            *self.state.last_window_size.lock() = Some((col_width, row_height));
            if self
                .state
                .send_async_channel_notices
                .load(Ordering::Relaxed)
            {
                session.xon_xoff_request(channel, true)?;
            }
            session.channel_success(channel)?;
            Ok(())
        }

        async fn exec_request(
            &mut self,
            channel: ChannelId,
            _data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.state.exec_requests.fetch_add(1, Ordering::SeqCst);
            #[cfg(target_os = "macos")]
            if self.state.scp_enabled.load(Ordering::Relaxed)
                && _data == SFTP_SERVER_COMMAND.as_bytes()
            {
                session.channel_failure(channel)?;
                return Ok(());
            }
            #[cfg(target_os = "macos")]
            if self.state.scp_enabled.load(Ordering::Relaxed)
                && _data != SFTP_SERVER_COMMAND.as_bytes()
            {
                let ssh_channel = self.subsystem_channels.remove(&channel).unwrap();
                self.forwarded_channels.insert(channel);
                session.channel_success(channel)?;
                external_sftp::run_scp_fixture(ssh_channel, session.handle(), _data).await;
                return Ok(());
            }
            #[cfg(target_os = "macos")]
            if self.state.real_exec_enabled.load(Ordering::Relaxed)
                && _data != SFTP_SERVER_COMMAND.as_bytes()
            {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let cmd = String::from_utf8_lossy(_data).into_owned();
                let mut ssh_channel = self.subsystem_channels.remove(&channel).unwrap();
                self.forwarded_channels.insert(channel);
                let handle = session.handle();
                session.channel_success(channel)?;
                tokio::spawn(async move {
                    let mut child = match tokio::process::Command::new("/bin/sh")
                        .arg("-c")
                        .arg(&cmd)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                    {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = handle
                                .extended_data(channel, 1, e.to_string().as_bytes().into())
                                .await;
                            let _ = handle.exit_status_request(channel, 127).await;
                            let _ = handle.close(channel).await;
                            return;
                        }
                    };
                    let mut stdin = child.stdin.take();
                    let mut stdout = child.stdout.take().unwrap();
                    let mut stderr = child.stderr.take().unwrap();
                    let handle_out = handle.clone();
                    let out_task = tokio::spawn(async move {
                        let mut buf = [0u8; 32 * 1024];
                        loop {
                            match stdout.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if handle_out.data(channel, buf[..n].into()).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    let handle_err = handle.clone();
                    let err_task = tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        loop {
                            match stderr.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if handle_err
                                        .extended_data(channel, 1, buf[..n].into())
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    loop {
                        tokio::select! {
                            msg = ssh_channel.wait() => {
                                match msg {
                                    Some(ChannelMsg::Data { data }) => {
                                        if let Some(si) = &mut stdin {
                                            if si.write_all(&data).await.is_err() {
                                                stdin = None;
                                            }
                                        }
                                    }
                                    Some(ChannelMsg::Eof) => {
                                        drop(stdin.take());
                                    }
                                    Some(ChannelMsg::Close) | None => {
                                        drop(stdin.take());
                                        break;
                                    }
                                    Some(_) => {}
                                }
                            }
                            status = child.wait() => {
                                drop(stdin.take());
                                let code = status.ok().and_then(|s| s.code()).unwrap_or(1) as u32;
                                let _ = out_task.await;
                                let _ = err_task.await;
                                let _ = handle.exit_status_request(channel, code).await;
                                let _ = handle.eof(channel).await;
                                let _ = handle.close(channel).await;
                                return;
                            }
                        }
                    }
                    drop(stdin);
                    let status = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(1) as u32;
                    let _ = out_task.await;
                    let _ = err_task.await;
                    let _ = handle.exit_status_request(channel, status).await;
                    let _ = handle.eof(channel).await;
                    let _ = handle.close(channel).await;
                });
                return Ok(());
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if self.state.sftp_exec_enabled.load(Ordering::Relaxed)
                && _data == SFTP_SERVER_COMMAND.as_bytes()
            {
                let ssh_channel = self.subsystem_channels.remove(&channel).unwrap();
                self.forwarded_channels.insert(channel);
                session.channel_success(channel)?;
                russh_sftp::server::run(
                    ssh_channel.into_stream(),
                    external_sftp::SftpOnly::new(self.state.clone()),
                )
                .await;
                return Ok(());
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if self.state.sftp_only.load(Ordering::Relaxed) {
                session.channel_failure(channel)?;
                return Ok(());
            }
            if self.state.reject_exec.load(Ordering::Relaxed) {
                session.channel_failure(channel)?;
                return Ok(());
            }
            session.channel_success(channel)?;
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.state.shell_requests.fetch_add(1, Ordering::SeqCst);
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if self.state.sftp_only.load(Ordering::Relaxed) {
                session.channel_failure(channel)?;
                return Ok(());
            }
            if self
                .state
                .send_async_channel_notices
                .load(Ordering::Relaxed)
            {
                session.xon_xoff_request(channel, true)?;
                session.data(channel, b"EARLY_BANNER\r\n".as_slice().into())?;
            }
            session.channel_success(channel)?;
            session.data(channel, b"MOCK_SSH_READY\r\n".as_slice().into())?;
            Ok(())
        }

        async fn window_change_request(
            &mut self,
            _channel: ChannelId,
            col_width: u32,
            row_height: u32,
            _pix_width: u32,
            _pix_height: u32,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            *self.state.last_window_size.lock() = Some((col_width, row_height));
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if self.forwarded_channels.contains(&channel) {
                return Ok(());
            }
            if data == b"exit\n" {
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
            } else {
                // Echo back with prefix
                let mut reply = b"ECHO:".to_vec();
                reply.extend_from_slice(data);
                session.data(channel, reply.into())?;
            }
            Ok(())
        }
    }

    async fn spawn_mock_server(expected_pubkey_b64: Option<String>) -> (u16, MockServerState) {
        spawn_mock_hop(expected_pubkey_b64, None, "secret-pass").await
    }

    async fn spawn_mock_hop(
        expected_pubkey_b64: Option<String>,
        forward_to_port: Option<u16>,
        password: &str,
    ) -> (u16, MockServerState) {
        let server_key = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519).unwrap();
        let config = Arc::new(server::Config {
            keys: vec![server_key],
            ..server::Config::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = MockServerState {
            expected_password: password.to_owned(),
            expected_pubkey_b64,
            auth_attempts: Arc::new(AtomicUsize::new(0)),
            last_window_size: Arc::new(Mutex::new(None)),
            forward_to_port,
            shell_requests: Arc::new(AtomicUsize::new(0)),
            pty_requests: Arc::new(AtomicUsize::new(0)),
            exec_requests: Arc::new(AtomicUsize::new(0)),
            #[cfg(target_os = "macos")]
            scp_enabled: Arc::new(AtomicBool::new(false)),
            keyboard_interactive: Arc::new(AtomicBool::new(false)),
            send_async_channel_notices: Arc::new(AtomicBool::new(false)),
            reject_exec: Arc::new(AtomicBool::new(false)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_enabled: Arc::new(AtomicBool::new(false)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_stalled: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "macos")]
            real_exec_enabled: Arc::new(AtomicBool::new(false)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_exec_enabled: Arc::new(AtomicBool::new(false)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_readonly: Arc::new(AtomicBool::new(false)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_only: Arc::new(AtomicBool::new(false)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_upload: Arc::new(Mutex::new(None)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_subsystems: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_directory_closes: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_file_operations: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            sftp_session_ends: Arc::new(AtomicUsize::new(0)),
        };
        let mut srv = MockSshServer {
            state: state.clone(),
        };
        tokio::spawn(async move {
            let _ = srv.run_on_socket(config, &listener).await;
        });
        (port, state)
    }

    fn password_target(port: u16, password: &str) -> SshHostConfig {
        let mut config = SshHostConfig::new("127.0.0.1", port, "tester");
        config.auth = AuthMethod::Password {
            password: SecretText::new(password),
        };
        config
    }

    fn fixture_otp() -> pipit_core::TotpConfig {
        pipit_core::TotpConfig {
            secret: SecretText::new("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"),
            digits: 6,
            step_secs: 3600,
        }
    }

    #[tokio::test]
    async fn one_shot_rejects_interactive_auth_before_dialing() {
        let mut prompt = password_target(1, "fixture");
        prompt.auth = AuthMethod::Prompt;
        let mut totp = password_target(1, "fixture");
        totp.totp = Some(fixture_otp());

        for config in [prompt, totp] {
            let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
            let options = handshake_options(
                config,
                Arc::new(MemoryHostKeyStore::default()),
                Arc::new(|_| panic!("interactive host-key callback must not run")),
            );
            let result =
                crate::probe_linux_metrics_once(options, route, &CancellationToken::new()).await;
            assert!(matches!(
                result,
                Err(crate::OneShotProbeError::RequiresInteractiveSession)
            ));
        }
    }

    #[tokio::test]
    async fn one_shot_rejects_an_unknown_key_before_authentication() {
        let (port, server) = spawn_mock_server(None).await;
        let config = password_target(port, "secret-pass");
        let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
        let options = handshake_options(
            config,
            Arc::new(MemoryHostKeyStore::default()),
            Arc::new(|_| panic!("interactive host-key callback must not run")),
        );
        let result =
            crate::probe_linux_metrics_once(options, route, &CancellationToken::new()).await;
        assert!(matches!(
            result,
            Err(crate::OneShotProbeError::UntrustedHostKey)
        ));
        assert_eq!(server.auth_attempts.load(Ordering::Relaxed), 0);
        assert_eq!(server.shell_requests.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn keyboard_interactive_uses_totp_only_for_the_otp_prompt() {
        let (port, server) = spawn_mock_server(None).await;
        server.keyboard_interactive.store(true, Ordering::Relaxed);
        let mut config = password_target(port, "secret-pass");
        config.totp = Some(fixture_otp());
        let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
        let mut options = handshake_options(
            config,
            Arc::new(MemoryHostKeyStore::default()),
            Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
        );
        let count = Arc::new(AtomicUsize::new(0));
        let prompts = count.clone();
        options.auth_prompt_cb = Some(Arc::new(move |request| {
            assert_eq!(request.kind, AuthPromptKind::KeyboardInteractive);
            assert_eq!(request.message.as_deref(), Some("Security answer:"));
            prompts.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                Some(AuthPromptResponse {
                    secret: SecretText::new("fixture-confirmation"),
                    save_to_vault: false,
                })
            })
        }));
        SshTransport::test_connection(options, route, &SshAttempt::new(|_| {}))
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert_eq!(server.shell_requests.load(Ordering::Relaxed), 0);
    }

    fn handshake_options(
        config: SshHostConfig,
        store: Arc<MemoryHostKeyStore>,
        host_key_cb: HostKeyChallengeCallback,
    ) -> SshConnectOptions {
        SshConnectOptions {
            config,
            initial_size: TerminalSize::new(80, 24),
            host_key_store: store,
            host_key_cb,
            auth_prompt_cb: None,
            check_openssh_known_hosts: false,
            shell_integration: false,
        }
    }

    #[tokio::test]
    async fn two_bastions_share_test_and_live_route_and_the_auxiliary_channel_outlives_the_shell() {
        let (target_port, target_server) = spawn_mock_hop(None, None, "target-secret").await;
        let (inner_port, inner_server) =
            spawn_mock_hop(None, Some(target_port), "inner-secret").await;
        let (outer_port, outer_server) =
            spawn_mock_hop(None, Some(inner_port), "outer-secret").await;
        let (outer_id, inner_id) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let mut config = password_target(target_port, "target-secret");
        config.proxy_jump = vec![
            pipit_core::ProxyJumpSpec::HostId(outer_id),
            pipit_core::ProxyJumpSpec::HostId(inner_id),
        ];
        let route = || {
            SshRoute::resolve(config.clone(), |jump| match jump {
                pipit_core::ProxyJumpSpec::HostId(id) if *id == outer_id => {
                    Ok(password_target(outer_port, "outer-secret"))
                }
                pipit_core::ProxyJumpSpec::HostId(id) if *id == inner_id => {
                    Ok(password_target(inner_port, "inner-secret"))
                }
                other => inline_jump(other),
            })
            .unwrap()
        };
        let store = Arc::new(MemoryHostKeyStore::default());
        let checked_ports = Arc::new(Mutex::new(Vec::new()));
        let callback: HostKeyChallengeCallback = {
            let checked = checked_ports.clone();
            Arc::new(move |challenge| {
                let HostKeyChallenge::Unknown { port, .. } = challenge else {
                    panic!("expected a new host key");
                };
                checked.lock().push(port);
                Box::pin(async { HostKeyDecision::TrustAndSave })
            })
        };

        SshTransport::test_connection(
            handshake_options(config.clone(), store.clone(), callback.clone()),
            route(),
            &SshAttempt::new(|_| {}),
        )
        .await
        .unwrap();
        assert!(store.entries.lock().is_empty());
        assert_eq!(target_server.shell_requests.load(Ordering::SeqCst), 0);

        let transport = SshTransport::connect_on_route(
            handshake_options(config.clone(), store.clone(), callback),
            route(),
            &SshAttempt::new(|_| {}),
            &TokioHandle::current(),
        )
        .await
        .unwrap();
        assert_eq!(
            *checked_ports.lock(),
            [
                outer_port,
                inner_port,
                target_port,
                outer_port,
                inner_port,
                target_port
            ]
        );
        assert_eq!(store.entries.lock().len(), 3);
        for server in [&outer_server, &inner_server, &target_server] {
            assert_eq!(server.auth_attempts.load(Ordering::SeqCst), 2);
        }
        assert_eq!(target_server.shell_requests.load(Ordering::SeqCst), 1);
        let auxiliary = transport.connection_handle();
        let mut output = transport.take_output_rx().unwrap();
        transport.close().unwrap();
        drop(transport);
        timeout(Duration::from_secs(3), async {
            while output.recv().await.is_some() {}
            assert!(auxiliary.open_session_channel().await.is_ok());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ssh_pane_can_attach_another_shell_without_replacing_its_output_stream() {
        let (port, _) = spawn_mock_server(None).await;
        let store = Arc::new(MemoryHostKeyStore::default());
        let shell = crate::SshShell::new(TerminalSize::new(80, 24));
        let mut output = shell.take_output_rx().unwrap();
        for input in [b"first attachment\n".as_slice(), b"second attachment\n"] {
            let options = handshake_options(
                password_target(port, "secret-pass"),
                store.clone(),
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustAndSave })),
            );
            let transport = SshTransport::connect(options, &TokioHandle::current())
                .await
                .unwrap();
            let (detached, code) = tokio::sync::oneshot::channel();
            shell
                .attach(
                    uuid::Uuid::new_v4(),
                    Arc::new(transport),
                    &TokioHandle::current(),
                    move |status| {
                        let _ = detached.send(status);
                    },
                )
                .unwrap();
            shell.write(input).unwrap();
            shell.write(b"exit\n").unwrap();
            timeout(Duration::from_secs(5), async {
                let mut text = Vec::new();
                while let Some(item) = output.recv().await {
                    match item {
                        TransportOutput::Data(chunk) => text.extend_from_slice(&chunk),
                        TransportOutput::Detached => break,
                        TransportOutput::Exited(_) => panic!("detach must preserve the stream"),
                    }
                }
                assert!(text.windows(input.len()).any(|slice| slice == input));
                assert_eq!(code.await.unwrap(), Some(0));
            })
            .await
            .unwrap();
        }
        shell.close().unwrap();
        assert!(
            timeout(Duration::from_secs(5), output.recv())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn sftp_queue_remembers_original_host_and_keeps_files_safe_after_shell_closes() {
        use crate::{
            ConflictPolicy, TransferJob, TransferManager, TransferOperation, TransferState,
            TransferTarget,
        };
        use pipit_core::{SessionDestination, SessionId};

        async fn wait_for_finished(manager: &TransferManager, address: &str) -> TransferJob {
            timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(job) = manager
                        .list()
                        .into_iter()
                        .find(|job| job.target.destination.address == address)
                        && !job.state.is_active()
                    {
                        return job;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("SFTP job finishes")
        }

        let mut connections = Vec::new();
        for name in ["A", "B"] {
            let (port, server) = spawn_mock_server(None).await;
            server.sftp_enabled.store(true, Ordering::Relaxed);
            let transport = SshTransport::connect(
                handshake_options(
                    password_target(port, "secret-pass"),
                    Arc::new(MemoryHostKeyStore::default()),
                    Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
                ),
                &TokioHandle::current(),
            )
            .await
            .unwrap();
            let target = TransferTarget {
                session: SessionId::new(),
                title: name.to_owned(),
                destination: SessionDestination {
                    host_profile_id: Some(uuid::Uuid::new_v4()),
                    address: format!("tester@127.0.0.1:{port}"),
                    temporary_ssh: false,
                },
            };
            connections.push((transport, target, server));
        }
        let (transport_a, target_a, server_a) = connections.remove(0);
        let (transport_b, target_b, server_b) = connections.remove(0);
        let connection_a = transport_a.connection_handle();
        let connection_b = transport_b.connection_handle();
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("local");
        let destination_a = temp.path().join("A").join("file.txt");
        let destination_b = temp.path().join("B").join("file.txt");
        for path in [&destination_a, &destination_b] {
            std::fs::create_dir(path.parent().unwrap()).unwrap();
        }
        std::fs::write(&local, b"new contents").unwrap();
        std::fs::write(&destination_b, b"old contents").unwrap();
        let history = temp.path().join("transfers.json");
        let manager = Arc::new(TransferManager::open(
            history.clone(),
            1,
            TokioHandle::current(),
        ));
        let upload = |path: &std::path::Path| TransferOperation::Upload {
            local: local.clone(),
            remote: path.to_str().unwrap().to_owned(),
        };
        manager.enqueue(target_a.clone(), &connection_a, [upload(&destination_a)]);
        manager.enqueue(target_b.clone(), &connection_b, [upload(&destination_b)]);
        transport_a.close().unwrap();
        drop(transport_a);
        drop(connection_a);
        let finished_a = wait_for_finished(&manager, &target_a.destination.address).await;
        assert!(
            matches!(
                finished_a.state,
                TransferState::Completed { warning: None, .. }
            ),
            "{:?}",
            finished_a.state
        );
        assert_eq!(std::fs::read(&destination_a).unwrap(), b"new contents");
        let conflict = wait_for_finished(&manager, &target_b.destination.address).await;
        assert_eq!(conflict.state, TransferState::Conflict);
        assert_eq!(std::fs::read(&destination_b).unwrap(), b"old contents");
        assert!(!manager.restart(
            conflict.id,
            &target_a,
            connection_b.clone(),
            Some(ConflictPolicy::Overwrite),
            false
        ));
        assert!(manager.restart(
            conflict.id,
            &target_b,
            connection_b.clone(),
            Some(ConflictPolicy::KeepBoth),
            false
        ));
        let kept_both = wait_for_finished(&manager, &target_b.destination.address).await;
        assert_eq!(kept_both.id, conflict.id);
        assert!(
            matches!(
                kept_both.state,
                TransferState::Completed { warning: None, .. }
            ),
            "{:?}",
            kept_both.state
        );
        assert_eq!(
            std::fs::read(match kept_both.state {
                TransferState::Completed { destination, .. } => {
                    assert!(destination.ends_with(".txt") && destination.contains("file_"));
                    destination
                }
                _ => unreachable!(),
            })
            .unwrap(),
            b"new contents"
        );
        assert_eq!(std::fs::read(&destination_b).unwrap(), b"old contents");
        manager.enqueue(target_b.clone(), &connection_b, [upload(&destination_b)]);
        let conflict = wait_for_finished(&manager, &target_b.destination.address).await;
        assert!(manager.restart(
            conflict.id,
            &target_b,
            connection_b.clone(),
            Some(ConflictPolicy::Overwrite),
            false
        ));
        let overwritten = wait_for_finished(&manager, &target_b.destination.address).await;
        assert!(
            matches!(
                overwritten.state,
                TransferState::Completed { warning: None, .. }
            ),
            "{:?}",
            overwritten.state
        );
        assert_eq!(std::fs::read(&destination_b).unwrap(), b"new contents");
        let downloaded = temp.path().join("saved.txt");
        manager.enqueue(
            target_b.clone(),
            &connection_b,
            [TransferOperation::Download {
                remote: destination_b.to_str().unwrap().to_owned(),
                local: downloaded.clone(),
                size: 12,
            }],
        );
        let download = wait_for_finished(&manager, &target_b.destination.address).await;
        assert!(
            matches!(
                download.state,
                TransferState::Completed { warning: None, .. }
            ),
            "{:?}",
            download.state
        );
        assert_eq!(std::fs::read(downloaded).unwrap(), b"new contents");
        assert_eq!(server_a.auth_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(server_b.auth_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read_dir(destination_a.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            std::fs::read_dir(destination_b.parent().unwrap())
                .unwrap()
                .count(),
            2
        );
        assert_eq!(
            TransferManager::open(history, 1, TokioHandle::current())
                .list()
                .len(),
            4
        );

        let service = crate::SftpService::from_ssh(&connection_b).await.unwrap();
        let path = destination_b.to_str().unwrap();
        let first = service.read_text(path).await.unwrap();
        assert_eq!(first.text, "new contents");
        let (saved, _) = service
            .save_text(
                path,
                "editor saved",
                crate::RemoteEditPolicy::IfUnchanged(first.revision),
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap();
        std::fs::write(&destination_b, b"another active editor").unwrap();
        let conflict = service
            .save_text(
                path,
                "stale document",
                crate::RemoteEditPolicy::IfUnchanged(saved),
                tokio_util::sync::CancellationToken::new(),
            )
            .await;
        assert!(matches!(conflict, Err(crate::TransferError::RemoteChanged)));
        assert_eq!(
            std::fs::read(&destination_b).unwrap(),
            b"another active editor"
        );
        assert_eq!(
            std::fs::read_dir(destination_b.parent().unwrap())
                .unwrap()
                .count(),
            2
        );

        use std::os::unix::fs::PermissionsExt;
        let key = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519).unwrap();
        let public = format!("ssh-ed25519 {}", key.public_key().public_key_base64());
        let synthetic_home = temp.path().join("test-account");
        std::fs::create_dir(&synthetic_home).unwrap();
        let home = synthetic_home.to_str().unwrap();
        assert!(service.deploy_public_key_at(home, &public).await.unwrap());
        assert!(!service.deploy_public_key_at(home, &public).await.unwrap());
        let ssh = synthetic_home.join(".ssh");
        let authorized = ssh.join("authorized_keys");
        assert_eq!(std::fs::read_to_string(&authorized).unwrap().trim(), public);
        assert_eq!(ssh.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(
            authorized.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );

        server_b.sftp_stalled.store(true, Ordering::Relaxed);
        let denied_path = destination_b.with_file_name("denied.txt");
        manager.enqueue(
            target_b.clone(),
            &connection_b,
            [upload(&denied_path), upload(&denied_path)],
        );
        let timed_out = wait_for_finished(&manager, &target_b.destination.address).await;
        assert!(
            matches!(timed_out.state, TransferState::Failed(ref error) if error.contains("opening SFTP timed out")),
            "{:?}",
            timed_out.state
        );
        server_b.sftp_stalled.store(false, Ordering::Relaxed);
        server_b.sftp_readonly.store(true, Ordering::Relaxed);
        assert!(manager.restart(timed_out.id, &target_b, connection_b, None, false));
        let denied = wait_for_finished(&manager, &target_b.destination.address).await;
        assert!(
            matches!(denied.state, TransferState::Failed(ref error) if error.to_ascii_lowercase().contains("permission denied")),
            "{:?}",
            denied.state
        );
        assert!(!denied_path.exists());
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[tokio::test]
    async fn sftp_queue_uploads_nested_and_empty_directories_and_keeps_both_on_conflict() {
        use crate::{
            ConflictPolicy, TransferJob, TransferManager, TransferOperation, TransferState,
            TransferTarget,
        };
        use pipit_core::{SessionDestination, SessionId};

        if cfg!(windows) && std::env::var_os("PIPIT_TEST_SFTP_SERVER").is_none() {
            return;
        }

        async fn wait_for_finished(manager: &TransferManager) -> TransferJob {
            timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(job) = manager.list().into_iter().next()
                        && !job.state.is_active()
                    {
                        return job;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("SFTP job finishes")
        }

        let (port, server) = spawn_mock_server(None).await;
        server.sftp_enabled.store(true, Ordering::Relaxed);
        let transport = SshTransport::connect(
            handshake_options(
                password_target(port, "secret-pass"),
                Arc::new(MemoryHostKeyStore::default()),
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
            ),
            &TokioHandle::current(),
        )
        .await
        .unwrap();
        let connection = transport.connection_handle();
        let target = TransferTarget {
            session: SessionId::new(),
            title: "SFTP fixture".into(),
            destination: SessionDestination {
                host_profile_id: None,
                address: format!("tester@127.0.0.1:{port}"),
                temporary_ssh: true,
            },
        };
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("local");
        std::fs::create_dir_all(local.join("nested").join("empty")).unwrap();
        std::fs::write(local.join("nested").join("data.txt"), b"first").unwrap();
        std::fs::write(local.join("root.txt"), b"second").unwrap();
        let remote_parent = temp.path().join("remote");
        let existing = remote_parent.join("folder");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("original.txt"), b"original").unwrap();
        let manager = Arc::new(TransferManager::open(
            temp.path().join("transfers.json"),
            1,
            TokioHandle::current(),
        ));
        let mut uploads = manager.subscribe_uploads();
        let remote = existing.to_str().unwrap().replace('\\', "/");
        manager.enqueue(
            target.clone(),
            &connection,
            [TransferOperation::UploadDirectory { local, remote }],
        );
        let conflict = wait_for_finished(&manager).await;
        assert_eq!(conflict.state, TransferState::Conflict);
        assert_eq!(std::fs::read_dir(&remote_parent).unwrap().count(), 1);

        assert!(manager.restart(
            conflict.id,
            &target,
            connection.clone(),
            Some(ConflictPolicy::KeepBoth),
            false,
        ));
        let job = wait_for_finished(&manager).await;
        assert!(
            matches!(job.state, TransferState::Completed { warning: None, .. }),
            "{:?}",
            job.state
        );
        assert_eq!((job.bytes_done, job.bytes_total), (11, 11));
        let (_, refreshed_path) = uploads.try_recv().unwrap();
        assert_eq!(
            refreshed_path,
            remote_parent.to_str().unwrap().replace('\\', "/")
        );
        let TransferState::Completed { destination, .. } = job.state else {
            unreachable!()
        };
        let copied = std::path::PathBuf::from(destination);
        assert!(
            copied
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("folder_")
        );
        assert_eq!(std::fs::read(copied.join("root.txt")).unwrap(), b"second");
        assert_eq!(
            std::fs::read(copied.join("nested").join("data.txt")).unwrap(),
            b"first"
        );
        assert!(copied.join("nested").join("empty").is_dir());
        assert_eq!(
            std::fs::read(existing.join("original.txt")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read_dir(&remote_parent).unwrap().count(), 2);

        let downloads = Arc::new(TransferManager::open(
            temp.path().join("downloads.json"),
            1,
            TokioHandle::current(),
        ));
        let mut refreshed = downloads.subscribe_downloads();
        let dest = temp.path().join("local");
        downloads.enqueue(
            target.clone(),
            &connection,
            [TransferOperation::DownloadDirectory {
                local: dest.clone(),
                remote: copied.to_str().unwrap().replace('\\', "/"),
            }],
        );
        let conflict = wait_for_finished(&downloads).await;
        assert_eq!(conflict.state, TransferState::Conflict);
        assert!(downloads.restart(
            conflict.id,
            &target,
            connection.clone(),
            Some(ConflictPolicy::KeepBoth),
            false
        ));
        let done = wait_for_finished(&downloads).await;
        assert!(
            matches!(done.state, TransferState::Completed { warning: None, .. }),
            "{:?}",
            done.state
        );
        assert_eq!((done.bytes_done, done.bytes_total), (11, 11));
        assert_eq!(refreshed.try_recv().unwrap(), temp.path());
        let TransferState::Completed { destination, .. } = done.state else {
            unreachable!()
        };
        let received = std::path::PathBuf::from(destination);
        assert!(
            received
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("local_")
        );
        assert!(received.join("nested/empty").is_dir());
        assert_eq!(
            std::fs::read(received.join("nested/data.txt")).unwrap(),
            b"first"
        );
        assert_eq!(std::fs::read(received.join("root.txt")).unwrap(), b"second");
        let service = crate::SftpService::from_ssh(&connection).await.unwrap();
        let overwrite = crate::sftp::TransferCopy::new(
            Default::default(),
            Default::default(),
            ConflictPolicy::Overwrite,
        );
        let total = std::sync::atomic::AtomicU64::new(0);
        let existing_path = existing.to_str().unwrap().replace('\\', "/");
        service
            .upload_directory(&received, &existing_path, &overwrite, &total)
            .await
            .unwrap();
        assert!(!existing.join("original.txt").exists());
        assert_eq!(std::fs::read(existing.join("root.txt")).unwrap(), b"second");
        std::fs::write(dest.join("old"), b"old").unwrap();
        service
            .download_directory(&existing_path, &dest, &overwrite, &total)
            .await
            .unwrap();
        assert!(!dest.join("old").exists());
        assert!(dest.join("nested/empty").is_dir());
        // Two already waiting conflicts must resolve together, never across batches.
        for policy in [
            ConflictPolicy::Overwrite,
            ConflictPolicy::KeepBoth,
            ConflictPolicy::Skip,
        ] {
            let batch = Arc::new(TransferManager::open(
                temp.path().join(format!("batch-{policy:?}.json")),
                1,
                TokioHandle::current(),
            ));
            let operation = |name: &str| TransferOperation::Download {
                local: dest.join(name),
                remote: format!("{existing_path}/{name}"),
                size: 0,
            };
            batch.enqueue(
                target.clone(),
                &connection,
                [operation("root.txt"), operation("nested/data.txt")],
            );
            batch.enqueue(target.clone(), &connection, [operation("root.txt")]);
            let wait = || async {
                timeout(Duration::from_secs(10), async {
                    while batch.list().iter().any(|j| j.state.is_active()) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap()
            };
            wait().await;
            let jobs = batch.list();
            assert!(
                jobs.iter()
                    .all(|j| j.state == TransferState::Conflict && j.bytes_done == 0)
            );
            let selected = jobs
                .iter()
                .find(|j| j.operation.filename() == "data.txt")
                .unwrap();
            if policy == ConflictPolicy::Skip {
                batch.skip_conflict(selected.id, true);
            } else {
                assert!(batch.restart(
                    selected.id,
                    &target,
                    connection.clone(),
                    Some(policy),
                    true
                ));
            }
            wait().await;
            for job in batch.list() {
                if job.batch != selected.batch {
                    assert_eq!(job.state, TransferState::Conflict);
                } else if policy == ConflictPolicy::Skip {
                    assert_eq!(job.state, TransferState::Skipped);
                } else {
                    assert!(
                        matches!(job.state, TransferState::Completed { .. }),
                        "{:?}",
                        job.state
                    );
                }
            }
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dest, copied.join("link")).unwrap();
            let service = crate::SftpService::from_ssh(&connection).await.unwrap();
            let rejected = temp.path().join("rejected");
            let copy = crate::sftp::TransferCopy::new(
                Default::default(),
                Default::default(),
                ConflictPolicy::Ask,
            );
            assert!(
                service
                    .download_directory(
                        copied.to_str().unwrap(),
                        &rejected,
                        &copy,
                        &std::sync::atomic::AtomicU64::new(0)
                    )
                    .await
                    .is_err()
            );
            assert!(!rejected.exists());
            assert!(
                !std::fs::read_dir(temp.path()).unwrap().any(|e| e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part"))
            );
        }
    }

    #[tokio::test]
    async fn canceled_host_key_prompt_and_rejected_bastion_never_reach_target_authentication() {
        let (target_port, target_server) = spawn_mock_server(None).await;
        let (jump_port, jump_server) = spawn_mock_hop(None, Some(target_port), "correct").await;
        let mut config = password_target(target_port, "secret-pass");
        config
            .proxy_jump
            .push(pipit_core::ProxyJumpSpec::HostId(uuid::Uuid::new_v4()));
        let route = || {
            SshRoute::resolve(config.clone(), |_| Ok(password_target(jump_port, "wrong"))).unwrap()
        };
        let store = Arc::new(MemoryHostKeyStore::default());
        let attempt = SshAttempt::new(|_| {});
        let cancel_at_key: HostKeyChallengeCallback = {
            let attempt = attempt.clone();
            Arc::new(move |_| {
                attempt.cancel();
                Box::pin(async { HostKeyDecision::TrustAndSave })
            })
        };
        let failure = SshTransport::test_connection(
            handshake_options(config.clone(), store.clone(), cancel_at_key),
            route(),
            &attempt,
        )
        .await
        .unwrap_err();
        assert_eq!(failure.kind, crate::SshFailureKind::Cancelled);
        assert_eq!(failure.progress.stage, SshStage::VerifyHost);
        assert!(store.entries.lock().is_empty());
        assert_eq!(jump_server.auth_attempts.load(Ordering::SeqCst), 0);

        let failure = SshTransport::test_connection(
            handshake_options(
                config.clone(),
                store,
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
            ),
            route(),
            &SshAttempt::new(|_| {}),
        )
        .await
        .unwrap_err();
        assert_eq!(failure.progress.stage, SshStage::Authenticate);
        assert_eq!(failure.progress.hop, 1);
        assert_eq!(target_server.auth_attempts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn authenticates_to_socks_before_establishing_ssh() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (target_port, target_server) = spawn_mock_server(None).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let proxy = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 4];
            stream.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 2, 0, 2]);
            stream.write_all(&[5, 2]).await.unwrap();
            let mut credentials = [0; 13];
            stream.read_exact(&mut credentials).await.unwrap();
            assert_eq!(&credentials, b"\x01\x05proxy\x05hello");
            stream.write_all(&[1, 0]).await.unwrap();
            let mut request = [0; 16];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..14], b"\x05\x01\x00\x03\x09127.0.0.1");
            assert_eq!(&request[14..], &target_port.to_be_bytes());
            let mut remote = tokio::net::TcpStream::connect(("127.0.0.1", target_port))
                .await
                .unwrap();
            stream
                .write_all(b"\x05\x00\x00\x03\x05bound\x00\x16")
                .await
                .unwrap();
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut remote).await;
        });
        let mut config = password_target(target_port, "secret-pass");
        config.proxy = Some(pipit_core::SshProxyConfig::Socks5 {
            host: "127.0.0.1".to_string(),
            port: proxy_port,
            username: Some("proxy".to_string()),
            password: Some(SecretText::new("hello")),
        });
        let route = SshRoute::resolve(config.clone(), inline_jump).unwrap();
        SshTransport::test_connection(
            handshake_options(
                config,
                Arc::new(MemoryHostKeyStore::default()),
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
            ),
            route,
            &SshAttempt::new(|_| {}),
        )
        .await
        .unwrap();
        assert_eq!(target_server.auth_attempts.load(Ordering::SeqCst), 1);
        timeout(Duration::from_secs(3), proxy)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn ssh_tofu_password_echo_resize_and_exit() {
        let (port, srv_state) = spawn_mock_server(None).await;
        let store = Arc::new(MemoryHostKeyStore::default());
        let saw_unknown = Arc::new(AtomicBool::new(false));
        let saw_unknown_cb = Arc::clone(&saw_unknown);

        let challenge_cb: HostKeyChallengeCallback = Arc::new(move |ch| {
            let flag = Arc::clone(&saw_unknown_cb);
            Box::pin(async move {
                assert!(matches!(ch, HostKeyChallenge::Unknown { .. }));
                flag.store(true, Ordering::SeqCst);
                HostKeyDecision::TrustAndSave
            })
        });

        let mut cfg = SshHostConfig::new("127.0.0.1", port, "tester");
        cfg.auth = AuthMethod::Password {
            password: SecretText::new("secret-pass"),
        };

        let transport = SshTransport::connect(
            SshConnectOptions {
                config: cfg,
                initial_size: TerminalSize::new(80, 24),
                host_key_store: store.clone(),
                host_key_cb: challenge_cb,
                auth_prompt_cb: None,
                check_openssh_known_hosts: false,
                shell_integration: false,
            },
            &tokio::runtime::Handle::current(),
        )
        .await
        .expect("SSH connect");

        assert!(saw_unknown.load(Ordering::SeqCst));
        assert!(store.lookup("127.0.0.1", port).is_some());

        let mut rx = transport.take_output_rx().expect("output rx");
        transport.write(b"ping").unwrap();
        transport.resize(TerminalSize::new(120, 40)).unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(*srv_state.last_window_size.lock(), Some((120, 40)));

        transport.write(b"exit\n").unwrap();

        let mut collected = String::new();
        let mut exited = None;
        timeout(Duration::from_secs(5), async {
            while let Some(item) = rx.recv().await {
                match item {
                    TransportOutput::Data(b) => collected.push_str(&String::from_utf8_lossy(&b)),
                    TransportOutput::Exited(code) => {
                        exited = code;
                        break;
                    }
                    TransportOutput::Detached => unreachable!("a single SSH shell does not detach"),
                }
            }
        })
        .await
        .expect("SSH session finishes cleanly");

        assert!(collected.contains("MOCK_SSH_READY"));
        assert!(collected.contains("ECHO:ping"));
        assert_eq!(exited, Some(0));
    }

    #[tokio::test]
    async fn ssh_host_key_mismatch_aborts_before_any_credentials_sent() {
        let (port, srv_state) = spawn_mock_server(None).await;
        let store = Arc::new(MemoryHostKeyStore::default());
        store
            .save(
                "127.0.0.1",
                port,
                StoredHostKey {
                    key_type: "ssh-ed25519".to_string(),
                    public_key_base64: "AAAABOGUSKEY==".to_string(),
                    fingerprint_sha256: "SHA256:bogus".to_string(),
                },
            )
            .unwrap();

        let saw_mismatch = Arc::new(AtomicBool::new(false));
        let saw_mismatch_cb = Arc::clone(&saw_mismatch);
        let challenge_cb: HostKeyChallengeCallback = Arc::new(move |ch| {
            let flag = Arc::clone(&saw_mismatch_cb);
            Box::pin(async move {
                assert!(matches!(ch, HostKeyChallenge::Mismatch { .. }));
                flag.store(true, Ordering::SeqCst);
                HostKeyDecision::Reject
            })
        });

        let mut cfg = SshHostConfig::new("127.0.0.1", port, "tester");
        cfg.auth = AuthMethod::Password {
            password: SecretText::new("secret-pass"),
        };

        let result = SshTransport::connect(
            SshConnectOptions {
                config: cfg,
                initial_size: TerminalSize::new(80, 24),
                host_key_store: store,
                host_key_cb: challenge_cb,
                auth_prompt_cb: None,
                check_openssh_known_hosts: false,
                shell_integration: false,
            },
            &tokio::runtime::Handle::current(),
        )
        .await;

        assert!(result.is_err());
        assert!(saw_mismatch.load(Ordering::SeqCst));
        assert_eq!(
            srv_state.auth_attempts.load(Ordering::SeqCst),
            0,
            "ZERO auth attempts may reach the server on host-key mismatch!"
        );
    }

    #[tokio::test]
    async fn ssh_host_key_mismatch_trust_and_save_replaces_pin_and_connects() {
        let (port, srv_state) = spawn_mock_server(None).await;
        let store = Arc::new(MemoryHostKeyStore::default());
        store
            .save(
                "127.0.0.1",
                port,
                StoredHostKey {
                    key_type: "ssh-ed25519".to_string(),
                    public_key_base64: "AAAABOGUSKEY==".to_string(),
                    fingerprint_sha256: "SHA256:bogus".to_string(),
                },
            )
            .unwrap();

        let saw_mismatch = Arc::new(AtomicBool::new(false));
        let saw_mismatch_cb = Arc::clone(&saw_mismatch);
        let challenge_cb: HostKeyChallengeCallback = Arc::new(move |ch| {
            let flag = Arc::clone(&saw_mismatch_cb);
            Box::pin(async move {
                assert!(matches!(ch, HostKeyChallenge::Mismatch { .. }));
                flag.store(true, Ordering::SeqCst);
                HostKeyDecision::TrustAndSave
            })
        });

        let transport = SshTransport::connect(
            SshConnectOptions {
                config: password_target(port, "secret-pass"),
                initial_size: TerminalSize::new(80, 24),
                host_key_store: store.clone(),
                host_key_cb: challenge_cb,
                auth_prompt_cb: None,
                check_openssh_known_hosts: false,
                shell_integration: false,
            },
            &TokioHandle::current(),
        )
        .await
        .expect("trusting the changed host key should connect");

        assert!(saw_mismatch.load(Ordering::SeqCst));
        assert_eq!(srv_state.auth_attempts.load(Ordering::SeqCst), 1);
        let stored = store.lookup("127.0.0.1", port).expect("stored host key");
        assert_ne!(stored.public_key_base64, "AAAABOGUSKEY==");
        assert_ne!(stored.fingerprint_sha256, "SHA256:bogus");
        transport.close().unwrap();
    }

    #[tokio::test]
    async fn ssh_host_key_mismatch_trust_once_connects_without_replacing_pin() {
        let (port, srv_state) = spawn_mock_server(None).await;
        let store = Arc::new(MemoryHostKeyStore::default());
        store
            .save(
                "127.0.0.1",
                port,
                StoredHostKey {
                    key_type: "ssh-ed25519".to_string(),
                    public_key_base64: "AAAABOGUSKEY==".to_string(),
                    fingerprint_sha256: "SHA256:bogus".to_string(),
                },
            )
            .unwrap();

        let challenge_cb: HostKeyChallengeCallback = Arc::new(|ch| {
            Box::pin(async move {
                assert!(matches!(ch, HostKeyChallenge::Mismatch { .. }));
                HostKeyDecision::TrustOnce
            })
        });

        let transport = SshTransport::connect(
            SshConnectOptions {
                config: password_target(port, "secret-pass"),
                initial_size: TerminalSize::new(80, 24),
                host_key_store: store.clone(),
                host_key_cb: challenge_cb,
                auth_prompt_cb: None,
                check_openssh_known_hosts: false,
                shell_integration: false,
            },
            &TokioHandle::current(),
        )
        .await
        .expect("trusting the changed host key for one session should connect");

        assert_eq!(srv_state.auth_attempts.load(Ordering::SeqCst), 1);
        let stored = store.lookup("127.0.0.1", port).expect("stored host key");
        assert_eq!(stored.public_key_base64, "AAAABOGUSKEY==");
        assert_eq!(stored.fingerprint_sha256, "SHA256:bogus");
        transport.close().unwrap();
    }

    #[tokio::test]
    async fn ssh_encrypted_ed25519_private_key_auth() {
        let client_key = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519).unwrap();
        let pub_b64 = client_key.public_key().public_key_base64();
        let encrypted_key = client_key
            .encrypt(&mut rand::rngs::OsRng, b"key-passphrase-42")
            .unwrap();
        let pem = encrypted_key
            .to_openssh(LineEnding::LF)
            .unwrap()
            .to_string();

        let (port, _srv_state) = spawn_mock_server(Some(pub_b64)).await;
        let store = Arc::new(MemoryHostKeyStore::default());
        let challenge_cb: HostKeyChallengeCallback =
            Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce }));

        let mut cfg = SshHostConfig::new("127.0.0.1", port, "tester");
        cfg.auth = AuthMethod::PrivateKey {
            private_key_pem: SecretText::new(pem),
            passphrase: Some(SecretText::new("key-passphrase-42")),
        };

        let transport = SshTransport::connect(
            SshConnectOptions {
                config: cfg,
                initial_size: TerminalSize::new(80, 24),
                host_key_store: store,
                host_key_cb: challenge_cb,
                auth_prompt_cb: None,
                check_openssh_known_hosts: false,
                shell_integration: false,
            },
            &tokio::runtime::Handle::current(),
        )
        .await
        .expect("SSH encrypted Ed25519 key auth succeeds");

        transport.close().unwrap();
    }

    #[tokio::test]
    async fn ssh_open_channel_handles_async_notices_early_data_and_exec_fallback() {
        let (port, srv_state) = spawn_mock_server(None).await;
        srv_state
            .send_async_channel_notices
            .store(true, Ordering::Relaxed);
        srv_state.reject_exec.store(true, Ordering::Relaxed);

        let store = Arc::new(MemoryHostKeyStore::default());
        let challenge_cb: HostKeyChallengeCallback =
            Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce }));
        let cfg = password_target(port, "secret-pass");

        let transport = SshTransport::connect(
            SshConnectOptions {
                config: cfg,
                initial_size: TerminalSize::new(80, 24),
                host_key_store: store,
                host_key_cb: challenge_cb,
                auth_prompt_cb: None,
                check_openssh_known_hosts: false,
                shell_integration: true,
            },
            &tokio::runtime::Handle::current(),
        )
        .await
        .expect("interactive shell should succeed despite async notices and rejected exec");

        let mut rx = transport.take_output_rx().expect("output rx");
        transport.write(b"exit\n").unwrap();

        let mut collected = String::new();
        timeout(Duration::from_secs(5), async {
            while let Some(item) = rx.recv().await {
                match item {
                    TransportOutput::Data(b) => collected.push_str(&String::from_utf8_lossy(&b)),
                    TransportOutput::Exited(_) => break,
                    TransportOutput::Detached => unreachable!(),
                }
            }
        })
        .await
        .expect("SSH session finishes cleanly");

        assert!(collected.contains("EARLY_BANNER"));
        assert!(collected.contains("MOCK_SSH_READY"));
        assert_eq!(srv_state.shell_requests.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn single_file_upload_resumes_and_invalidates_and_cancels_cleanly() {
        use crate::{
            ConflictPolicy, FileFingerprint, SftpService, TransferCheckpoint, TransferCopy,
            TransferError, TransferOutcome, UploadFileCheckpoint,
        };

        let (port, server) = spawn_mock_server(None).await;
        server.sftp_enabled.store(true, Ordering::Relaxed);
        let transport = SshTransport::connect(
            handshake_options(
                password_target(port, "secret-pass"),
                Arc::new(MemoryHostKeyStore::default()),
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
            ),
            &TokioHandle::current(),
        )
        .await
        .unwrap();
        let connection = transport.connection_handle();
        let service = SftpService::from_ssh(&connection).await.unwrap();

        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("big_upload.bin");
        let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &payload).unwrap();
        let fp = FileFingerprint::from_std_metadata(&std::fs::metadata(&src).unwrap());

        let remote_dir = temp.path().join("remote");
        std::fs::create_dir_all(&remote_dir).unwrap();
        let remote_dest = remote_dir.join("big_upload.bin");
        let remote_part = remote_dir.join(".pipit-resume-test.part");

        // Seed a partial remote .part file matching the first 96 KiB.
        let prefix = 96 * 1024;
        std::fs::write(&remote_part, &payload[..prefix]).unwrap();

        let mut opts = TransferCopy::new(
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            CancellationToken::new(),
            ConflictPolicy::Ask,
        );
        opts.resume = Some(crate::sftp::ResumeControl {
            checkpoint: Some(TransferCheckpoint::UploadFile(UploadFileCheckpoint {
                remote_part: remote_part.to_str().unwrap().to_owned(),
                source: fp,
                offset: prefix as u64,
            })),
            pause: Arc::new(AtomicBool::new(false)),
            on_checkpoint: None,
        });

        let outcome = service
            .upload(&src, remote_dest.to_str().unwrap(), &opts)
            .await
            .unwrap();
        assert!(matches!(outcome, TransferOutcome::Committed { .. }));
        assert_eq!(std::fs::read(&remote_dest).unwrap(), payload);
        assert!(!remote_part.exists());

        // Modified source must return InvalidCheckpoint and remove stale .part.
        let stale_part = remote_dir.join(".pipit-stale.part");
        std::fs::write(&stale_part, &payload[..4096]).unwrap();
        let mut stale_fp = fp;
        stale_fp.size += 1;
        let mut stale_opts = TransferCopy::new(
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            CancellationToken::new(),
            ConflictPolicy::Overwrite,
        );
        stale_opts.resume = Some(crate::sftp::ResumeControl {
            checkpoint: Some(TransferCheckpoint::UploadFile(UploadFileCheckpoint {
                remote_part: stale_part.to_str().unwrap().to_owned(),
                source: stale_fp,
                offset: 4096,
            })),
            pause: Arc::new(AtomicBool::new(false)),
            on_checkpoint: None,
        });
        let err = service
            .upload(&src, remote_dest.to_str().unwrap(), &stale_opts)
            .await
            .unwrap_err();
        assert!(matches!(err, TransferError::InvalidCheckpoint));
        assert!(!stale_part.exists());

        // Explicit cancel must clean up its temporary .part file.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let cancel_opts = TransferCopy::new(
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cancelled,
            ConflictPolicy::Ask,
        );
        let cancel_dest = remote_dir.join("cancelled.bin");
        let err = service
            .upload(&src, cancel_dest.to_str().unwrap(), &cancel_opts)
            .await
            .unwrap_err();
        assert!(matches!(err, TransferError::Cancelled));
        assert!(!cancel_dest.exists());
        assert!(
            !std::fs::read_dir(&remote_dir).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".part"))
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn folder_streaming_archive_upload_download_and_sftp_fallback() {
        use crate::{ConflictPolicy, SftpService, TransferCopy, TransferMode, TransferOutcome};
        use pipit_core::DirectoryArchiveMode;

        // Build a fixture folder with 25 small files + 1 large file (>2 MiB) + 1 empty dir.
        let temp = tempfile::tempdir().unwrap();
        let src_dir = temp.path().join("src_tree");
        std::fs::create_dir_all(src_dir.join("sub/empty")).unwrap();
        for i in 0..25 {
            std::fs::write(
                src_dir.join(format!("sub/small_{i:02}.txt")),
                format!("payload-{i}-hello-streaming-tar"),
            )
            .unwrap();
        }
        let large_bytes: Vec<u8> = (0..(2 * 1024 * 1024 + 4096))
            .map(|i| (i % 199) as u8)
            .collect();
        std::fs::write(src_dir.join("big.bin"), &large_bytes).unwrap();
        // macOS AppleDouble sidecar should be skipped during archive upload.
        std::fs::write(src_dir.join("sub/._small_00.txt"), b"appledouble").unwrap();

        // 1. Streaming archive mode over SSH exec (tar + auto compression).
        let (port, server) = spawn_mock_server(None).await;
        server.sftp_enabled.store(true, Ordering::Relaxed);
        server.real_exec_enabled.store(true, Ordering::Relaxed);
        let transport = SshTransport::connect(
            handshake_options(
                password_target(port, "secret-pass"),
                Arc::new(MemoryHostKeyStore::default()),
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
            ),
            &TokioHandle::current(),
        )
        .await
        .unwrap();
        let conn = transport.connection_handle();
        let service = SftpService::from_ssh(&conn).await.unwrap();

        let remote_up = temp.path().join("remote_up");
        let mode_sink = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let mut up_opts = TransferCopy::new(
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            CancellationToken::new(),
            ConflictPolicy::Ask,
        );
        up_opts.archive_mode = DirectoryArchiveMode::Auto;
        up_opts.mode_sink = Some(Arc::clone(&mode_sink));
        let total = std::sync::atomic::AtomicU64::new(0);
        let res = service
            .upload_directory(&src_dir, remote_up.to_str().unwrap(), &up_opts, &total)
            .await
            .unwrap();
        assert!(matches!(res, TransferOutcome::Committed { .. }));
        assert_eq!(
            TransferMode::from_u8(mode_sink.load(Ordering::Relaxed)),
            TransferMode::ArchiveStream
        );
        assert!(remote_up.join("sub/empty").is_dir());
        assert!(!remote_up.join("sub/._small_00.txt").exists());
        assert_eq!(
            std::fs::read(remote_up.join("big.bin")).unwrap(),
            large_bytes
        );
        for i in 0..25 {
            assert_eq!(
                std::fs::read_to_string(remote_up.join(format!("sub/small_{i:02}.txt"))).unwrap(),
                format!("payload-{i}-hello-streaming-tar")
            );
        }

        // Streaming archive download from the uploaded folder.
        let local_dl = temp.path().join("local_dl");
        let dl_mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let mut dl_opts = TransferCopy::new(
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            CancellationToken::new(),
            ConflictPolicy::Ask,
        );
        dl_opts.archive_mode = DirectoryArchiveMode::Auto;
        dl_opts.mode_sink = Some(Arc::clone(&dl_mode));
        let dl_res = service
            .download_directory(remote_up.to_str().unwrap(), &local_dl, &dl_opts, &total)
            .await
            .unwrap();
        assert!(matches!(dl_res, TransferOutcome::Committed { .. }));
        assert_eq!(
            TransferMode::from_u8(dl_mode.load(Ordering::Relaxed)),
            TransferMode::ArchiveStream
        );
        assert!(local_dl.join("sub/empty").is_dir());
        assert_eq!(
            std::fs::read(local_dl.join("big.bin")).unwrap(),
            large_bytes
        );
        for i in 0..25 {
            assert_eq!(
                std::fs::read_to_string(local_dl.join(format!("sub/small_{i:02}.txt"))).unwrap(),
                format!("payload-{i}-hello-streaming-tar")
            );
        }

        // 2. SFTP-only server rejecting exec must transparently fall back without error.
        let (fb_port, fb_server) = spawn_mock_server(None).await;
        fb_server.sftp_enabled.store(true, Ordering::Relaxed);
        fb_server.reject_exec.store(true, Ordering::Relaxed);
        let fb_transport = SshTransport::connect(
            handshake_options(
                password_target(fb_port, "secret-pass"),
                Arc::new(MemoryHostKeyStore::default()),
                Arc::new(|_| Box::pin(async { HostKeyDecision::TrustOnce })),
            ),
            &TokioHandle::current(),
        )
        .await
        .unwrap();
        let fb_conn = fb_transport.connection_handle();
        let fb_service = SftpService::from_ssh(&fb_conn).await.unwrap();
        let fb_up = temp.path().join("remote_fb");
        let fb_mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let mut fb_opts = TransferCopy::new(
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            CancellationToken::new(),
            ConflictPolicy::Ask,
        );
        fb_opts.archive_mode = DirectoryArchiveMode::Auto;
        fb_opts.mode_sink = Some(Arc::clone(&fb_mode));
        fb_opts.max_sub_concurrency = 3;
        let fb_res = fb_service
            .upload_directory(&src_dir, fb_up.to_str().unwrap(), &fb_opts, &total)
            .await
            .unwrap();
        assert!(matches!(fb_res, TransferOutcome::Committed { .. }));
        assert_eq!(
            TransferMode::from_u8(fb_mode.load(Ordering::Relaxed)),
            TransferMode::ArchiveFallback
        );
        assert_eq!(std::fs::read(fb_up.join("big.bin")).unwrap(), large_bytes);
        assert_eq!(
            std::fs::read_to_string(fb_up.join("sub/small_24.txt")).unwrap(),
            "payload-24-hello-streaming-tar"
        );
    }
}
