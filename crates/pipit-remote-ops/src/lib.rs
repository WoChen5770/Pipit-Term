mod accelerators;
mod containers;
mod host_probes;
mod monitoring;
mod system;

pub use accelerators::{Accelerator, AcceleratorKind};
pub use containers::{
    Availability, Container, ContainerAction, ContainerDetails, ContainerMount, ContainerPort,
    Engine, Inventory, Logs, Resources,
};
pub use host_probes::{HostProbeCoordinator, HostProbeKey, OneShotSnapshot};
pub use monitoring::{MonitorRegistry, MonitorTarget, SampleView};
pub use system::{ListeningPort, Process, ProcessDetails, RemoteUser, Signal};

use std::time::Duration;

use pipit_transport::SshConnectionHandle;
use russh::ChannelMsg;
use tokio_util::sync::CancellationToken;

const LIMIT: usize = 2 * 1024 * 1024;
const DEFAULT_CAPTURE_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, thiserror::Error)]
pub enum OpsError {
    #[error("SSH command was cancelled")]
    Cancelled,
    #[error("SSH command timed out")]
    Timeout,
    #[error("SSH command could not run")]
    Connection,
    #[error("The host denied the request")]
    Permission,
    #[error("The remote command is unavailable")]
    Unsupported,
    #[error("The remote command failed")]
    Failed,
    #[error("The remote output exceeded the collection limit")]
    TooLarge,
    #[error("The remote response could not be parsed")]
    Invalid,
    #[error("The selected process has changed or exited")]
    StaleProcess,
}

#[derive(Clone)]
pub struct RemoteOps(pub SshConnectionHandle);

struct Capture {
    output: String,
    stderr: String,
    code: Option<u32>,
}

impl Capture {
    fn checked(self) -> Result<String, OpsError> {
        if self.code == Some(0) {
            Ok(self.output)
        } else {
            Err(self.error())
        }
    }

    fn error(&self) -> OpsError {
        let has_permission_denied = |text: &str| {
            let lower = text.to_ascii_lowercase();
            lower.contains("permission denied")
                || lower.contains("operation not permitted")
                || lower.contains("access is denied")
        };
        if self.code == Some(127) {
            OpsError::Unsupported
        } else if has_permission_denied(&self.stderr) || has_permission_denied(&self.output) {
            OpsError::Permission
        } else {
            OpsError::Failed
        }
    }
}

impl RemoteOps {
    async fn capture(&self, command: &str, stop: &CancellationToken) -> Result<Capture, OpsError> {
        self.capture_with_timeout(command, DEFAULT_CAPTURE_TIMEOUT, stop)
            .await
    }

    async fn capture_with_timeout(
        &self,
        command: &str,
        duration: Duration,
        stop: &CancellationToken,
    ) -> Result<Capture, OpsError> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = self
            .exec(command, duration, stop, |bytes, is_stderr| {
                let total = stdout
                    .len()
                    .saturating_add(stderr.len())
                    .saturating_add(bytes.len());
                if total > LIMIT {
                    return Err(OpsError::TooLarge);
                }
                if is_stderr {
                    stderr.extend_from_slice(bytes);
                } else {
                    stdout.extend_from_slice(bytes);
                }
                Ok(())
            })
            .await?;
        Ok(Capture {
            output: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            code,
        })
    }

    async fn exec(
        &self,
        command: &str,
        duration: Duration,
        stop: &CancellationToken,
        mut output: impl FnMut(&[u8], bool) -> Result<(), OpsError>,
    ) -> Result<Option<u32>, OpsError> {
        let deadline = tokio::time::Instant::now() + duration;
        let mut channel = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(OpsError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => return Err(OpsError::Timeout),
            result = self.0.open_session_channel() => result.map_err(|_| OpsError::Connection)?,
        };
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Err(OpsError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => Err(OpsError::Timeout),
            result = async {
                channel.exec(true, command).await.map_err(|_| OpsError::Connection)?;
                channel.eof().await.map_err(|_| OpsError::Connection)?;
                let mut code = None;
                while let Some(message) = channel.wait().await {
                    match message {
                        ChannelMsg::Data { data } => output(&data, false)?,
                        ChannelMsg::ExtendedData { data, .. } => output(&data, true)?,
                        ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                        ChannelMsg::Failure => return Err(OpsError::Failed),
                        ChannelMsg::Close => break,
                        _ => {}
                    }
                }
                Ok(code)
            } => result,
        };
        if result.is_err() {
            let _ = tokio::time::timeout(Duration::from_secs(1), channel.close()).await;
        }
        result
    }
}
