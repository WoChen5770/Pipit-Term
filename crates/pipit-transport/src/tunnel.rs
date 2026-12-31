use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use pipit_core::{CoreError, CoreResult, SshProxyConfig, TunnelDirection, TunnelRule};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::ssh::SshConnectionHandle;

const MAX_TUNNEL_CONNECTIONS: usize = 128;
const PROXY_DIAL_TIMEOUT: Duration = Duration::from_secs(15);

/// Live runtime counters for an active SSH tunnel.
#[derive(Debug, Clone)]
pub struct TunnelStats {
    pub rule_id: Uuid,
    pub active_connections: usize,
    pub bytes_tx: u64,
    pub bytes_rx: u64,
    pub running: bool,
}

struct RunningTunnel {
    cancel: CancellationToken,
    active_connections: Arc<AtomicUsize>,
    bytes_tx: Arc<AtomicU64>,
    bytes_rx: Arc<AtomicU64>,
}

struct StartingTunnel<'a> {
    starting: &'a Mutex<HashSet<Uuid>>,
    id: Uuid,
}

impl Drop for StartingTunnel<'_> {
    fn drop(&mut self) {
        self.starting.lock().remove(&self.id);
    }
}

/// Manages Local (`-L`), Remote (`-R`), and Dynamic SOCKS5 (`-D`) SSH port forwards.
#[derive(Default)]
pub struct TunnelManager {
    running: Mutex<HashMap<Uuid, RunningTunnel>>,
    starting: Mutex<HashSet<Uuid>>,
}

impl TunnelManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a Local (`-L`) or Dynamic SOCKS5 (`-D`) tunnel over an active `SshConnectionHandle`.
    pub async fn start_tunnel(
        &self,
        rule: &TunnelRule,
        conn: SshConnectionHandle,
        tokio_handle: &TokioHandle,
    ) -> CoreResult<()> {
        {
            let mut starting = self.starting.lock();
            if self.running.lock().contains_key(&rule.meta.id) || !starting.insert(rule.meta.id) {
                return Ok(());
            }
        }
        let _starting = StartingTunnel {
            starting: &self.starting,
            id: rule.meta.id,
        };

        let cancel = CancellationToken::new();
        let active = Arc::new(AtomicUsize::new(0));
        let tx = Arc::new(AtomicU64::new(0));
        let rx = Arc::new(AtomicU64::new(0));

        match &rule.direction {
            TunnelDirection::Local {
                bind_host,
                bind_port,
                remote_host,
                remote_port,
            } => {
                let listener = TcpListener::bind((bind_host.as_str(), *bind_port))
                    .await
                    .map_err(|e| {
                        CoreError::Transport(format!("bind {bind_host}:{bind_port} failed: {e}"))
                    })?;

                let c_cancel = cancel.clone();
                let c_active = Arc::clone(&active);
                let c_tx = Arc::clone(&tx);
                let c_rx = Arc::clone(&rx);
                let r_host = remote_host.clone();
                let r_port = *remote_port;
                let slots = Arc::new(Semaphore::new(MAX_TUNNEL_CONNECTIONS));

                tokio_handle.spawn(async move {
                    loop {
                        tokio::select! {
                            _ = c_cancel.cancelled() => break,
                            accepted = listener.accept() => {
                                let (mut stream, peer) = match accepted {
                                    Ok(pair) => pair,
                                    Err(err) => {
                                        warn!("local tunnel accept error: {err}");
                                        tokio::select! {
                                            _ = c_cancel.cancelled() => break,
                                            _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                                        }
                                    }
                                };
                                let Ok(_permit) = Arc::clone(&slots).try_acquire_owned() else {
                                    warn!("local tunnel connection limit reached; rejecting peer {peer}");
                                    continue;
                                };
                                let ch_conn = conn.clone();
                                let ch_host = r_host.clone();
                                let ch_cancel = c_cancel.clone();
                                let ch_active = Arc::clone(&c_active);
                                let ch_tx = Arc::clone(&c_tx);
                                let ch_rx = Arc::clone(&c_rx);
                                tokio::spawn(async move {
                                    let _permit = _permit;
                                    ch_active.fetch_add(1, Ordering::Relaxed);
                                    let relay = async {
                                        if let Ok(Ok(channel)) = tokio::time::timeout(
                                            PROXY_DIAL_TIMEOUT,
                                            ch_conn.open_direct_tcpip(
                                                &ch_host,
                                                r_port,
                                                &peer.ip().to_string(),
                                                peer.port(),
                                            ),
                                        )
                                        .await
                                        {
                                            let mut ch_stream = channel.into_stream();
                                            if let Ok((sent, recvd)) = tokio::io::copy_bidirectional(&mut stream, &mut ch_stream).await {
                                                ch_tx.fetch_add(sent, Ordering::Relaxed);
                                                ch_rx.fetch_add(recvd, Ordering::Relaxed);
                                            }
                                        }
                                    };
                                    tokio::select! {
                                        _ = ch_cancel.cancelled() => {}
                                        _ = relay => {}
                                    }
                                    ch_active.fetch_sub(1, Ordering::Relaxed);
                                });
                            }
                        }
                    }
                    debug!("local tunnel stopped");
                });
            }
            TunnelDirection::Dynamic {
                bind_host,
                bind_port,
            } => {
                let listener = TcpListener::bind((bind_host.as_str(), *bind_port))
                    .await
                    .map_err(|e| {
                        CoreError::Transport(format!("bind SOCKS5 {bind_host}:{bind_port}: {e}"))
                    })?;

                let c_cancel = cancel.clone();
                let c_active = Arc::clone(&active);
                let c_tx = Arc::clone(&tx);
                let c_rx = Arc::clone(&rx);
                let slots = Arc::new(Semaphore::new(MAX_TUNNEL_CONNECTIONS));

                tokio_handle.spawn(async move {
                    loop {
                        tokio::select! {
                            _ = c_cancel.cancelled() => break,
                            accepted = listener.accept() => {
                                let (stream, peer) = match accepted {
                                    Ok(pair) => pair,
                                    Err(err) => {
                                        warn!("SOCKS5 tunnel accept error: {err}");
                                        tokio::select! {
                                            _ = c_cancel.cancelled() => break,
                                            _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                                        }
                                    }
                                };
                                let Ok(_permit) = Arc::clone(&slots).try_acquire_owned() else {
                                    warn!("SOCKS5 tunnel connection limit reached; rejecting peer {peer}");
                                    continue;
                                };
                                let ch_conn = conn.clone();
                                let ch_cancel = c_cancel.clone();
                                let ch_active = Arc::clone(&c_active);
                                let ch_tx = Arc::clone(&c_tx);
                                let ch_rx = Arc::clone(&c_rx);
                                tokio::spawn(async move {
                                    let _permit = _permit;
                                    ch_active.fetch_add(1, Ordering::Relaxed);
                                    tokio::select! {
                                        _ = ch_cancel.cancelled() => {}
                                        _ = handle_socks5_client(stream, peer, ch_conn, ch_tx, ch_rx) => {}
                                    }
                                    ch_active.fetch_sub(1, Ordering::Relaxed);
                                });
                            }
                        }
                    }
                });
            }
            TunnelDirection::Remote {
                bind_host,
                bind_port,
                local_host,
                local_port,
            } => {
                let bound_port = conn.request_tcpip_forward(bind_host, *bind_port).await?;
                let cancel_host = bind_host.clone();
                // An explicit-port success has no payload (RFC 4254 §7.1),
                // which russh reports as zero rather than the requested port.
                let cancel_port = if bound_port == 0 {
                    *bind_port
                } else {
                    u16::try_from(bound_port).unwrap_or(*bind_port)
                };
                {
                    let mut guard = self.running.lock();
                    guard.insert(
                        rule.meta.id,
                        RunningTunnel {
                            cancel: cancel.clone(),
                            active_connections: Arc::clone(&active),
                            bytes_tx: Arc::clone(&tx),
                            bytes_rx: Arc::clone(&rx),
                        },
                    );
                }
                conn.register_remote_forward(crate::ssh::RemoteForwardTarget {
                    bind_host: cancel_host.clone(),
                    bind_port: cancel_port,
                    local_host: local_host.clone(),
                    local_port: *local_port,
                    cancel: cancel.clone(),
                    active_connections: active,
                    bytes_tx: tx,
                    bytes_rx: rx,
                    slots: Arc::new(Semaphore::new(MAX_TUNNEL_CONNECTIONS)),
                });
                let cancel_conn = conn.clone();
                let cancel_token = cancel;
                tokio_handle.spawn(async move {
                    cancel_token.cancelled().await;
                    cancel_conn.unregister_remote_forward(&cancel_host, cancel_port);
                    let _ = cancel_conn
                        .cancel_tcpip_forward(&cancel_host, cancel_port)
                        .await;
                });
                return Ok(());
            }
        }

        let mut guard = self.running.lock();
        if guard.contains_key(&rule.meta.id) {
            drop(guard);
            cancel.cancel();
            return Ok(());
        }
        guard.insert(
            rule.meta.id,
            RunningTunnel {
                cancel,
                active_connections: active,
                bytes_tx: tx,
                bytes_rx: rx,
            },
        );
        Ok(())
    }

    pub fn stop_tunnel(&self, rule_id: Uuid) {
        if let Some(t) = self.running.lock().remove(&rule_id) {
            t.cancel.cancel();
        }
    }

    pub fn stop_all(&self) {
        let mut guard = self.running.lock();
        for (_, t) in guard.drain() {
            t.cancel.cancel();
        }
    }

    pub fn running_count(&self) -> usize {
        self.running.lock().len()
    }

    pub fn stats(&self, rule_id: Uuid) -> TunnelStats {
        if let Some(t) = self.running.lock().get(&rule_id) {
            TunnelStats {
                rule_id,
                active_connections: t.active_connections.load(Ordering::Relaxed),
                bytes_tx: t.bytes_tx.load(Ordering::Relaxed),
                bytes_rx: t.bytes_rx.load(Ordering::Relaxed),
                running: true,
            }
        } else {
            TunnelStats {
                rule_id,
                active_connections: 0,
                bytes_tx: 0,
                bytes_rx: 0,
                running: false,
            }
        }
    }
}

impl Drop for TunnelManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// Minimal SOCKS5 server handshake for `-D` dynamic forwarding.
async fn handle_socks5_client(
    mut stream: TcpStream,
    peer: std::net::SocketAddr,
    conn: SshConnectionHandle,
    tx: Arc<AtomicU64>,
    rx: Arc<AtomicU64>,
) -> CoreResult<()> {
    let (target_host, target_port) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut hdr = [0_u8; 2];
            stream
                .read_exact(&mut hdr)
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;
            if hdr[0] != 0x05 {
                return Err(CoreError::Transport(
                    "unsupported SOCKS version".to_string(),
                ));
            }
            let mut methods = vec![0_u8; usize::from(hdr[1])];
            stream
                .read_exact(&mut methods)
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;
            if !methods.contains(&0x00) {
                let _ = stream.write_all(&[0x05, 0xFF]).await;
                return Err(CoreError::Transport(
                    "SOCKS5 client does not accept NO AUTH".to_string(),
                ));
            }
            // Reply: NO AUTH (0x00)
            stream
                .write_all(&[0x05, 0x00])
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;

            let mut req = [0_u8; 4];
            stream
                .read_exact(&mut req)
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;
            if req[0] != 0x05 || req[2] != 0x00 {
                return Err(CoreError::Transport(
                    "malformed SOCKS5 request header".to_string(),
                ));
            }
            if req[1] != 0x01 {
                return Err(CoreError::Transport(
                    "only SOCKS5 CONNECT supported".to_string(),
                ));
            }
            let target_host = match req[3] {
                0x01 => {
                    let mut ip = [0_u8; 4];
                    stream
                        .read_exact(&mut ip)
                        .await
                        .map_err(|e| CoreError::Transport(e.to_string()))?;
                    std::net::Ipv4Addr::from(ip).to_string()
                }
                0x03 => {
                    let len = stream
                        .read_u8()
                        .await
                        .map_err(|e| CoreError::Transport(e.to_string()))?;
                    if len == 0 {
                        return Err(CoreError::Transport("empty SOCKS5 domain name".to_string()));
                    }
                    let mut dom = vec![0_u8; usize::from(len)];
                    stream
                        .read_exact(&mut dom)
                        .await
                        .map_err(|e| CoreError::Transport(e.to_string()))?;
                    let host = String::from_utf8(dom).map_err(|_| {
                        CoreError::Transport("invalid UTF-8 SOCKS5 domain name".to_string())
                    })?;
                    if host.chars().any(|c| c.is_control() || c.is_whitespace()) {
                        return Err(CoreError::Transport(
                            "invalid characters in SOCKS5 domain name".to_string(),
                        ));
                    }
                    host
                }
                0x04 => {
                    let mut ip = [0_u8; 16];
                    stream
                        .read_exact(&mut ip)
                        .await
                        .map_err(|e| CoreError::Transport(e.to_string()))?;
                    std::net::Ipv6Addr::from(ip).to_string()
                }
                _ => {
                    return Err(CoreError::Transport(
                        "invalid SOCKS5 address type".to_string(),
                    ));
                }
            };
            let target_port = stream
                .read_u16()
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;
            if target_port == 0 {
                return Err(CoreError::Transport(
                    "invalid SOCKS5 target port 0".to_string(),
                ));
            }
            Ok::<_, CoreError>((target_host, target_port))
        })
        .await
        .map_err(|_| CoreError::Transport("SOCKS5 handshake timed out".to_string()))??;

    let channel = match tokio::time::timeout(
        PROXY_DIAL_TIMEOUT,
        conn.open_direct_tcpip(
            &target_host,
            target_port,
            &peer.ip().to_string(),
            peer.port(),
        ),
    )
    .await
    .unwrap_or_else(|_| {
        Err(CoreError::Transport(
            "SOCKS5 target open timed out".to_string(),
        ))
    }) {
        Ok(ch) => ch,
        Err(err) => {
            // RFC 1928 failure reply: REP = 0x05 (Connection refused)
            let _ = stream
                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return Err(err);
        }
    };
    // Reply success
    stream
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await
        .map_err(|e| CoreError::Transport(e.to_string()))?;

    let mut ch_stream = channel.into_stream();
    match tokio::io::copy_bidirectional(&mut stream, &mut ch_stream).await {
        Ok((s, r)) => {
            tx.fetch_add(s, Ordering::Relaxed);
            rx.fetch_add(r, Ordering::Relaxed);
        }
        Err(e) => warn!("SOCKS5 copy ended: {e}"),
    }
    Ok(())
}

/// Dial an outbound `TcpStream` either directly or through an HTTP CONNECT / SOCKS5 proxy.
pub async fn dial_tcp_with_proxy(
    target_host: &str,
    target_port: u16,
    proxy: Option<&SshProxyConfig>,
) -> CoreResult<TcpStream> {
    tokio::time::timeout(
        PROXY_DIAL_TIMEOUT,
        dial_tcp_with_proxy_inner(target_host, target_port, proxy),
    )
    .await
    .map_err(|_| {
        CoreError::Transport(format!(
            "TCP/proxy connection to {target_host}:{target_port} timed out"
        ))
    })?
}

async fn dial_tcp_with_proxy_inner(
    target_host: &str,
    target_port: u16,
    proxy: Option<&SshProxyConfig>,
) -> CoreResult<TcpStream> {
    match proxy {
        None => TcpStream::connect((target_host, target_port))
            .await
            .map_err(|e| {
                CoreError::Transport(format!("TCP connect {target_host}:{target_port}: {e}"))
            }),
        Some(SshProxyConfig::HttpConnect {
            host,
            port,
            username,
            password,
        }) => {
            let mut stream = TcpStream::connect((host.as_str(), *port))
                .await
                .map_err(|e| CoreError::Transport(format!("HTTP proxy connect: {e}")))?;
            let authority = pipit_core::connection_address("", target_host, target_port);
            if authority
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(CoreError::Transport(
                    "Invalid HTTP proxy destination".to_owned(),
                ));
            }
            let mut req = Zeroizing::new(format!(
                "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n"
            ));
            if let Some(u) = username {
                let p = password.as_ref().map(|s| s.expose()).unwrap_or("");
                let raw = Zeroizing::new(format!("{u}:{p}"));
                let creds = Zeroizing::new(
                    base64::engine::general_purpose::STANDARD.encode(raw.as_bytes()),
                );
                let creds = creds.as_str();
                req.push_str(&format!("Proxy-Authorization: Basic {creds}\r\n"));
            }
            req.push_str("\r\n");
            stream
                .write_all(req.as_bytes())
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;

            // Preserve any tunneled bytes the proxy sends immediately after its headers.
            let mut headers = Vec::new();
            while headers.len() < 16 * 1024 && !headers.ends_with(b"\r\n\r\n") {
                headers.push(
                    stream
                        .read_u8()
                        .await
                        .map_err(|e| CoreError::Transport(e.to_string()))?,
                );
            }
            let response = String::from_utf8_lossy(&headers);
            let mut status = response.lines().next().unwrap_or("").split_whitespace();
            if !headers.ends_with(b"\r\n\r\n")
                || !matches!(status.next(), Some("HTTP/1.0" | "HTTP/1.1"))
                || !matches!(
                    status.next().and_then(|code| code.parse::<u16>().ok()),
                    Some(200..=299)
                )
            {
                return Err(CoreError::Transport(
                    "HTTP CONNECT proxy rejected the request".into(),
                ));
            }
            Ok(stream)
        }
        Some(SshProxyConfig::Socks5 {
            host,
            port,
            username,
            password,
        }) => {
            let mut stream = TcpStream::connect((host.as_str(), *port))
                .await
                .map_err(|e| CoreError::Transport(format!("SOCKS5 proxy connect: {e}")))?;

            let has_auth = username.is_some();
            if has_auth {
                stream
                    .write_all(&[0x05, 0x02, 0x00, 0x02])
                    .await
                    .map_err(|e| CoreError::Transport(e.to_string()))?;
            } else {
                stream
                    .write_all(&[0x05, 0x01, 0x00])
                    .await
                    .map_err(|e| CoreError::Transport(e.to_string()))?;
            }

            let mut greeting = [0_u8; 2];
            stream
                .read_exact(&mut greeting)
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;

            if greeting[0] != 0x05 {
                return Err(CoreError::Transport("Invalid SOCKS5 greeting".into()));
            }
            if greeting[1] == 0x02
                && let Some(username) = username
            {
                let u = username.as_bytes();
                let p = password
                    .as_ref()
                    .map(|s| s.expose().as_bytes())
                    .unwrap_or(&[]);
                if u.is_empty() || u.len() > 255 || p.len() > 255 {
                    return Err(CoreError::Transport(
                        "Invalid SOCKS5 credentials length".into(),
                    ));
                }
                let mut auth_msg = Zeroizing::new(Vec::with_capacity(3 + u.len() + p.len()));
                auth_msg.push(0x01);
                auth_msg.push(u.len() as u8);
                auth_msg.extend_from_slice(u);
                auth_msg.push(p.len() as u8);
                auth_msg.extend_from_slice(p);
                stream
                    .write_all(&auth_msg)
                    .await
                    .map_err(|e| CoreError::Transport(e.to_string()))?;
                let mut auth_resp = [0_u8; 2];
                stream
                    .read_exact(&mut auth_resp)
                    .await
                    .map_err(|e| CoreError::Transport(e.to_string()))?;
                if auth_resp != [0x01, 0x00] {
                    return Err(CoreError::Transport(
                        "SOCKS5 authentication failed".to_string(),
                    ));
                }
            } else if greeting[1] != 0x00 {
                return Err(CoreError::Transport(
                    "SOCKS5 no acceptable auth method".to_string(),
                ));
            }

            let host_bytes = target_host.as_bytes();
            if host_bytes.is_empty() || host_bytes.len() > 255 {
                return Err(CoreError::Transport(
                    "Invalid SOCKS5 destination length".into(),
                ));
            }
            let mut req = Vec::with_capacity(7 + host_bytes.len());
            req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
            req.extend_from_slice(host_bytes);
            req.extend_from_slice(&target_port.to_be_bytes());
            stream
                .write_all(&req)
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;

            let mut rep = [0_u8; 4];
            stream
                .read_exact(&mut rep)
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;
            if rep[0] != 0x05 || rep[1] != 0x00 || rep[2] != 0x00 {
                return Err(CoreError::Transport(format!(
                    "SOCKS5 connect failed (code {})",
                    rep[1]
                )));
            }
            let address_len = match rep[3] {
                0x01 => 4,
                0x03 => usize::from(
                    stream
                        .read_u8()
                        .await
                        .map_err(|e| CoreError::Transport(e.to_string()))?,
                ),
                0x04 => 16,
                _ => {
                    return Err(CoreError::Transport(
                        "Invalid SOCKS5 reply address type".into(),
                    ));
                }
            };
            let mut address_and_port = [0u8; 257];
            stream
                .read_exact(&mut address_and_port[..address_len + 2])
                .await
                .map_err(|e| CoreError::Transport(e.to_string()))?;
            Ok(stream)
        }
    }
}
