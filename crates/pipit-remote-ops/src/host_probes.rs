use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use pipit_transport::{
    HostMetricSample, OneShotProbeError, RttProbeResult, SshConnectOptions, SshRoute, TcpRttTarget,
    monitor::probe_linux_metrics_once_with, probe_tcp_rtt,
};
use tokio::{runtime::Handle, sync::Semaphore, task::JoinSet};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Accelerator, RemoteOps, accelerators::AcceleratorCache};

const RTT_TIMEOUT: Duration = Duration::from_millis(2500);
const RTT_TTL: Duration = Duration::from_secs(15);
const BATCH_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostProbeKey {
    pub host_id: Uuid,
    pub target: TcpRttTarget,
}

#[derive(Debug, Clone)]
pub enum OneShotSnapshot {
    Idle,
    Probing,
    Ready {
        sample: HostMetricSample,
        accelerators: Vec<Accelerator>,
        captured_at: SystemTime,
    },
    RequiresSession,
    Unsupported,
    Error(String),
}

#[derive(Default)]
struct ProbeCache {
    rtt: HashMap<HostProbeKey, (RttProbeResult, Instant)>,
    snapshots: HashMap<Uuid, OneShotSnapshot>,
    pending_snapshots: HashMap<Uuid, CancellationToken>,
}

pub struct HostProbeCoordinator {
    cache: Arc<Mutex<ProbeCache>>,
    sockets: Arc<Semaphore>,
    visible: HashSet<HostProbeKey>,
    rtt: Option<(CancellationToken, tokio::task::JoinHandle<()>)>,
}

impl Default for HostProbeCoordinator {
    fn default() -> Self {
        Self {
            cache: Default::default(),
            sockets: Arc::new(Semaphore::new(8)),
            visible: Default::default(),
            rtt: None,
        }
    }
}

impl Drop for HostProbeCoordinator {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl HostProbeCoordinator {
    pub fn rtt(&self, key: &HostProbeKey) -> Option<RttProbeResult> {
        match key.target {
            TcpRttTarget::Indirect => Some(RttProbeResult::Indirect),
            TcpRttTarget::Unsupported => Some(RttProbeResult::Unsupported),
            TcpRttTarget::Direct { .. } => {
                self.cache.lock().rtt.get(key).map(|(result, _)| *result)
            }
        }
    }

    pub fn snapshot(&self, host: &Uuid) -> OneShotSnapshot {
        self.cache
            .lock()
            .snapshots
            .get(host)
            .cloned()
            .unwrap_or(OneShotSnapshot::Idle)
    }

    pub fn reconcile_rtt(
        &mut self,
        visible: HashSet<HostProbeKey>,
        runtime: &Handle,
        updated: impl Fn(Vec<(HostProbeKey, RttProbeResult)>) + Send + 'static,
    ) {
        if visible != self.visible {
            self.cancel_rtt();
            self.visible = visible;
        } else if self
            .rtt
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
        {
            return;
        }
        let pending: Vec<_> = {
            let mut cache = self.cache.lock();
            cache.rtt.retain(|key, (_, captured)| {
                self.visible.contains(key) || captured.elapsed() < RTT_TTL
            });
            self.visible
                .iter()
                .filter(|key| {
                    matches!(key.target, TcpRttTarget::Direct { .. })
                        && cache
                            .rtt
                            .get(*key)
                            .is_none_or(|(_, captured)| captured.elapsed() >= RTT_TTL)
                })
                .cloned()
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        let token = CancellationToken::new();
        let cancel = token.clone();
        let cache = self.cache.clone();
        let sockets = self.sockets.clone();
        let task = runtime.spawn(async move {
            let mut tasks = JoinSet::new();
            for key in pending {
                let sockets = sockets.clone();
                tasks.spawn(async move {
                    let _permit = sockets
                        .acquire_owned()
                        .await
                        .expect("probe semaphore is open");
                    let TcpRttTarget::Direct { host, port } = &key.target else {
                        unreachable!()
                    };
                    let result = probe_tcp_rtt(host, *port, RTT_TIMEOUT).await;
                    (key, result)
                });
            }
            let mut tick = tokio::time::interval_at(
                tokio::time::Instant::now() + BATCH_INTERVAL,
                BATCH_INTERVAL,
            );
            let mut batch = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    _ = tick.tick() => flush_rtt(&cache, &cancel, &mut batch, &updated),
                    result = tasks.join_next() => match result {
                        Some(Ok(sample)) => batch.push(sample),
                        Some(Err(_)) => continue,
                        None => break,
                    },
                }
            }
            flush_rtt(&cache, &cancel, &mut batch, &updated);
        });
        self.rtt = Some((token, task));
    }

    pub fn probe_once(
        &self,
        host: Uuid,
        options: SshConnectOptions,
        route: SshRoute,
        runtime: &Handle,
        updated: impl FnOnce() + Send + 'static,
    ) {
        let cancel = CancellationToken::new();
        {
            let mut cache = self.cache.lock();
            if cache.pending_snapshots.contains_key(&host) {
                return;
            }
            cache.pending_snapshots.insert(host, cancel.clone());
            cache.snapshots.insert(host, OneShotSnapshot::Probing);
        }
        let cache = self.cache.clone();
        runtime.spawn(async move {
            let accelerator_cancel = cancel.clone();
            let result = probe_linux_metrics_once_with(
                options,
                route,
                &cancel,
                move |connection| async move {
                    let mut devices = AcceleratorCache::default();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(3),
                        devices.refresh(&RemoteOps(connection), &accelerator_cancel),
                    )
                    .await;
                    devices.devices()
                },
            )
            .await;
            let state = match result {
                Ok((sample, accelerators)) => OneShotSnapshot::Ready {
                    sample,
                    accelerators,
                    captured_at: SystemTime::now(),
                },
                Err(
                    OneShotProbeError::RequiresInteractiveSession
                    | OneShotProbeError::UntrustedHostKey,
                ) => OneShotSnapshot::RequiresSession,
                Err(OneShotProbeError::Unsupported) => OneShotSnapshot::Unsupported,
                Err(OneShotProbeError::Cancelled) => {
                    let mut should_notify = false;
                    if !cancel.is_cancelled() {
                        let mut cache = cache.lock();
                        if cache
                            .pending_snapshots
                            .get(&host)
                            .is_some_and(|token| !token.is_cancelled())
                        {
                            cache.pending_snapshots.remove(&host);
                            if matches!(cache.snapshots.get(&host), Some(OneShotSnapshot::Probing))
                            {
                                cache.snapshots.insert(host, OneShotSnapshot::Idle);
                                should_notify = true;
                            }
                        }
                    }
                    if should_notify {
                        updated();
                    }
                    return;
                }
                Err(error) => OneShotSnapshot::Error(error.to_string()),
            };
            {
                let mut cache = cache.lock();
                if cancel.is_cancelled() {
                    return;
                }
                cache.pending_snapshots.remove(&host);
                cache.snapshots.insert(host, state);
            }
            updated();
        });
    }

    fn cancel_rtt(&mut self) {
        if let Some((token, _)) = self.rtt.take() {
            token.cancel();
        }
    }

    pub fn require_session(&self, host: Uuid) {
        let mut cache = self.cache.lock();
        if let Some(token) = cache.pending_snapshots.remove(&host) {
            token.cancel();
        }
        cache
            .snapshots
            .insert(host, OneShotSnapshot::RequiresSession);
    }

    pub fn retain_pending_snapshots(&mut self, visible: impl Fn(&Uuid) -> bool) {
        let mut cache = self.cache.lock();
        let ProbeCache {
            pending_snapshots,
            snapshots,
            ..
        } = &mut *cache;
        pending_snapshots.retain(|host, token| {
            if visible(host) {
                return true;
            }
            token.cancel();
            snapshots.remove(host);
            false
        });
    }

    pub fn cancel(&mut self) {
        self.cancel_rtt();
        self.visible.clear();
        self.retain_pending_snapshots(|_| false);
    }

    pub fn purge(&mut self) {
        self.cancel();
        *self.cache.lock() = ProbeCache::default();
    }
}

fn flush_rtt(
    cache: &Mutex<ProbeCache>,
    cancel: &CancellationToken,
    batch: &mut Vec<(HostProbeKey, RttProbeResult)>,
    updated: &impl Fn(Vec<(HostProbeKey, RttProbeResult)>),
) {
    if batch.is_empty() {
        return;
    }
    {
        let mut cache = cache.lock();
        if cancel.is_cancelled() {
            return;
        }
        let now = Instant::now();
        cache.rtt.extend(
            batch
                .iter()
                .map(|(key, result)| (key.clone(), (*result, now))),
        );
    }
    updated(std::mem::take(batch));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refreshing_expired_rtt_keeps_the_previous_reading_until_replaced() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = HostProbeKey {
            host_id: Uuid::new_v4(),
            target: TcpRttTarget::Direct {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
            },
        };
        let mut probes = HostProbeCoordinator::default();
        let previous = RttProbeResult::Reachable(Duration::from_millis(42));
        probes.cache.lock().rtt.insert(
            key.clone(),
            (previous, Instant::now() - RTT_TTL - Duration::from_secs(1)),
        );
        assert_eq!(probes.rtt(&key), Some(previous));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        probes.reconcile_rtt(
            HashSet::from([key.clone()]),
            &Handle::current(),
            move |batch| {
                let _ = tx.send(batch);
            },
        );
        assert_eq!(probes.rtt(&key), Some(previous));
        let batch = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(probes.rtt(&key), Some(batch[0].1));
        assert!(matches!(batch[0].1, RttProbeResult::Reachable(_)));
    }

    #[tokio::test]
    async fn reachable_targets_are_cached_and_purge_clears_all_snapshots() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut probes = HostProbeCoordinator::default();
        let host_id = Uuid::new_v4();
        let key = HostProbeKey {
            host_id,
            target: TcpRttTarget::Direct {
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
            },
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        probes.reconcile_rtt(
            HashSet::from([key.clone()]),
            &Handle::current(),
            move |batch| {
                let _ = tx.send(batch);
            },
        );
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            probes.rtt(&key),
            Some(RttProbeResult::Reachable(_))
        ));
        probes.require_session(host_id);
        probes.purge();
        assert_eq!(probes.rtt(&key), None);
        assert!(matches!(probes.snapshot(&host_id), OneShotSnapshot::Idle));
    }

    #[test]
    fn filtering_cancels_only_removed_pending_snapshots() {
        let mut probes = HostProbeCoordinator::default();
        let keep = Uuid::new_v4();
        let hide = Uuid::new_v4();
        let cached = Uuid::new_v4();
        let keep_token = CancellationToken::new();
        let hide_token = CancellationToken::new();
        {
            let mut cache = probes.cache.lock();
            cache.pending_snapshots.insert(keep, keep_token.clone());
            cache.pending_snapshots.insert(hide, hide_token.clone());
            cache.snapshots.insert(keep, OneShotSnapshot::Probing);
            cache.snapshots.insert(hide, OneShotSnapshot::Probing);
        }
        probes.require_session(cached);
        probes.retain_pending_snapshots(|host| host == &keep);
        assert!(matches!(probes.snapshot(&keep), OneShotSnapshot::Probing));
        assert!(matches!(probes.snapshot(&hide), OneShotSnapshot::Idle));
        assert!(matches!(
            probes.snapshot(&cached),
            OneShotSnapshot::RequiresSession
        ));
        assert!(hide_token.is_cancelled() && !keep_token.is_cancelled());
        probes.purge();
        assert!(keep_token.is_cancelled());
        assert!(matches!(probes.snapshot(&keep), OneShotSnapshot::Idle));
        assert!(matches!(probes.snapshot(&cached), OneShotSnapshot::Idle));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_rtt_wave_does_not_publish_or_repopulate_cache() {
        let key = HostProbeKey {
            host_id: Uuid::new_v4(),
            target: TcpRttTarget::Direct {
                host: "127.0.0.1".into(),
                port: 1,
            },
        };
        let mut probes = HostProbeCoordinator::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        probes.reconcile_rtt(
            HashSet::from([key.clone()]),
            &Handle::current(),
            move |batch| {
                let _ = tx.send(batch);
            },
        );
        probes.cancel();
        assert_eq!(rx.recv().await, None);
        assert_eq!(probes.rtt(&key), None);
    }
}
