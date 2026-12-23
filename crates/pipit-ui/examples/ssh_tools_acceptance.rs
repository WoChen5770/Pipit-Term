use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, AppearanceMode, AuthMethod, HostProfile, HostsViewMode, ProtocolConfig,
    SecretText, SessionDestination, SessionId, SessionRegistry, SessionState, SettingsStore,
    SidebarMode, SshHostConfig, TunnelDirection, TunnelRule, VaultRecordMeta,
};
use pipit_transport::{
    TransferOperation, TransferState, TransferTarget, compute_sha256_fingerprint,
};
use pipit_ui::{AppShell, CrispIconAssets, ThemeRegistry, apply_ui_theme};
use pipit_vault::VaultService;
use russh::keys::{Algorithm, PrivateKey, PublicKeyBase64};
use russh::server::{self, Auth, Msg, Server, Session};
use russh::{Channel, ChannelId};
use uuid::Uuid;

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}

#[derive(Clone, Default)]
struct FixtureServer {
    samples: Arc<AtomicUsize>,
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
        session.data(channel, b"\x1b[2J\x1b[HSSH tools acceptance\r\nLocal disposable fixture\r\n\r\nfixture@localhost:~$ ".as_slice().into())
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
            "[{\"Config\":{\"Env\":[\"APP_ENV=production\",\"DATABASE_URL=fixture-secret\"]},\"Mounts\":[{\"Source\":\"/srv/config\",\"Destination\":\"/etc/app\",\"Mode\":\"ro\"}]}]".into()
        } else if command.starts_with("docker logs") {
            "2026-12-23T08:00:01Z INFO Server listening on 0.0.0.0:8080\n2026-12-23T08:00:02Z INFO Database connection ready\n2026-12-23T08:00:03Z INFO GET /health 200 2ms\n".into()
        } else if command.starts_with("LC_ALL=C ps") {
            "123 1 app 72.4 4.2 688128 02:43:17 api-server /usr/bin/api-server --port 8080\n234 1 postgres 12.8 18.1 2965504 12:11:48 postgres /usr/lib/postgresql/17/bin/postgres\n345 1 root 0.3 0.7 114688 03:28:15 dockerd /usr/bin/dockerd\n456 1 root 0.1 0.1 16384 01:02:30 sshd /usr/sbin/sshd -D\n".into()
        } else if command.starts_with("LC_ALL=C ss") {
            "tcp LISTEN 0 128 0.0.0.0:8080 0.0.0.0:* users:((\"api-server\",pid=123,fd=9))\ntcp LISTEN 0 128 [::]:5432 [::]:* users:((\"postgres\",pid=234,fd=6))\nudp UNCONN 0 0 127.0.0.1:53 0.0.0.0:* users:((\"dnsmasq\",pid=567,fd=4))\n".into()
        } else if command.starts_with("p=/proc/") {
            let nonce = nonce(&command, "--PIPIT-ARGS-");
            let stat = format!("123 (api-server) S {} 456", vec!["0"; 18].join(" "));
            format!(
                "{stat}\n--PIPIT-ARGS-{nonce}--\n/usr/bin/api-server\0--port\08080\0\n--PIPIT-ENV-{nonce}--\nAPP_ENV=production\0API_KEY=fixture-secret\0\n--PIPIT-STAT-{nonce}--\n{stat}\n"
            )
        } else if command.contains("uname") {
            "Linux\n".into()
        } else if command.contains("pwd") {
            "/srv/app\n".into()
        } else {
            String::new()
        };
        session.data(channel, output.into_bytes().into())?;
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
    for (name, direction) in [
        (
            "PostgreSQL",
            TunnelDirection::Local {
                bind_host: "127.0.0.1".into(),
                bind_port: 15432,
                remote_host: "127.0.0.1".into(),
                remote_port: 5432,
            },
        ),
        (
            "Development callback",
            TunnelDirection::Remote {
                bind_host: "127.0.0.1".into(),
                bind_port: 18080,
                local_host: "127.0.0.1".into(),
                local_port: 3000,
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
        vault
            .save_tunnel(TunnelRule {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                host_id: host.meta.id,
                direction,
                auto_start: false,
            })
            .unwrap();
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
                "id": Uuid::new_v4(),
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
            let (handle, _) = gpui_kit::open_window(options, cx, |window, cx| {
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
                    for (button, name) in [
                        ("right-rail-btn-monitor", "monitor"),
                        ("right-rail-btn-containers", "containers"),
                        ("container-details-fa12345678901234", "container-details"),
                        ("remote-detail-back", "containers-return"),
                        ("container-logs-fa12345678901234", "container-logs"),
                        ("remote-detail-back", "containers-return-from-logs"),
                        ("container-pane-2", "compose"),
                        ("right-rail-btn-processes", "processes"),
                        ("remote-proc-mode-ports", "ports"),
                        ("right-rail-btn-tunnels", "tunnels"),
                        ("tunnel-create-rule", "tunnel-form"),
                        ("right-rail-btn-transfers", "transfers"),
                    ] {
                        cx.update(|cx| {
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                window.click(button, cx);
                            })
                            .unwrap()
                        });
                        cx.background_executor()
                            .timer(Duration::from_millis(if name == "monitor" {
                                3200
                            } else {
                                650
                            }))
                            .await;
                        cx.update(|cx| {
                            cx.update_window(handle.into(), |_, window, cx| {
                                window.render_frame(cx);
                                window
                                    .render_to_image()
                                    .unwrap()
                                    .save(capture.join(format!("{name}.png")))
                                    .unwrap();
                            })
                            .unwrap()
                        });
                    }
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
