use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use pipit_core::{AuthMethod, CoreError, CoreResult, ProxyJumpSpec, SshHostConfig, SshProxyConfig};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_JUMP_HOSTS: usize = 8;

/// The fully resolved sequence of SSH endpoints and optional outbound proxy.
pub struct SshRoute {
    pub(crate) endpoints: Vec<SshHostConfig>,
    pub(crate) proxy: Option<SshProxyConfig>,
}

impl SshRoute {
    pub fn endpoints(&self) -> &[SshHostConfig] {
        &self.endpoints
    }

    pub fn resolve(
        target: SshHostConfig,
        lookup: impl Fn(&ProxyJumpSpec) -> CoreResult<SshHostConfig>,
    ) -> CoreResult<Self> {
        let mut endpoints = Vec::new();
        let mut ancestors = Vec::new();
        let mut target = target;
        let outbound_proxy = target.proxy.take();
        append_endpoint(target, &lookup, &mut ancestors, &mut endpoints)?;
        let outer_proxy = endpoints[0].proxy.take();
        if endpoints.iter().any(|endpoint| endpoint.proxy.is_some()) {
            return Err(CoreError::Transport(
                "An outbound proxy can only precede the first SSH hop".into(),
            ));
        }
        if outer_proxy.is_some() && outbound_proxy.is_some() && outer_proxy != outbound_proxy {
            return Err(CoreError::Transport(
                "The target and first SSH hop specify different outbound proxies".into(),
            ));
        }
        Ok(Self {
            endpoints,
            proxy: outbound_proxy.or(outer_proxy),
        })
    }

    pub fn display_route(&self) -> Vec<String> {
        let mut route = vec!["Local".to_owned()];
        if let Some(proxy) = &self.proxy {
            let (kind, host, port) = match proxy {
                SshProxyConfig::HttpConnect { host, port, .. } => ("HTTP CONNECT", host, port),
                SshProxyConfig::Socks5 { host, port, .. } => ("SOCKS5", host, port),
            };
            route.push(format!(
                "{kind} {}",
                pipit_core::connection_address("", host, *port)
            ));
        }
        route.extend(
            self.endpoints.iter().map(|host| {
                pipit_core::connection_address(&host.username, &host.hostname, host.port)
            }),
        );
        route
    }
}

fn append_endpoint(
    mut endpoint: SshHostConfig,
    lookup: &impl Fn(&ProxyJumpSpec) -> CoreResult<SshHostConfig>,
    ancestors: &mut Vec<(String, u16)>,
    output: &mut Vec<SshHostConfig>,
) -> CoreResult<()> {
    if ancestors.len() + output.len() > MAX_JUMP_HOSTS {
        return Err(CoreError::Transport(
            "The SSH route exceeds eight jump hosts".into(),
        ));
    }
    if let Some(host) = endpoint
        .hostname
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
    {
        endpoint.hostname = host.to_owned();
    }
    if endpoint.hostname.is_empty()
        || endpoint.port == 0
        || endpoint.username.trim().is_empty()
        || endpoint.hostname.chars().any(|ch| {
            ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '@' | '[' | ']' | '?' | '#')
        })
    {
        return Err(CoreError::Transport(
            "Each SSH endpoint needs a host, port, and username".into(),
        ));
    }
    if matches!(endpoint.auth, AuthMethod::CredentialRef { .. }) {
        return Err(CoreError::Transport(
            "An SSH route credential could not be resolved".into(),
        ));
    }
    crate::preferred_ssh_algorithms(&endpoint.algorithms, endpoint.legacy_algorithms)?;
    if endpoint.forward_agent {
        return Err(CoreError::Transport("SSH Agent forwarding is unavailable in this build. Disable it in the connection profile.".into()));
    }
    let identity = (
        endpoint.hostname.trim_end_matches('.').to_ascii_lowercase(),
        endpoint.port,
    );
    if ancestors.contains(&identity)
        || output.iter().any(|hop| {
            hop.port == identity.1
                && hop
                    .hostname
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(&identity.0)
        })
    {
        return Err(CoreError::Transport(
            "An SSH jump route contains a cycle".into(),
        ));
    }
    ancestors.push(identity);
    for jump in std::mem::take(&mut endpoint.proxy_jump) {
        let next = lookup(&jump)?;
        append_endpoint(next, lookup, ancestors, output)?;
    }
    ancestors.pop();
    output.push(endpoint);
    Ok(())
}

pub fn inline_jump(jump: &ProxyJumpSpec) -> CoreResult<SshHostConfig> {
    match jump {
        ProxyJumpSpec::Inline {
            hostname,
            port,
            username,
        } => Ok(SshHostConfig::new(hostname, *port, username)),
        _ => Err(CoreError::Transport(
            "A jump-host reference could not be resolved".into(),
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshStage {
    Dial,
    Forward,
    VerifyHost,
    Authenticate,
    OpenChannel,
    ProbeSftp,
}

impl SshStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dial => "Network connection",
            Self::Forward => "Jump-host forwarding",
            Self::VerifyHost => "SSH handshake and host identity",
            Self::Authenticate => "SSH authentication",
            Self::OpenChannel => "Interactive shell",
            Self::ProbeSftp => "SFTP availability",
        }
    }

    fn timeout(self) -> Duration {
        match self {
            Self::Authenticate | Self::VerifyHost => Duration::from_secs(90),
            _ => Duration::from_secs(20),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshProgress {
    pub attempt_id: Uuid,
    pub hop: usize,
    pub total_hops: usize,
    pub stage: SshStage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshFailureKind {
    Cancelled,
    TimedOut,
    Failed,
}

#[derive(Debug, thiserror::Error)]
pub struct SshFailure {
    pub progress: SshProgress,
    pub kind: SshFailureKind,
    pub detail: Option<String>,
}

impl std::fmt::Display for SshFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.detail.as_deref().filter(|detail| !detail.is_empty()) {
            Some(detail) => write!(
                f,
                "{} (hop {}/{}) — {detail}",
                self.progress.stage.label(),
                self.progress.hop,
                self.progress.total_hops,
            ),
            None => write!(
                f,
                "{} (hop {}/{}) — {:?}",
                self.progress.stage.label(),
                self.progress.hop,
                self.progress.total_hops,
                self.kind,
            ),
        }
    }
}

#[derive(Clone)]
pub struct SshAttempt {
    id: Uuid,
    cancellation: CancellationToken,
    observer: Arc<dyn Fn(SshProgress) + Send + Sync>,
}

impl SshAttempt {
    pub fn new(observer: impl Fn(SshProgress) + Send + Sync + 'static) -> Self {
        Self {
            id: Uuid::new_v4(),
            cancellation: CancellationToken::new(),
            observer: Arc::new(observer),
        }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub(crate) fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub(crate) async fn run<T, E: std::fmt::Display>(
        &self,
        hop: usize,
        total_hops: usize,
        stage: SshStage,
        operation: impl Future<Output = Result<T, E>>,
    ) -> Result<T, SshFailure> {
        let progress = SshProgress {
            attempt_id: self.id,
            hop,
            total_hops,
            stage,
        };
        (self.observer)(progress);

        let (kind, detail) = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => (SshFailureKind::Cancelled, None),
            result = tokio::time::timeout(stage.timeout(), operation) => match result {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(error)) => {
                    let message = error.to_string();
                    tracing::warn!(
                        stage = stage.label(),
                        hop,
                        total_hops,
                        error = %message,
                        "SSH stage failed"
                    );
                    (SshFailureKind::Failed, Some(message))
                }
                Err(_) => {
                    self.cancel();
                    (SshFailureKind::TimedOut, None)
                }
            }
        };
        Err(SshFailure {
            progress,
            kind,
            detail,
        })
    }
}

#[cfg(test)]
mod tests {
    use pipit_core::{ProxyJumpSpec, SshHostConfig};
    use uuid::Uuid;

    use super::{SshRoute, inline_jump};

    #[test]
    fn nested_jump_references_expand_from_client_to_target() {
        let id = Uuid::new_v4();
        let mut target = SshHostConfig::new("target.example", 22, "user");
        target.proxy_jump = vec![ProxyJumpSpec::HostId(id)];
        let route = SshRoute::resolve(target, |jump| match jump {
            ProxyJumpSpec::HostId(key) if *key == id => {
                let mut jump_host = SshHostConfig::new("inner.example", 2222, "inner");
                jump_host.proxy_jump.push(ProxyJumpSpec::Inline {
                    hostname: "outer.example".to_owned(),
                    port: 22,
                    username: "outer".to_owned(),
                });
                Ok(jump_host)
            }
            other => inline_jump(other),
        })
        .unwrap();
        assert_eq!(
            route.display_route(),
            [
                "Local",
                "outer@outer.example:22",
                "inner@inner.example:2222",
                "user@target.example:22"
            ]
        );
    }

    #[test]
    fn references_and_cycles_fail_before_a_route_can_dial() {
        let mut target = SshHostConfig::new("target.example", 22, "user");
        target.proxy_jump = vec![ProxyJumpSpec::HostId(Uuid::new_v4())];
        assert!(SshRoute::resolve(target.clone(), inline_jump).is_err());
        assert!(
            SshRoute::resolve(target, |_| {
                Ok(SshHostConfig::new("TARGET.example.", 22, "alternate"))
            })
            .is_err()
        );
    }
}
