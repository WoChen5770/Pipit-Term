mod mirror;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pipit_core::{CoreError, CoreResult, TerminalSize, TerminalTransport, TransportOutput};
use pipit_transport::{LocalPtyConfig, LocalPtyTransport};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub use mirror::AdbMirror;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(12);
const LIST_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub model: String,
    pub state: String,
    pub wireless: bool,
}

impl AdbDevice {
    pub fn authorized(&self) -> bool {
        self.state == "device"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbFile {
    pub name: String,
    pub directory: bool,
}

#[derive(Clone)]
pub struct Adb {
    program: PathBuf,
}

impl Default for Adb {
    fn default() -> Self {
        let candidate = std::env::var_os("PIPIT_ADB").map(PathBuf::from);
        let program = candidate
            .or_else(|| {
                let binary = if cfg!(windows) { "adb.exe" } else { "adb" };
                std::env::var_os("PATH").and_then(|path| {
                    std::env::split_paths(&path)
                        .map(|directory| directory.join(binary))
                        .find(|path| path.is_file())
                })
            })
            .or_else(|| {
                ["/opt/homebrew/bin/adb", "/usr/local/bin/adb"]
                    .into_iter()
                    .map(PathBuf::from)
                    .find(|path| path.is_file())
            })
            .unwrap_or_else(|| PathBuf::from("adb"));
        Self { program }
    }
}

impl Adb {
    pub async fn devices(&self) -> CoreResult<Vec<AdbDevice>> {
        let output = self
            .run(
                self.command(None)?.args(["devices", "-l"]),
                LIST_LIMIT,
                COMMAND_TIMEOUT,
            )
            .await?;
        Ok(parse_devices(&String::from_utf8_lossy(&output)))
    }

    /// Join a device that already allows wireless ADB or has been paired.
    pub async fn connect(&self, address: &str) -> CoreResult<()> {
        let address = address.trim();
        if address.contains('@') {
            return Err(error("Enter a wireless ADB host and port"));
        }
        let target = pipit_core::parse_temporary_ssh(address, true, "_")
            .filter(|target| address.ends_with(&format!(":{}", target.port)))
            .ok_or_else(|| error("Enter a wireless ADB host and port"))?;
        let address = pipit_core::connection_address("", &target.hostname, target.port);
        let response = self
            .run(
                self.command(None)?.args(["connect", &address]),
                4096,
                COMMAND_TIMEOUT,
            )
            .await?;
        let response = String::from_utf8_lossy(&response);
        if response.starts_with("connected to ") || response.starts_with("already connected to ") {
            Ok(())
        } else {
            Err(error(
                "ADB could not connect. Check the address and pair wireless debugging on the device first.",
            ))
        }
    }

    pub fn shell(&self, serial: &str) -> CoreResult<AdbShell> {
        if !valid_serial(serial) {
            return Err(error("Invalid ADB device serial"));
        }
        let command = LocalPtyConfig::command(
            self.program.to_string_lossy().into_owned(),
            vec!["-s".into(), serial.into(), "shell".into(), "-tt".into()],
        )
        .with_size(TerminalSize::default());
        LocalPtyTransport::spawn(command).map(AdbShell)
    }

    pub async fn list_files(&self, serial: &str, directory: &str) -> CoreResult<Vec<AdbFile>> {
        let directory = quote_path(directory)?;
        let command = format!(
            r#"find {directory} -mindepth 1 -maxdepth 1 -exec sh -c 'for f do
                if [ -d "$f" ]; then t=d; else t=f; fi
                printf "%s%s\000" "$t" "${{f##*/}}"
            done' pipit-list {{}} +"#,
        );
        let output = self
            .shell_output(serial, &command, LIST_LIMIT, COMMAND_TIMEOUT)
            .await?;
        Ok(parse_files(&output))
    }

    pub async fn pull_file(&self, serial: &str, remote: &str, local: &Path) -> CoreResult<()> {
        quote_path(remote)?;
        let parent = local
            .parent()
            .ok_or_else(|| error("Choose a local destination"))?;
        let stage = tempfile::NamedTempFile::new_in(parent)
            .map_err(io_error)?
            .into_temp_path();
        self.run(
            self.command(Some(serial))?
                .arg("pull")
                .arg(remote)
                .arg(stage.as_os_str()),
            64 * 1024,
            Duration::from_secs(300),
        )
        .await?;
        stage
            .persist_noclobber(local)
            .map_err(|error| io_error(error.error))?;
        Ok(())
    }

    pub async fn push_file(&self, serial: &str, local: &Path, directory: &str) -> CoreResult<()> {
        let name = local
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| error("Invalid local file name"))?;
        if !local.is_file() {
            return Err(error("Choose a regular file"));
        }
        let temporary = tempfile::Builder::new()
            .prefix(".pipit-adb-")
            .tempfile()
            .map_err(io_error)?;
        let temporary = temporary
            .path()
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap();
        let remote = format!("{}/{name}", directory.trim_end_matches('/'));
        let stage = format!("{}/{temporary}", directory.trim_end_matches('/'));
        let stage_arg = quote_path(&stage)?;
        let remote_arg = quote_path(&remote)?;
        let result = async {
            self.run(
                self.command(Some(serial))?
                    .arg("push")
                    .arg(local)
                    .arg(&stage),
                64 * 1024,
                Duration::from_secs(300),
            )
            .await?;
            self.shell_output(
                serial,
                &format!("mv -n -- {stage_arg} {remote_arg} && test ! -e {stage_arg}"),
                4096,
                COMMAND_TIMEOUT,
            )
            .await?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = self
                .shell_output(
                    serial,
                    &format!("rm -f -- {stage_arg}"),
                    4096,
                    COMMAND_TIMEOUT,
                )
                .await;
        }
        result
    }

    pub(crate) async fn shell_output(
        &self,
        serial: &str,
        command: &str,
        limit: usize,
        timeout: Duration,
    ) -> CoreResult<Vec<u8>> {
        self.run(
            self.command(Some(serial))?.args(["exec-out", command]),
            limit,
            timeout,
        )
        .await
    }

    pub(crate) async fn input(&self, serial: &str, args: Vec<OsString>) -> CoreResult<()> {
        self.run(
            self.command(Some(serial))?
                .args(["shell", "-T", "input"])
                .args(args),
            4096,
            Duration::from_secs(4),
        )
        .await
        .map(|_| ())
    }

    fn command(&self, serial: Option<&str>) -> CoreResult<Command> {
        let mut command = Command::new(&self.program);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        if let Some(serial) = serial {
            if !valid_serial(serial) {
                return Err(error("Invalid ADB device serial"));
            }
            command.args(["-s", serial]);
        }
        Ok(command)
    }

    async fn run(
        &self,
        command: &mut Command,
        limit: usize,
        timeout: Duration,
    ) -> CoreResult<Vec<u8>> {
        let mut child = command.kill_on_drop(true).stdin(Stdio::null())
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
            .map_err(|cause| {
                if cause.kind() == std::io::ErrorKind::NotFound {
                    error("ADB was not found. Install Android SDK Platform-Tools and add adb to PATH.")
                } else {
                    io_error(cause)
                }
            })?;
        tokio::time::timeout(timeout, async move {
            let mut output = Vec::new();
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| error("ADB output is unavailable"))?;
            stdout
                .take((limit + 1) as u64)
                .read_to_end(&mut output)
                .await
                .map_err(io_error)?;
            if output.len() > limit {
                return Err(error("ADB response exceeds the supported size"));
            }
            if !child.wait().await.map_err(io_error)?.success() {
                return Err(error(
                    "ADB command failed. Verify the device is connected and authorized.",
                ));
            }
            Ok(output)
        })
        .await
        .map_err(|_| error("ADB command timed out"))?
    }
}

pub struct AdbShell(LocalPtyTransport);

impl TerminalTransport for AdbShell {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        self.0.write(data)
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        self.0.resize(size)
    }

    fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
        self.0.take_output_rx()
    }

    fn close(&self) -> CoreResult<()> {
        self.0.close()
    }

    fn protocol_label(&self) -> &'static str {
        "ADB Shell"
    }
}

fn io_error(cause: std::io::Error) -> CoreError {
    CoreError::Transport(cause.to_string())
}

fn error(message: &str) -> CoreError {
    CoreError::Transport(message.into())
}

fn valid_serial(serial: &str) -> bool {
    !serial.is_empty()
        && serial.len() <= 200
        && !serial.starts_with('-')
        && serial
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:%-[]".contains(&byte))
}

fn parse_devices(output: &str) -> Vec<AdbDevice> {
    output
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?;
            let state = words.next()?;
            if !valid_serial(serial)
                || !matches!(
                    state,
                    "device" | "offline" | "unauthorized" | "recovery" | "sideload" | "no"
                )
            {
                return None;
            }
            let model = words
                .find_map(|part| part.strip_prefix("model:"))
                .unwrap_or(serial);
            Some(AdbDevice {
                serial: serial.into(),
                model: model.replace('_', " "),
                state: state.into(),
                wireless: serial.contains(':') || serial.ends_with("._adb-tls-connect._tcp"),
            })
        })
        .take(128)
        .collect()
}

fn parse_files(data: &[u8]) -> Vec<AdbFile> {
    let mut files: Vec<_> = data
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let (&kind, name) = entry.split_first()?;
            let name = std::str::from_utf8(name).ok()?;
            if !matches!(kind, b'f' | b'd')
                || name.is_empty()
                || matches!(name, "." | "..")
                || name.contains('/')
                || name.chars().any(char::is_control)
            {
                return None;
            }
            Some(AdbFile {
                name: name.into(),
                directory: kind == b'd',
            })
        })
        .take(4096)
        .collect();
    files.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.cmp(&b.name))
    });
    files
}

fn quote_path(path: &str) -> CoreResult<String> {
    if !path.starts_with('/') || path.len() > 4096 || path.chars().any(char::is_control) {
        return Err(error("Invalid Android file path"));
    }
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_usb_wireless_and_authorization_states() {
        let devices = parse_devices(
            "List of devices attached\nserial\tdevice usb:1 model:Pixel_Test\n\
                                  192.0.2.1:5555\toffline\nserial22\tunauthorized\n",
        );
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].model, "Pixel Test");
        assert!(devices[0].authorized());
        assert!(devices[1].wireless);
        assert!(!devices[2].authorized());
        assert_eq!(
            parse_files(b"fz file.txt\0ddirectory\0f../wrong\0")[0].name,
            "directory"
        );
        assert_eq!(quote_path("/sdcard/a 'b").unwrap(), "'/sdcard/a '\\''b'");
        assert!(quote_path("-x").is_err());
    }
}
