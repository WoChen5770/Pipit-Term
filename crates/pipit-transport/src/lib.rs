//! Terminal transport backends for Pipit Term.
//!
//! - Wave 1: `LocalPtyTransport` (`portable-pty`)
//! - Wave 2: `SshTransport` (`russh`)
//! - Wave 3: TOTP 2FA, ProxyJump/HTTP/SOCKS5/TunnelManager, multiplexed `SftpService`
//!
//! This crate is strictly UI-agnostic and MUST NOT depend on GPUI.

mod command;
pub use command::{CommandError, CommandOutput, CommandTarget};

pub mod et;
pub mod local_pty;
pub mod monitor;
pub mod mosh;
mod roaming;
pub mod serial;
pub mod sftp;
mod shell_integration;
pub mod ssh;
mod ssh_algorithms;
pub mod ssh_route;
mod ssh_shell;
pub mod telnet;
pub mod tmux;
pub mod totp;
mod transfers;
pub mod tunnel;
mod x11;

pub use local_pty::{LocalPtyConfig, LocalPtyTransport};
pub use monitor::{
    DiskMount, HostMetricSample, HostMonitorService, LINUX_MONITOR_EXEC_CMD, MonitorRingBuffer,
    MonitorStatus, NetInterface, OneShotProbeError, RawCounterSnapshot, RttProbeResult,
    TcpRttTarget, probe_linux_metrics_once, probe_tcp_rtt,
};
pub use mosh::{MoshAuxiliarySsh, MoshConnectInfo, MoshLinkHealth, parse_mosh_connect};
pub use roaming::RoamingTerminal;
pub use serial::{SerialPortInfo, SerialTransport, discover_serial_ports, validate_serial_config};
pub use sftp::{
    ConflictPolicy, DirectoryTransferCheckpoint, DownloadCheckpoint, FileFingerprint,
    LargeFileCheckpoint, LocalEditWatcher, MAX_EDIT_BYTES, RemoteEditPolicy, RemoteText, SftpEntry,
    SftpRevision, SftpService, TransferCheckpoint, TransferCopy, TransferError, TransferMode,
    TransferOutcome, UploadFileCheckpoint, safe_download_name,
};
pub use ssh::{
    AuthPromptCallback, HostKeyChallengeCallback, HostKeyStore, SshConnectOptions,
    SshConnectionHandle, SshTransport, StoredHostKey, compute_sha256_fingerprint,
    ssh_public_key_for_auth,
};
pub use ssh_algorithms::preferred_ssh_algorithms;
pub use ssh_route::{
    SshAttempt, SshFailure, SshFailureKind, SshProgress, SshRoute, SshStage, inline_jump,
};
pub use ssh_shell::SshShell;
pub use telnet::{TelnetParser, TelnetTransport, encode_naws, escape_telnet_payload};
pub use totp::generate_totp_code;
pub use transfers::{
    RemoteFileOperation, TransferJob, TransferManager, TransferOperation, TransferState,
    TransferTarget,
};
pub use tunnel::{TunnelManager, TunnelStats, dial_tcp_with_proxy};
