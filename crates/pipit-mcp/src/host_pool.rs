use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pipit_core::{
    AuthMethod, CoreError, CoreResult, HostKeyDecision, HostProfile, ProtocolConfig, ProxyJumpSpec,
    SshHostConfig, TerminalSize,
};
use pipit_transport::{
    HostKeyChallengeCallback, HostKeyStore, SftpService, SshAttempt, SshConnectOptions,
    SshConnectionHandle, SshRoute, SshTransport, StoredHostKey, inline_jump,
};
use pipit_vault::VaultService;
use uuid::Uuid;

const IDLE_TTL: Duration = Duration::from_secs(120);

/// Non-interactive `HostKeyStore` backed by `VaultService` known hosts.
pub struct VaultKnownHostStore {
    vault: Arc<VaultService>,
}

impl VaultKnownHostStore {
    pub fn new(vault: Arc<VaultService>) -> Self {
        Self { vault }
    }
}

impl HostKeyStore for VaultKnownHostStore {
    fn lookup(&self, host: &str, port: u16) -> Option<StoredHostKey> {
        self.vault
            .find_known_host(host, port)
            .ok()
            .flatten()
            .map(|r| StoredHostKey {
                key_type: r.key_type,
                public_key_base64: r.public_key_base64,
                fingerprint_sha256: r.fingerprint_sha256,
            })
    }

    fn save(&self, host: &str, port: u16, key: StoredHostKey) -> CoreResult<()> {
        self.vault
            .upsert_known_host(
                host,
                port,
                key.key_type,
                key.public_key_base64,
                key.fingerprint_sha256,
            )
            .map(|_| ())
            .map_err(|e| CoreError::Transport(format!("failed to persist known host: {e}")))
    }
}

/// Snapshot of a background SSH/SFTP connection currently held open by `HostPool`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PooledHostInfo {
    pub host_id: Uuid,
    pub name: String,
    pub address: String,
    pub has_sftp: bool,
    pub connected_secs: u64,
    pub idle_secs: u64,
}

#[derive(Clone)]
struct PooledEntry {
    revision: u64,
    name: String,
    address: String,
    conn: SshConnectionHandle,
    sftp: Option<Arc<SftpService>>,
    connected_at: Instant,
    last_used: Instant,
}

/// Multiplexed background SSH/SFTP connection pool for saved hosts (`target.type == "host"`).
///
/// Keyed by `host_id` and invalidated automatically whenever `HostProfile.meta.revision` changes
/// or after 120 seconds of inactivity. Never prompts interactively for unknown host keys or
/// passwords — hosts must have pre-verified host keys and non-interactive Vault credentials.
#[derive(Clone)]
pub struct HostPool {
    vault: Arc<VaultService>,
    entries: Arc<Mutex<HashMap<Uuid, PooledEntry>>>,
    connects: Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>,
}

impl HostPool {
    pub fn new(vault: Arc<VaultService>) -> Self {
        Self {
            vault,
            entries: Arc::new(Mutex::new(HashMap::new())),
            connects: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn resolve_host(&self, host_id: Uuid) -> Result<HostProfile, String> {
        let hosts = self
            .vault
            .list_hosts()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        hosts
            .into_iter()
            .find(|h| h.meta.id == host_id && !h.meta.is_deleted())
            .ok_or_else(|| format!("Saved host {host_id} not found"))
    }

    pub fn evict_idle(&self) -> Vec<SshConnectionHandle> {
        let now = Instant::now();
        let mut stale = Vec::new();
        let mut guard = self.entries.lock();
        guard.retain(|_, entry| {
            if now.duration_since(entry.last_used) >= IDLE_TTL {
                stale.push(entry.conn.clone());
                false
            } else {
                true
            }
        });
        stale
    }

    /// List all non-expired background SSH/SFTP host connections, most recently active first.
    pub fn active_connections(&self) -> Vec<PooledHostInfo> {
        let now = Instant::now();
        let guard = self.entries.lock();
        let mut list: Vec<(Instant, PooledHostInfo)> = guard
            .iter()
            .filter_map(|(&host_id, entry)| {
                let idle = now.duration_since(entry.last_used);
                if idle >= IDLE_TTL {
                    return None;
                }
                Some((
                    entry.last_used,
                    PooledHostInfo {
                        host_id,
                        name: entry.name.clone(),
                        address: entry.address.clone(),
                        has_sftp: entry.sftp.is_some(),
                        connected_secs: now.duration_since(entry.connected_at).as_secs(),
                        idle_secs: idle.as_secs(),
                    },
                ))
            })
            .collect();
        list.sort_by(|a, b| b.0.cmp(&a.0));
        list.into_iter().map(|(_, info)| info).collect()
    }

    pub fn has_active_connections(&self) -> bool {
        let now = Instant::now();
        self.entries
            .lock()
            .values()
            .any(|entry| now.duration_since(entry.last_used) < IDLE_TTL)
    }

    pub async fn cleanup_idle(&self) {
        let stale = self.evict_idle();
        for conn in stale {
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.disconnect_route()).await;
        }
    }

    pub async fn disconnect_host(&self, host_id: Uuid) {
        let removed = self.entries.lock().remove(&host_id);
        if let Some(entry) = removed {
            let _ =
                tokio::time::timeout(Duration::from_secs(2), entry.conn.disconnect_route()).await;
        }
    }

    pub async fn disconnect_all(&self) {
        let drained: Vec<_> = {
            let mut guard = self.entries.lock();
            guard.drain().map(|(_, entry)| entry.conn).collect()
        };
        for conn in drained {
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.disconnect_route()).await;
        }
    }

    /// Obtain or establish a pooled `SshConnectionHandle` for the given saved SSH host.
    pub async fn get_ssh(
        &self,
        host_id: Uuid,
    ) -> Result<(HostProfile, SshConnectionHandle), String> {
        let host = self.resolve_host(host_id)?;
        let revision = host.meta.revision;

        if let Some(existing) = self.cached_connection(host_id, revision) {
            return Ok((host, existing));
        }

        let connect_lock = {
            let mut guard = self.connects.lock();
            Arc::clone(
                guard
                    .entry(host_id)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let _connect_guard = connect_lock.lock().await;

        let host = self.resolve_host(host_id)?;
        let revision = host.meta.revision;
        if let Some(existing) = self.cached_connection(host_id, revision) {
            return Ok((host, existing));
        }

        let ssh = match &host.protocol {
            ProtocolConfig::Ssh(cfg) => cfg.clone(),
            ProtocolConfig::Mosh(cfg) => cfg.ssh.clone(),
            _ => {
                return Err(format!("Saved host '{}' is not an SSH host", host.name));
            }
        };

        let (resolved_ssh, route) = self
            .resolve_ssh_route(ssh)
            .map_err(|e| format!("Failed to resolve SSH route for '{}': {e}", host.name))?;

        if route
            .endpoints()
            .iter()
            .any(|hop| matches!(hop.auth, AuthMethod::Prompt) || hop.totp.is_some())
        {
            return Err(format!(
                "Host '{}' (or a jump host in its route) requires interactive authentication or 2FA; open an interactive session first.",
                host.name
            ));
        }

        let host_key_store = Arc::new(VaultKnownHostStore::new(Arc::clone(&self.vault)));
        let host_key_cb: HostKeyChallengeCallback =
            Arc::new(|_| Box::pin(async { HostKeyDecision::Reject }));
        let opts = SshConnectOptions {
            config: resolved_ssh,
            initial_size: TerminalSize::default(),
            host_key_store,
            host_key_cb,
            auth_prompt_cb: None,
            check_openssh_known_hosts: true,
            shell_integration: false,
        };

        let attempt = SshAttempt::new(|_| {});
        let conn = SshTransport::connect_handle(opts, route, &attempt)
            .await
            .map_err(|err| format!("SSH connect failed for '{}': {err}", host.name))?;

        let now = Instant::now();
        let old = self.entries.lock().insert(
            host_id,
            PooledEntry {
                revision,
                name: host.name.clone(),
                address: host.connection_address(),
                conn: conn.clone(),
                sftp: None,
                connected_at: now,
                last_used: now,
            },
        );
        if let Some(prev) = old {
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(2), prev.conn.disconnect_route())
                    .await;
            });
        }

        Ok((host, conn))
    }

    /// Obtain or open a pooled `SftpService` for the given saved SSH host.
    pub async fn get_sftp(&self, host_id: Uuid) -> Result<(HostProfile, Arc<SftpService>), String> {
        let (mut host, conn) = self.get_ssh(host_id).await?;
        if let Some(existing) = {
            let mut guard = self.entries.lock();
            guard.get_mut(&host_id).and_then(|entry| {
                entry.last_used = Instant::now();
                entry.sftp.clone()
            })
        } {
            return Ok((host, existing));
        }

        let sftp = match SftpService::from_ssh(&conn).await {
            Ok(service) => Arc::new(service),
            Err(e) => {
                self.invalidate_if_current(host_id, &conn).await;
                return Err(format!(
                    "Failed to open SFTP subsystem on '{}': {e}",
                    host.name
                ));
            }
        };
        let resolved_protocol = sftp.protocol();
        if host
            .try_ssh_config()
            .is_some_and(|cfg| cfg.file_transfer_protocol != Some(resolved_protocol))
        {
            let mut updated = host.clone();
            if let Some(ssh) = updated.try_ssh_config_mut() {
                ssh.file_transfer_protocol = Some(resolved_protocol);
                if let Ok(saved) = self
                    .vault
                    .save_host_if_current(updated, Some(host.meta.revision))
                {
                    host = saved;
                }
            }
        }
        if let Some(entry) = self.entries.lock().get_mut(&host_id)
            && entry.conn.same_connection(&conn)
        {
            entry.revision = host.meta.revision;
            entry.sftp = Some(Arc::clone(&sftp));
            entry.last_used = Instant::now();
        }
        Ok((host, sftp))
    }

    /// Invalidate a broken connection so the next call reconnects cleanly.
    pub async fn invalidate(&self, host_id: Uuid) {
        self.disconnect_host(host_id).await;
    }

    /// Invalidate a pooled connection only if it is still the current entry for `host_id`.
    pub async fn invalidate_if_current(&self, host_id: Uuid, conn: &SshConnectionHandle) {
        let removed = {
            let mut guard = self.entries.lock();
            if guard
                .get(&host_id)
                .is_some_and(|entry| entry.conn.same_connection(conn))
            {
                guard.remove(&host_id)
            } else {
                None
            }
        };
        if let Some(entry) = removed {
            let _ =
                tokio::time::timeout(Duration::from_secs(2), entry.conn.disconnect_route()).await;
        }
    }

    fn cached_connection(&self, host_id: Uuid, revision: u64) -> Option<SshConnectionHandle> {
        let mut guard = self.entries.lock();
        let entry = guard.get_mut(&host_id)?;
        if entry.revision == revision && Instant::now().duration_since(entry.last_used) < IDLE_TTL {
            entry.last_used = Instant::now();
            Some(entry.conn.clone())
        } else {
            None
        }
    }

    fn resolve_ssh_route(&self, target: SshHostConfig) -> CoreResult<(SshHostConfig, SshRoute)> {
        let target = self.resolve_ssh_auth(target)?;
        let route = SshRoute::resolve(target.clone(), |jump| {
            let host = match jump {
                ProxyJumpSpec::Inline { .. } => return inline_jump(jump),
                ProxyJumpSpec::HostId(id) => self
                    .vault
                    .list_hosts()
                    .map_err(|_| {
                        CoreError::Transport("Unlock the Vault to use saved jump hosts".into())
                    })?
                    .into_iter()
                    .find(|h| &h.meta.id == id && !h.meta.is_deleted())
                    .ok_or_else(|| {
                        CoreError::Transport(format!("Saved SSH jump host {id} was not found"))
                    })?,
                ProxyJumpSpec::OpenSshAlias { alias, .. } => {
                    return Err(CoreError::Transport(format!(
                        "OpenSSH jump alias '{alias}' is not supported in non-interactive MCP mode"
                    )));
                }
            };
            let ProtocolConfig::Ssh(ssh) = host.protocol else {
                return Err(CoreError::Transport(
                    "Jump host requires an SSH profile".into(),
                ));
            };
            self.resolve_ssh_auth(ssh)
        })?;
        Ok((target, route))
    }

    fn resolve_ssh_auth(&self, mut ssh: SshHostConfig) -> CoreResult<SshHostConfig> {
        if matches!(ssh.auth, AuthMethod::CredentialRef { .. }) {
            let (username, auth) = self
                .vault
                .resolve_auth(&ssh.auth)
                .map_err(|e| CoreError::Transport(format!("Credential lookup failed: {e}")))?;
            if ssh.username.is_empty()
                && let Some(user) = username
            {
                ssh.username = user;
            }
            ssh.auth = auth;
        }
        Ok(ssh)
    }
}
