use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread;

use bytes::Bytes;
use pipit_core::{CoreError, CoreResult, TerminalSize, TerminalTransport, TransportOutput};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::mpsc as tokio_mpsc;
use tracing::{debug, trace, warn};

/// Bounded channel capacity for PTY -> Tokio output chunks (backpressure limit).
const OUTPUT_CHANNEL_CAPACITY: usize = 64;
/// Read buffer chunk size per syscall (16 KiB).
const READ_CHUNK_SIZE: usize = 16 * 1024;
/// Bounded channel capacity for Tokio/UI -> PTY write commands.
const WRITE_CHANNEL_CAPACITY: usize = 256;

/// Configuration for spawning a local PTY process.
#[derive(Debug, Clone)]
pub struct LocalPtyConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub size: TerminalSize,
    pub env: Vec<(String, String)>,
}

impl LocalPtyConfig {
    /// Resolve OS-default interactive login shell configuration.
    ///
    /// - On macOS, resolves `$SHELL` and falls back to `/bin/zsh` with `-l`.
    /// - On Windows, prefers `pwsh.exe`, then `powershell.exe`, then `%COMSPEC%` / `cmd.exe`.
    pub fn default_for_os() -> Self {
        #[cfg(windows)]
        let (program, args) = (resolve_default_windows_shell(), Vec::new());

        #[cfg(not(windows))]
        let (program, args) = {
            let program = std::env::var("SHELL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if cfg!(target_os = "macos") {
                        "/bin/zsh".to_string()
                    } else {
                        "/bin/sh".to_string()
                    }
                });
            let args = if cfg!(unix) {
                vec!["-l".to_string()]
            } else {
                Vec::new()
            };
            (program, args)
        };

        let cwd = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let lang = std::env::var("LANG")
            .ok()
            .filter(|v| v.to_uppercase().contains("UTF-8") || v.to_uppercase().contains("UTF8"))
            .unwrap_or_else(|| "en_US.UTF-8".to_string());

        Self {
            program,
            args,
            cwd,
            size: TerminalSize::default(),
            env: vec![
                ("TERM".to_string(), "xterm-256color".to_string()),
                ("COLORTERM".to_string(), "truecolor".to_string()),
                ("LANG".to_string(), lang),
            ],
        }
    }

    /// Build a config for executing an explicit program and arguments (useful for custom commands or tests).
    pub fn command(program: impl Into<String>, args: Vec<String>) -> Self {
        let mut cfg = Self::default_for_os();
        cfg.program = program.into();
        cfg.args = args;
        cfg
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_size(mut self, size: TerminalSize) -> Self {
        self.size = size;
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

impl Default for LocalPtyConfig {
    fn default() -> Self {
        Self::default_for_os()
    }
}

#[cfg(windows)]
fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(windows)]
fn resolve_default_windows_shell() -> String {
    if find_on_path("pwsh.exe").is_some() {
        return "pwsh.exe".to_string();
    }
    if find_on_path("powershell.exe").is_some() {
        return "powershell.exe".to_string();
    }
    std::env::var("COMSPEC")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "cmd.exe".to_string())
}

fn to_pty_size(size: TerminalSize) -> CoreResult<PtySize> {
    if size.cols == 0 || size.rows == 0 {
        return Err(CoreError::InvalidDimensions {
            cols: size.cols,
            rows: size.rows,
        });
    }
    Ok(PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width: size.cols.saturating_mul(size.cell_width),
        pixel_height: size.rows.saturating_mul(size.cell_height),
    })
}

/// Local PTY backend implementing `TerminalTransport` via `portable-pty`.
pub struct LocalPtyTransport {
    program: String,
    #[cfg(unix)]
    shell_pid: Option<u32>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    child: Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>>,
    write_tx: Mutex<Option<std_mpsc::SyncSender<Vec<u8>>>>,
    output_rx: Mutex<Option<tokio_mpsc::Receiver<TransportOutput>>>,
    closed: Arc<AtomicBool>,
}

impl LocalPtyTransport {
    /// Allocate a PTY, spawn the configured command, and launch dedicated reader/writer threads.
    pub fn spawn(config: LocalPtyConfig) -> CoreResult<Self> {
        let pty_size = to_pty_size(config.size)?;
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(pty_size)
            .map_err(|e| CoreError::Transport(format!("failed to open PTY: {e}")))?;

        let mut cmd = CommandBuilder::new(&config.program);
        for arg in &config.args {
            cmd.arg(arg);
        }
        if let Some(ref cwd) = config.cwd
            && cwd.exists()
        {
            cmd.cwd(cwd);
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let child = pair.slave.spawn_command(cmd).map_err(|e| {
            CoreError::Transport(format!("failed to spawn {}: {e}", config.program))
        })?;
        #[cfg(unix)]
        let shell_pid = child.process_id();

        // Drop slave immediately in parent so EOF propagates cleanly when child exits.
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| CoreError::Transport(format!("failed to clone PTY reader: {e}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| CoreError::Transport(format!("failed to take PTY writer: {e}")))?;

        let master_arc: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>> =
            Arc::new(Mutex::new(Some(pair.master)));
        let child_arc: Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>> =
            Arc::new(Mutex::new(Some(child)));
        let exit_code_slot: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
        let closed = Arc::new(AtomicBool::new(false));

        let (output_tx, output_rx) = tokio_mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let (write_tx, write_rx) = std_mpsc::sync_channel::<Vec<u8>>(WRITE_CHANNEL_CAPACITY);

        // On Windows ConPTY, the output pipe does not signal EOF when the child process exits
        // until the pseudo-console (`MasterPty`) is closed. Watch for natural child exit and
        // drop `master` so `reader_loop` unblocks cleanly with the child's exit code.
        #[cfg(windows)]
        {
            let waiter_master = Arc::clone(&master_arc);
            let waiter_child = Arc::clone(&child_arc);
            let waiter_exit = Arc::clone(&exit_code_slot);
            let waiter_closed = Arc::clone(&closed);
            thread::Builder::new()
                .name("pipit-pty-waiter".to_string())
                .spawn(move || {
                    loop {
                        if waiter_closed.load(Ordering::Acquire) {
                            break;
                        }
                        let exited = {
                            let Ok(mut guard) = waiter_child.lock() else {
                                break;
                            };
                            match guard.as_mut() {
                                Some(proc) => match proc.try_wait() {
                                    Ok(Some(status)) => {
                                        let _ = guard.take();
                                        Some(status.exit_code() as i32)
                                    }
                                    Ok(None) => None,
                                    Err(_) => {
                                        let _ = guard.take();
                                        Some(-1)
                                    }
                                },
                                None => break,
                            }
                        };
                        if let Some(code) = exited {
                            if let Ok(mut slot) = waiter_exit.lock() {
                                *slot = Some(code);
                            }
                            // Give ConPTY a brief moment to flush final output bytes before closing HPCON.
                            thread::sleep(std::time::Duration::from_millis(50));
                            if let Ok(mut m) = waiter_master.lock() {
                                let _ = m.take();
                            }
                            break;
                        }
                        thread::sleep(std::time::Duration::from_millis(25));
                    }
                })
                .map_err(|e| {
                    CoreError::Transport(format!("failed to spawn PTY waiter thread: {e}"))
                })?;
        }

        // Dedicated blocking writer thread (independent of reader backpressure).
        let writer_closed = Arc::clone(&closed);
        thread::Builder::new()
            .name("pipit-pty-writer".to_string())
            .spawn(move || {
                Self::writer_loop(writer, write_rx, writer_closed);
            })
            .map_err(|e| CoreError::Transport(format!("failed to spawn PTY writer thread: {e}")))?;

        // Dedicated blocking reader thread with bounded backpressured Tokio channel.
        let reader_child = Arc::clone(&child_arc);
        let reader_exit = Arc::clone(&exit_code_slot);
        let reader_closed = Arc::clone(&closed);
        thread::Builder::new()
            .name("pipit-pty-reader".to_string())
            .spawn(move || {
                Self::reader_loop(reader, output_tx, reader_child, reader_exit, reader_closed);
            })
            .map_err(|e| CoreError::Transport(format!("failed to spawn PTY reader thread: {e}")))?;

        Ok(Self {
            program: config.program,
            #[cfg(unix)]
            shell_pid,
            master: master_arc,
            child: child_arc,
            write_tx: Mutex::new(Some(write_tx)),
            output_rx: Mutex::new(Some(output_rx)),
            closed,
        })
    }

    fn writer_loop(
        mut writer: Box<dyn Write + Send>,
        write_rx: std_mpsc::Receiver<Vec<u8>>,
        closed: Arc<AtomicBool>,
    ) {
        while let Ok(chunk) = write_rx.recv() {
            if closed.load(Ordering::Acquire) {
                break;
            }
            if let Err(err) = writer.write_all(&chunk) {
                debug!("PTY write error (closing writer): {err}");
                break;
            }
            if let Err(err) = writer.flush() {
                debug!("PTY flush error (closing writer): {err}");
                break;
            }
        }
        trace!("PTY writer thread exited");
    }

    fn reader_loop(
        mut reader: Box<dyn Read + Send>,
        output_tx: tokio_mpsc::Sender<TransportOutput>,
        child: Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>>,
        exit_code_slot: Arc<Mutex<Option<i32>>>,
        closed: Arc<AtomicBool>,
    ) {
        let mut buf = vec![0_u8; READ_CHUNK_SIZE];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    debug!("PTY reader reached EOF");
                    break;
                }
                Ok(n) => {
                    let payload = Bytes::copy_from_slice(&buf[..n]);
                    if output_tx
                        .blocking_send(TransportOutput::Data(payload))
                        .is_err()
                    {
                        debug!("PTY output receiver dropped; stopping reader");
                        break;
                    }
                }
                Err(err) => {
                    if !closed.load(Ordering::Acquire) {
                        debug!("PTY read ended with error: {err}");
                    }
                    break;
                }
            }
        }

        // Reap child exit code without leaving a zombie process.
        let pre_reaped = exit_code_slot.lock().ok().and_then(|mut s| s.take());
        let exit_code = pre_reaped.or_else(|| Self::reap_child(&child));
        let _ = output_tx.blocking_send(TransportOutput::Exited(exit_code));
        trace!(?exit_code, "PTY reader thread exited");
    }

    fn reap_child(child: &Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>>) -> Option<i32> {
        let mut guard = child.lock().ok()?;
        let mut proc = guard.take()?;
        match proc.wait() {
            Ok(status) => Some(status.exit_code() as i32),
            Err(err) => {
                warn!("failed waiting on PTY child: {err}");
                None
            }
        }
    }
}

impl TerminalTransport for LocalPtyTransport {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        let guard = self
            .write_tx
            .lock()
            .map_err(|_| CoreError::Transport("writer lock poisoned".to_string()))?;
        let tx = guard.as_ref().ok_or(CoreError::TransportClosed)?;
        tx.send(data.to_vec())
            .map_err(|_| CoreError::TransportClosed)
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        let pty_size = to_pty_size(size)?;
        let guard = self
            .master
            .lock()
            .map_err(|_| CoreError::Transport("master lock poisoned".to_string()))?;
        let master = guard.as_ref().ok_or(CoreError::TransportClosed)?;
        master
            .resize(pty_size)
            .map_err(|e| CoreError::Transport(format!("PTY resize failed: {e}")))
    }

    fn take_output_rx(&self) -> Option<tokio_mpsc::Receiver<TransportOutput>> {
        self.output_rx.lock().ok()?.take()
    }

    fn close(&self) -> CoreResult<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        // Drop writer channel so writer thread exits.
        if let Ok(mut tx) = self.write_tx.lock() {
            let _ = tx.take();
        }

        // Drop PTY master to deliver SIGHUP / EOF to child.
        if let Ok(mut master) = self.master.lock() {
            let _ = master.take();
        }

        // Kill and reap child if still running to prevent zombies.
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut proc) = guard.take()
        {
            match proc.try_wait() {
                Ok(Some(_)) => {}
                _ => {
                    let _ = proc.kill();
                    let _ = proc.wait();
                }
            }
        }

        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "Local PTY"
    }

    fn local_shell_program(&self) -> Option<&str> {
        Some(&self.program)
    }

    fn local_shell_is_foreground(&self) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        #[cfg(unix)]
        {
            let Ok(master) = self.master.try_lock() else {
                return false;
            };
            return self.shell_pid.is_some()
                && master
                    .as_ref()
                    .and_then(|master| master.process_group_leader())
                    .and_then(|pid| u32::try_from(pid).ok())
                    == self.shell_pid;
        }
        #[cfg(not(unix))]
        true
    }
}

impl Drop for LocalPtyTransport {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    async fn read_until_contains(
        transport: &LocalPtyTransport,
        rx: &mut tokio_mpsc::Receiver<TransportOutput>,
        needle: &str,
        deadline: Duration,
    ) -> String {
        let mut collected = String::new();
        let result = timeout(deadline, async {
            while let Some(item) = rx.recv().await {
                match item {
                    TransportOutput::Data(bytes) => {
                        let chunk = String::from_utf8_lossy(&bytes);
                        // Windows ConPTY emits DSR (`ESC[6n`) on startup and waits for a cursor
                        // position report (`ESC[1;1R`), which `TerminalEngine` sends in the app.
                        if chunk.contains("\x1b[6n") {
                            let _ = transport.write(b"\x1b[1;1R");
                        }
                        collected.push_str(&chunk);
                        if collected.contains(needle) {
                            break;
                        }
                    }
                    TransportOutput::Exited(_) => break,
                    TransportOutput::Detached => unreachable!("local PTY does not detach"),
                }
            }
        })
        .await;
        assert!(
            result.is_ok(),
            "timed out waiting for {needle:?}; collected so far: {collected:?}"
        );
        collected
    }

    #[tokio::test]
    async fn round_trip_command_output_and_natural_exit_status() {
        #[cfg(unix)]
        let cfg = LocalPtyConfig::command(
            "/bin/sh",
            vec!["-c".to_string(), "echo PIPIT_HELLO && exit 7".to_string()],
        )
        .with_size(TerminalSize::new(80, 24));

        #[cfg(windows)]
        let cfg = LocalPtyConfig::command(
            "cmd.exe",
            vec!["/C".to_string(), "echo PIPIT_HELLO & exit 7".to_string()],
        )
        .with_size(TerminalSize::new(80, 24));

        let transport = LocalPtyTransport::spawn(cfg).expect("spawn shell");
        let mut rx = transport.take_output_rx().expect("output rx");

        let mut text = String::new();
        let mut exit_code = None;
        timeout(Duration::from_secs(10), async {
            while let Some(item) = rx.recv().await {
                match item {
                    TransportOutput::Data(b) => {
                        let chunk = String::from_utf8_lossy(&b);
                        if chunk.contains("\x1b[6n") {
                            let _ = transport.write(b"\x1b[1;1R");
                        }
                        text.push_str(&chunk);
                    }
                    TransportOutput::Exited(code) => {
                        exit_code = code;
                        break;
                    }
                    TransportOutput::Detached => unreachable!("local PTY does not detach"),
                }
            }
        })
        .await
        .expect("command finishes promptly");

        assert!(text.contains("PIPIT_HELLO"), "output was: {text:?}");
        assert_eq!(exit_code, Some(7));
    }

    #[tokio::test]
    async fn dynamic_resize_updates_stty_size() {
        #[cfg(unix)]
        {
            let cfg =
                LocalPtyConfig::command("/bin/sh", vec![]).with_size(TerminalSize::new(80, 24));
            let transport = LocalPtyTransport::spawn(cfg).expect("spawn sh");
            let mut rx = transport.take_output_rx().expect("output rx");

            // Resize to 132x43 and verify via `stty size` (outputs "<rows> <cols>")
            transport
                .resize(TerminalSize::new(132, 43))
                .expect("resize PTY");
            transport
                .write(b"stty size\nexit 0\n")
                .expect("write commands");

            let output =
                read_until_contains(&transport, &mut rx, "43 132", Duration::from_secs(5)).await;
            assert!(
                output.contains("43 132"),
                "unexpected stty output: {output:?}"
            );
        }

        #[cfg(windows)]
        {
            let cfg = LocalPtyConfig::command("cmd.exe", vec!["/Q".to_string()])
                .with_size(TerminalSize::new(80, 24));
            let transport = LocalPtyTransport::spawn(cfg).expect("spawn cmd.exe");
            let mut rx = transport.take_output_rx().expect("output rx");

            transport
                .resize(TerminalSize::new(132, 43))
                .expect("resize ConPTY");
            transport
                .write(b"echo PIPIT_RESIZE_OK\r\nexit 0\r\n")
                .expect("write commands");

            let output = read_until_contains(
                &transport,
                &mut rx,
                "PIPIT_RESIZE_OK",
                Duration::from_secs(10),
            )
            .await;
            assert!(
                output.contains("PIPIT_RESIZE_OK"),
                "unexpected output: {output:?}"
            );
            let _ = transport.close();
        }
    }

    #[tokio::test]
    async fn ctrl_c_interrupts_running_process_and_close_cleans_up() {
        #[cfg(unix)]
        {
            let cfg =
                LocalPtyConfig::command("/bin/sh", vec![]).with_size(TerminalSize::new(80, 24));
            let transport = LocalPtyTransport::spawn(cfg).expect("spawn sh");
            let mut rx = transport.take_output_rx().expect("output rx");

            // Start a sleep loop, interrupt with Ctrl+C (0x03), then print marker.
            transport.write(b"sleep 30\n").expect("write sleep");
            tokio::time::sleep(Duration::from_millis(150)).await;
            transport.write(&[0x03]).expect("send Ctrl+C");
            tokio::time::sleep(Duration::from_millis(100)).await;
            transport.write(b"echo AFTER_CTRL_C\n").expect("write echo");

            let output =
                read_until_contains(&transport, &mut rx, "AFTER_CTRL_C", Duration::from_secs(5))
                    .await;
            assert!(output.contains("AFTER_CTRL_C"));

            // Explicit close must terminate cleanly without hanging.
            transport.close().expect("close transport");
            assert!(transport.write(b"echo nope\n").is_err());
        }

        #[cfg(windows)]
        {
            let cfg = LocalPtyConfig::command("cmd.exe", vec!["/Q".to_string()])
                .with_size(TerminalSize::new(80, 24));
            let transport = LocalPtyTransport::spawn(cfg).expect("spawn cmd.exe");
            let mut rx = transport.take_output_rx().expect("output rx");

            // Wait until ConPTY finishes startup handshake and shell is ready for input.
            transport
                .write(b"echo PIPIT_READY\r\n")
                .expect("write ready");
            let _ =
                read_until_contains(&transport, &mut rx, "PIPIT_READY", Duration::from_secs(10))
                    .await;

            // Start a blocking pause, interrupt with Ctrl+C (0x03), then verify shell responsiveness.
            transport.write(b"pause\r\n").expect("write pause");
            tokio::time::sleep(Duration::from_millis(250)).await;
            transport.write(&[0x03]).expect("send Ctrl+C");
            tokio::time::sleep(Duration::from_millis(250)).await;
            transport
                .write(b"echo AFTER_CTRL_C\r\n")
                .expect("write echo");

            let output =
                read_until_contains(&transport, &mut rx, "AFTER_CTRL_C", Duration::from_secs(10))
                    .await;
            assert!(output.contains("AFTER_CTRL_C"));

            transport.close().expect("close transport");
            assert!(transport.write(b"echo nope\r\n").is_err());
        }
    }
}
