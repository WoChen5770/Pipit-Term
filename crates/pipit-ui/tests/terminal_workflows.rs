#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use pipit_core::TerminalTransport;
use pipit_core::{SessionId, SessionMetadata, SessionRegistry, TerminalPalette, TerminalSize};
use pipit_terminal::TerminalSession;
use pipit_transport::{LocalPtyConfig, LocalPtyTransport};

struct SessionGuard {
    registry: Arc<SessionRegistry>,
    id: SessionId,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = self.registry.close_session(self.id);
    }
}

fn spawn_script(script: String) -> (Arc<TerminalSession>, SessionGuard) {
    let transport = Arc::new(
        LocalPtyTransport::spawn(
            LocalPtyConfig::command("/bin/sh", vec!["-c".to_owned(), script])
                .with_cwd(std::env::temp_dir()),
        )
        .expect("spawn isolated test shell"),
    );
    let registry = Arc::new(SessionRegistry::new());
    let id = SessionId::new();
    let session = TerminalSession::spawn(
        id,
        transport.clone(),
        TerminalSize::default(),
        2000,
        TerminalPalette::default(),
        registry.clone(),
        &tokio::runtime::Handle::current(),
    );
    registry
        .register_terminal(
            SessionMetadata::new_terminal(id, "PTY workflow test", "Local PTY"),
            transport,
            Some(session.clone()),
        )
        .unwrap();
    (session, SessionGuard { registry, id })
}

fn visible_text(session: &TerminalSession) -> String {
    session
        .engine()
        .snapshot(true)
        .cells
        .iter()
        .map(|row| {
            row.iter()
                .filter(|cell| !cell.flags.wide_char_spacer)
                .map(|cell| cell.c)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn wait_for(mut ready: impl FnMut() -> bool, message: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {message}"));
}

#[tokio::test]
async fn finite_50k_and_200k_pty_bursts_preserve_the_tail_and_next_command() {
    let recordings = tempfile::tempdir().unwrap();
    for lines in [50_000, 200_000] {
        let script = format!(
            r#"/usr/bin/seq 1 {lines}; printf '\n__TAIL_{lines}__\n'; IFS= read -r input; /bin/sh -c "$input""#
        );
        let (session, _guard) = spawn_script(script);
        let attempt = pipit_core::session_history::ConnectionAttempt {
            id: uuid::Uuid::new_v4(),
            generation: 1,
        };
        session.configure_recording(
            pipit_terminal::SessionRecordingIndex {
                version: 1,
                attempt,
                session: session.id,
                host_id: None,
                title: "output stress fixture".into(),
                protocol: "Local PTY".into(),
                start_ms: pipit_core::now_ms().max(0) as u64,
                destination_fingerprint: None,
                segments: Vec::new(),
            },
            0,
        );
        let recording = recordings
            .path()
            .join(format!("{}.cast", uuid::Uuid::new_v4()));
        session.start_recording(recording.clone(), None).unwrap();
        let marker = format!("__TAIL_{lines}__");
        wait_for(
            || visible_text(&session).contains(&marker),
            "finite PTY tail",
        )
        .await;
        // The result is assembled by printf so terminal echo alone cannot pass.
        session
            .write_input(b"printf '__%s_%s_%s__\\n' NEXT COMMAND OK\r")
            .unwrap();
        wait_for(
            || visible_text(&session).contains("__NEXT_COMMAND_OK__"),
            "next command result",
        )
        .await;
        session.finish_recording(false);
        session.recording_flush().unwrap().await.unwrap();
        let player = pipit_terminal::RecordingPlayer::load(&recording).unwrap();
        assert!(!player.events.is_empty());
        assert!(
            player
                .events
                .iter()
                .all(|event| matches!(event.kind.as_str(), "o" | "r"))
        );
        if session.recording_error().is_some() {
            assert!(session.recording_index().unwrap().segments[0].incomplete);
        }
    }
}

#[tokio::test]
async fn continuous_pty_output_can_be_interrupted_without_losing_the_final_frame() {
    let (session, _guard) = spawn_script(r#"trap 'printf "\n__INTERRUPTED__\n"; exit 0' INT; while :; do printf 'output-protection-stream-123456789\n'; done"#.to_owned());
    wait_for(|| session.output_protection_active(), "output protection").await;
    session.set_scroll_paused(true);
    assert!(session.scroll_paused());
    session.interrupt_output().unwrap();
    assert!(!session.scroll_paused());
    wait_for(
        || visible_text(&session).contains("__INTERRUPTED__"),
        "Ctrl+C final frame",
    )
    .await;
}

#[tokio::test]
async fn real_local_shell_replaces_echoed_triggers_preserves_surroundings_and_keeps_completion() {
    exercise_snippet_expansion("/bin/bash").await;
}

#[tokio::test]
async fn real_zsh_multiline_snippet_waits_for_a_second_enter() {
    if !std::path::Path::new("/bin/zsh").is_file() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let transport = Arc::new(
        LocalPtyTransport::spawn(
            LocalPtyConfig::command("/bin/zsh", vec!["-f".into()])
                .with_cwd(directory.path())
                .with_env("ZDOTDIR", directory.path().to_string_lossy())
                .with_shell_integration(),
        )
        .unwrap(),
    );
    let registry = Arc::new(SessionRegistry::new());
    let id = SessionId::new();
    let session = TerminalSession::spawn(
        id,
        transport.clone(),
        TerminalSize::new(160, 30),
        100,
        Default::default(),
        registry.clone(),
        &tokio::runtime::Handle::current(),
    );
    registry
        .register_terminal(
            SessionMetadata::new_terminal(id, "Multiline input fixture", "Local PTY"),
            transport,
            Some(session.clone()),
        )
        .unwrap();
    let _guard = SessionGuard { registry, id };
    wait_for(
        || {
            session.engine().modes().bracketed_paste
                && session
                    .engine()
                    .snapshot(true)
                    .command_blocks
                    .last()
                    .is_some_and(|block| block.input.is_some())
        },
        "bracketed-paste Shell prompt",
    )
    .await;
    session.write_input(b"multi").unwrap();
    wait_for(
        || {
            session
                .editable_input_context()
                .is_some_and(|context| context.text == "multi")
        },
        "multiline trigger echo",
    )
    .await;
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    let quote =
        |path: &std::path::Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
    let body = format!(
        "printf first > {}\nprintf second > {}",
        quote(&first),
        quote(&second)
    );
    session
        .replace_shell_token(&session.editable_input_context().unwrap(), 0..5, &body)
        .unwrap();
    wait_for(
        || {
            visible_text(&session).contains("printf first")
                && visible_text(&session).contains("printf second")
        },
        "multiline paste remains visible",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !first.exists() && !second.exists(),
        "filling a multiline snippet must not execute it"
    );
    session.write_input(b"\r").unwrap();
    wait_for(
        || first.exists() && second.exists(),
        "second Enter executes the filled commands",
    )
    .await;
    assert_eq!(std::fs::read(first).unwrap(), b"first");
    assert_eq!(std::fs::read(second).unwrap(), b"second");
}

#[tokio::test]
async fn zsh_login_shell_expands_snippets_with_a_custom_prompt() {
    if std::path::Path::new("/bin/zsh").is_file() {
        exercise_snippet_expansion("/bin/zsh").await;
    }
}

async fn exercise_snippet_expansion(program: &str) {
    let profile = tempfile::tempdir().unwrap();
    std::fs::write(profile.path().join(".zshrc"), "PROMPT='custom> '\n").unwrap();
    let registry = Arc::new(SessionRegistry::new());
    let spawn = |name: &str| {
        let transport = Arc::new(
            LocalPtyTransport::spawn(
                LocalPtyConfig::command(
                    program,
                    if program.ends_with("zsh") {
                        vec!["-l".into()]
                    } else {
                        Vec::new()
                    },
                )
                .with_cwd(profile.path())
                .with_env("HOME", profile.path().to_string_lossy())
                .with_env("ZDOTDIR", profile.path().to_string_lossy())
                .with_shell_integration(),
            )
            .unwrap(),
        );
        let id = SessionId::new();
        let session = TerminalSession::spawn(
            id,
            transport.clone(),
            TerminalSize::default(),
            100,
            TerminalPalette::default(),
            registry.clone(),
            &tokio::runtime::Handle::current(),
        );
        let mut metadata = SessionMetadata::new_terminal(id, name, "Local PTY");
        metadata.state = pipit_core::SessionState::Running;
        registry
            .register_terminal(metadata, transport.clone(), Some(session.clone()))
            .unwrap();
        (
            session,
            transport,
            SessionGuard {
                registry: registry.clone(),
                id,
            },
        )
    };
    let (source, transport, _source_guard) = spawn("Snippet source");
    let (other, _other_transport, _other_guard) = spawn("Other session");
    wait_for(
        || {
            source
                .engine()
                .snapshot(true)
                .command_blocks
                .last()
                .is_some_and(|b| b.input.is_some())
        },
        "OSC 133 editable prompt",
    )
    .await;
    if program.ends_with("zsh") {
        assert!(visible_text(&source).contains("custom>"));
    }
    source.write_input(b"sout").unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == "sout")
        },
        "typed trigger echo",
    )
    .await;
    let before = source.editable_input_context().unwrap();
    source
        .replace_shell_token(&before, 0..4, "System.out.println()")
        .unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == "System.out.println()")
        },
        "actual shell replacement",
    )
    .await;
    let expanded = source.editable_input_context().unwrap();
    assert_eq!(expanded.prompt_generation, before.prompt_generation);
    assert!(!visible_text(&other).contains("System.out.println()"));
    assert!(source.replace_shell_token(&before, 0..4, "stale").is_err());
    source.clear_shell_input(&expanded).unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text.is_empty())
        },
        "empty edited line",
    )
    .await;
    source.write_input(b"prefix sout suffix").unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == "prefix sout suffix")
        },
        "surrounding text echo",
    )
    .await;
    for _ in 0..7 {
        source.write_input(b"\x1b[D").unwrap();
    }
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.cursor == "prefix sout".len())
        },
        "cursor before suffix",
    )
    .await;
    let middle = source.editable_input_context().unwrap();
    source
        .replace_shell_token(&middle, 7..11, "System.out.println()")
        .unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == "prefix System.out.println() suffix")
        },
        "preserved prefix and suffix",
    )
    .await;
    source
        .clear_shell_input(&source.editable_input_context().unwrap())
        .unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text.is_empty())
        },
        "clear before original completion",
    )
    .await;
    std::fs::write(
        profile.path().join("__pipit_completion_fixture__"),
        "fixture",
    )
    .unwrap();
    source.write_input(b"cat __pipit_comp").unwrap();
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == "cat __pipit_comp")
        },
        "completion prefix",
    )
    .await;
    source.write_input(b"\t").unwrap();
    wait_for(
        || visible_text(&source).contains("__pipit_completion_fixture__"),
        "unchanged native file completion",
    )
    .await;
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text.trim_end() == "cat __pipit_completion_fixture__")
        },
        "editable input resumes after native completion",
    )
    .await;
    let completed = source.editable_input_context().unwrap();
    // Zsh can remove its auto-inserted completion space when another space is typed.
    let separator = if completed.text.ends_with(' ') {
        ""
    } else {
        " "
    };
    source
        .write_input(format!("{separator}sout").as_bytes())
        .unwrap();
    let typed = format!("{}{separator}sout", completed.text);
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == typed)
        },
        "trigger after native completion",
    )
    .await;
    let trigger = source.editable_input_context().unwrap();
    source
        .replace_shell_token(
            &trigger,
            trigger.cursor - 4..trigger.cursor,
            "System.out.println()",
        )
        .unwrap();
    let expanded = format!("{}{separator}System.out.println()", completed.text);
    wait_for(
        || {
            source
                .editable_input_context()
                .is_some_and(|c| c.text == expanded)
        },
        "snippet expansion after native completion",
    )
    .await;
    assert!(!visible_text(&other).contains("__pipit_completion_fixture__"));
    transport.close().unwrap();
    wait_for(
        || {
            registry.get(source.id).is_some_and(|h| {
                matches!(h.metadata().state, pipit_core::SessionState::Exited { .. })
            })
        },
        "source disconnect",
    )
    .await;
    assert!(source.write_input(b"must not replay\r").is_err());
}
