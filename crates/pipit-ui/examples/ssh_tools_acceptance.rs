//! Native SSH inspector acceptance using a disposable localhost SSH endpoint.
//!
//! `cargo run -p pipit-ui --example ssh_tools_acceptance -- --capture=target/ssh-tools-acceptance/dark`
//! Add `--light`, `--narrow` (820×800), or `--en` to exercise other layouts.
//! Add `--container-only` for the same-tab container split regression alone.
//! Capture mode asserts interactions and exits; without it the window stays open.
//! Transfer progress is injected into the real queue; persisted history is seeded.
//! Tunnel checks relay actual bytes for local, remote, and SOCKS5 forwarding.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use parking_lot::{Mutex, RwLock};
use pipit_core::{
    AppLanguage, AppearanceMode, AuthMethod, HostProfile, HostsViewMode, ProtocolConfig,
    SecretText, SessionDestination, SessionId, SessionRegistry, SessionState, SettingsStore,
    SidebarMode, SshHostConfig, TunnelDirection, TunnelRule, VaultRecordMeta,
};
use pipit_transport::{
    TransferError, TransferOperation, TransferState, TransferTarget, compute_sha256_fingerprint,
};
use pipit_ui::{AppShell, CrispIconAssets, ThemeRegistry, apply_ui_theme};
use pipit_vault::VaultService;
use russh::keys::{Algorithm, PrivateKey, PublicKeyBase64};
use russh::server::{self, Auth, Msg, Server, Session};
use russh::{Channel, ChannelId};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}

#[derive(Clone, Default)]
struct FixtureServer {
    samples: Arc<AtomicUsize>,
    forwards: Arc<Mutex<HashMap<u32, CancellationToken>>>,
    terminals: HashSet<ChannelId>,
}

impl Server for FixtureServer {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}

fn nonce(command: &str, marker: &str) -> String {
    command
        .split_once(marker)
        .unwrap()
        .1
        .split_once("--")
        .unwrap()
        .0
        .to_owned()
}

fn unused_local_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn assert_visible(window: &Window, id: &str) {
    let snapshot = window.try_find(SharedString::from(id.to_owned()));
    assert!(
        snapshot.is_some_and(|element| element.visible()),
        "expected visible acceptance control {id:?}"
    );
}

fn save_capture(window: &mut Window, cx: &mut App, directory: &std::path::Path, name: &str) {
    window.hover("tab-group-content", cx);
    window.render_frame(cx);
    window
        .render_to_image()
        .unwrap()
        .save(directory.join(format!("{name}.png")))
        .unwrap();
}

fn enter(window: &mut Window, cx: &mut App, id: &'static str, value: &str) {
    window.click(id, cx);
    window.press("cmd-a", cx);
    window.press("backspace", cx);
    if !value.is_empty() {
        window.input(value, cx);
    }
    window.render_frame(cx);
    assert_eq!(window.find(id).value(), Some(value));
}

fn terminal_text(registry: &SessionRegistry, session: SessionId) -> String {
    registry
        .get(session)
        .unwrap()
        .runtime_as::<pipit_terminal::TerminalSession>()
        .unwrap()
        .engine()
        .visible_screen_text()
}

async fn verify_forward(port: u16, socks: bool) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        if socks {
            stream.write_all(&[5, 1, 0]).await.unwrap();
            let mut greeting = [0; 2];
            stream.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 0]);
            // CONNECT 127.0.0.1:5432 to the fixture echo service.
            stream
                .write_all(&[5, 1, 0, 1, 127, 0, 0, 1, 0x15, 0x38])
                .await
                .unwrap();
            let mut response = [0; 10];
            stream.read_exact(&mut response).await.unwrap();
            assert_eq!(&response[..2], &[5, 0]);
        }
        let payload = b"pipit native tunnel acceptance";
        stream.write_all(payload).await.unwrap();
        let mut response = vec![0; payload.len()];
        stream.read_exact(&mut response).await.unwrap();
        assert_eq!(response, payload);
    })
    .await
    .expect("SSH tunnel traffic timed out");
}

impl server::Handler for FixtureServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "fixture" && password == "fixture" {
            Auth::Accept
        } else {
            Auth::Reject {
                proceed_with_methods: None,
            }
        })
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    // Echo actual SSH direct-tcpip traffic, without touching external services.
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        if host != "127.0.0.1" || port != 5432 {
            return Ok(false);
        }
        tokio::spawn(async move {
            let mut stream = channel.into_stream();
            let (mut read, mut write) = tokio::io::split(&mut stream);
            let _ = tokio::io::copy(&mut read, &mut write).await;
        });
        Ok(true)
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        if address != "127.0.0.1" {
            return Ok(false);
        }
        let Ok(listener) = tokio::net::TcpListener::bind((address, *port as u16)).await else {
            return Ok(false);
        };
        *port = u32::from(listener.local_addr().unwrap().port());
        let bound_port = *port;
        let cancel = CancellationToken::new();
        self.forwards.lock().insert(bound_port, cancel.clone());
        let handle = session.handle();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((mut socket, peer)) = accepted else { break; };
                        let handle = handle.clone();
                        let cancel = cancel.clone();
                        tokio::spawn(async move {
                            let Ok(channel) = handle.channel_open_forwarded_tcpip(
                                "127.0.0.1", bound_port, peer.ip().to_string(), u32::from(peer.port())
                            ).await else { return; };
                            let mut stream = channel.into_stream();
                            tokio::select! {
                                _ = cancel.cancelled() => {},
                                _ = tokio::io::copy_bidirectional(&mut socket, &mut stream) => {},
                            }
                        });
                    }
                }
            }
        });
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        _: &str,
        port: u32,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        if let Some(cancel) = self.forwards.lock().remove(&port) {
            cancel.cancel();
        }
        Ok(true)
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

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        self.terminals.insert(channel);
        session.data(channel, b"\x1b[2J\x1b[HSSH tools acceptance\r\nLocal disposable fixture\r\n\r\nfixture@localhost:~$ ".as_slice().into())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.terminals.contains(&channel) {
            session.data(channel, data.to_vec().into())?;
        }
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data);
        session.channel_success(channel)?;
        if command.starts_with("docker exec -it ") {
            self.terminals.insert(channel);
            return session.data(
                channel,
                b"Container terminal ready\r\nroot@postgres:/# "
                    .as_slice()
                    .into(),
            );
        }
        let output = if command.starts_with("head -n1 /proc/stat") {
            let sample = self.samples.fetch_add(1, Ordering::Relaxed);
            let active = 200 + sample * 40;
            let idle = 800 + sample * 60;
            format!(
                "cpu {active} 0 0 {idle} 0 0 0 0\n---MEM---\nMemTotal: 16777216 kB\nMemAvailable: 9437184 kB\n---LOAD---\n0.42 0.31 0.28\n---NET---\neth0: {} 0 0 0 0 0 0 0 {} 0 0 0 0 0 0 0\n---DF---\n/dev/sda 100 37 63 37% /\n",
                1200000 + sample * 180000,
                400000 + sample * 24000
            )
        } else if command.contains("smi") {
            String::new()
        } else if command.starts_with("command -v docker") {
            "27.5.1\n".into()
        } else if command.contains("docker ps -a") {
            let nonce = nonce(&command, "--PIPIT-CONTAINERS-");
            let mut rows = Vec::new();
            for (id, name, image, state, project, service) in [
                (
                    "ab12345678901234",
                    "api-gateway",
                    "nginx:1.27-alpine",
                    "running",
                    "platform",
                    "gateway",
                ),
                (
                    "cd12345678901234",
                    "api-service",
                    "registry.example/app:2.4.0",
                    "running",
                    "platform",
                    "api",
                ),
                (
                    "ef12345678901234",
                    "postgres",
                    "postgres:17-alpine",
                    "running",
                    "data",
                    "database",
                ),
                (
                    "fa12345678901234",
                    "redis",
                    "redis:7-alpine",
                    "exited",
                    "data",
                    "cache",
                ),
            ] {
                rows.push(serde_json::json!({ "ID": id, "Names": name, "Image": image,
                    "State": state, "Labels": format!("com.docker.compose.project={project},com.docker.compose.service={service}") }).to_string());
            }
            format!(
                "\n--PIPIT-CONTAINERS-{nonce}--\n{}\n--PIPIT-IMAGES-{nonce}--\n{{\"Repository\":\"nginx\",\"Tag\":\"1.27-alpine\",\"Size\":\"48 MB\"}}\n--PIPIT-VOLUMES-{nonce}--\n{{\"Name\":\"data-postgres\",\"Driver\":\"local\"}}\n",
                rows.join("\n")
            )
        } else if command.contains("docker stats --no-stream") {
            "{\"ID\":\"ab12345678901234\",\"CPUPerc\":\"2.4%\",\"MemUsage\":\"48 MiB / 2 GiB\"}\n{\"ID\":\"cd12345678901234\",\"CPUPerc\":\"18.2%\",\"MemUsage\":\"384 MiB / 2 GiB\"}\n".into()
        } else if command.starts_with("docker inspect") {
            serde_json::json!([{
                "Config": {"Image":"redis:7-alpine", "Env":["APP_ENV=production","DATABASE_URL=fixture-secret"], "ExposedPorts":{"6379/tcp":{}}},
                "State": {"Status":"exited"}, "Path":"docker-entrypoint.sh", "Args":["redis-server"],
                "HostConfig": {"RestartPolicy":{"Name":"unless-stopped"}, "PortBindings":{"6379/tcp":[{"HostIp":"0.0.0.0","HostPort":"16379"},{"HostIp":"::","HostPort":"16379"}]}},
                "NetworkSettings": {"Ports":null, "Networks":{"data_default":{"IPAddress":"172.20.0.3"}}},
                "Mounts": [
                    {"Type":"volume","Source":"/var/lib/docker/volumes/data-redis/_data","Destination":"/data","RW":true},
                    {"Type":"bind","Source":"/srv/config/redis.conf","Destination":"/etc/redis/redis.conf","RW":false}
                ]
            }]).to_string()
        } else if command.starts_with("docker logs") {
            "2026-12-23T08:00:01Z INFO Server listening on 0.0.0.0:8080\n2026-12-23T08:00:02Z INFO Database connection ready\n2026-12-23T08:00:03Z INFO GET /health 200 2ms\n".into()
        } else if command.starts_with("LC_ALL=C ps") {
            "123 1 app 72.4 4.2 688128 02:43:17 api-server /usr/bin/api-server --port 8080\n234 1 postgres 12.8 18.1 2965504 12:11:48 postgres /usr/lib/postgresql/17/bin/postgres\n345 1 root 0.3 0.7 114688 03:28:15 dockerd /usr/bin/dockerd\n456 1 root 0.1 0.1 16384 01:02:30 sshd /usr/sbin/sshd -D\n".into()
        } else if command.starts_with("LC_ALL=C ss") {
            "tcp LISTEN 0 128 0.0.0.0:8080 0.0.0.0:* users:((\"api-server\",pid=123,fd=9))\ntcp LISTEN 0 128 [::]:5432 [::]:* users:((\"postgres\",pid=234,fd=6))\nudp UNCONN 0 0 127.0.0.1:53 0.0.0.0:* users:((\"dnsmasq\",pid=567,fd=4))\n".into()
        } else if command.starts_with("LC_ALL=C id -u") {
            "1000\nfixture\n".into()
        } else if command.starts_with("p=/proc/") {
            let nonce = nonce(&command, "--PIPIT-ARGS-");
            let stat = format!("123 (api-server) S {} 456", vec!["0"; 18].join(" "));
            format!(
                "{stat}\n--PIPIT-ARGS-{nonce}--\n/usr/bin/api-server\0--port\08080\0\n--PIPIT-ENV-{nonce}--\nAPP_ENV=production\0API_KEY=fixture-secret\0\n--PIPIT-UID-{nonce}--\n1000\n--PIPIT-STAT-{nonce}--\n{stat}\n"
            )
        } else if command.contains("uname") {
            "Linux\n".into()
        } else if command.contains("pwd") {
            "/srv/app\n".into()
        } else {
            String::new()
        };
        session.data(channel, output.into_bytes().into())?;
        if command.starts_with("docker logs") && command.contains("--follow") {
            return Ok(());
        }
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

fn main() {
    let arguments: Vec<_> = std::env::args().collect();
    let light = arguments.iter().any(|arg| arg == "--light");
    let narrow = arguments.iter().any(|arg| arg == "--narrow");
    let english = arguments.iter().any(|arg| arg == "--en");
    let container_only = arguments.iter().any(|arg| arg == "--container-only");
    let capture = arguments
        .iter()
        .find_map(|arg| arg.strip_prefix("--capture="))
        .map(std::path::PathBuf::from);
    let directory = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let key = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519).unwrap();
    let public = key.public_key().public_key_base64();
    let port = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            FixtureServer::default()
                .run_on_socket(
                    Arc::new(server::Config {
                        keys: vec![key],
                        ..Default::default()
                    }),
                    &listener,
                )
                .await
                .unwrap();
        });
        port
    });
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("disposable ssh tools fixture").unwrap();
    vault
        .upsert_known_host(
            "127.0.0.1",
            port,
            "ssh-ed25519",
            &public,
            compute_sha256_fingerprint(&public),
        )
        .unwrap();
    let mut config = SshHostConfig::new("127.0.0.1", port, "fixture");
    config.auth = AuthMethod::Password {
        password: SecretText::new("fixture"),
    };
    let host = vault
        .save_host(HostProfile {
            meta: VaultRecordMeta::new(Uuid::nil()),
            name: "Production · SSH fixture".into(),
            group_id: None,
            tags: Vec::new(),
            protocol: ProtocolConfig::Ssh(config),
            notes: None,
            appearance: Default::default(),
        })
        .unwrap();
    let local_tunnel_port = unused_local_port();
    let remote_tunnel_port = unused_local_port();
    let echo_port = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut read, mut write) = stream.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        port
    });
    let mut local_tunnel_id = Uuid::nil();
    let mut remote_tunnel_id = Uuid::nil();
    for (name, direction) in [
        (
            "PostgreSQL",
            TunnelDirection::Local {
                bind_host: "127.0.0.1".into(),
                bind_port: local_tunnel_port,
                remote_host: "127.0.0.1".into(),
                remote_port: 5432,
            },
        ),
        (
            "Development callback",
            TunnelDirection::Remote {
                bind_host: "127.0.0.1".into(),
                bind_port: remote_tunnel_port,
                local_host: "127.0.0.1".into(),
                local_port: echo_port,
            },
        ),
        (
            "Private network",
            TunnelDirection::Dynamic {
                bind_host: "127.0.0.1".into(),
                bind_port: 1080,
            },
        ),
    ] {
        let saved = vault
            .save_tunnel(TunnelRule {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                host_id: host.meta.id,
                direction,
                auto_start: false,
            })
            .unwrap();
        if name == "PostgreSQL" {
            local_tunnel_id = saved.meta.id;
        } else if name == "Development callback" {
            remote_tunnel_id = saved.meta.id;
        }
    }
    let target = TransferTarget {
        session: SessionId::new(),
        title: host.name.clone(),
        destination: SessionDestination {
            host_profile_id: Some(host.meta.id),
            address: format!("fixture@127.0.0.1:{port}"),
            temporary_ssh: false,
        },
    };
    let failed_transfer_id = Uuid::new_v4();
    let oldest_transfer_id = Uuid::new_v4();
    let jobs: Vec<_> = (0..103)
        .map(|index| {
            let operation = if index % 2 == 0 {
                TransferOperation::Download {
                    remote: format!("/srv/backups/database-{index}.tar.zst"),
                    local: directory.path().join(format!("database-{index}.tar.zst")),
                    size: 134217728,
                }
            } else {
                TransferOperation::Upload {
                    local: directory.path().join(format!("release-{index}.zip")),
                    remote: format!("/srv/releases/release-{index}.zip"),
                }
            };
            let state = if index == 102 {
                TransferState::Failed("Connection interrupted during transfer".into())
            } else {
                TransferState::Completed {
                    destination: "/srv/releases".into(),
                    warning: None,
                }
            };
            serde_json::json!({
                "id": if index == 102 { failed_transfer_id } else if index == 0 { oldest_transfer_id } else { Uuid::new_v4() },
                "batch": Uuid::new_v4(),
                "target": target,
                "operation": operation,
                "state": state,
                "bytes_done": 134217728,
                "bytes_total": 134217728,
                "generation": 1,
            })
        })
        .collect();
    std::fs::write(
        directory.path().join("transfers.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "jobs": jobs })).unwrap(),
    )
    .unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = if english {
                AppLanguage::En
            } else {
                AppLanguage::ZhCn
            };
            settings.appearance_mode = if light {
                AppearanceMode::Light
            } else {
                AppearanceMode::Dark
            };
            settings.reduce_motion = true;
            settings.sidebar_mode = SidebarMode::IconRail;
            settings.hosts_view_mode = HostsViewMode::CompactList;
            settings.auto_open_sftp_on_ssh = false;
        })
        .unwrap();
    let registry = Arc::new(SessionRegistry::new());
    let runtime_handle = runtime.handle().clone();
    gpui_kit::application()
        .with_assets(CrispIconAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
            let theme = themes
                .write()
                .resolve_active_theme(
                    if light {
                        AppearanceMode::Light
                    } else {
                        AppearanceMode::Dark
                    },
                    "graphite",
                    "cloud",
                    !light,
                )
                .clone();
            apply_ui_theme(
                if light {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                },
                &theme,
                cx,
            );
            cx.set_global(Resources {
                _runtime: runtime,
                _directory: directory,
            });
            let mut options = TitleBar::window_options();
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(if narrow { 820.0 } else { 1280.0 }), px(800.0)),
                cx,
            )));
            if let Some(titlebar) = &mut options.titlebar {
                titlebar.title = Some("Pipit · SSH Tools Acceptance".into());
            }
            let fixture_vault = Arc::clone(&vault);
            let fixture_runtime = runtime_handle.clone();
            let (handle, shell) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault,
                        settings,
                        themes,
                        runtime_handle,
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
            let transfer_manager = shell.read(cx).transfer_manager();
            let download_progress = Arc::new(AtomicU64::new(32 * 1024 * 1024));
            let download_total = Arc::new(AtomicU64::new(128 * 1024 * 1024));
            let upload_progress = Arc::new(AtomicU64::new(48 * 1024 * 1024));
            let upload_total = Arc::new(AtomicU64::new(96 * 1024 * 1024));
            let download_cancel = CancellationToken::new();
            let download_id = transfer_manager.track_stream(
                target.clone(),
                "database-snapshot.tar.zst".into(),
                false,
                Arc::clone(&download_progress),
                Arc::clone(&download_total),
                download_cancel.clone(),
            );
            let upload_id = transfer_manager.track_stream(
                target.clone(),
                "release-bundle.tar.zst".into(),
                true,
                Arc::clone(&upload_progress),
                Arc::clone(&upload_total),
                CancellationToken::new(),
            );
            cx.activate(true);
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                cx.update(|cx| {
                    cx.update_window(handle.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.hover(SharedString::from(format!("home-row-{}", host.meta.id)), cx);
                        window.click(
                            SharedString::from(format!("host-connect-{}", host.meta.id)),
                            cx,
                        );
                    })
                    .unwrap()
                });
                for attempt in 0..100 {
                    if registry
                        .list()
                        .iter()
                        .any(|meta| meta.state == SessionState::Running)
                    {
                        break;
                    }
                    assert!(attempt < 99, "SSH fixture did not connect");
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }
                if let Some(capture) = capture {
                    std::fs::create_dir_all(&capture).unwrap();
                    let result_path = capture.join("result.json");
                    if result_path.exists() {
                        std::fs::remove_file(&result_path).unwrap();
                    }
                    if !container_only {
                    for (button, marker, name) in [
                        ("right-rail-btn-monitor", "monitor-refresh-btn", "monitor"),
                        (
                            "right-rail-btn-containers",
                            "remote-containers-refresh",
                            "containers",
                        ),
                        (
                            "container-details-fa12345678901234",
                            "remote-port-mappings",
                            "container-details",
                        ),
                        (
                            "remote-detail-back",
                            "remote-containers-refresh",
                            "containers-return",
                        ),
                        (
                            "container-logs-fa12345678901234",
                            "remote-logs-follow-toggle",
                            "container-logs",
                        ),
                        ("remote-logs-follow-toggle", "remote-logs-follow-toggle", "logs-paused"),
                        ("remote-logs-more", "remote-logs-follow-toggle", "logs-more"),
                        ("remote-logs-follow-toggle", "remote-logs-follow-toggle", "logs-following"),
                        (
                            "remote-detail-back",
                            "remote-containers-refresh",
                            "containers-return-from-logs",
                        ),
                        ("container-pane-1", "remote-prune-images", "images"),
                        ("container-pane-2", "compose-open-data", "compose"),
                        ("compose-action-data-1", "remote-action-apply", "compose-confirmation"),
                        ("remote-action-cancel", "compose-open-data", "compose-cancelled"),
                        ("compose-open-data", "container-details-fa12345678901234", "compose-containers"),
                        (
                            "right-rail-btn-processes",
                            "remote-proc-mode-processes",
                            "processes",
                        ),
                        ("fixture-process-details", "remote-environment", "process-details"),
                        ("remote-detail-back", "remote-proc-mode-processes", "processes-return"),
                        ("remote-proc-mode-ports", "remote-proc-mode-ports", "ports"),
                        (
                            "right-rail-btn-tunnels",
                            "right-rail-btn-tunnels",
                            "tunnels",
                        ),
                    ] {
                        cx.update(|cx| {
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                if button == "fixture-process-details" {
                                    window.click(("remote-process-detail", 123u32), cx);
                                } else {
                                    window.click(button, cx);
                                }
                            })
                            .unwrap()
                        });
                        if name == "monitor" {
                            // Allow two samples for CPU and network deltas.
                            cx.background_executor().timer(Duration::from_millis(3200)).await;
                        }
                        for attempt in 0..50 {
                            cx.background_executor().timer(Duration::from_millis(100)).await;
                            let ready = cx.update(|cx| {
                                cx.update_window(handle.into(), |_, window, cx| {
                                    window.render_frame(cx);
                                    let ready = window.try_find(marker).is_some_and(|item| item.visible())
                                        && match button {
                                            "right-rail-btn-processes" => window.try_find(("remote-process-detail", 123u32)).is_some_and(|item| item.visible()),
                                            "remote-proc-mode-ports" => window.try_find(("remote-port-copy", 0usize)).is_some_and(|item| item.visible()),
                                            _ => true,
                                        };
                                    if !ready && attempt == 49 {
                                        save_capture(window, cx, &capture, &format!("failure-{name}"));
                                    }
                                    ready
                                }).unwrap()
                            });
                            if ready { break; }
                            assert!(attempt < 49, "timed out waiting for {name}: {marker}");
                        }
                        cx.update(|cx| {
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                assert_visible(window, marker);
                                match button {
                                    "right-rail-btn-processes" => assert!(
                                        window
                                            .try_find(("remote-process-detail", 123u32))
                                            .is_some_and(|element| element.visible()),
                                        "process view did not reveal fixture process details"
                                    ),
                                    "remote-proc-mode-ports" => assert!(
                                        window
                                            .try_find(("remote-port-copy", 0usize))
                                            .is_some_and(|element| element.visible()),
                                        "ports view did not reveal fixture listener rows"
                                    ),
                                    _ => {}
                                }
                                save_capture(window, cx, &capture, name);
                                if name == "container-details" {
                                    window.click(("remote-port-mappings", 0usize), cx);
                                    assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()), Some("0.0.0.0:16379 → 6379/tcp".into()));
                                    window.scroll("remote-containers-scroll", ScrollDelta::Pixels(point(px(0.0), px(-250.0))), cx);
                                    window.render_frame(cx);
                                    save_capture(window, cx, &capture, "container-mounts-and-networks");
                                    window.click(("remote-mounts-scroll", 1usize), cx);
                                    let copied = cx.read_from_clipboard().and_then(|item| item.text()).unwrap();
                                    assert!(copied.contains("只读") || copied.contains("read-only"));
                                    assert!(copied.contains("/srv/config/redis.conf"));
                                    window.scroll("remote-containers-scroll", ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))), cx);
                                    window.render_frame(cx);
                                }
                                if name == "container-details" || name == "process-details" {
                                    window.click("remote-environment", cx);
                                    window.render_frame(cx);
                                    assert_eq!(window.find("remote-environment").label(), Some(if english {
                                        "Hide environment values"
                                    } else {
                                        "隐藏数值"
                                    }));
                                    save_capture(window, cx, &capture, &format!("{name}-revealed"));
                                    window.click("remote-environment", cx);
                                }
                                if name == "logs-paused" || name == "logs-following" {
                                    assert_eq!(window.find("remote-logs-follow-toggle").label(), Some(
                                        match (english, name == "logs-paused") {
                                            (true, true) => "Resume Following",
                                            (true, false) => "Stop Following",
                                            (false, true) => "继续跟随",
                                            (false, false) => "停止跟随",
                                        }
                                    ));
                                }
                            })
                            .unwrap()
                        });
                    }
                    let tunnel_switch = format!("tun-sw-{local_tunnel_id}");
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            let switch = window.find(SharedString::from(tunnel_switch.clone()));
                            assert_eq!(
                                switch.checked(),
                                Some(false),
                                "fixture tunnel should start stopped"
                            );
                            window.click(SharedString::from(tunnel_switch.clone()), cx);
                        })
                        .unwrap()
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    fixture_runtime.spawn(verify_forward(local_tunnel_port, false)).await.unwrap();
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(
                                window
                                    .find(SharedString::from(tunnel_switch.clone()))
                                    .checked(),
                                Some(true),
                                "starting the local SSH tunnel did not turn its switch on"
                            );
                            save_capture(window, cx, &capture, "tunnels-running");
                            window.click(SharedString::from(tunnel_switch.clone()), cx);
                        })
                        .unwrap()
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(
                                window
                                    .find(SharedString::from(tunnel_switch.clone()))
                                    .checked(),
                                Some(false),
                                "stopping the local SSH tunnel did not turn its switch off"
                            );
                            window.click(SharedString::from(format!("tun-sw-{remote_tunnel_id}")), cx);
                        }).unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    fixture_runtime.spawn(verify_forward(remote_tunnel_port, false)).await.unwrap();
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(window.find(SharedString::from(format!("tun-sw-{remote_tunnel_id}"))).checked(), Some(true));
                            save_capture(window, cx, &capture, "tunnels-remote-running");
                            window.click(SharedString::from(format!("tun-sw-{remote_tunnel_id}")), cx);
                        }).unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    assert!(std::net::TcpListener::bind(("127.0.0.1", remote_tunnel_port)).is_ok(),
                        "stopping reverse forwarding must release the remote listener");
                    // Editing must reuse the existing identity and preserve hidden metadata.
                    let mut original = fixture_vault.list_tunnels().unwrap().into_iter().find(|rule| rule.meta.id == local_tunnel_id).unwrap();
                    original.auto_start = true;
                    let original = fixture_vault.save_tunnel(original).unwrap();
                    for id in [local_tunnel_id, remote_tunnel_id] {
                        let rule = fixture_vault.list_tunnels().unwrap().into_iter().find(|rule| rule.meta.id == id).unwrap();
                        cx.update(|cx| {
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                window.click(SharedString::from(format!("tun-edit-{id}")), cx);
                                window.scroll("right-inspector-scroll", ScrollDelta::Pixels(point(px(0.0), px(100_000.0))), cx);
                                window.render_frame(cx);
                                assert_eq!(window.find("tunnel-name").value(), Some(rule.name.as_str()));
                                assert_eq!(window.find("tunnel-bind-host").value(), Some("127.0.0.1"));
                                let expected_port = if id == local_tunnel_id { local_tunnel_port } else { remote_tunnel_port }.to_string();
                                assert_eq!(window.find("tunnel-port").value(), Some(expected_port.as_str()));
                                let expected_endpoint = if id == local_tunnel_id { "127.0.0.1:5432".to_owned() } else { format!("127.0.0.1:{echo_port}") };
                                assert_eq!(window.find("tunnel-endpoint").value(), Some(expected_endpoint.as_str()));
                                assert_eq!(window.find("tun-add-btn").label(), Some(if english { "Save Changes" } else { "保存修改" }));
                                enter(window, cx, "tunnel-name", "Unsaved draft");
                                save_capture(window, cx, &capture, if id == local_tunnel_id { "tunnel-edit-local" } else { "tunnel-edit-remote" });
                                window.click("tunnel-close-form", cx);
                                window.render_frame(cx);
                                assert_eq!(fixture_vault.list_tunnels().unwrap().into_iter().find(|saved| saved.meta.id == id).unwrap(), rule,
                                    "cancelling an edit must not change the persisted rule");
                            }).unwrap()
                        });
                    }
                    let edited_port = unused_local_port();
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.click(SharedString::from(format!("tun-edit-{local_tunnel_id}")), cx);
                            window.render_frame(cx);
                            enter(window, cx, "tunnel-name", "PostgreSQL edited");
                            enter(window, cx, "tunnel-port", &edited_port.to_string());
                            enter(window, cx, "tunnel-bind-host", "0.0.0.0");
                            window.click("tun-add-btn", cx);
                            window.render_frame(cx);
                            let rules = fixture_vault.list_tunnels().unwrap();
                            assert_eq!(rules.len(), 3, "editing must not create a duplicate rule");
                            let edited = rules.iter().find(|rule| rule.meta.id == local_tunnel_id).unwrap();
                            assert_eq!(edited.host_id, original.host_id);
                            assert!(edited.auto_start);
                            assert_eq!(edited.name, "PostgreSQL edited");
                            assert!(matches!(&edited.direction, TunnelDirection::Local {bind_host, bind_port, remote_host, remote_port} if bind_host == "0.0.0.0" && *bind_port == edited_port && remote_host == "127.0.0.1" && *remote_port == 5432));
                            window.click(SharedString::from(tunnel_switch.clone()), cx);
                        }).unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    fixture_runtime.spawn(verify_forward(edited_port, false)).await.unwrap();
                    assert!(std::net::TcpListener::bind(("127.0.0.1", local_tunnel_port)).is_ok());
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click(SharedString::from(format!("tun-edit-{local_tunnel_id}")), cx);
                            window.scroll("right-inspector-scroll", ScrollDelta::Pixels(point(px(0.0), px(100_000.0))), cx);
                            window.render_frame(cx);
                            save_capture(window, cx, &capture, "tunnel-edit-running");
                            enter(window, cx, "tunnel-name", "PostgreSQL final");
                            window.click("tun-add-btn", cx);
                            window.render_frame(cx);
                            assert_eq!(window.find(SharedString::from(tunnel_switch.clone())).checked(), Some(false),
                                "saving a running rule must stop its stale runtime configuration");
                            save_capture(window, cx, &capture, "tunnel-edited-stopped");
                        }).unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    assert!(std::net::TcpListener::bind(("127.0.0.1", edited_port)).is_ok(), "editing a running rule must release its old listener");
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(window.find(SharedString::from(format!("tun-sw-{remote_tunnel_id}"))).checked(), Some(false));
                            window.click("tunnel-create-rule", cx);
                            window.render_frame(cx);
                            assert_visible(window, "tun-add-btn");
                            save_capture(window, cx, &capture, "tunnel-form");
                            window.click("tun-add-btn", cx);
                            window.render_frame(cx);
                            assert_eq!(fixture_vault.list_tunnels().unwrap().len(), 3,
                                "invalid empty form must not create a rule");
                            window.click("tunnel-mode-remote", cx);
                            window.render_frame(cx);
                            assert_eq!(window.find("tun-add-btn").label(), Some(if english {
                                "Save Remote Forward"
                            } else { "保存远程转发" }));
                            assert_visible(window, "tunnel-endpoint");
                            save_capture(window, cx, &capture, "tunnel-form-remote");
                            window.click("tunnel-mode-dynamic", cx);
                            window.render_frame(cx);
                            assert!(window.try_find("tunnel-endpoint").is_none());
                            save_capture(window, cx, &capture, "tunnel-form-socks");
                            enter(window, cx, "tunnel-name", "Acceptance SOCKS");
                            enter(window, cx, "tunnel-port", "0");
                            window.click("tun-add-btn", cx);
                            window.render_frame(cx);
                            assert_eq!(fixture_vault.list_tunnels().unwrap().len(), 3);
                            save_capture(window, cx, &capture, "tunnel-form-invalid");
                            window.click("pipit-toast-close", cx);
                        }).unwrap()
                    });
                    let socks_port = unused_local_port();
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            enter(window, cx, "tunnel-port", &socks_port.to_string());
                            window.click("tun-add-btn", cx);
                            window.render_frame(cx);
                            assert!(window.try_find("tun-add-btn").is_none());
                        }).unwrap()
                    });
                    let socks_rule = fixture_vault.list_tunnels().unwrap().into_iter()
                        .find(|rule| rule.name == "Acceptance SOCKS").expect("rule was not saved");
                    let socks_switch = format!("tun-sw-{}", socks_rule.meta.id);
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click(SharedString::from(format!("tun-edit-{}", socks_rule.meta.id)), cx);
                            window.scroll("right-inspector-scroll", ScrollDelta::Pixels(point(px(0.0), px(100_000.0))), cx);
                            window.render_frame(cx);
                            assert!(window.try_find("tunnel-endpoint").is_none(), "editing SOCKS must keep dynamic mode");
                            assert_eq!(window.find("tunnel-port").value(), Some(socks_port.to_string().as_str()));
                            enter(window, cx, "tunnel-name", "Acceptance SOCKS edited");
                            save_capture(window, cx, &capture, "tunnel-edit-socks");
                            window.click("tun-add-btn", cx);
                            let edited = fixture_vault.list_tunnels().unwrap().into_iter().find(|rule| rule.meta.id == socks_rule.meta.id).unwrap();
                            assert_eq!(edited.direction, socks_rule.direction);
                            assert_eq!(edited.name, "Acceptance SOCKS edited");
                            window.scroll("right-inspector-scroll",
                                ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))), cx);
                            window.render_frame(cx);
                            window.click(SharedString::from(socks_switch.clone()), cx);
                        }).unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    fixture_runtime.spawn(verify_forward(socks_port, true)).await.unwrap();
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(window.find(SharedString::from(socks_switch.clone())).checked(), Some(true));
                            save_capture(window, cx, &capture, "tunnels-socks-running");
                            window.click(SharedString::from(format!("tun-del-{}", socks_rule.meta.id)), cx);
                            window.render_frame(cx);
                            assert_visible(window, "confirm-prompt-accept");
                            window.click("confirm-prompt-accept", cx);
                        }).unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    assert_eq!(fixture_vault.list_tunnels().unwrap().len(), 3);
                    assert!(std::net::TcpListener::bind(("127.0.0.1", socks_port)).is_ok(),
                        "deleting an active tunnel must release its listener");
                    assert!(std::net::TcpListener::bind(("127.0.0.1", local_tunnel_port)).is_ok(),
                        "stopping a tunnel must release its listener");
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.click("right-rail-btn-transfers", cx);
                            window.render_frame(cx);
                            assert_visible(window, "transfer-center-scroll");
                            assert_visible(window, &format!("transfer-cancel-{download_id}"));
                            assert_visible(window, &format!("transfer-cancel-{upload_id}"));
                            save_capture(window, cx, &capture, "transfers");
                            window.click("transfer-filter-1", cx);
                            window.render_frame(cx);
                            assert!(window.try_find(SharedString::from(format!(
                                "transfer-copy-path-{failed_transfer_id}"
                            ))).is_none(), "active filter must hide historical failures");
                            assert_visible(window, &format!("transfer-cancel-{download_id}"));
                            assert_visible(window, &format!("transfer-cancel-{upload_id}"));
                            save_capture(window, cx, &capture, "transfers-progress");
                        })
                        .unwrap()
                    });
                    download_progress.fetch_add(8 * 1024 * 1024, Ordering::Relaxed);
                    upload_progress.fetch_add(12 * 1024 * 1024, Ordering::Relaxed);
                    shell.update(cx, |_, cx| cx.notify());
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert!(window.find(SharedString::from(format!("transfer-progress-{download_id}")))
                                .label().unwrap().contains("40.0 MB"));
                            save_capture(window, cx, &capture, "transfers-progress-updated");
                            window.click(SharedString::from(format!("transfer-cancel-{download_id}")), cx);
                            assert!(download_cancel.is_cancelled());
                        }).unwrap()
                    });
                    transfer_manager.finish_stream(download_id, Err(TransferError::Cancelled));
                    upload_progress.store(upload_total.load(Ordering::Relaxed), Ordering::Relaxed);
                    transfer_manager.finish_stream(upload_id, Ok(()));
                    shell.update(cx, |_, cx| cx.notify());
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click("transfer-filter-3", cx);
                            window.render_frame(cx);
                            assert!(window.try_find(SharedString::from(format!(
                                "transfer-cancel-{download_id}"
                            ))).is_none(), "history must not show active controls");
                            assert_visible(
                                window,
                                &format!("transfer-copy-path-{failed_transfer_id}"),
                            );
                            assert!(window.try_find("transfer-load-older").is_some());
                            save_capture(window, cx, &capture, "transfers-history");
                            window.scroll(
                                "transfer-center-scroll",
                                ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))),
                                cx,
                            );
                            window.render_frame(cx);
                            assert_visible(window, "transfer-load-older");
                            window.click("transfer-load-older", cx);
                            window.render_frame(cx);
                            assert!(window.try_find("transfer-load-older").is_none());
                            window.scroll(
                                "transfer-center-scroll",
                                ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))),
                                cx,
                            );
                            window.render_frame(cx);
                            assert_visible(
                                window,
                                &format!("transfer-copy-path-{oldest_transfer_id}"),
                            );
                            save_capture(window, cx, &capture, "transfers-older");
                            assert!(window.try_find("transfer-search").is_none(), "transfer history no longer has a search box");
                        })
                        .unwrap()
                    });
                    cx.background_executor().timer(Duration::from_millis(150)).await;
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            window.click("transfer-filter-2", cx);
                            window.render_frame(cx);
                            assert_visible(window, &format!("transfer-retry-{failed_transfer_id}"));
                            assert!(window.try_find(SharedString::from(format!("transfer-copy-path-{oldest_transfer_id}"))).is_none());
                            save_capture(window, cx, &capture, "transfers-issues");
                            window.click(SharedString::from(format!("transfer-retry-{failed_transfer_id}")), cx);
                            let job = transfer_manager.list().into_iter().find(|job| job.id == failed_transfer_id).unwrap();
                            assert!(serde_json::to_value(&job).unwrap()["generation"].as_u64().unwrap() > 1,
                                "retry must start a new attempt through the matching live SSH session: {job:?}");
                            assert_eq!(job.target.session, target.session,
                                "retry must preserve the original history provenance");
                        }).unwrap()
                    });
                    // This fixture deliberately rejects SFTP: retry must surface the error.
                    for attempt in 0..50 {
                        let job = transfer_manager.list().into_iter().find(|job| job.id == failed_transfer_id).unwrap();
                        if let TransferState::Failed(error) = job.state {
                            assert_ne!(error, "Connection interrupted during transfer");
                            break;
                        }
                        assert!(attempt < 49, "retry did not finish with a visible SFTP error");
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                    }
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            save_capture(window, cx, &capture, "transfers-retry-error");
                            window.click("transfer-clear-completed", cx);
                            window.render_frame(cx);
                            assert_eq!(transfer_manager.list().len(), 2,
                                "clear completed must preserve failed and cancelled transfers");
                            window.click("transfer-filter-3", cx);
                            window.render_frame(cx);
                            save_capture(window, cx, &capture, "transfers-cleared");
                        }).unwrap()
                    });
                    }
                    let host_session = registry.list().into_iter().find(|meta| meta.state == SessionState::Running).unwrap().id;
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.click("right-rail-btn-containers", cx);
                        }).unwrap()
                    });
                    for attempt in 0..50 {
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                        let ready = cx.update(|cx| {
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                if window.try_find("container-pane-0").is_some_and(|item| item.visible()) {
                                    window.click("container-pane-0", cx);
                                }
                                window.render_frame(cx);
                                window.try_find("container-terminal-ef12345678901234").is_some_and(|item| item.visible())
                            }).unwrap()
                        });
                        if ready { break; }
                        assert!(attempt < 49, "container terminal action did not appear");
                    }
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.click("container-terminal-ef12345678901234", cx);
                        }).unwrap()
                    });
                    let mut container_session = None;
                    for attempt in 0..50 {
                        container_session = registry.list().into_iter()
                            .find(|meta| meta.id != host_session && meta.state == SessionState::Running)
                            .map(|meta| meta.id);
                        if container_session.is_some() { break; }
                        assert!(attempt < 49, "container terminal did not open");
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                    }
                    let container_session = container_session.unwrap();
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(window.find_all("tab-group-content").len(), 2);
                            assert!(window.try_find(SharedString::from(format!("top-tab-title-{host_session}"))).is_some());
                            assert!(window.try_find(SharedString::from(format!("top-tab-title-{container_session}"))).is_none(),
                                "container must share the original SSH workspace tab");
                            let left = window.find(SharedString::from(format!("session-pane-header-{host_session}"))).bounds();
                            let right = window.find(SharedString::from(format!("session-pane-header-{container_session}"))).bounds();
                            assert_eq!(left.top(), right.top());
                            assert!(right.left() >= left.right(), "container pane must be to the right of the SSH pane");
                            window.input("container-split-input", cx);
                        }).unwrap()
                    });
                    for attempt in 0..50 {
                        if terminal_text(&registry, container_session).contains("container-split-input") { break; }
                        assert!(attempt < 49, "keyboard input did not reach the container pane");
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                    }
                    assert!(!terminal_text(&registry, host_session).contains("container-split-input"));
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.hover(SharedString::from(format!("session-pane-header-{container_session}")), cx);
                            window.render_frame(cx);
                            window.render_to_image().unwrap().save(capture.join("container-terminal-split.png")).unwrap();
                            window.click(SharedString::from(format!("pane-header-close-{container_session}")), cx);
                            window.render_frame(cx);
                            if window.try_find("confirm-prompt-accept").is_some() {
                                window.click("confirm-prompt-accept", cx);
                            }
                        }).unwrap()
                    });
                    for attempt in 0..50 {
                        if registry.get(container_session).is_none() { break; }
                        assert!(attempt < 49, "closing the container split did not remove its session");
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                    }
                    assert_eq!(registry.get(host_session).unwrap().metadata().state, SessionState::Running);
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            window.render_frame(cx);
                            assert_eq!(window.find_all("tab-group-content").len(), 1);
                            window.input("host-still-connected", cx);
                        }).unwrap()
                    });
                    for attempt in 0..50 {
                        if terminal_text(&registry, host_session).contains("host-still-connected") { break; }
                        assert!(attempt < 49, "closing the container pane disrupted the parent SSH terminal");
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                    }
                    cx.update(|cx| {
                        cx.update_window(handle.into(), |_, window, cx| {
                            save_capture(window, cx, &capture, "container-terminal-closed");
                        }).unwrap()
                    });
                    std::fs::write(&result_path, serde_json::to_vec_pretty(&serde_json::json!({
                        "status": "passed",
                        "theme": if light { "light" } else { "dark" },
                        "width": if narrow { 820 } else { 1280 },
                        "height": 800,
                        "language": if english { "en" } else { "zh-CN" },
                        "fixture": "disposable localhost SSH; seeded transfer history and stream counters",
                        "checks": if container_only {
                            vec!["container terminal splits right in the existing SSH tab, receives input, and closes without disconnecting its parent"]
                        } else {
                            vec!["monitor", "containers", "compose", "container ports, mount type/access and networks; copy rows; environment masking", "logs follow and load more", "processes and ports", "local/remote/SOCKS5 tunnel byte round trips", "tunnel editing, cancellation, identity/metadata preservation, changed bind port and active listener cleanup", "tunnel validation, creation, deletion and listener cleanup", "upload/download progress and cancel", "history pagination, filters, issues, cross-session retry and clear completed without a search box", "container terminal splits right in the existing SSH tab, receives input, and closes without disconnecting its parent"]
                        }
                    })).unwrap()).unwrap();
                    println!("Native SSH tools acceptance passed: {}", capture.display());
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
