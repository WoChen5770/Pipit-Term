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

/// Single point-in-time Linux remote host resource sample.
#[derive(Debug, Clone, PartialEq)]
pub struct HostMetricSample {
    pub available: MetricAvailability,
    pub cpu_percent: f32,
    pub mem_used_mib: u64,
    pub mem_total_mib: u64,
    pub load_1m: f32,
    pub disk_used_percent: f32,
    pub net_rx_bytes_per_sec: u64,
    pub net_tx_bytes_per_sec: u64,
}

/// Distinguishes measured zeroes from unavailable readings in partial samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricAvailability {
    pub cpu: bool,
    pub memory: bool,
    pub disk: bool,
    pub load: bool,
    pub network: bool,
}

/// Raw cumulative counters parsed from `/proc/stat` and `/proc/net/dev` for delta math.
#[derive(Debug, Clone, Copy, Default)]
pub struct RawCounterSnapshot {
    pub cpu_total: u64,
    pub cpu_idle: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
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
        let cpu = self.prev_counters.and_then(|(prev, _)| {
            let total = parsed.counters.cpu_total.checked_sub(prev.cpu_total)?;
            let idle = parsed.counters.cpu_idle.checked_sub(prev.cpu_idle)?;
            (total > 0).then(|| {
                (100.0 * total.saturating_sub(idle) as f32 / total as f32).clamp(0.0, 100.0)
            })
        });
        let network = self.prev_counters.and_then(|(prev, network_available)| {
            if !network_available || !parsed.network_available {
                return None;
            }
            let secs = elapsed_secs.max(0.1);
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
        self.prev_counters = Some((parsed.counters, parsed.network_available));
        let sample = HostMetricSample {
            available: MetricAvailability {
                cpu: cpu.is_some(),
                memory: parsed.memory_available,
                disk: parsed.disk_used_percent.is_some(),
                load: parsed.load_1m.is_some(),
                network: network.is_some(),
            },
            cpu_percent: cpu.unwrap_or_default(),
            mem_used_mib: parsed.mem_used_mib,
            mem_total_mib: parsed.mem_total_mib,
            load_1m: parsed.load_1m.unwrap_or_default(),
            disk_used_percent: parsed.disk_used_percent.unwrap_or_default(),
            net_rx_bytes_per_sec: network.unwrap_or_default().0,
            net_tx_bytes_per_sec: network.unwrap_or_default().1,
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
    stopped: Arc<AtomicBool>,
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
        let stopped = Arc::new(AtomicBool::new(false));

        let svc = Arc::new(Self {
            ring: Arc::clone(&ring),
            status: Arc::clone(&status),
            paused: Arc::clone(&paused),
            stopped: Arc::clone(&stopped),
        });

        let poll_interval = interval.max(Duration::from_millis(500));
        tokio_handle.spawn(async move {
            let mut last_tick = Instant::now();
            let mut consecutive_unparseable: u8 = 0;

            while !stopped.load(Ordering::Acquire) {
                if !paused.load(Ordering::Acquire) {
                    match connection
                        .exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 512 * 1024)
                        .await
                    {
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
                tokio::time::sleep(poll_interval).await;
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
        self.stopped.store(true, Ordering::Release);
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
pub const LINUX_MONITOR_EXEC_CMD: &str = "head -n1 /proc/stat; echo ---MEM---; grep -E '^(MemTotal|MemAvailable):' /proc/meminfo; echo ---LOAD---; cat /proc/loadavg; echo ---NET---; cat /proc/net/dev; echo ---DF---; df -P / | tail -n1";

struct ParsedBundle {
    counters: RawCounterSnapshot,
    mem_used_mib: u64,
    mem_total_mib: u64,
    memory_available: bool,
    load_1m: Option<f32>,
    disk_used_percent: Option<f32>,
    network_available: bool,
}

fn parse_linux_metrics_bundle(output: &str) -> Option<ParsedBundle> {
    let mut cpu_total = None;
    let mut cpu_idle = 0_u64;
    let mut mem_total_kib = 0_u64;
    let mut mem_avail_kib = None::<u64>;
    let mut load_1m = None::<f32>;
    let mut net_rx = 0_u64;
    let mut net_tx = 0_u64;
    let mut network_available = false;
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
            "---NET---" => {
                section = "NET";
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
                    cpu_idle = nums[3] + nums.get(4).copied().unwrap_or(0);
                }
            }
            "MEM" => {
                if let Some(rest) = trimmed.strip_prefix("MemTotal:") {
                    mem_total_kib = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                } else if let Some(rest) = trimmed.strip_prefix("MemAvailable:") {
                    mem_avail_kib = rest.split_whitespace().next().and_then(|s| s.parse().ok());
                }
            }
            "LOAD" => {
                load_1m = trimmed
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0);
            }
            "NET" => {
                if let Some((iface, rest)) = trimmed.split_once(':') {
                    let mut counters = rest.split_whitespace();
                    if let Some(rx) = counters
                        .next()
                        .and_then(|counter| counter.parse::<u64>().ok())
                        && let Some(tx) = counters
                            .nth(7)
                            .and_then(|counter| counter.parse::<u64>().ok())
                    {
                        network_available = true;
                        if iface.trim() != "lo" {
                            net_rx = net_rx.saturating_add(rx);
                            net_tx = net_tx.saturating_add(tx);
                        }
                    }
                }
            }
            "DF" => {
                for tok in trimmed.split_whitespace() {
                    if let Some(pct) = tok.strip_suffix('%')
                        && let Ok(v) = pct.parse::<f32>()
                    {
                        disk_pct = (0.0..=100.0).contains(&v).then_some(v);
                    }
                }
            }
            _ => {}
        }
    }

    let cpu_total = cpu_total?;
    let mem_total_mib = mem_total_kib / 1024;
    let mem_used_mib = mem_total_kib.saturating_sub(mem_avail_kib.unwrap_or_default()) / 1024;

    Some(ParsedBundle {
        counters: RawCounterSnapshot {
            cpu_total,
            cpu_idle,
            net_rx_bytes: net_rx,
            net_tx_bytes: net_tx,
        },
        mem_used_mib,
        mem_total_mib,
        memory_available: mem_total_mib > 0 && mem_avail_kib.is_some(),
        load_1m,
        disk_used_percent: disk_pct,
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
}
