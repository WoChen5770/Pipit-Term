use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pipit_core::SessionId;
use pipit_transport::{
    HostMetricSample, LINUX_MONITOR_EXEC_CMD, MonitorRingBuffer, MonitorStatus, SshConnectionHandle,
};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::accelerators::AcceleratorCache;
use crate::{Accelerator, RemoteOps};

pub struct MonitorTarget {
    pub session: SessionId,
    pub host_profile_id: Option<Uuid>,
    pub identity: String,
    pub connection: SshConnectionHandle,
}

pub struct SampleView {
    pub status: MonitorStatus,
    pub samples: Vec<HostMetricSample>,
    pub accelerators: Vec<Accelerator>,
    pub no_accelerators: bool,
    pub last_sample: Option<Instant>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum MonitorIdentity {
    Profile(Uuid),
    Endpoint(String),
}

#[derive(Default)]
pub struct MonitorRegistry {
    alias: HashMap<SessionId, MonitorIdentity>,
    profiles: HashMap<Uuid, BTreeSet<SessionId>>,
    hosts: BTreeMap<MonitorIdentity, Host>,
}

struct Host {
    data: Arc<Mutex<Data>>,
    worker: Option<Worker>,
}

struct Data {
    ring: MonitorRingBuffer,
    status: MonitorStatus,
    last_sample: Option<Instant>,
    accelerators: AcceleratorCache,
}

struct Worker {
    connection: SshConnectionHandle,
    intervals: [Duration; 2],
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Default for Host {
    fn default() -> Self {
        Self {
            data: Arc::new(Mutex::new(Data {
                ring: MonitorRingBuffer::default(),
                status: MonitorStatus::Idle,
                last_sample: None,
                accelerators: AcceleratorCache::default(),
            })),
            worker: None,
        }
    }
}

impl MonitorRegistry {
    pub fn reconcile(
        &mut self,
        connected: Vec<MonitorTarget>,
        visible: &HashSet<SessionId>,
        intervals: [Duration; 2],
        runtime: &Handle,
    ) {
        let mut groups: BTreeMap<MonitorIdentity, Vec<MonitorTarget>> = BTreeMap::new();
        self.alias.clear();
        self.profiles.clear();
        for target in connected {
            if let Some(id) = target.host_profile_id {
                self.profiles.entry(id).or_default().insert(target.session);
            }
            let identity = target.host_profile_id.map_or_else(
                || MonitorIdentity::Endpoint(target.identity.clone()),
                MonitorIdentity::Profile,
            );
            self.alias.insert(target.session, identity.clone());
            groups.entry(identity).or_default().push(target);
        }
        self.hosts
            .retain(|identity, _| groups.contains_key(identity));
        for (identity, targets) in groups {
            let host = self.hosts.entry(identity).or_default();
            if !targets
                .iter()
                .any(|target| visible.contains(&target.session))
            {
                host.pause();
                continue;
            }
            let unsupported = host.data.lock().status == MonitorStatus::Unsupported;
            if host.worker.as_ref().is_some_and(|worker| {
                (!worker.task.is_finished() || unsupported)
                    && worker.intervals == intervals
                    && targets
                        .iter()
                        .any(|target| target.connection.same_connection(&worker.connection))
            }) {
                continue;
            }
            host.pause();
            let connection = targets
                .iter()
                .find(|target| visible.contains(&target.session))
                .unwrap_or(&targets[0])
                .connection
                .clone();
            host.start(connection, intervals, runtime);
        }
    }

    pub fn view(&self, session: SessionId) -> Option<SampleView> {
        let host = self.hosts.get(self.alias.get(&session)?)?;
        let data = host.data.lock();
        Some(SampleView {
            status: data.status.clone(),
            samples: data.ring.samples().iter().cloned().collect(),
            accelerators: data.accelerators.devices(),
            no_accelerators: data.accelerators.absent(),
            last_sample: data.last_sample,
        })
    }

    pub fn view_for_host_profile(&self, id: Uuid) -> Option<SampleView> {
        self.view(self.session_for_host_profile(id)?)
    }

    pub fn session_for_host_profile(&self, id: Uuid) -> Option<SessionId> {
        self.profiles.get(&id)?.first().copied()
    }

    pub fn latest_for_host_profile(
        &self,
        id: Uuid,
    ) -> Option<(Option<HostMetricSample>, Vec<Accelerator>)> {
        let session = self.session_for_host_profile(id)?;
        let host = self.hosts.get(self.alias.get(&session)?)?;
        let data = host.data.lock();
        Some((data.ring.latest().cloned(), data.accelerators.devices()))
    }

    pub fn pause(&mut self) {
        for host in self.hosts.values_mut() {
            host.pause();
        }
    }

    pub fn refresh(&mut self) {
        self.pause();
        for host in self.hosts.values_mut() {
            let mut data = host.data.lock();
            data.status = MonitorStatus::Idle;
            data.accelerators = AcceleratorCache::default();
        }
    }

    pub fn release(&mut self, session: SessionId) {
        self.profiles.retain(|_, sessions| {
            sessions.remove(&session);
            !sessions.is_empty()
        });
        if let Some(identity) = self.alias.remove(&session)
            && !self.alias.values().any(|alias| alias == &identity)
        {
            self.hosts.remove(&identity);
        }
    }
}

impl Host {
    fn pause(&mut self) {
        if self.worker.take().is_some() {
            let mut data = self.data.lock();
            if matches!(
                data.status,
                MonitorStatus::Polling | MonitorStatus::Error(_)
            ) {
                data.status = MonitorStatus::Idle;
            }
        }
    }

    fn start(
        &mut self,
        connection: SshConnectionHandle,
        intervals: [Duration; 2],
        runtime: &Handle,
    ) {
        let [metrics_interval, accelerator_interval] =
            intervals.map(|interval| interval.max(Duration::from_secs(1)));
        let data = self.data.clone();
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let worker_connection = connection.clone();
        let task = runtime.spawn(async move {
            let remote = RemoteOps(connection);
            let metrics = async {
                if data.lock().status == MonitorStatus::Unsupported {
                    return;
                }
                let mut invalid_attempts = 0;
                loop {
                    let result = remote.capture(LINUX_MONITOR_EXEC_CMD, &cancel).await;
                    {
                        let mut data = data.lock();
                        if cancel.is_cancelled() {
                            return;
                        }
                        match result {
                            Ok(output) => {
                                let now = Instant::now();
                                let elapsed = data
                                    .last_sample
                                    .map_or(1.0, |prior| now.duration_since(prior).as_secs_f64());
                                if data
                                    .ring
                                    .push_from_proc_output(&output.output, elapsed)
                                    .is_some()
                                {
                                    data.last_sample = Some(now);
                                    data.status = MonitorStatus::Polling;
                                    invalid_attempts = 0;
                                } else {
                                    invalid_attempts += 1;
                                    if invalid_attempts >= 2 {
                                        data.status = MonitorStatus::Unsupported;
                                        return;
                                    }
                                    data.status =
                                        MonitorStatus::Error("Invalid system metrics".into());
                                }
                            }
                            Err(error) => data.status = MonitorStatus::Error(error.to_string()),
                        }
                    }
                    if cancelled_during(metrics_interval, &cancel).await {
                        return;
                    }
                }
            };
            let accelerators = async {
                let mut cache = data.lock().accelerators.clone();
                while !cache.absent() && !cancel.is_cancelled() {
                    cache.refresh(&remote, &cancel).await;
                    {
                        let mut data = data.lock();
                        if cancel.is_cancelled() {
                            return;
                        }
                        data.accelerators = cache.clone();
                    }
                    if cancelled_during(accelerator_interval, &cancel).await {
                        return;
                    }
                }
            };
            tokio::join!(metrics, accelerators);
        });
        self.worker = Some(Worker {
            connection: worker_connection,
            intervals,
            cancel: worker_cancel,
            task,
        });
    }
}

async fn cancelled_during(duration: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(duration) => false,
    }
}
