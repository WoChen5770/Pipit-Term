use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pipit_core::{
    AuthMethod, CoreResult, HostKeyDecision, SecretText, SessionId, SshHostConfig, TerminalSize,
    TerminalTransport, TransportOutput,
};
use pipit_remote_ops::{Availability, Engine, MonitorRegistry, MonitorTarget, RemoteOps, Signal};
use pipit_transport::{
    HostKeyStore, SshConnectOptions, SshRoute, SshTransport, StoredHostKey,
    compute_sha256_fingerprint, inline_jump, probe_linux_metrics_once,
};
use russh::keys::{Algorithm, PrivateKey, PublicKeyBase64};
use russh::server::{self, Auth, Msg, Server, Session};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const ID: &str = "fixture";
const CONTAINER: &str = "ab12345678901234";

struct FixtureHostKey(u16, StoredHostKey);
impl HostKeyStore for FixtureHostKey {
    fn lookup(&self, host: &str, port: u16) -> Option<StoredHostKey> {
        (host == "127.0.0.1" && port == self.0).then(|| self.1.clone())
    }
    fn save(&self, _: &str, _: u16, _: StoredHostKey) -> CoreResult<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Activity {
    sampling: AtomicUsize,
    accelerators: AtomicUsize,
    signals: AtomicUsize,
    auth: AtomicUsize,
}

#[derive(Clone, Copy)]
enum Docker {
    Available,
    StatsTimedOut,
    Denied,
    Missing,
}

#[derive(Clone)]
struct Fixture {
    docker: Docker,
    activity: Arc<Activity>,
}

impl Server for Fixture {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}

impl server::Handler for Fixture {
    type Error = russh::Error;

    async fn auth_password(&mut self, username: &str, password: &str) -> Result<Auth, Self::Error> {
        self.activity.auth.fetch_add(1, Ordering::SeqCst);
        if username == ID && password == ID {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
            })
        }
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        input: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = std::str::from_utf8(input).unwrap();
        session.channel_success(channel)?;
        let (mut stdout, code) = if command.starts_with("grep '^cpu' /proc/stat") {
            let sample = self.activity.sampling.fetch_add(1, Ordering::SeqCst);
            let active = 10 + sample * 10;
            let idle = 80 + sample * 10;
            (
                format!(
                    "cpu {active} 0 {active} {idle} 0 0 0 0\n---MEM---\nMemTotal: 8388608 kB\nMemAvailable: 4194304 kB\n---LOAD---\n0.1 0.2 0.3\n---NET---\neth0: 321 0 0 0 0 0 0 0 20 0 0 0 0 0 0 0\n---DF---\n/dev/sda 128 64 64 50% /\n"
                ),
                0,
            )
        } else if command.contains("smi") {
            self.activity.accelerators.fetch_add(1, Ordering::SeqCst);
            (String::new(), 127)
        } else if command.starts_with("command -v docker") {
            match self.docker {
                Docker::Available | Docker::StatsTimedOut => ("26.0.1\n".into(), 0),
                Docker::Denied => (
                    "permission denied while trying to connect to the Docker daemon socket\n"
                        .into(),
                    1,
                ),
                Docker::Missing => (String::new(), 127),
            }
        } else if command.contains("docker ps -a") {
            let nonce_start =
                command.find("--PIPIT-CONTAINERS-").unwrap() + "--PIPIT-CONTAINERS-".len();
            let nonce_end = nonce_start + command[nonce_start..].find("--").unwrap();
            let nonce = &command[nonce_start..nonce_end];
            (
                format!(
                    "\n--PIPIT-CONTAINERS-{nonce}--\n{{\"ID\":\"{CONTAINER}\",\"Names\":\"web\",\"State\":\"running\",\"Labels\":\"com.docker.compose.project=demo\"}}\n\n--PIPIT-IMAGES-{nonce}--\n\n--PIPIT-VOLUMES-{nonce}--\n"
                ),
                0,
            )
        } else if command.contains("docker stats --no-stream") {
            match self.docker {
                Docker::StatsTimedOut => (String::new(), 124),
                _ => (
                    format!(
                        "{{\"ID\":\"{CONTAINER}\",\"CPUPerc\":\"1.5%\",\"MemUsage\":\"32 MiB / 1 GiB\"}}\n"
                    ),
                    0,
                ),
            }
        } else if command.starts_with("docker logs") {
            session.data(channel, b"first\nsec".as_slice().into())?;
            ("ond\n".into(), 0)
        } else if command.starts_with("docker exec") {
            assert!(command.contains(CONTAINER));
            session.data(channel, b"container ready\r\n".as_slice().into())?;
            return Ok(());
        } else if command.starts_with("p=/proc/123") {
            let stat = format!("123 (fixture) S {} 456", vec!["0"; 18].join(" "));
            let nonce_start = command.find("--PIPIT-ARGS-").unwrap() + "--PIPIT-ARGS-".len();
            let nonce_end = nonce_start + command[nonce_start..].find("--").unwrap();
            let nonce = &command[nonce_start..nonce_end];
            let args_marker = format!("\n--PIPIT-ARGS-{nonce}--\n");
            let env_marker = format!("\n--PIPIT-ENV-{nonce}--\n");
            let uid_marker = format!("\n--PIPIT-UID-{nonce}--\n");
            let stat_marker = format!("\n--PIPIT-STAT-{nonce}--\n");
            (
                format!(
                    "{stat}{args_marker}fixture\0--work\0{env_marker}PIPIT_NO_ACCESS_{nonce}{uid_marker}1000\n{stat_marker}{stat}\n"
                ),
                0,
            )
        } else if command.contains("kill -s TERM 123") {
            assert!(command.contains("= '456'"));
            self.activity.signals.fetch_add(1, Ordering::SeqCst);
            (String::new(), 0)
        } else if command.starts_with("LC_ALL=C netstat") {
            ("tcp6 0 0 :::8080 :::* LISTEN 123/fixture\n".into(), 0)
        } else {
            (String::new(), 127)
        };
        if !stdout.is_empty() {
            session.data(channel, std::mem::take(&mut stdout).into_bytes().into())?;
        }
        session.exit_status_request(channel, code)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

async fn fixture_options(docker: Docker) -> (SshConnectOptions, Arc<Activity>) {
    let activity = Arc::new(Activity::default());
    let mut fixture = Fixture {
        docker,
        activity: activity.clone(),
    };
    let private = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let public_key_base64 = private.public_key().public_key_base64();
    let key = StoredHostKey {
        key_type: private.algorithm().as_str().to_string(),
        fingerprint_sha256: compute_sha256_fingerprint(&public_key_base64),
        public_key_base64,
    };
    let config = Arc::new(server::Config {
        keys: vec![private],
        ..server::Config::default()
    });
    tokio::spawn(async move {
        let _ = fixture.run_on_socket(config, &listener).await;
    });
    let mut config = SshHostConfig::new("127.0.0.1", port, ID);
    config.auth = AuthMethod::Password {
        password: SecretText::new(ID),
    };
    (
        SshConnectOptions {
            config,
            initial_size: TerminalSize::new(80, 24),
            host_key_store: Arc::new(FixtureHostKey(port, key)),
            host_key_cb: Arc::new(|_| Box::pin(async { HostKeyDecision::Reject })),
            auth_prompt_cb: None,
            check_openssh_known_hosts: false,
            shell_integration: false,
        },
        activity,
    )
}

async fn connect(docker: Docker) -> (SshTransport, Arc<Activity>) {
    let (options, activity) = fixture_options(docker).await;
    let transport = SshTransport::connect(options, &Handle::current())
        .await
        .unwrap();
    (transport, activity)
}

#[tokio::test]
async fn one_shot_samples_cpu_delta_with_one_verified_login_and_no_follow_up_polling() {
    let (options, activity) = fixture_options(Docker::Missing).await;
    let route = SshRoute::resolve(options.config.clone(), inline_jump).unwrap();
    let sample = probe_linux_metrics_once(options, route, &CancellationToken::new())
        .await
        .unwrap();
    assert!((sample.cpu_percent - 66.67).abs() < 0.1);
    assert_eq!(sample.mem_used_mib, 4096);
    assert_eq!(sample.disk_used_percent, 50.0);
    assert_eq!(activity.auth.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_eq!(activity.sampling.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn detects_engine_downgrades_streams_logs_and_opens_an_isolated_pty() {
    let (transport, activity) = connect(Docker::Available).await;
    let connection = transport.connection_handle();
    let remote = RemoteOps(connection.clone());
    let stop = CancellationToken::new();
    assert!(matches!(
        remote.detect_engine(&stop).await.unwrap(),
        Availability::Ready(Engine::Docker, _)
    ));
    let inventory = remote.inventory(Engine::Docker, &stop).await.unwrap();
    assert_eq!(inventory.containers[0].project.as_deref(), Some("demo"));
    let (sender, logs) = watch::channel(String::new());
    remote
        .stream_container_logs(Engine::Docker, CONTAINER, 500, true, &stop, sender)
        .await
        .unwrap();
    assert_eq!(&*logs.borrow(), "first\nsecond\n");
    let command = RemoteOps::container_shell(Engine::Docker, CONTAINER).unwrap();
    let child = SshTransport::open_command_pty(
        connection,
        TerminalSize::new(80, 24),
        &command,
        &Handle::current(),
    )
    .await
    .unwrap();
    let mut output = child.take_output_rx().unwrap();
    let data = tokio::time::timeout(Duration::from_secs(2), output.recv())
        .await
        .unwrap();
    assert!(matches!(data, Some(TransportOutput::Data(bytes)) if bytes == "container ready\r\n"));
    child.close().unwrap();
    assert_eq!(activity.auth.load(Ordering::SeqCst), 1);
    let details = remote.process_details(123, &stop).await.unwrap();
    assert_eq!(details.command, "fixture --work");
    assert!(details.environment.is_none());
    remote
        .signal(&details, Signal::Terminate, &stop)
        .await
        .unwrap();
    assert_eq!(activity.signals.load(Ordering::SeqCst), 1);
    assert_eq!(
        remote.listening_ports(&stop).await.unwrap()[0].pid,
        Some(123)
    );
    for (mode, allowed) in [(Docker::Denied, false), (Docker::Missing, true)] {
        let (transport, _) = connect(mode).await;
        let status = RemoteOps(transport.connection_handle())
            .detect_engine(&stop)
            .await
            .unwrap();
        assert!(if allowed {
            matches!(status, Availability::Missing)
        } else {
            matches!(status, Availability::PermissionDenied)
        });
    }
}

async fn wait_for(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn two_hosts_share_their_views_and_stop_hidden_polling() {
    let (a, calls_a) = connect(Docker::Missing).await;
    let (b, calls_b) = connect(Docker::Missing).await;
    let first = SessionId::new();
    let same_host = SessionId::new();
    let other = SessionId::new();
    let profile = uuid::Uuid::new_v4();
    let targets = || {
        vec![
            MonitorTarget {
                session: first,
                host_profile_id: Some(profile),
                identity: "fixture:a".into(),
                connection: a.connection_handle(),
            },
            MonitorTarget {
                session: same_host,
                host_profile_id: Some(profile),
                identity: "fixture:a".into(),
                connection: a.connection_handle(),
            },
            MonitorTarget {
                session: other,
                host_profile_id: None,
                identity: "fixture:b".into(),
                connection: b.connection_handle(),
            },
        ]
    };
    let mut registry = MonitorRegistry::default();
    let intervals = [Duration::from_secs(1); 2];
    let handle = Handle::current();
    registry.reconcile(
        targets(),
        &HashSet::from([first, same_host, other]),
        intervals,
        &handle,
    );
    wait_for(|| {
        registry
            .view(first)
            .is_some_and(|v| v.no_accelerators && v.samples.len() == 1)
            && registry
                .view(other)
                .is_some_and(|v| v.no_accelerators && v.samples.len() == 1)
    })
    .await;
    assert_eq!(
        registry.view(first).unwrap().samples,
        registry.view(same_host).unwrap().samples
    );
    assert_eq!(calls_a.sampling.load(Ordering::SeqCst), 1);
    assert_eq!(
        registry.view_for_host_profile(profile).unwrap().samples,
        registry.view(first).unwrap().samples
    );
    assert_eq!(calls_b.sampling.load(Ordering::SeqCst), 1);
    registry.reconcile(targets(), &HashSet::from([first]), intervals, &handle);
    wait_for(|| registry.view(first).unwrap().samples.len() >= 2).await;
    assert_eq!(calls_b.sampling.load(Ordering::SeqCst), 1);
    assert_eq!(calls_a.accelerators.load(Ordering::SeqCst), 2);
    assert_eq!(calls_b.accelerators.load(Ordering::SeqCst), 2);
    registry.pause();
}

#[tokio::test]
async fn container_inventory_succeeds_when_stats_times_out() {
    let (options, _) = fixture_options(Docker::StatsTimedOut).await;
    let transport = SshTransport::connect(options, &Handle::current())
        .await
        .unwrap();
    let ops = RemoteOps(transport.connection_handle());
    let stop = CancellationToken::new();
    let inventory = ops.inventory(Engine::Docker, &stop).await.unwrap();
    assert_eq!(inventory.containers.len(), 1);
    assert_eq!(inventory.containers[0].name, "web");
    assert!(inventory.containers[0].resources.is_none());
}
