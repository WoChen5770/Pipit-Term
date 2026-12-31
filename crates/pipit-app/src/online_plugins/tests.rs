use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pipit_core::external_plugin_service::PluginError as ServicePluginError;
use pipit_core::external_tools::{PLUGIN_FORMAT_VERSION, PluginManifest, ToolId};
use pipit_core::online_plugin_registry::{
    MAX_REGISTRY_BYTES, OnlineInstallPhase, OnlineInstallProgress, OnlineInstallRequest,
    OnlinePluginError, OnlinePluginService, OnlinePluginTarget,
};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;

use super::ReqwestOnlinePluginService;
use crate::external_plugins::{PluginManager, PluginStatus};

fn make_plugin_package(tool: ToolId, version: &str, padding_len: usize) -> Vec<u8> {
    let manifest = PluginManifest {
        format_version: PLUGIN_FORMAT_VERSION,
        tool_id: tool,
        version: version.to_owned(),
        purpose: tool.protocol(),
        executable: tool.executable_name().to_owned(),
    };
    let mut exe = vec![b'M', b'Z'];
    exe.extend((0..padding_len).map(|i| (i % 251) as u8));

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file("manifest.json", stored).unwrap();
        writer
            .write_all(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        writer.start_file(manifest.executable, stored).unwrap();
        writer.write_all(&exe).unwrap();
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Clone)]
struct MockResponse {
    status: &'static str,
    body: Vec<u8>,
    content_length: Option<u64>,
    chunk_size: Option<usize>,
    chunk_delay: Duration,
}

impl MockResponse {
    fn ok(body: Vec<u8>) -> Self {
        let len = body.len() as u64;
        Self {
            status: "200 OK",
            body,
            content_length: Some(len),
            chunk_size: None,
            chunk_delay: Duration::ZERO,
        }
    }

    fn ok_streamed(body: Vec<u8>, chunk_size: usize, chunk_delay: Duration) -> Self {
        let len = body.len() as u64;
        Self {
            status: "200 OK",
            body,
            content_length: Some(len),
            chunk_size: Some(chunk_size),
            chunk_delay,
        }
    }
}

async fn start_mock_server(
    routes: HashMap<String, MockResponse>,
) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = Arc::new(routes);
    let hits = Arc::new(Mutex::new(Vec::new()));
    let hits_clone = Arc::clone(&hits);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let routes = Arc::clone(&routes);
            let hits = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                hits.lock().unwrap().push(path.clone());

                let Some(resp) = routes.get(&path).cloned() else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };

                let header = match resp.content_length {
                    Some(len) => format!(
                        "HTTP/1.1 {}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
                        resp.status
                    ),
                    None => format!("HTTP/1.1 {}\r\nConnection: close\r\n\r\n", resp.status),
                };
                if stream.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                if let Some(chunk_size) = resp.chunk_size {
                    for chunk in resp.body.chunks(chunk_size) {
                        if stream.write_all(chunk).await.is_err() {
                            return;
                        }
                        if !resp.chunk_delay.is_zero() {
                            tokio::time::sleep(resp.chunk_delay).await;
                        }
                    }
                } else {
                    let _ = stream.write_all(&resp.body).await;
                }
            });
        }
    });

    (format!("http://{addr}"), hits, handle)
}

fn fixture_manager() -> (tempfile::TempDir, Arc<PluginManager>) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("plugins");
    (dir, Arc::new(PluginManager::new(root).unwrap()))
}

fn progress_collector() -> (
    Arc<Mutex<Vec<OnlineInstallProgress>>>,
    Arc<dyn Fn(OnlineInstallProgress) + Send + Sync>,
) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let cloned = Arc::clone(&events);
    let cb = Arc::new(move |progress: OnlineInstallProgress| {
        cloned.lock().unwrap().push(progress);
    });
    (events, cb)
}

fn tool_status(manager: &PluginManager, tool: ToolId) -> PluginStatus {
    manager
        .list()
        .into_iter()
        .find(|info| info.tool == tool)
        .unwrap()
        .status
}

#[tokio::test]
async fn concurrent_multi_tool_downloads_report_monotonic_progress_and_install() {
    let (_dir, manager) = fixture_manager();
    let putty_pkg = make_plugin_package(ToolId::Putty, "1.0.0", 24 * 1024);
    let xshell_pkg = make_plugin_package(ToolId::Xshell, "2.1.0", 28 * 1024);
    let winscp_pkg = make_plugin_package(ToolId::Winscp, "1.3.0", 20 * 1024);

    let mut routes = HashMap::new();
    routes.insert(
        "/putty.pipit-plugin".into(),
        MockResponse::ok_streamed(putty_pkg.clone(), 4096, Duration::from_millis(2)),
    );
    routes.insert(
        "/xshell.pipit-plugin".into(),
        MockResponse::ok_streamed(xshell_pkg.clone(), 4096, Duration::from_millis(2)),
    );
    routes.insert(
        "/winscp.pipit-plugin".into(),
        MockResponse::ok_streamed(winscp_pkg.clone(), 4096, Duration::from_millis(2)),
    );
    let (base, _hits, server) = start_mock_server(routes).await;

    let service = Arc::new(
        ReqwestOnlinePluginService::new_for_test(
            Arc::clone(&manager),
            format!("{base}/registry.json"),
        )
        .unwrap(),
    );

    let (p1, cb1) = progress_collector();
    let (p2, cb2) = progress_collector();
    let (p3, cb3) = progress_collector();

    let jobs = [
        (
            ToolId::Putty,
            "1.0.0",
            "/putty.pipit-plugin",
            putty_pkg,
            cb1,
        ),
        (
            ToolId::Xshell,
            "2.1.0",
            "/xshell.pipit-plugin",
            xshell_pkg,
            cb2,
        ),
        (
            ToolId::Winscp,
            "1.3.0",
            "/winscp.pipit-plugin",
            winscp_pkg,
            cb3,
        ),
    ];

    let handles: Vec<_> = jobs
        .into_iter()
        .map(|(tool, version, path, bytes, cb)| {
            let service = Arc::clone(&service);
            let url = format!("{base}{path}");
            tokio::spawn(async move {
                service
                    .install_online(
                        OnlineInstallRequest {
                            tool,
                            expected_version: version.into(),
                            target: OnlinePluginTarget {
                                url,
                                sha256: sha256_hex(&bytes),
                                size: bytes.len() as u64,
                            },
                            mirror: None,
                        },
                        cb,
                        CancellationToken::new(),
                    )
                    .await
            })
        })
        .collect();

    for handle in handles {
        handle.await.unwrap().unwrap();
    }

    assert_eq!(tool_status(&manager, ToolId::Putty), PluginStatus::Enabled);
    assert_eq!(tool_status(&manager, ToolId::Xshell), PluginStatus::Enabled);
    assert_eq!(tool_status(&manager, ToolId::Winscp), PluginStatus::Enabled);
    assert_eq!(
        manager
            .verify_installed(ToolId::Xshell)
            .unwrap()
            .manifest
            .version,
        "2.1.0"
    );

    for events in [p1, p2, p3] {
        let log = events.lock().unwrap();
        assert!(!log.is_empty());
        let download_percents: Vec<u8> = log
            .iter()
            .filter(|e| e.phase == OnlineInstallPhase::Downloading)
            .filter_map(|e| e.percent)
            .collect();
        assert_eq!(download_percents.first().copied(), Some(0));
        assert_eq!(download_percents.last().copied(), Some(100));
        assert!(download_percents.windows(2).all(|w| w[0] <= w[1]));
        assert!(log.iter().any(|e| e.phase == OnlineInstallPhase::Verifying));
        assert!(
            log.iter()
                .any(|e| e.phase == OnlineInstallPhase::Installing)
        );
    }

    server.abort();
}

#[tokio::test]
async fn cancel_in_flight_download_stops_and_leaves_plugin_uninstalled() {
    let (_dir, manager) = fixture_manager();
    let pkg = make_plugin_package(ToolId::Putty, "1.0.0", 40 * 1024);
    let mut routes = HashMap::new();
    routes.insert(
        "/slow.pipit-plugin".into(),
        MockResponse::ok_streamed(pkg.clone(), 1024, Duration::from_millis(25)),
    );
    let (base, _hits, server) = start_mock_server(routes).await;

    let service = ReqwestOnlinePluginService::new_for_test(
        Arc::clone(&manager),
        format!("{base}/registry.json"),
    )
    .unwrap();

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let cb = Arc::new(move |progress: OnlineInstallProgress| {
        if progress.phase == OnlineInstallPhase::Downloading && progress.downloaded_bytes > 0 {
            cancel_trigger.cancel();
        }
    });

    let err = service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.0.0".into(),
                target: OnlinePluginTarget {
                    url: format!("{base}/slow.pipit-plugin"),
                    sha256: sha256_hex(&pkg),
                    size: pkg.len() as u64,
                },
                mirror: None,
            },
            cb,
            cancel,
        )
        .await
        .unwrap_err();
    assert_eq!(err, OnlinePluginError::Cancelled);
    assert_eq!(
        tool_status(&manager, ToolId::Putty),
        PluginStatus::NotInstalled
    );
    server.abort();
}

#[tokio::test]
async fn rejects_sha_mismatch_size_mismatch_oversized_stream_and_tool_mismatch() {
    let (_dir, manager) = fixture_manager();
    let putty_pkg = make_plugin_package(ToolId::Putty, "1.0.0", 1024);
    let xshell_pkg = make_plugin_package(ToolId::Xshell, "1.0.0", 1024);

    let mut routes = HashMap::new();
    routes.insert(
        "/putty.pipit-plugin".into(),
        MockResponse::ok(putty_pkg.clone()),
    );
    routes.insert(
        "/xshell.pipit-plugin".into(),
        MockResponse::ok(xshell_pkg.clone()),
    );
    routes.insert(
        "/overstream.pipit-plugin".into(),
        MockResponse {
            status: "200 OK",
            body: vec![b'X'; 4096],
            content_length: None,
            chunk_size: Some(512),
            chunk_delay: Duration::ZERO,
        },
    );
    let (base, _hits, server) = start_mock_server(routes).await;

    let service = ReqwestOnlinePluginService::new_for_test(
        Arc::clone(&manager),
        format!("{base}/registry.json"),
    )
    .unwrap();
    let (_, cb) = progress_collector();

    // 1. SHA-256 mismatch
    let err = service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.0.0".into(),
                target: OnlinePluginTarget {
                    url: format!("{base}/putty.pipit-plugin"),
                    sha256: "0".repeat(64),
                    size: putty_pkg.len() as u64,
                },
                mirror: None,
            },
            cb.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, OnlinePluginError::IntegrityMismatch);

    // 2. Declared size mismatch (content-length doesn't match)
    let err = service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.0.0".into(),
                target: OnlinePluginTarget {
                    url: format!("{base}/putty.pipit-plugin"),
                    sha256: sha256_hex(&putty_pkg),
                    size: putty_pkg.len() as u64 + 100,
                },
                mirror: None,
            },
            cb.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, OnlinePluginError::IntegrityMismatch);

    // 3. Oversized stream exceeding declared target.size (without Content-Length)
    let err = service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.0.0".into(),
                target: OnlinePluginTarget {
                    url: format!("{base}/overstream.pipit-plugin"),
                    sha256: sha256_hex(&vec![b'X'; 100]),
                    size: 100,
                },
                mirror: None,
            },
            cb.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, OnlinePluginError::SizeLimit);

    // 4. Cross-tool manifest.tool_id mismatch
    let err = service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.0.0".into(),
                target: OnlinePluginTarget {
                    url: format!("{base}/xshell.pipit-plugin"),
                    sha256: sha256_hex(&xshell_pkg),
                    size: xshell_pkg.len() as u64,
                },
                mirror: None,
            },
            cb,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, OnlinePluginError::ToolMismatch);
    assert_eq!(
        tool_status(&manager, ToolId::Putty),
        PluginStatus::NotInstalled
    );

    server.abort();
}

#[tokio::test]
async fn mirror_prefix_and_custom_json_registry_with_relative_package_url_work() {
    let (_dir, manager) = fixture_manager();
    let putty_pkg = make_plugin_package(ToolId::Putty, "1.0.0", 512);
    let sha = sha256_hex(&putty_pkg);
    let size = putty_pkg.len() as u64;

    let official_registry =
        "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/registry/registry.json";
    let github_pkg_url = "https://github.com/WoChen5770/PipitTerm-Plugins/releases/download/plugin-putty-v1.0.0/pipit-putty-1.0.0.pipit-plugin";

    let prefix_registry_body = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "plugins": [{
            "id": "putty",
            "kind": "tool-adapter",
            "purpose": "ssh",
            "version": "1.0.0",
            "targets": {
                "test-target": {
                    "url": github_pkg_url,
                    "sha256": sha,
                    "size": size
                }
            }
        }]
    }))
    .unwrap();

    let custom_registry_body = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "plugins": [{
            "id": "putty",
            "kind": "tool-adapter",
            "purpose": "ssh",
            "version": "1.1.0",
            "targets": {
                "test-target": {
                    "url": "packages/pipit-putty.pipit-plugin",
                    "sha256": sha,
                    "size": size
                }
            }
        }]
    }))
    .unwrap();

    let mut routes = HashMap::new();
    routes.insert(
        format!("/gh-proxy/{official_registry}"),
        MockResponse::ok(prefix_registry_body),
    );
    routes.insert(
        format!("/gh-proxy/{github_pkg_url}"),
        MockResponse::ok(putty_pkg.clone()),
    );
    routes.insert(
        "/corp/registry.json".into(),
        MockResponse::ok(custom_registry_body),
    );
    routes.insert(
        "/corp/packages/pipit-putty.pipit-plugin".into(),
        MockResponse::ok(putty_pkg.clone()),
    );
    routes.insert(
        "/huge/registry.json".into(),
        MockResponse::ok(vec![b' '; MAX_REGISTRY_BYTES + 1]),
    );
    let (base, hits, server) = start_mock_server(routes).await;

    let service = ReqwestOnlinePluginService::new_for_test(
        Arc::clone(&manager),
        official_registry.to_owned(),
    )
    .unwrap();
    let (_, cb) = progress_collector();

    // Prefix mirror fetches rewritten registry and rewritten package URL.
    let prefix_mirror = Some(format!("{base}/gh-proxy"));
    let catalog = service.fetch_registry(prefix_mirror.clone()).await.unwrap();
    let target = catalog
        .entry(ToolId::Putty)
        .unwrap()
        .target_for("test-target")
        .unwrap()
        .clone();
    service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.0.0".into(),
                target,
                mirror: prefix_mirror,
            },
            cb.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(tool_status(&manager, ToolId::Putty), PluginStatus::Enabled);

    // Custom .json registry resolves relative package URL cleanly.
    let custom_mirror = Some(format!("{base}/corp/registry.json"));
    let catalog = service.fetch_registry(custom_mirror.clone()).await.unwrap();
    assert_eq!(catalog.entry(ToolId::Putty).unwrap().version, "1.1.0");
    let rel_target = catalog
        .entry(ToolId::Putty)
        .unwrap()
        .target_for("test-target")
        .unwrap()
        .clone();
    service
        .install_online(
            OnlineInstallRequest {
                tool: ToolId::Putty,
                expected_version: "1.1.0".into(),
                target: rel_target,
                mirror: custom_mirror,
            },
            cb,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Oversized registry payload is rejected.
    let err = service
        .fetch_registry(Some(format!("{base}/huge/registry.json")))
        .await
        .unwrap_err();
    assert!(matches!(err, OnlinePluginError::InvalidRegistry(_)));

    let recorded = hits.lock().unwrap().clone();
    assert!(recorded.contains(&format!("/gh-proxy/{official_registry}")));
    assert!(recorded.contains(&format!("/gh-proxy/{github_pkg_url}")));
    assert!(recorded.contains(&"/corp/registry.json".to_owned()));
    assert!(recorded.contains(&"/corp/packages/pipit-putty.pipit-plugin".to_owned()));

    server.abort();
}

#[tokio::test]
async fn online_upgrade_preserves_disabled_state_and_rejects_in_use_plugin() {
    let (dir, manager) = fixture_manager();
    let v1_path = dir.path().join("putty-v1.pipit-plugin");
    std::fs::write(&v1_path, make_plugin_package(ToolId::Putty, "1.0.0", 256)).unwrap();
    manager
        .install(manager.preview_package(&v1_path).unwrap())
        .unwrap();

    let v2_bytes = make_plugin_package(ToolId::Putty, "2.0.0", 512);
    let mut routes = HashMap::new();
    routes.insert(
        "/putty-v2.pipit-plugin".into(),
        MockResponse::ok(v2_bytes.clone()),
    );
    let (base, _hits, server) = start_mock_server(routes).await;

    let service = ReqwestOnlinePluginService::new_for_test(
        Arc::clone(&manager),
        format!("{base}/registry.json"),
    )
    .unwrap();
    let (_, cb) = progress_collector();
    let req = OnlineInstallRequest {
        tool: ToolId::Putty,
        expected_version: "2.0.0".into(),
        target: OnlinePluginTarget {
            url: format!("{base}/putty-v2.pipit-plugin"),
            sha256: sha256_hex(&v2_bytes),
            size: v2_bytes.len() as u64,
        },
        mirror: None,
    };

    // In-use lease blocks online upgrade safely and keeps v1.0.0.
    let lease = manager.begin_use(ToolId::Putty).unwrap();
    let err = service
        .install_online(req.clone(), cb.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err, OnlinePluginError::Install(ServicePluginError::Busy));
    assert_eq!(
        manager
            .verify_installed(ToolId::Putty)
            .unwrap()
            .manifest
            .version,
        "1.0.0"
    );
    drop(lease);

    // Disabled state is preserved across online upgrade.
    manager.set_enabled(ToolId::Putty, false).unwrap();
    service
        .install_online(req, cb, CancellationToken::new())
        .await
        .unwrap();
    let upgraded = manager.verify_installed(ToolId::Putty).unwrap();
    assert_eq!(upgraded.manifest.version, "2.0.0");
    assert!(!upgraded.state.enabled);
    assert_eq!(tool_status(&manager, ToolId::Putty), PluginStatus::Disabled);

    server.abort();
}
