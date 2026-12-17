use std::process::Stdio;
use std::time::Duration;

use pipit_core::CoreError;
use russh::{ChannelMsg, Sig};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::SshConnectionHandle;

const MAX_OUTPUT: usize = 24 * 1024;

#[derive(Debug, Default)]
pub struct CommandOutput {
    pub output: Vec<u8>,
    pub exit_code: Option<i32>,
    pub truncated: bool,
}

impl CommandOutput {
    fn append_capped(&mut self, bytes: &[u8], max_bytes: usize) {
        let available = max_bytes.saturating_sub(self.output.len());
        self.output
            .extend_from_slice(&bytes[..bytes.len().min(available)]);
        self.truncated |= bytes.len() > available;
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("Command was stopped")]
    Cancelled,
    #[error("Command timed out")]
    Timeout,
    #[error("Command could not run")]
    Failed,
}

pub enum CommandTarget {
    Local,
    Ssh(SshConnectionHandle),
}

impl CommandTarget {
    pub async fn run(
        self,
        command: &str,
        timeout: Duration,
        stop: CancellationToken,
    ) -> Result<CommandOutput, CommandError> {
        self.run_capped(command, timeout, stop, MAX_OUTPUT).await
    }

    pub async fn run_capped(
        self,
        command: &str,
        timeout: Duration,
        stop: CancellationToken,
        max_bytes: usize,
    ) -> Result<CommandOutput, CommandError> {
        let deadline = tokio::time::Instant::now() + timeout;
        if stop.is_cancelled() {
            return Err(CommandError::Cancelled);
        }
        match self {
            Self::Local => run_local(command, deadline, stop, max_bytes).await,
            Self::Ssh(connection) => run_ssh(connection, command, deadline, stop, max_bytes).await,
        }
    }
}

async fn run_local(
    text: &str,
    deadline: tokio::time::Instant,
    stop: CancellationToken,
    max_bytes: usize,
) -> Result<CommandOutput, CommandError> {
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(text).process_group(0);
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/s", "/c"]).raw_arg(text);
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        command
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| CommandError::Failed)?;
    let stdout = child.stdout.take().ok_or(CommandError::Failed)?;
    let stderr = child.stderr.take().ok_or(CommandError::Failed)?;
    let outcome = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(CommandError::Cancelled),
        _ = tokio::time::sleep_until(deadline) => Err(CommandError::Timeout),
        result = async {
            let (stdout, stderr, status) = tokio::try_join!(read_stream(stdout, max_bytes), read_stream(stderr, max_bytes), child.wait())
                .map_err(|_| CommandError::Failed)?;
            let mut result = stdout;
            result.append_capped(&stderr.output, max_bytes);
            result.truncated |= stderr.truncated;
            result.exit_code = status.code();
            Ok(result)
        } => result
    };
    if outcome.is_err() {
        stop_local(&mut child).await;
    }
    outcome
}

async fn read_stream(
    mut stream: impl AsyncRead + Unpin,
    max_bytes: usize,
) -> std::io::Result<CommandOutput> {
    let mut result = CommandOutput::default();
    let mut buffer = [0; 4096];
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Ok(result);
        }
        result.append_capped(&buffer[..count], max_bytes);
    }
}

async fn stop_local(child: &mut Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        {
            // The child was started in its own process group.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            let mut taskkill = Command::new("taskkill.exe");
            taskkill
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .creation_flags(0x08000000)
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = tokio::time::timeout(Duration::from_secs(2), taskkill.status()).await;
        }
    }
    let _ = child.kill().await;
}

async fn run_ssh(
    connection: SshConnectionHandle,
    command: &str,
    deadline: tokio::time::Instant,
    stop: CancellationToken,
    max_bytes: usize,
) -> Result<CommandOutput, CommandError> {
    let mut channel = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(CommandError::Cancelled),
        _ = tokio::time::sleep_until(deadline) => return Err(CommandError::Timeout),
        channel = connection.open_session_channel() => channel.map_err(|_: CoreError| CommandError::Failed)?,
    };
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(CommandError::Cancelled),
        _ = tokio::time::sleep_until(deadline) => Err(CommandError::Timeout),
        result = async {
            channel.exec(true, command).await.map_err(|_| CommandError::Failed)?;
            channel.eof().await.map_err(|_| CommandError::Failed)?;
            let mut result = CommandOutput::default();
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => result.append_capped(&data, max_bytes),
                    ChannelMsg::ExitStatus { exit_status } => result.exit_code = i32::try_from(exit_status).ok(),
                    ChannelMsg::Failure => return Err(CommandError::Failed),
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            Ok(result)
        } => result,
    };
    if result.is_err() {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            let _ = channel.signal(Sig::TERM).await;
            channel.close().await
        })
        .await;
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_job_has_exit_code_timeout_and_explicit_cancellation() {
        let stop = CancellationToken::new();
        let result = CommandTarget::Local
            .run(
                "printf fixture; exit 3",
                Duration::from_secs(4),
                stop.clone(),
            )
            .await
            .unwrap();
        assert_eq!(result.output, b"fixture");
        assert_eq!(result.exit_code, Some(3));
        let (result, _) = tokio::join!(
            CommandTarget::Local.run("sleep 10", Duration::from_secs(4), stop.clone()),
            async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                stop.cancel();
            }
        );
        assert!(matches!(result, Err(CommandError::Cancelled)));
        assert!(matches!(
            CommandTarget::Local
                .run(
                    "sleep 10",
                    Duration::from_millis(30),
                    CancellationToken::new()
                )
                .await,
            Err(CommandError::Timeout)
        ));
    }
}
