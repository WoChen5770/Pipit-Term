mod ssp;

use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use pipit_core::{MoshPredictionPolicy, TerminalSize};
use zeroize::Zeroizing;

use crate::RoamingTerminal;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use pipit_core::{CoreError, CoreResult};

use crate::ssh::SshConnectionHandle;

/// Parsed `MOSH CONNECT <udp_port> <base64_session_key>` response from remote `mosh-server`.
#[derive(Clone, PartialEq, Eq)]
pub struct MoshConnectInfo {
    pub udp_port: u16,
    pub session_key: String,
}

impl std::fmt::Debug for MoshConnectInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MoshConnectInfo")
            .field("udp_port", &self.udp_port)
            .finish_non_exhaustive()
    }
}

pub async fn connect_mosh(
    connection: &SshConnectionHandle,
    host: &str,
    server_binary: &str,
    size: TerminalSize,
    policy: MoshPredictionPolicy,
    runtime: &tokio::runtime::Handle,
) -> CoreResult<(RoamingTerminal, Arc<MoshLinkHealth>)> {
    if server_binary.is_empty()
        || !server_binary
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        || server_binary.starts_with('-')
    {
        return Err(CoreError::Transport(
            "invalid mosh-server executable".into(),
        ));
    }
    let command = format!("{server_binary} new -s -c 256 -l LANG=en_US.UTF-8");
    let banner = Zeroizing::new(connection.exec_stdout_capped(&command, 8192).await?);
    let info = parse_mosh_connect(&banner)?;
    let decoded = Zeroizing::new(
        STANDARD_NO_PAD
            .decode(info.session_key.as_bytes())
            .map_err(|_| CoreError::Transport("invalid Mosh session key".into()))?,
    );
    let key = Zeroizing::new(
        <[u8; 16]>::try_from(decoded.as_slice())
            .map_err(|_| CoreError::Transport("invalid Mosh session key".into()))?,
    );
    let address = tokio::net::lookup_host((host, info.udp_port))
        .await
        .map_err(|error| CoreError::Transport(error.to_string()))?
        .next()
        .ok_or_else(|| CoreError::Transport("Mosh server address was not resolved".into()))?;
    let socket = ssp::socket(address)
        .await
        .map_err(|error| CoreError::Transport(error.to_string()))?;
    let (transport, io) = RoamingTerminal::new("Mosh", size);
    let health = Arc::new(MoshLinkHealth::default());
    let status = health.clone();
    runtime.spawn(async move {
        ssp::run(address, socket, &key, io, status, policy).await;
    });
    Ok((transport, health))
}

/// Live link-health telemetry for a Mosh UDP session (roaming & sleep/wake diagnostics).
#[derive(Debug, Default)]
pub struct MoshLinkHealth {
    last_contact_ms: AtomicU64,
    rtt_ms: AtomicU64,
    roaming_rebinds: AtomicU64,
    connected: AtomicBool,
}

impl MoshLinkHealth {
    pub fn record_contact(&self, now_ms: u64, rtt_ms: u64) {
        self.last_contact_ms.store(now_ms, Ordering::Relaxed);
        self.rtt_ms.store(rtt_ms, Ordering::Relaxed);
        self.connected.store(true, Ordering::Relaxed);
    }

    pub fn record_roaming_rebind(&self) {
        self.roaming_rebinds.fetch_add(1, Ordering::Relaxed);
    }

    pub fn rtt_ms(&self) -> u64 {
        self.rtt_ms.load(Ordering::Relaxed)
    }

    pub fn last_contact_ms(&self) -> u64 {
        self.last_contact_ms.load(Ordering::Relaxed)
    }
}

/// Parses `mosh-server new` output to extract the UDP port and 128-bit AES-OCB session key.
pub fn parse_mosh_connect(stdout: &str) -> CoreResult<MoshConnectInfo> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("MOSH CONNECT ") {
            let mut parts = rest.split_whitespace();
            let port_str = parts.next().ok_or_else(|| {
                CoreError::Transport("malformed MOSH CONNECT line (missing port)".to_string())
            })?;
            let key = parts.next().ok_or_else(|| {
                CoreError::Transport("malformed MOSH CONNECT line (missing key)".to_string())
            })?;
            let udp_port: u16 = port_str
                .parse()
                .map_err(|_| CoreError::Transport(format!("invalid Mosh UDP port: {port_str}")))?;
            if udp_port == 0 || parts.next().is_some() {
                return Err(CoreError::Transport("invalid MOSH CONNECT banner".into()));
            }
            return Ok(MoshConnectInfo {
                udp_port,
                session_key: key.to_string(),
            });
        }
    }

    if stdout.contains("command not found") || stdout.contains("No such file") {
        return Err(CoreError::Transport(
            "mosh-server is not installed on the remote host (install via apt/yum/brew install mosh)".to_string(),
        ));
    }

    Err(CoreError::Transport(
        "did not receive MOSH CONNECT banner from remote host".to_string(),
    ))
}

/// Decoupled auxiliary SSH handle holder attached to a Mosh session so Wave 3 SFTP
/// and Wave 4 Host Monitor work alongside UDP Mosh without touching the Mosh socket.
#[derive(Clone, Default)]
pub struct MoshAuxiliarySsh {
    handle: Arc<parking_lot::Mutex<Option<SshConnectionHandle>>>,
}

impl MoshAuxiliarySsh {
    pub fn set(&self, handle: SshConnectionHandle) {
        *self.handle.lock() = Some(handle);
    }

    pub fn get(&self) -> Option<SshConnectionHandle> {
        self.handle.lock().clone()
    }

    pub fn clear(&self) {
        *self.handle.lock() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mosh_connect_banner_and_missing_server_diagnostic() {
        let output = "\nMOSH CONNECT 60001 4NeCCgvZFe2RnPgrcU1PQw\n\nmosh-server (mosh 1.4.0)\n";
        let info = parse_mosh_connect(output).unwrap();
        assert_eq!(info.udp_port, 60001);
        assert_eq!(info.session_key, "4NeCCgvZFe2RnPgrcU1PQw");

        let err = parse_mosh_connect("bash: mosh-server: command not found").unwrap_err();
        assert!(err.to_string().contains("not installed"));
    }
}
