//! Opt-in live protocol checks using the production engines; no credentials are stored.
//! Run `remote_themes_acceptance ssh|rdp host port username [known-hosts-file]`.
//! The password is read from a terminal with echo disabled. These checks do not replace native UI acceptance.
use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pipit_core::{
    AuthMethod, CoreResult, DesktopScalingMode, DesktopTransport, HostKeyChallenge,
    HostKeyDecision, RdpConfig, RgbColor, SecretText, SessionState, SshHostConfig, TerminalSize,
    TerminalTransport, TransportOutput,
};
use pipit_desktop::RdpSession;
use pipit_terminal::{GridPoint, SelectionKind, SelectionRange, TerminalEngine};
use pipit_transport::sftp::SftpService;
use pipit_transport::ssh::{HostKeyStore, SshConnectOptions, SshTransport, StoredHostKey};
use pipit_ui::ThemeRegistry;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

type CheckResult<T> = Result<T, Box<dyn Error>>;

struct NoStoredKeys;
impl HostKeyStore for NoStoredKeys {
    fn lookup(&self, _: &str, _: u16) -> Option<StoredHostKey> {
        None
    }
    fn save(&self, _: &str, _: u16, _: StoredHostKey) -> CoreResult<()> {
        Ok(())
    }
}

fn password() -> CheckResult<SecretText> {
    let echo_disabled = std::process::Command::new("/bin/stty")
        .arg("-echo")
        .status()?
        .success();
    if !echo_disabled {
        return Err("password input requires a terminal".into());
    }
    struct RestoreEcho;
    impl Drop for RestoreEcho {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/bin/stty").arg("echo").status();
        }
    }
    let restore = RestoreEcho;
    print!("Acceptance password (not echoed): ");
    io::stdout().flush()?;
    let mut text = zeroize::Zeroizing::new(String::new());
    io::stdin().read_line(&mut text)?;
    let secret = SecretText::new(text.trim_end_matches(['\r', '\n']));
    drop(restore);
    println!();
    Ok(secret)
}

fn color_of(engine: &TerminalEngine, text: &str) -> CheckResult<(usize, usize, RgbColor)> {
    for (row, cells) in engine.snapshot(true).cells.iter().enumerate() {
        let line: String = cells.iter().map(|cell| cell.c).collect();
        if let Some(col) = line.find(text) {
            return Ok((row, col, cells[col].fg));
        }
    }
    Err(format!("missing live terminal output: {text}").into())
}

async fn ssh(
    host: &str,
    port: u16,
    username: &str,
    secret: SecretText,
    pins: &Path,
) -> CheckResult<Value> {
    let keys: Vec<String> = std::fs::read_to_string(pins)?
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2).map(str::to_owned))
        .collect();
    if keys.is_empty() {
        return Err("no observed host keys supplied".into());
    }
    let mut config = SshHostConfig::new(host, port, username);
    config.auth = AuthMethod::Password { password: secret };
    let handle = tokio::runtime::Handle::current();
    let transport = SshTransport::connect(SshConnectOptions {
        config, initial_size: TerminalSize::new(96, 32), host_key_store: Arc::new(NoStoredKeys),
        host_key_cb: Arc::new(move |challenge| {
            let accepted = matches!(&challenge, HostKeyChallenge::Unknown { public_key_base64, .. } if keys.contains(public_key_base64));
            Box::pin(async move { if accepted { HostKeyDecision::TrustOnce } else { HostKeyDecision::Reject } })
        }),
        auth_prompt_cb: None, check_openssh_known_hosts: true, shell_integration: false,
    }, &handle).await?;
    let connection = transport.connection_handle();
    let system = connection.exec_stdout("uname -s").await?.trim().to_owned();
    let mut panes = Vec::new();
    let mut pumps = Vec::new();
    for label in ["LEFT", "RIGHT"] {
        let command = format!(
            r#"sh -c 'printf "\033[31mINDEXED_RED_{label}\033[0m \033[38;2;50;160;200mTRUE_RGB\033[0m\n"; printf "PID_%s\n" "$$"; i=0; while [ "$i" -lt 10 ]; do printf "TICK_{label}_%s\n" "$i"; i=$((i+1)); sleep 1; done'"#
        );
        let pane = SshTransport::open_command_pty(
            connection.clone(),
            TerminalSize::new(96, 32),
            &command,
            &handle,
        )
        .await?;
        assert!(pane.connection_handle().same_connection(&connection));
        let engine = Arc::new(TerminalEngine::new(
            TerminalSize::new(96, 32),
            100,
            ThemeRegistry::new().active().palette.clone(),
        ));
        let pump_engine = engine.clone();
        let mut output = pane.take_output_rx().ok_or("missing SSH output stream")?;
        pumps.push(tokio::spawn(async move {
            let mut bytes = 0;
            while let Some(event) = output.recv().await {
                match event {
                    TransportOutput::Data(data) => {
                        bytes += data.len();
                        pump_engine.feed_bytes(&data);
                    }
                    TransportOutput::Detached | TransportOutput::Exited(_) => break,
                }
            }
            bytes
        }));
        panes.push((pane, engine));
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        while panes
            .iter()
            .any(|(_, engine)| !engine.recent_text(32).contains("PID_"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let pids: Vec<String> = panes
        .iter()
        .map(|(_, engine)| {
            engine
                .recent_text(32)
                .lines()
                .find(|line| line.starts_with("PID_"))
                .unwrap()
                .trim()
                .to_owned()
        })
        .collect();
    assert_ne!(pids[0], pids[1]);
    let mut themes = Vec::new();
    for theme in ThemeRegistry::new().list() {
        for (pane, engine) in &panes {
            engine.set_palette(theme.palette.clone());
            let (row, col, red) = color_of(engine, "INDEXED_RED_")?;
            assert_eq!(red, theme.palette.ansi[1]);
            assert_eq!(color_of(engine, "TRUE_RGB")?.2, RgbColor::new(50, 160, 200));
            assert!(pids.iter().any(|pid| engine.recent_text(32).contains(pid)));
            engine.set_selection(Some(SelectionRange {
                start: GridPoint {
                    line: row as i32,
                    col,
                },
                end: GridPoint {
                    line: row as i32,
                    col: col + 10,
                },
                kind: SelectionKind::Character,
            }));
            engine.search("TRUE_RGB", true, false);
            let snapshot = engine.snapshot(true);
            assert_eq!(snapshot.default_bg, theme.palette.background);
            assert_eq!(snapshot.selection_bg, theme.palette.selection_bg);
            assert_eq!(snapshot.search_match_bg, theme.palette.search_match_bg);
            assert_eq!(snapshot.search_active_bg, theme.palette.search_active_bg);
            assert!(!snapshot.visible_search_matches.is_empty());
            engine.clear_selection();
            engine.clear_search();
            pane.resize(TerminalSize::new(100, 32))?;
            engine.resize(TerminalSize::new(100, 32));
        }
        themes.push(theme.id.clone());
    }
    let sftp = SftpService::from_ssh(&connection).await?;
    let remote_dir = format!(
        "/tmp/pipit-theme-acceptance-{}",
        uuid::Uuid::new_v4().simple()
    );
    sftp.mkdir(&remote_dir).await?;
    sftp.chmod(&remote_dir, 0o700).await?;
    let original = format!("{remote_dir}/sample.txt");
    let renamed = format!("{remote_dir}/sample-renamed.txt");
    let test_result: CheckResult<Value> = async {
        let local = tempfile::tempdir()?;
        let source = local.path().join("sample.txt");
        let destination = local.path().join("download.txt");
        let content = "Pipit SFTP round trip\r\n中文与 English\n\tindent preserved\n".as_bytes();
        std::fs::write(&source, content)?;
        let uploaded = Arc::new(AtomicU64::new(0));
        sftp.upload_file(&source, &original, uploaded.clone(), CancellationToken::new()).await?;
        assert!(sftp.list_dir(&remote_dir).await?.iter().any(|entry| entry.name == "sample.txt"));
        sftp.rename(&original, &renamed).await?;
        sftp.chmod(&renamed, 0o640).await?;
        assert_eq!(sftp.stat(&renamed).await?.permissions.unwrap_or(0) & 0o777, 0o640);
        let downloaded = Arc::new(AtomicU64::new(0));
        sftp.download_file(&renamed, &destination, downloaded.clone(), CancellationToken::new()).await?;
        assert_eq!(std::fs::read(destination)?, content);
        Ok(json!({"upload_bytes":uploaded.load(Ordering::Relaxed), "download_bytes":downloaded.load(Ordering::Relaxed),
            "exact_byte_match":true, "directory_listing":true, "rename":true, "permissions":true}))
    }.await;
    for file in [&original, &renamed] {
        if sftp.stat(file).await.is_ok() {
            sftp.remove_file(file).await?;
        }
    }
    sftp.remove_dir(&remote_dir).await?;
    let transfer = test_result?;
    assert_eq!(
        connection
            .exec_stdout("printf PIPIT_CONNECTION_ALIVE")
            .await?,
        "PIPIT_CONNECTION_ALIVE"
    );
    let mut output_bytes = Vec::new();
    for pump in pumps {
        output_bytes.push(tokio::time::timeout(Duration::from_secs(15), pump).await??);
    }
    for (pane, _) in panes {
        pane.close()?;
    }
    transport.close()?;
    Ok(
        json!({"connected":true,"system":system,"same_authenticated_connection":true,
        "independent_remote_pty_pids":pids,"terminal_output_bytes":output_bytes,"themes":themes,
        "indexed_colors_refreshed":true,"true_color_preserved":true,"selection_and_search":true,
        "remote_processes_preserved":true,"sftp":transfer,"remote_test_directory_removed":true,
        "native_ui":false}),
    )
}

async fn rdp(host: &str, port: u16, username: &str, secret: SecretText) -> CheckResult<Value> {
    let session = RdpSession::new(
        RdpConfig {
            hostname: host.into(),
            port,
            domain: None,
            username: username.into(),
            password: Some(secret),
            enable_nla: true,
            scaling_mode: DesktopScalingMode::FitToPane,
            via_ssh_jump: None,
            clipboard_mode: None,
            clipboard_file_transfer: None,
            map_cmd_clipboard_shortcuts: None,
        },
        1024,
        768,
    );
    let mut frames = session.take_frame_rx().ok_or("missing RDP frame stream")?;
    let (tx, mut states) = tokio::sync::mpsc::unbounded_channel();
    session.start(
        &tokio::runtime::Handle::current(),
        Arc::new(move |state| {
            let _ = tx.send(state);
        }),
    );
    let checked: CheckResult<Value> = tokio::time::timeout(Duration::from_secs(40), async {
        let mut running = false;
        let mut first_frame = None;
        while !running || first_frame.is_none() {
            tokio::select! {
                state = states.recv() => match state {
                    Some(SessionState::Running) => running = true,
                    Some(SessionState::Disconnected { reason }) => return Err(reason.unwrap_or_else(|| "RDP disconnected".into()).into()),
                    None => return Err("RDP state stream closed".into()),
                    _ => {},
                },
                frame = frames.recv() => {
                    let frame = frame.ok_or("RDP frame stream closed")?;
                    if frame.width > 0 && frame.height > 0 && !frame.pixels.is_empty() {
                        first_frame = Some(json!({"width":frame.width,"height":frame.height,"pixel_bytes":frame.pixels.len()}));
                    }
                }
            }
        }
        Ok(json!({"connected":true,"running":true,"nla_enabled":true,"first_frame":first_frame,
            "framebuffer_generation":session.framebuffer().snapshot().generation,"native_ui":false}))
    }).await.unwrap_or_else(|_| Err("RDP login/frame timeout".into()));
    session.close()?;
    checked
}

fn main() -> CheckResult<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        return Err("usage: ssh|rdp host port username [known-hosts-file]".into());
    }
    let mode = &args[1];
    let host = &args[2];
    let port: u16 = args[3].parse()?;
    let secret = password()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        match mode.as_str() {
            "ssh" => {
                ssh(
                    host,
                    port,
                    &args[4],
                    secret,
                    Path::new(args.get(5).ok_or("known-hosts file required")?),
                )
                .await
            }
            "rdp" => rdp(host, port, &args[4], secret).await,
            _ => Err("unknown protocol".into()),
        }
    });
    let report = match &result {
        Ok(checks) => {
            json!({"protocol":mode,"host":host,"port":port,"outcome":"passed","checks":checks})
        }
        Err(error) => {
            json!({"protocol":mode,"host":host,"port":port,"outcome":"failed","error":error.to_string()})
        }
    };
    let evidence = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../测试/四主题验收/remote");
    std::fs::create_dir_all(&evidence)?;
    std::fs::write(
        evidence.join(format!("{mode}-engine.json")),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    result.map(|_| ())
}
