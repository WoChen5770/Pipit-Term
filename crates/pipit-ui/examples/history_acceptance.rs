//! Native production UI with disposable, network-free history fixtures.
//! `cargo run -p pipit-ui --example history_acceptance -- --scene read --light --narrow --en`
use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::command_history::{CommandEvent, HistoryScope, RecordingAnchor, SubmissionId};
use pipit_core::session_history::{
    ConnectionAttempt, HistorySessionSummary, destination_fingerprint,
};
use pipit_core::{
    AppLanguage, AppearanceMode, CoreResult, HostProfile, ProtocolConfig, SecretText, SessionId,
    SessionRegistry, SettingsStore, SnippetRecord, SshHostConfig, TerminalSize, TerminalTransport,
    TransportOutput, VaultRecordMeta,
};
use pipit_terminal::{RecordedSegment, SessionRecorder, SessionRecordingIndex};
use pipit_ui::{AppShell, Quit, ThemeRegistry, apply_ui_theme};
use pipit_vault::{LocalHistoryStore, VaultService};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;
actions!(
    history_acceptance,
    [
        HistoryTimeline,
        HistoryRead,
        HistoryReplay,
        HistorySuggestions,
        HistoryPartialSuggestions,
        HistoryGhostSuggestion,
        HistoryAppearance,
        HistoryWindowSize,
        HistoryLanguage
    ]
);

struct Resources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for Resources {}
struct MockShell;
impl TerminalTransport for MockShell {
    fn write(&self, _: &[u8]) -> CoreResult<()> {
        Ok(())
    }
    fn resize(&self, _: TerminalSize) -> CoreResult<()> {
        Ok(())
    }
    fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
        None
    }
    fn close(&self) -> CoreResult<()> {
        Ok(())
    }
    fn protocol_label(&self) -> &'static str {
        "SSH"
    }
}
fn main() {
    let arguments = std::env::args().collect::<Vec<_>>();
    let scene = arguments
        .windows(2)
        .find(|pair| pair[0] == "--scene")
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| "timeline".into());
    let light = arguments.iter().any(|arg| arg == "--light");
    let narrow = arguments.iter().any(|arg| arg == "--narrow");
    let en = arguments.iter().any(|arg| arg == "--en");
    let directory = tempfile::Builder::new()
        .prefix("pipit-history-acceptance-")
        .tempdir()
        .unwrap();
    let recordings = directory.path().join("recordings");
    std::fs::create_dir_all(recordings.join("managed")).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime_handle = runtime.handle().clone();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("disposable acceptance fixture").unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = if en {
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
            settings.session_history.save_commands = true;
            settings.session_history.recording_notice_accepted = true;
        })
        .unwrap();
    let mut hosts = Vec::new();
    for (name, address) in [
        ("prod-web-01", "web-a.example.invalid"),
        ("prod-db-primary", "db.example.invalid"),
        ("prod-web-01", "web-b.example.invalid"),
    ] {
        hosts.push(
            vault
                .save_host(HostProfile {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    name: name.into(),
                    group_id: None,
                    tags: Vec::new(),
                    protocol: ProtocolConfig::Ssh(SshHostConfig::new(address, 22, "root")),
                    notes: None,
                    appearance: Default::default(),
                })
                .unwrap(),
        );
    }
    let mut snippet_ids = Vec::new();
    for (trigger, body) in [
        ("doc", "docker compose logs --f"),
        ("docp", "docker compose ps"),
        ("docr", "docker compose restart"),
    ] {
        let mut snippet = SnippetRecord::new(trigger, body);
        snippet.trigger = Some(trigger.into());
        snippet_ids.push(vault.save_snippet(snippet).unwrap().meta.id);
    }
    let now = pipit_core::now_ms().max(0) as u64;
    let attempt = ConnectionAttempt {
        id: Uuid::new_v4(),
        generation: 1,
    };
    let session = SessionId::new();
    let start = now - 3_600_000;
    let segment = Uuid::new_v4();
    let path = recordings.join(format!("{segment}.cast"));
    let mut recorder =
        SessionRecorder::start(path.clone(), TerminalSize::new(96, 24), None).unwrap();
    recorder.record_output(b"\x1b]133;A\x07root@prod-web-01:~# \x1b]133;B\x07docker compose logs --f nginx\r\n\x1b]133;C\x07").unwrap();
    for n in 0..120 {
        recorder.record_output(format!("\x1b[36mnginx\x1b[0m | 10.0.0.{} - GET /health HTTP/1.1 200 OK · request {}\r\n",n%20+1,n).as_bytes()).unwrap();
    }
    recorder
        .record_output(b"\x1b]133;D;0\x07\x1b]133;A\x07root@prod-web-01:~# \x1b]133;B\x07")
        .unwrap();
    recorder.finish().unwrap();
    let mut cast_lines=vec![serde_json::json!({"version":2,"width":96,"height":24,"timestamp":start/1000}).to_string(),serde_json::to_string(&(0.0,"o","\x1b]133;A\x07root@prod-web-01:~# \x1b]133;B\x07docker compose logs --f nginx\r\n\x1b]133;C\x07")).unwrap()];
    for n in 0..120 {
        cast_lines.push(
            serde_json::to_string(&(
                n as f64 + 1.,
                "o",
                format!("\x1b[36mnginx\x1b[0m | GET /health HTTP/1.1 200 OK · request {n}\r\n"),
            ))
            .unwrap(),
        );
    }
    cast_lines.push(
        serde_json::to_string(&(
            120.0,
            "o",
            "\x1b]133;D;0\x07\x1b]133;A\x07root@prod-web-01:~# \x1b]133;B\x07",
        ))
        .unwrap(),
    );
    std::fs::write(&path, cast_lines.join("\n") + "\n").unwrap();

    let fingerprint = destination_fingerprint("SSH", &hosts[0].connection_address());
    let index = SessionRecordingIndex {
        version: 1,
        attempt,
        session,
        host_id: Some(hosts[0].meta.id),
        title: hosts[0].name.clone(),
        protocol: "SSH".into(),
        start_ms: start,
        destination_fingerprint: Some(fingerprint.clone()),
        segments: vec![RecordedSegment {
            id: segment,
            file_name: format!("{segment}.cast"),
            start_offset_ms: 0,
            end_offset_ms: Some(120_000),
            missing_initial_state: false,
            incomplete: false,
            reason: None,
            missing: false,
        }],
    };
    std::fs::write(
        recordings
            .join("managed")
            .join(format!("{}.json", attempt.id)),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    let mut logs = Vec::new();
    for (n, host) in hosts.iter().cycle().take(7).enumerate() {
        let time = if n < 4 {
            now - (n as u64 + 1) * 3_600_000
        } else {
            now - 86_400_000 - (n as u64) * 3_600_000
        };
        logs.push(serde_json::json!({"event_id":if n==0{attempt.id}else{Uuid::new_v4()},"generation":1,"destination_fingerprint":destination_fingerprint("SSH",&host.connection_address()),"session":if n==0{session}else{SessionId::new()},"title":host.name,"protocol":"SSH","profile":host.meta.id,"start_ms":time,"end_ms":time+120_000,"elapsed_ms":120_000,"outcome":"ended","failure_stage":null}));
    }
    std::fs::write(
        directory.path().join("connections.json"),
        serde_json::to_vec(&serde_json::json!({"version":1,"entries":logs})).unwrap(),
    )
    .unwrap();
    let history = LocalHistoryStore::new(directory.path().join("local-history"), &vault);
    history.configure(true, Default::default());
    let vault_id = vault.local_history_vault_id().unwrap();
    let scope = HistoryScope::ssh(
        vault_id,
        Some(hosts[0].meta.id),
        "web-a.example.invalid",
        22,
        "root",
    )
    .unwrap();
    for n in 0..44 {
        history
            .append(CommandEvent {
                id: SubmissionId {
                    attempt_id: attempt.id,
                    prompt_generation: n + 1,
                    sequence: 1,
                },
                scope: scope.clone(),
                command: SecretText::new(if n < 26 {
                    "docker compose logs --f nginx"
                } else {
                    "docker compose logs --f xray"
                }),
                submitted_ms: start + n * 1000,
                exit_code: if n % 3 == 0 { None } else { Some(0) },
                recording: Some(RecordingAnchor {
                    segment_id: segment,
                    offset_ms: 0,
                }),
                session_summary: Some(HistorySessionSummary {
                    attempt,
                    session,
                    title: hosts[0].name.clone(),
                    protocol: "SSH".into(),
                    start_ms: start,
                    destination_fingerprint: Some(fingerprint.clone()),
                }),
            })
            .unwrap();
    }
    for (id, count) in snippet_ids.iter().zip([32, 47, 12]) {
        for _ in 0..count {
            history.use_snippet(vault_id, *id, now);
        }
    }
    let wait = Instant::now();
    while !history.snapshot().is_some_and(|snapshot| {
        snapshot.events().len() == 44
            && snapshot
                .snippet_usage()
                .iter()
                .map(|usage| usage.count)
                .sum::<u64>()
                == 91
    }) {
        assert!(wait.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
    let data_path = directory.path().to_owned();
    let host = hosts.remove(0);
    let width = if narrow { 720. } else { 1280. };
    let height = if narrow { 480. } else { 800. };
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move|cx|{gpui_kit::init(cx);let themes=Arc::new(RwLock::new(ThemeRegistry::new()));let snapshot=settings.snapshot();let theme=themes.write().resolve_active_theme(snapshot.appearance_mode,&snapshot.dark_theme_id,&snapshot.light_theme_id,!light).clone();apply_ui_theme(if light{ThemeMode::Light}else{ThemeMode::Dark},&theme,cx);cx.set_global(Resources{_runtime:runtime,_directory:directory});cx.on_action(|_:&Quit,cx|cx.quit());cx.bind_keys([KeyBinding::new("cmd-q",Quit,None),KeyBinding::new("cmd-1",HistoryTimeline,None),KeyBinding::new("cmd-2",HistoryRead,None),KeyBinding::new("cmd-3",HistoryReplay,None),KeyBinding::new("cmd-4",HistorySuggestions,None),KeyBinding::new("cmd-5",HistoryAppearance,None),KeyBinding::new("cmd-6",HistoryWindowSize,None),KeyBinding::new("cmd-7",HistoryLanguage,None)]);
        let mut options=TitleBar::window_options();options.window_bounds=Some(WindowBounds::Windowed(Bounds::centered(None,size(px(width),px(height)),cx)));options.window_min_size=Some(size(px(720.),px(480.)));if let Some(titlebar)=&mut options.titlebar{titlebar.title=Some("Pipit Term · Session History Acceptance".into());}
        let fixture_host=host.clone();let preferences=settings.clone();
        let(handle,shell)=gpui_kit::open_window(options,cx,|window,cx|{eprintln!("HISTORY_ACCEPTANCE_READY scene={scene} size={width}x{height} scale={} fixture={}",window.scale_factor(),data_path.display());let shell=cx.new(|cx|AppShell::new(Arc::new(SessionRegistry::new()),vault,settings,themes,runtime_handle,window,cx));shell.update(cx,|shell,cx|shell.prepare_history_acceptance(&scene,Some(host),attempt.id,Some(Arc::new(MockShell)),window,cx));shell}).unwrap();
        macro_rules! bind_scene {($action:ty,$scene:literal)=>{{let shell=shell.clone();let host=fixture_host.clone();cx.on_action(move|_:&$action,cx|{let _=handle.update(cx,|_,window,cx|shell.update(cx,|shell,cx|shell.prepare_history_acceptance($scene,Some(host.clone()),attempt.id,Some(Arc::new(MockShell)),window,cx)));});}}}
        bind_scene!(HistoryTimeline,"timeline");bind_scene!(HistoryRead,"read");bind_scene!(HistoryReplay,"replay");bind_scene!(HistorySuggestions,"suggestions");bind_scene!(HistoryPartialSuggestions,"suggestions-partial");bind_scene!(HistoryGhostSuggestion,"suggestions-ghost");
        let appearance_preferences=preferences.clone();cx.on_action(move|_:&HistoryAppearance,_|{let _=appearance_preferences.update(|settings|settings.appearance_mode=settings.appearance_mode.toggle_dark_light());});
        cx.on_action(move|_:&HistoryWindowSize,cx|{let _=handle.update(cx,|_,window,_|{let narrow=window.bounds().size.width<px(1000.);window.resize(if narrow{size(px(1280.),px(800.))}else{size(px(720.),px(480.))});});});
        cx.on_action(move|_:&HistoryLanguage,_|{let _=preferences.update(|settings|settings.language=if settings.language==AppLanguage::En{AppLanguage::ZhCn}else{AppLanguage::En});});
        cx.set_menus(vec![Menu{name:"验收场景".into(),disabled:false,items:vec![MenuItem::action("时间线 (⌘1)",HistoryTimeline),MenuItem::action("阅读 (⌘2)",HistoryRead),MenuItem::action("回放 (⌘3)",HistoryReplay),MenuItem::action("候选 (⌘4)",HistorySuggestions),MenuItem::action("前缀候选 do",HistoryPartialSuggestions),MenuItem::action("单项灰字 --f x",HistoryGhostSuggestion),MenuItem::action("深浅色 (⌘5)",HistoryAppearance),MenuItem::action("窗口尺寸 (⌘6)",HistoryWindowSize),MenuItem::action("中英文 (⌘7)",HistoryLanguage),MenuItem::action("退出验收",Quit)]}]);cx.activate(true);
    });
}
