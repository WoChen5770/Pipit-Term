use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pipit_core::{AuthMethod, HostKeyDecision, ProtocolConfig, SshHostConfig};
use tokio::runtime::Handle as TokioHandle;
use tokio_util::sync::CancellationToken;

use crate::ssh::{SshConnectOptions, SshConnectionHandle, authenticate_route};
use crate::{SshAttempt, SshRoute, SshStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RttProbeResult {
    Reachable(Duration),
    Timeout,
    Unreachable,
    Indirect,
    Unsupported,
}

/// A TCP probe holds only the address, without connection credentials.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TcpRttTarget {
    Direct { host: String, port: u16 },
    Indirect,
    Unsupported,
}

impl From<&ProtocolConfig> for TcpRttTarget {
    fn from(protocol: &ProtocolConfig) -> Self {
        fn ssh(config: &SshHostConfig) -> TcpRttTarget {
            if config.proxy.is_some() || !config.proxy_jump.is_empty() {
                TcpRttTarget::Indirect
            } else {
                TcpRttTarget::Direct {
                    host: config.hostname.clone(),
                    port: config.port,
                }
            }
        }

        let (host, port) = match protocol {
            ProtocolConfig::Ssh(config) => return ssh(config),
            ProtocolConfig::Mosh(config) => return ssh(&config.ssh),
            ProtocolConfig::Serial(_) | ProtocolConfig::Adb(_) => return Self::Unsupported,
            ProtocolConfig::Rdp(config) if config.via_ssh_jump.is_some() => return Self::Indirect,
            ProtocolConfig::Vnc(config) if config.via_ssh_jump.is_some() => return Self::Indirect,
            ProtocolConfig::Rdp(config) => (&config.hostname, config.port),
            ProtocolConfig::Vnc(config) => (&config.hostname, config.port),
            ProtocolConfig::Telnet(config) => (&config.hostname, config.port),
        };
        Self::Direct {
            host: host.clone(),
            port,
        }
    }
}

pub async fn probe_tcp_rtt(host: &str, port: u16, timeout: Duration) -> RttProbeResult {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    // Resolve first so the reported duration measures the TCP connection, not DNS.
    let lookup = async {
        let addresses: Vec<_> = tokio::net::lookup_host((host, port)).await?.collect();
        let start = Instant::now();
        tokio::net::TcpStream::connect(addresses.as_slice()).await?;
        Ok::<_, std::io::Error>(start.elapsed())
    };
    classify_tcp_probe(lookup, timeout).await
}

async fn classify_tcp_probe(
    connect: impl Future<Output = std::io::Result<Duration>>,
    timeout: Duration,
) -> RttProbeResult {
    match tokio::time::timeout(timeout, connect).await {
        Ok(Ok(elapsed)) => RttProbeResult::Reachable(elapsed),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::TimedOut => RttProbeResult::Timeout,
        Ok(Err(_)) => RttProbeResult::Unreachable,
        Err(_) => RttProbeResult::Timeout,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OneShotProbeError {
    #[error("Open a session to authenticate")]
    RequiresInteractiveSession,
    #[error("Open a session to verify the SSH host key")]
    UntrustedHostKey,
    #[error("Linux host metrics are unavailable")]
    Unsupported,
    #[error("Metric probe cancelled")]
    Cancelled,
    #[error("Metric probe timed out")]
    Timeout,
    #[error("Could not collect host metrics")]
    Connection,
}

/// Read two cumulative-counter snapshots using an ephemeral, verified SSH connection.
pub async fn probe_linux_metrics_once(
    options: SshConnectOptions,
    route: SshRoute,
    cancel: &CancellationToken,
) -> Result<HostMetricSample, OneShotProbeError> {
    probe_linux_metrics_once_with(options, route, cancel, |_| async {})
        .await
        .map(|(sample, ())| sample)
}

/// Collect optional extra data on the same ephemeral connection, so callers
/// can extend a snapshot without a second login or a dependency on UI types.
pub async fn probe_linux_metrics_once_with<T, F: Future<Output = T>>(
    mut options: SshConnectOptions,
    route: SshRoute,
    cancel: &CancellationToken,
    extra: impl FnOnce(SshConnectionHandle) -> F,
) -> Result<(HostMetricSample, T), OneShotProbeError> {
    if route
        .endpoints
        .iter()
        .any(|endpoint| matches!(endpoint.auth, AuthMethod::Prompt) || endpoint.totp.is_some())
    {
        return Err(OneShotProbeError::RequiresInteractiveSession);
    }

    let rejected_key = Arc::new(AtomicBool::new(false));
    let rejected = rejected_key.clone();
    options.host_key_cb = Arc::new(move |_| {
        rejected.store(true, Ordering::Relaxed);
        Box::pin(async { HostKeyDecision::Reject })
    });
    options.auth_prompt_cb = None;
    let attempt = SshAttempt::new(|_| {});
    let connection = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(OneShotProbeError::Cancelled),
        result = tokio::time::timeout(
            Duration::from_secs(12), authenticate_route(&options, route, &attempt, true)
        ) => result.map_err(|_| OneShotProbeError::Timeout)?,
    }
    .map_err(|failure| {
        if rejected_key.load(Ordering::Relaxed) {
            OneShotProbeError::UntrustedHostKey
        } else if failure.progress.stage == SshStage::Authenticate {
            OneShotProbeError::RequiresInteractiveSession
        } else {
            OneShotProbeError::Connection
        }
    })?;

    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(OneShotProbeError::Cancelled),
        result = tokio::time::timeout(Duration::from_secs(8), async {
            let mut ring = MonitorRingBuffer::new(1);
            let first = connection.exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 512 * 1024).await
                .map_err(|_| OneShotProbeError::Connection)?;
            let start = Instant::now();
            ring.push_from_proc_output(&first, 1.0).ok_or(OneShotProbeError::Unsupported)?;
            tokio::time::sleep(Duration::from_millis(400)).await;
            let second = connection.exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 512 * 1024).await
                .map_err(|_| OneShotProbeError::Connection)?;
            let sample = ring.push_from_proc_output(&second, start.elapsed().as_secs_f64())
                .ok_or(OneShotProbeError::Unsupported)?;
            let extra = extra(connection.clone()).await;
            Ok((sample, extra))
        }) => result.unwrap_or(Err(OneShotProbeError::Timeout)),
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), connection.disconnect_route()).await;
    result
}

/// Single mounted block filesystem returned by `df -Pk`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskMount {
    pub filesystem: String,
    pub mount: String,
    pub used_kib: u64,
    pub total_kib: u64,
    pub avail_kib: u64,
    pub used_percent: f32,
}

/// Per-interface network throughput and cumulative counters from `/proc/net/dev`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetInterface {
    pub name: String,
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
    pub rx_total_bytes: u64,
    pub tx_total_bytes: u64,
}

/// Single point-in-time Linux remote host resource sample.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostMetricSample {
    pub available: MetricAvailability,
    pub cpu_percent: f32,
    pub cpu_iowait_percent: f32,
    pub cpu_cores: u32,
    pub mem_used_mib: u64,
    pub mem_total_mib: u64,
    pub mem_buffers_mib: u64,
    pub mem_cached_mib: u64,
    pub swap_used_mib: u64,
    pub swap_total_mib: u64,
    pub load_1m: f32,
    pub load_5m: f32,
    pub load_15m: f32,
    pub tasks_running: u32,
    pub tasks_total: u32,
    pub uptime_secs: Option<u64>,
    pub kernel: Option<String>,
    pub disk_used_percent: f32,
    pub disks: Vec<DiskMount>,
    pub disk_read_bytes_per_sec: Option<u64>,
    pub disk_write_bytes_per_sec: Option<u64>,
    pub net_rx_bytes_per_sec: u64,
    pub net_tx_bytes_per_sec: u64,
    pub net_rx_total_bytes: u64,
    pub net_tx_total_bytes: u64,
    pub net_interfaces: Vec<NetInterface>,
}

/// Distinguishes measured zeroes from unavailable readings in partial samples.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetricAvailability {
    pub cpu: bool,
    pub memory: bool,
    pub disk: bool,
    pub load: bool,
    pub network: bool,
}

/// Raw cumulative counters parsed from `/proc/stat`, `/proc/net/dev`, and `/proc/diskstats`
/// for delta math.
#[derive(Debug, Clone, Default)]
pub struct RawCounterSnapshot {
    pub cpu_total: u64,
    pub cpu_idle: u64,
    pub cpu_iowait: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub net_ifaces: Vec<(String, u64, u64)>,
    pub disk_read_sectors: u64,
    pub disk_write_sectors: u64,
    pub disk_io_available: bool,
}

/// Bounded 60-sample ring buffer for sparkline rendering.
#[derive(Debug, Clone)]
pub struct MonitorRingBuffer {
    samples: VecDeque<HostMetricSample>,
    capacity: usize,
    prev_counters: Option<(RawCounterSnapshot, bool)>,
}

impl Default for MonitorRingBuffer {
    fn default() -> Self {
        Self::new(60)
    }
}

impl MonitorRingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity: capacity.max(1),
            prev_counters: None,
        }
    }

    pub fn push_from_proc_output(
        &mut self,
        output: &str,
        elapsed_secs: f64,
    ) -> Option<HostMetricSample> {
        let parsed = parse_linux_metrics_bundle(output)?;
        let secs = elapsed_secs.max(0.1);
        let (cpu, cpu_iowait) = self
            .prev_counters
            .as_ref()
            .and_then(|(prev, _)| {
                let total = parsed.counters.cpu_total.checked_sub(prev.cpu_total)?;
                let idle = parsed.counters.cpu_idle.checked_sub(prev.cpu_idle)?;
                let iowait = parsed.counters.cpu_iowait.saturating_sub(prev.cpu_iowait);
                (total > 0).then(|| {
                    (
                        (100.0 * total.saturating_sub(idle) as f32 / total as f32)
                            .clamp(0.0, 100.0),
                        (100.0 * iowait as f32 / total as f32).clamp(0.0, 100.0),
                    )
                })
            })
            .map_or((None, 0.0), |(c, io)| (Some(c), io));
        let network = self
            .prev_counters
            .as_ref()
            .and_then(|(prev, network_available)| {
                if !network_available || !parsed.network_available {
                    return None;
                }
                let rx = parsed
                    .counters
                    .net_rx_bytes
                    .checked_sub(prev.net_rx_bytes)?;
                let tx = parsed
                    .counters
                    .net_tx_bytes
                    .checked_sub(prev.net_tx_bytes)?;
                Some(((rx as f64 / secs) as u64, (tx as f64 / secs) as u64))
            });
        let mut net_interfaces: Vec<NetInterface> = parsed
            .counters
            .net_ifaces
            .iter()
            .map(|(name, rx_total, tx_total)| {
                let (rx_rate, tx_rate) = self
                    .prev_counters
                    .as_ref()
                    .and_then(|(prev, _)| {
                        let (_, prx, ptx) = prev.net_ifaces.iter().find(|(pn, _, _)| pn == name)?;
                        let drx = rx_total.checked_sub(*prx)?;
                        let dtx = tx_total.checked_sub(*ptx)?;
                        Some(((drx as f64 / secs) as u64, (dtx as f64 / secs) as u64))
                    })
                    .unwrap_or((0, 0));
                NetInterface {
                    name: name.clone(),
                    rx_bytes_per_sec: rx_rate,
                    tx_bytes_per_sec: tx_rate,
                    rx_total_bytes: *rx_total,
                    tx_total_bytes: *tx_total,
                }
            })
            .collect();
        net_interfaces.sort_by(|a, b| {
            let a_rate = a.rx_bytes_per_sec.saturating_add(a.tx_bytes_per_sec);
            let b_rate = b.rx_bytes_per_sec.saturating_add(b.tx_bytes_per_sec);
            b_rate
                .cmp(&a_rate)
                .then_with(|| {
                    b.rx_total_bytes
                        .saturating_add(b.tx_total_bytes)
                        .cmp(&a.rx_total_bytes.saturating_add(a.tx_total_bytes))
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        let (disk_read_bps, disk_write_bps) = self
            .prev_counters
            .as_ref()
            .and_then(|(prev, _)| {
                if !prev.disk_io_available || !parsed.counters.disk_io_available {
                    return None;
                }
                let r_sec = parsed
                    .counters
                    .disk_read_sectors
                    .checked_sub(prev.disk_read_sectors)?;
                let w_sec = parsed
                    .counters
                    .disk_write_sectors
                    .checked_sub(prev.disk_write_sectors)?;
                // Linux /proc/diskstats sector size is always 512 bytes.
                Some((
                    ((r_sec as f64 * 512.0) / secs) as u64,
                    ((w_sec as f64 * 512.0) / secs) as u64,
                ))
            })
            .map_or((None, None), |(r, w)| (Some(r), Some(w)));
        self.prev_counters = Some((parsed.counters.clone(), parsed.network_available));
        let sample = HostMetricSample {
            available: MetricAvailability {
                cpu: cpu.is_some(),
                memory: parsed.memory_available,
                disk: parsed.disk_used_percent.is_some(),
                load: parsed.load_1m.is_some(),
                network: network.is_some(),
            },
            cpu_percent: cpu.unwrap_or_default(),
            cpu_iowait_percent: cpu_iowait,
            cpu_cores: parsed.cpu_cores,
            mem_used_mib: parsed.mem_used_mib,
            mem_total_mib: parsed.mem_total_mib,
            mem_buffers_mib: parsed.mem_buffers_mib,
            mem_cached_mib: parsed.mem_cached_mib,
            swap_used_mib: parsed.swap_used_mib,
            swap_total_mib: parsed.swap_total_mib,
            load_1m: parsed.load_1m.unwrap_or_default(),
            load_5m: parsed.load_5m,
            load_15m: parsed.load_15m,
            tasks_running: parsed.tasks_running,
            tasks_total: parsed.tasks_total,
            uptime_secs: parsed.uptime_secs,
            kernel: parsed.kernel,
            disk_used_percent: parsed.disk_used_percent.unwrap_or_default(),
            disks: parsed.disks,
            disk_read_bytes_per_sec: disk_read_bps,
            disk_write_bytes_per_sec: disk_write_bps,
            net_rx_bytes_per_sec: network.unwrap_or_default().0,
            net_tx_bytes_per_sec: network.unwrap_or_default().1,
            net_rx_total_bytes: parsed.counters.net_rx_bytes,
            net_tx_total_bytes: parsed.counters.net_tx_bytes,
            net_interfaces,
        };
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample.clone());
        Some(sample)
    }

    pub fn samples(&self) -> &VecDeque<HostMetricSample> {
        &self.samples
    }

    pub fn latest(&self) -> Option<&HostMetricSample> {
        self.samples.back()
    }
}

/// Current lifecycle state of a `HostMonitorService` poller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorStatus {
    Idle,
    Polling,
    Unsupported,
    Error(String),
}

/// Non-intrusive remote Linux telemetry poller over a multiplexed non-PTY SSH `exec` channel.
pub struct HostMonitorService {
    ring: Arc<Mutex<MonitorRingBuffer>>,
    status: Arc<Mutex<MonitorStatus>>,
    paused: Arc<AtomicBool>,
    cancel: CancellationToken,
}

impl HostMonitorService {
    /// Start polling `LINUX_MONITOR_EXEC_CMD` at `interval` (default 2s) on the Tokio runtime.
    pub fn start(
        connection: SshConnectionHandle,
        interval: Duration,
        tokio_handle: &TokioHandle,
    ) -> Arc<Self> {
        let ring = Arc::new(Mutex::new(MonitorRingBuffer::default()));
        let status = Arc::new(Mutex::new(MonitorStatus::Polling));
        let paused = Arc::new(AtomicBool::new(false));
        let cancel = CancellationToken::new();

        let svc = Arc::new(Self {
            ring: Arc::clone(&ring),
            status: Arc::clone(&status),
            paused: Arc::clone(&paused),
            cancel: cancel.clone(),
        });

        let poll_interval = interval.max(Duration::from_millis(500));
        tokio_handle.spawn(async move {
            let mut last_tick = Instant::now();
            let mut consecutive_unparseable: u8 = 0;

            while !cancel.is_cancelled() {
                if !paused.load(Ordering::Acquire) {
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        res = connection.exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 512 * 1024) => res,
                    };
                    match result {
                        Ok(out) => {
                            let elapsed = last_tick.elapsed().as_secs_f64();
                            last_tick = Instant::now();
                            if ring.lock().push_from_proc_output(&out, elapsed).is_some() {
                                consecutive_unparseable = 0;
                                *status.lock() = MonitorStatus::Polling;
                            } else {
                                consecutive_unparseable = consecutive_unparseable.saturating_add(1);
                                if consecutive_unparseable >= 2 {
                                    *status.lock() = MonitorStatus::Unsupported;
                                    break;
                                }
                            }
                        }
                        Err(err) => {
                            *status.lock() = MonitorStatus::Error(err.to_string());
                            break;
                        }
                    }
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(poll_interval) => {}
                }
            }
        });

        svc
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        let mut st = self.status.lock();
        if paused && *st == MonitorStatus::Polling {
            *st = MonitorStatus::Idle;
        } else if !paused && *st == MonitorStatus::Idle {
            *st = MonitorStatus::Polling;
        }
    }

    pub fn stop(&self) {
        self.cancel.cancel();
    }

    pub fn status(&self) -> MonitorStatus {
        self.status.lock().clone()
    }

    pub fn latest(&self) -> Option<HostMetricSample> {
        self.ring.lock().latest().cloned()
    }

    pub fn samples(&self) -> Vec<HostMetricSample> {
        self.ring.lock().samples().iter().cloned().collect()
    }
}

/// Shell one-liner executed over a non-PTY SSH `exec` channel to gather all metrics in 1 round trip.
pub const LINUX_MONITOR_EXEC_CMD: &str = "grep '^cpu' /proc/stat; echo ---MEM---; grep -E '^(MemTotal|MemAvailable|Buffers|Cached|SwapTotal|SwapFree):' /proc/meminfo; echo ---LOAD---; cat /proc/loadavg; echo ---UPTIME---; cat /proc/uptime; echo ---UNAME---; uname -sr; echo ---NET---; cat /proc/net/dev; echo ---DISKIO---; cat /proc/diskstats 2>/dev/null || true; echo ---DF---; (df -Pk -x tmpfs -x devtmpfs -x squashfs -x overlay -x proc -x sysfs -x devpts -x efivarfs -x cgroup -x cgroup2 2>/dev/null || df -Pk)";

struct ParsedBundle {
    counters: RawCounterSnapshot,
    cpu_cores: u32,
    mem_used_mib: u64,
    mem_total_mib: u64,
    mem_buffers_mib: u64,
    mem_cached_mib: u64,
    swap_used_mib: u64,
    swap_total_mib: u64,
    memory_available: bool,
    load_1m: Option<f32>,
    load_5m: f32,
    load_15m: f32,
    tasks_running: u32,
    tasks_total: u32,
    uptime_secs: Option<u64>,
    kernel: Option<String>,
    disk_used_percent: Option<f32>,
    disks: Vec<DiskMount>,
    network_available: bool,
}

fn is_whole_block_device(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix("sd") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
    }
    if let Some(rest) = name.strip_prefix("vd") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
    }
    if let Some(rest) = name.strip_prefix("xvd") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
    }
    if let Some(rest) = name.strip_prefix("nvme") {
        return rest.contains('n') && !rest.contains('p');
    }
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn is_pseudo_filesystem(fs: &str, mount: &str) -> bool {
    if matches!(
        fs,
        "tmpfs"
            | "devtmpfs"
            | "squashfs"
            | "overlay"
            | "proc"
            | "sysfs"
            | "devpts"
            | "efivarfs"
            | "cgroup"
            | "cgroup2"
            | "udev"
            | "none"
            | "shm"
            | "nsfs"
    ) {
        return true;
    }
    fs.starts_with("tmpfs")
        || fs.starts_with("overlay")
        || fs.starts_with("cgroup")
        || mount.starts_with("/proc")
        || mount.starts_with("/sys")
        || mount.starts_with("/dev/")
        || mount.starts_with("/run/")
        || mount.starts_with("/snap/")
}

fn parse_df_row(line: &str) -> Option<DiskMount> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    // Standard `df -Pk` line: Filesystem 1024-blocks Used Available Capacity Mounted-on
    if parts.len() < 6 {
        return None;
    }
    if parts[0] == "Filesystem" {
        return None;
    }
    let total_kib = parts[1].parse::<u64>().ok()?;
    if total_kib == 0 {
        return None;
    }
    let used_kib = parts[2].parse::<u64>().ok()?;
    let avail_kib = parts[3].parse::<u64>().ok()?;
    let used_percent = parts[4]
        .strip_suffix('%')
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| (0.0..=100.0).contains(v))
        .unwrap_or_else(|| (used_kib as f32 / total_kib as f32 * 100.0).clamp(0.0, 100.0));
    let mount = parts[5..].join(" ");
    if !mount.starts_with('/') {
        return None;
    }
    let filesystem = parts[0].to_owned();
    if is_pseudo_filesystem(&filesystem, &mount) {
        return None;
    }
    Some(DiskMount {
        filesystem,
        mount,
        used_kib,
        total_kib,
        avail_kib,
        used_percent,
    })
}

fn parse_linux_metrics_bundle(output: &str) -> Option<ParsedBundle> {
    let mut cpu_total = None;
    let mut cpu_idle = 0_u64;
    let mut cpu_iowait = 0_u64;
    let mut cpu_cores = 0_u32;
    let mut mem_total_kib = 0_u64;
    let mut mem_avail_kib = None::<u64>;
    let mut mem_buffers_kib = 0_u64;
    let mut mem_cached_kib = 0_u64;
    let mut swap_total_kib = 0_u64;
    let mut swap_free_kib = 0_u64;
    let mut load_1m = None::<f32>;
    let mut load_5m = 0.0_f32;
    let mut load_15m = 0.0_f32;
    let mut tasks_running = 0_u32;
    let mut tasks_total = 0_u32;
    let mut uptime_secs = None::<u64>;
    let mut kernel = None::<String>;
    let mut net_rx = 0_u64;
    let mut net_tx = 0_u64;
    let mut net_ifaces: Vec<(String, u64, u64)> = Vec::new();
    let mut network_available = false;
    let mut disk_read_sectors = 0_u64;
    let mut disk_write_sectors = 0_u64;
    let mut disk_io_available = false;
    let mut disks: Vec<DiskMount> = Vec::new();
    let mut disk_pct = None::<f32>;

    let mut section = "STAT";
    for line in output.lines() {
        let trimmed = line.trim();
        match trimmed {
            "---MEM---" => {
                section = "MEM";
                continue;
            }
            "---LOAD---" => {
                section = "LOAD";
                continue;
            }
            "---UPTIME---" => {
                section = "UPTIME";
                continue;
            }
            "---UNAME---" => {
                section = "UNAME";
                continue;
            }
            "---NET---" => {
                section = "NET";
                continue;
            }
            "---DISKIO---" => {
                section = "DISKIO";
                continue;
            }
            "---DF---" => {
                section = "DF";
                continue;
            }
            "" => continue,
            _ => {}
        }

        match section {
            "STAT" if trimmed.starts_with("cpu ") => {
                let nums: Vec<u64> = trimmed
                    .split_whitespace()
                    .skip(1)
                    .filter_map(|s| s.parse().ok())
                    .collect();
                if nums.len() >= 4 {
                    cpu_total = Some(nums.iter().sum());
                    cpu_iowait = nums.get(4).copied().unwrap_or(0);
                    cpu_idle = nums[3] + cpu_iowait;
                }
            }
            "STAT" if trimmed.starts_with("cpu") => {
                if trimmed
                    .split_whitespace()
                    .next()
                    .and_then(|tag| tag.strip_prefix("cpu"))
                    .is_some_and(|suffix| {
                        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
                    })
                {
                    cpu_cores = cpu_cores.saturating_add(1);
                }
            }
            "MEM" => {
                let parse_kib = |rest: &str| {
                    rest.split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                };
                if let Some(rest) = trimmed.strip_prefix("MemTotal:") {
                    mem_total_kib = parse_kib(rest).unwrap_or(0);
                } else if let Some(rest) = trimmed.strip_prefix("MemAvailable:") {
                    mem_avail_kib = parse_kib(rest);
                } else if let Some(rest) = trimmed.strip_prefix("Buffers:") {
                    mem_buffers_kib = parse_kib(rest).unwrap_or(0);
                } else if let Some(rest) = trimmed.strip_prefix("Cached:") {
                    mem_cached_kib = parse_kib(rest).unwrap_or(0);
                } else if let Some(rest) = trimmed.strip_prefix("SwapTotal:") {
                    swap_total_kib = parse_kib(rest).unwrap_or(0);
                } else if let Some(rest) = trimmed.strip_prefix("SwapFree:") {
                    swap_free_kib = parse_kib(rest).unwrap_or(0);
                }
            }
            "LOAD" => {
                let mut parts = trimmed.split_whitespace();
                load_1m = parts
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0);
                load_5m = parts
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(0.0);
                load_15m = parts
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(0.0);
                if let Some((running, total)) = parts.next().and_then(|tok| tok.split_once('/')) {
                    tasks_running = running.parse().unwrap_or(0);
                    tasks_total = total.parse().unwrap_or(0);
                }
            }
            "UPTIME" => {
                uptime_secs = trimmed
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v as u64);
            }
            "UNAME" if kernel.is_none() => {
                let text = trimmed.to_owned();
                if !text.is_empty() {
                    kernel = Some(text);
                }
            }
            "NET" => {
                if let Some((iface, rest)) = trimmed.split_once(':') {
                    let iface_name = iface.trim();
                    let mut counters = rest.split_whitespace();
                    if let Some(rx) = counters
                        .next()
                        .and_then(|counter| counter.parse::<u64>().ok())
                        && let Some(tx) = counters
                            .nth(7)
                            .and_then(|counter| counter.parse::<u64>().ok())
                    {
                        network_available = true;
                        if iface_name != "lo" {
                            net_rx = net_rx.saturating_add(rx);
                            net_tx = net_tx.saturating_add(tx);
                            net_ifaces.push((iface_name.to_owned(), rx, tx));
                        }
                    }
                }
            }
            "DISKIO" => {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                // /proc/diskstats columns: major minor name rd_ios rd_merges rd_sec rd_ms wr_ios wr_merges wr_sec ...
                if parts.len() >= 10
                    && is_whole_block_device(parts[2])
                    && let (Ok(r_sec), Ok(w_sec)) =
                        (parts[5].parse::<u64>(), parts[9].parse::<u64>())
                {
                    disk_io_available = true;
                    disk_read_sectors = disk_read_sectors.saturating_add(r_sec);
                    disk_write_sectors = disk_write_sectors.saturating_add(w_sec);
                }
            }
            "DF" => {
                if let Some(mount) = parse_df_row(trimmed) {
                    if !disks.iter().any(|existing| existing.mount == mount.mount) {
                        disks.push(mount);
                    }
                } else {
                    for tok in trimmed.split_whitespace() {
                        if let Some(pct) = tok.strip_suffix('%')
                            && let Ok(v) = pct.parse::<f32>()
                        {
                            disk_pct = (0.0..=100.0).contains(&v).then_some(v);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    disks.sort_by(|a, b| {
        (a.mount != "/")
            .cmp(&(b.mount != "/"))
            .then_with(|| a.mount.cmp(&b.mount))
    });
    if let Some(primary) = disks
        .iter()
        .find(|d| d.mount == "/")
        .or_else(|| disks.first())
    {
        disk_pct = Some(primary.used_percent);
    }

    let cpu_total = cpu_total?;
    let mem_total_mib = mem_total_kib / 1024;
    let mem_used_mib = mem_total_kib.saturating_sub(mem_avail_kib.unwrap_or_default()) / 1024;
    let swap_total_mib = swap_total_kib / 1024;
    let swap_used_mib = swap_total_kib.saturating_sub(swap_free_kib) / 1024;

    Some(ParsedBundle {
        counters: RawCounterSnapshot {
            cpu_total,
            cpu_idle,
            cpu_iowait,
            net_rx_bytes: net_rx,
            net_tx_bytes: net_tx,
            net_ifaces,
            disk_read_sectors,
            disk_write_sectors,
            disk_io_available,
        },
        cpu_cores,
        mem_used_mib,
        mem_total_mib,
        mem_buffers_mib: mem_buffers_kib / 1024,
        mem_cached_mib: mem_cached_kib / 1024,
        swap_used_mib,
        swap_total_mib,
        memory_available: mem_total_mib > 0 && mem_avail_kib.is_some(),
        load_1m,
        load_5m,
        load_15m,
        tasks_running,
        tasks_total,
        uptime_secs,
        kernel,
        disk_used_percent: disk_pct,
        disks,
        network_available,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pending_tcp_attempt_has_a_bounded_timeout() {
        assert_eq!(
            classify_tcp_probe(std::future::pending(), Duration::from_millis(1)).await,
            RttProbeResult::Timeout
        );
    }

    #[test]
    fn partial_samples_keep_measured_zero_separate_from_missing_fields() {
        let mut ring = MonitorRingBuffer::default();
        ring.push_from_proc_output(
            "cpu 0 0 0 10
---NET---
lo: 0 0 0 0 0 0 0 0 0",
            1.0,
        )
        .unwrap();
        let sample = ring
            .push_from_proc_output(
                "cpu 0 0 0 20
---LOAD---
0.00 0.00 0.00
---NET---
lo: 0 0 0 0 0 0 0 0 0",
                1.0,
            )
            .unwrap();
        assert!(sample.available.cpu && sample.available.load && sample.available.network);
        assert_eq!(sample.cpu_percent, 0.0);
        assert_eq!(sample.load_1m, 0.0);
        assert_eq!(sample.net_rx_bytes_per_sec, 0);
        assert!(!sample.available.memory && !sample.available.disk);
    }

    #[test]
    fn parses_proc_and_df_and_computes_cpu_net_deltas() {
        let s1 = "\
cpu  1000 0 500 8500 0 0 0 0
---MEM---
MemTotal:       16384000 kB
MemAvailable:    8192000 kB
---LOAD---
0.42 0.35 0.28 1/200 1234
---NET---
  lo: 100 0 0 0 0 0 0 0 100 0 0 0 0 0 0 0
eth0: 10000 0 0 0 0 0 0 0 20000 0 0 0 0 0 0 0
---DF---
/dev/sda1 100000 45000 55000 45% /
";
        let s2 = "\
cpu  1500 0 500 9000 0 0 0 0
---MEM---
MemTotal:       16384000 kB
MemAvailable:    8192000 kB
---LOAD---
0.55 0.35 0.28 1/200 1234
---NET---
  lo: 100 0 0 0 0 0 0 0 100 0 0 0 0 0 0 0
eth0: 12000 0 0 0 0 0 0 0 24000 0 0 0 0 0 0 0
---DF---
/dev/sda1 100000 45000 55000 45% /
";
        let mut ring = MonitorRingBuffer::new(60);
        let first = ring.push_from_proc_output(s1, 2.0).unwrap();
        assert!(!first.available.cpu && !first.available.network);
        assert!(first.available.memory && first.available.load && first.available.disk);
        assert_eq!(first.mem_total_mib, 16000);
        assert_eq!(first.mem_used_mib, 8000);
        assert!((first.disk_used_percent - 45.0).abs() < 0.01);

        // Delta: total += 1000, idle += 500 => 50% CPU; rx += 2000 / 2s = 1000 B/s; tx += 4000 / 2s = 2000 B/s
        let second = ring.push_from_proc_output(s2, 2.0).unwrap();
        assert!(second.available.cpu && second.available.network);
        assert!((second.cpu_percent - 50.0).abs() < 0.1);
        assert_eq!(second.net_rx_bytes_per_sec, 1000);
        assert_eq!(second.net_tx_bytes_per_sec, 2000);

        // Malformed / non-Linux output returns None cleanly
        assert!(
            ring.push_from_proc_output("Darwin kernel unsupported", 2.0)
                .is_none()
        );
    }

    #[test]
    fn parses_multi_disk_swap_uptime_kernel_disk_io_and_ifaces() {
        let s1 = "\
cpu  1000 0 500 8000 500 0 0 0
cpu0 500 0 250 4000 250 0 0 0
cpu1 500 0 250 4000 250 0 0 0
---MEM---
MemTotal:       16384000 kB
MemAvailable:    8192000 kB
Buffers:          512000 kB
Cached:          2048000 kB
SwapTotal:       4096000 kB
SwapFree:        3072000 kB
---LOAD---
1.20 0.90 0.65 3/210 9999
---UPTIME---
90061.50 12345.00
---UNAME---
Linux 6.1.0-28-amd64
---NET---
  lo: 10 0 0 0 0 0 0 0 10 0 0 0 0 0 0 0
eth0: 10000 0 0 0 0 0 0 0 20000 0 0 0 0 0 0 0
docker0: 500 0 0 0 0 0 0 0 500 0 0 0 0 0 0 0
---DISKIO---
   8       0 sda 100 0 2000 0 50 0 1000 0 0 0 0
   8       1 sda1 100 0 2000 0 50 0 1000 0 0 0 0
 259       0 nvme0n1 10 0 400 0 20 0 800 0 0 0 0
---DF---
Filesystem     1024-blocks     Used Available Capacity Mounted on
tmpfs              4096000        0   4096000       0% /dev/shm
/dev/nvme0n1p1   512000000 256000000 256000000     50% /data
/dev/sda1        100000000  30000000  70000000     30% /
";
        let s2 = "\
cpu  1500 0 600 8200 700 0 0 0
cpu0 750 0 300 4100 350 0 0 0
cpu1 750 0 300 4100 350 0 0 0
---MEM---
MemTotal:       16384000 kB
MemAvailable:    8192000 kB
Buffers:          512000 kB
Cached:          2048000 kB
SwapTotal:       4096000 kB
SwapFree:        3072000 kB
---LOAD---
1.40 0.95 0.68 4/212 10001
---UPTIME---
90063.50 12346.00
---UNAME---
Linux 6.1.0-28-amd64
---NET---
  lo: 10 0 0 0 0 0 0 0 10 0 0 0 0 0 0 0
eth0: 14000 0 0 0 0 0 0 0 26000 0 0 0 0 0 0 0
docker0: 500 0 0 0 0 0 0 0 500 0 0 0 0 0 0 0
---DISKIO---
   8       0 sda 110 0 2008 0 60 0 1004 0 0 0 0
   8       1 sda1 110 0 2008 0 60 0 1004 0 0 0 0
 259       0 nvme0n1 10 0 400 0 20 0 800 0 0 0 0
---DF---
Filesystem     1024-blocks     Used Available Capacity Mounted on
tmpfs              4096000        0   4096000       0% /dev/shm
/dev/nvme0n1p1   512000000 256000000 256000000     50% /data
/dev/sda1        100000000  30000000  70000000     30% /
";
        let mut ring = MonitorRingBuffer::new(60);
        ring.push_from_proc_output(s1, 2.0).unwrap();
        let sample = ring.push_from_proc_output(s2, 2.0).unwrap();
        assert_eq!(sample.cpu_cores, 2);
        assert!((sample.cpu_iowait_percent - 20.0).abs() < 0.1);
        assert_eq!(sample.mem_buffers_mib, 500);
        assert_eq!(sample.mem_cached_mib, 2000);
        assert_eq!(sample.swap_total_mib, 4000);
        assert_eq!(sample.swap_used_mib, 1000);
        assert!((sample.load_5m - 0.95).abs() < 0.01);
        assert!((sample.load_15m - 0.68).abs() < 0.01);
        assert_eq!(sample.tasks_running, 4);
        assert_eq!(sample.tasks_total, 212);
        assert_eq!(sample.uptime_secs, Some(90063));
        assert_eq!(sample.kernel.as_deref(), Some("Linux 6.1.0-28-amd64"));
        // Pseudo tmpfs filtered out; `/` sorted first ahead of `/data`.
        assert_eq!(sample.disks.len(), 2);
        assert_eq!(sample.disks[0].mount, "/");
        assert_eq!(sample.disks[1].mount, "/data");
        assert!((sample.disk_used_percent - 30.0).abs() < 0.01);
        // Only whole disks sda & nvme0n1 counted (not sda1): +8 read sectors = 4096 B / 2s = 2048 B/s.
        assert_eq!(sample.disk_read_bytes_per_sec, Some(2048));
        assert_eq!(sample.disk_write_bytes_per_sec, Some(1024));
        assert_eq!(sample.net_interfaces.len(), 2);
        assert_eq!(sample.net_interfaces[0].name, "eth0");
        assert_eq!(sample.net_interfaces[0].rx_bytes_per_sec, 2000);
        assert_eq!(sample.net_interfaces[0].tx_bytes_per_sec, 3000);
    }
}
