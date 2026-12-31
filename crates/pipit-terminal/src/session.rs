use pipit_core::CoreError;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

use parking_lot::Mutex;
use pipit_core::{
    CoreResult, SessionEvent, SessionId, SessionRegistry, SessionState, TerminalPalette,
    TerminalSize, TerminalTransport, TransportOutput,
};
use tokio::runtime::Handle as TokioHandle;
use tracing::{debug, trace};
use zeroize::Zeroizing;

use crate::encoding::{SessionDecoder, TerminalEncoding};
use crate::engine::TerminalEngine;
use crate::events::TerminalEvent;
use crate::output::OutputProtection;
use crate::{RecordingCoordinator, SessionRecordingIndex};
use crate::{serial_modem, trzsz, zmodem};
use pipit_core::SecretText;
use pipit_core::command_history::{RecordingAnchor, SubmissionId, safe_command};
use pipit_core::session_history::ConnectionAttempt;

#[derive(Debug, Clone)]
pub enum CapturedCommand {
    Submitted {
        id: SubmissionId,
        command: SecretText,
        submitted_ms: u64,
        recording: Option<RecordingAnchor>,
    },
    Finished {
        id: SubmissionId,
        exit_code: Option<i32>,
    },
}

type CaptureCallback = Arc<dyn Fn(CapturedCommand) + Send + Sync>;
struct CommandCapture {
    attempt: ConnectionAttempt,
    callback: CaptureCallback,
}

/// Default local directory for asciicast v2 `.cast` session recordings (never synced to Vault).
pub fn default_recordings_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PipitTerm")
        .join("recordings")
}

/// Live terminal session combining `TerminalEngine`, `TerminalTransport`, and a
/// 1-slot coalesced wake channel for GPUI observers.
///
/// Stored inside `SessionRegistry` (as the type-erased `runtime` handle) so UI views
/// can attach, detach, and move across split panes without interrupting the pump task.
pub struct TerminalSession {
    pub id: SessionId,
    engine: Arc<TerminalEngine>,
    transport: Arc<dyn TerminalTransport>,
    dirty: Arc<AtomicBool>,
    encoding: Arc<AtomicU8>,
    output_protection: Arc<OutputProtection>,
    scroll_paused: Arc<AtomicBool>,
    recorder: Arc<RecordingCoordinator>,
    wake_tx: async_channel::Sender<()>,
    wake_rx: async_channel::Receiver<()>,
    zmodem_offers: Mutex<Option<tokio::sync::mpsc::Receiver<zmodem::Offer>>>,
    zmodem_active: Arc<AtomicBool>,
    serial_transfer: Option<mpsc::Sender<(zmodem::StreamProtocol, zmodem::Direction)>>,
    shell_input: Mutex<crate::shell_input::ShellInputTracker>,
    command_capture: Mutex<Option<CommandCapture>>,
    capture_attempt: Mutex<Option<ConnectionAttempt>>,
    pending_submission: Mutex<Option<CapturedCommand>>,
    last_submission: Mutex<Option<SubmissionId>>,
}

impl TerminalSession {
    /// Create a new `TerminalSession` and start its background Tokio pump task.
    pub fn spawn(
        id: SessionId,
        transport: Arc<dyn TerminalTransport>,
        initial_size: TerminalSize,
        scrollback_lines: usize,
        palette: TerminalPalette,
        registry: Arc<SessionRegistry>,
        tokio_handle: &TokioHandle,
    ) -> Arc<Self> {
        let engine = Arc::new(TerminalEngine::new(initial_size, scrollback_lines, palette));

        // Wire terminal-initiated PTY writes (e.g. DSR cursor position reports) back to transport.
        let write_transport = Arc::clone(&transport);
        engine.set_pty_write_callback(move |text| {
            let _ = write_transport.write(text.as_bytes());
        });

        // 1-slot bounded channel coalesces arbitrarily many wakeups into a single pending signal.
        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        let dirty = Arc::new(AtomicBool::new(false));
        let encoding = Arc::new(AtomicU8::new(TerminalEncoding::Utf8 as u8));
        let output_protection = Arc::new(OutputProtection::default());
        let scroll_paused = Arc::new(AtomicBool::new(false));
        let recorder = Arc::new(RecordingCoordinator::new());
        let (zmodem_tx, zmodem_rx) = tokio::sync::mpsc::channel(1);
        let zmodem_enabled = matches!(transport.protocol_label(), "SSH" | "Serial");
        let zmodem_active = Arc::new(AtomicBool::new(false));
        let (serial_transfer, mut serial_transfer_rx) = mpsc::channel(1);
        let serial_enabled = transport.protocol_label() == "Serial";
        let trzsz_enabled = transport.protocol_label() == "SSH";

        let session = Arc::new(Self {
            id,
            engine: Arc::clone(&engine),
            transport: Arc::clone(&transport),
            dirty: Arc::clone(&dirty),
            encoding: Arc::clone(&encoding),
            output_protection: Arc::clone(&output_protection),
            scroll_paused: Arc::clone(&scroll_paused),
            recorder: Arc::clone(&recorder),
            wake_tx: wake_tx.clone(),
            wake_rx,
            zmodem_offers: Mutex::new(zmodem_enabled.then_some(zmodem_rx)),
            zmodem_active: zmodem_active.clone(),
            serial_transfer: serial_enabled.then_some(serial_transfer),
            shell_input: Mutex::new(crate::shell_input::ShellInputTracker::default()),
            command_capture: Mutex::new(None),
            pending_submission: Mutex::new(None),
            last_submission: Mutex::new(None),
            capture_attempt: Mutex::new(None),
        });

        // Reconnect reuses SessionId. Revoke old capture and recording on the runtime
        // executor before new shell output can arrive, independently of GPUI's event bridge.
        let mut lifecycle = registry.subscribe();
        let lifecycle_session = Arc::downgrade(&session);
        tokio_handle.spawn(async move {
            loop {
                match lifecycle.recv().await {
                    Ok(SessionEvent::StateChanged {
                        id: event_id,
                        state,
                    }) if event_id == id && state != SessionState::Running => {
                        if let Some(session) = lifecycle_session.upgrade() {
                            session.command_capture.lock().take();
                            session.capture_attempt.lock().take();
                            session.invalidate_shell_input();
                            session.finish_recording(!matches!(state, SessionState::Exited { .. }));
                        } else {
                            break;
                        }
                    }
                    Ok(SessionEvent::Closed { id: event_id }) if event_id == id => {
                        break;
                    }
                    Ok(_) => {
                        if lifecycle_session.strong_count() == 0 {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(session) = lifecycle_session.upgrade() {
                            session.command_capture.lock().take();
                            session.capture_attempt.lock().take();
                            session.pending_submission.lock().take();
                        } else {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Forward OSC title & CWD events into SessionRegistry metadata.
        let mut ev_rx = engine.subscribe_events();
        let meta_registry = Arc::clone(&registry);
        let capture_session = Arc::downgrade(&session);
        tokio_handle.spawn(async move {
            loop {
                match ev_rx.recv().await {
                    Ok(TerminalEvent::TitleChanged(title)) if !title.is_empty() => {
                        let _ = meta_registry.update_metadata(id, |m| {
                            m.title = title;
                        });
                    }
                    Ok(TerminalEvent::CwdChanged(cwd)) => {
                        let _ = meta_registry.update_metadata(id, |m| {
                            m.cwd = Some(cwd);
                        });
                    }
                    Ok(TerminalEvent::CommandBoundary { generation, mark }) => {
                        if let Some(session) = capture_session.upgrade() {
                            session.command_boundary(generation, mark);
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(session) = capture_session.upgrade() {
                            // Lost execution boundaries revoke capture. Editable replacements still
                            // validate the current grid echo and do not depend on this async observer.
                            session.pending_submission.lock().take();
                            session.last_submission.lock().take();
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // Spawn Tokio terminal pump task reading from transport into TerminalEngine.
        if let Some(mut output_rx) = transport.take_output_rx() {
            let pump_engine = Arc::clone(&engine);
            let pump_dirty = Arc::clone(&dirty);
            let pump_recorder = Arc::clone(&recorder);
            let pump_wake = wake_tx;
            let pump_registry = Arc::clone(&registry);
            let pump_transport = Arc::clone(&transport);

            tokio_handle.spawn(async move {
                let mut decoder = SessionDecoder::default();
                let mut detector = zmodem::Detector::default();
                let mut trzsz_detector = trzsz::Detector::default();
                let mut deferred = VecDeque::new();
                let mut sync_tick = tokio::time::interval(Duration::from_millis(50));
                sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                loop {
                    tokio::select! {
                        item = async { if let Some(item) = deferred.pop_front() { Some(item) } else { output_rx.recv().await } } => {
                            match item {
                                Some(TransportOutput::Data(bytes)) => {
                                    let (bytes, trzsz_start) = if trzsz_enabled && !zmodem_tx.is_closed() {
                                        trzsz_detector.scan(bytes)
                                    } else { (bytes, None) };
                                    let (bytes, start) = if zmodem_enabled && !zmodem_tx.is_closed() {
                                        detector.scan(bytes)
                                    } else { (bytes, None) };
                                    output_protection.observe(bytes.len());
                                    // Release the engine lock between bounded chunks, allowing
                                    // UI snapshots and Ctrl+C during a single very large read.
                                    for chunk in bytes.chunks(16 * 1024) {
                                        let selected = TerminalEncoding::from_index(encoding.load(Ordering::Acquire));
                                        let decoded = decoder.decode(selected, chunk, false);
                                        if decoded.is_empty() { continue; }
                                        pump_recorder.record_output(&decoded);
                                        pump_engine.hold_scroll_if(&scroll_paused);
                                        let should_notify = pump_engine.feed_bytes(&decoded);
                                        pump_engine.hold_scroll_if(&scroll_paused);
                                        if should_notify {
                                            pump_dirty.store(true, Ordering::Release);
                                            let _ = pump_wake.try_send(());
                                        }
                                        tokio::task::yield_now().await;
                                    }
                                    if let Some(start) = trzsz_start {
                                        let endpoint = pump_transport.stream_endpoint().unwrap_or_else(|| pump_transport.clone());
                                        zmodem_active.store(true, Ordering::Release);
                                        let (rest, ended) = trzsz::run(start, &mut output_rx, endpoint.as_ref(), &zmodem_tx).await;
                                        zmodem_active.store(false, Ordering::Release);
                                        if !rest.is_empty() {
                                            deferred.push_back(TransportOutput::Data(rest));
                                        }
                                        if let Some(ended) = ended {
                                            deferred.push_back(ended);
                                        }
                                    } else if let Some(start) = start {
                                        let endpoint = pump_transport.stream_endpoint().unwrap_or_else(|| pump_transport.clone());
                                        zmodem_active.store(true, Ordering::Release);
                                        let (rest, ended) = zmodem::run(start, &mut output_rx, endpoint.as_ref(), &zmodem_tx).await;
                                        zmodem_active.store(false, Ordering::Release);
                                        if !rest.is_empty() {
                                            deferred.push_back(TransportOutput::Data(rest));
                                        }
                                        if let Some(ended) = ended {
                                            deferred.push_back(ended);
                                        }
                                    }
                                }
                                Some(TransportOutput::Exited(code)) => {
                                    let tail = [detector.flush(), trzsz_detector.flush()].concat();
                                    let tail = decoder.decode(TerminalEncoding::from_index(encoding.load(Ordering::Acquire)), &tail, true);
                                    if !tail.is_empty() {
                                        pump_recorder.record_output(&tail);
                                        pump_engine.feed_bytes(&tail);
                                    }
                                    pump_engine.flush_pending_output();
                                    output_protection.clear();
                                    pump_recorder.stop(None);
                                    debug!(%id, ?code, "terminal transport exited");
                                    let _ = pump_registry.set_state(id, SessionState::Exited { code });
                                    pump_dirty.store(true, Ordering::Release);
                                    let _ = pump_wake.try_send(());
                                    break;
                                }
                                Some(TransportOutput::Detached) => {
                                    let tail = [detector.flush(), trzsz_detector.flush()].concat();
                                    let tail = decoder.decode(TerminalEncoding::from_index(encoding.load(Ordering::Acquire)), &tail, true);
                                    decoder = SessionDecoder::default();
                                    if !tail.is_empty() {
                                        pump_recorder.record_output(&tail);
                                        pump_engine.feed_bytes(&tail);
                                    }
                                    pump_engine.flush_pending_output();
                                    output_protection.clear();
                                    pump_dirty.store(true, Ordering::Release);
                                    let _ = pump_wake.try_send(());
                                }
                                None => {
                                    let tail = [detector.flush(), trzsz_detector.flush()].concat();
                                    let tail = decoder.decode(TerminalEncoding::from_index(encoding.load(Ordering::Acquire)), &tail, true);
                                    if !tail.is_empty() {
                                        pump_recorder.record_output(&tail);
                                        pump_engine.feed_bytes(&tail);
                                    }
                                    pump_engine.flush_pending_output();
                                    output_protection.clear();
                                    pump_recorder.stop(Some("Transport output ended".into()));
                                    debug!(%id, "terminal transport output stream closed");
                                    let _ = pump_registry.set_state(id, SessionState::Exited { code: None });
                                    pump_dirty.store(true, Ordering::Release);
                                    let _ = pump_wake.try_send(());
                                    break;
                                }
                            }
                        }
                        Some((protocol, direction)) = serial_transfer_rx.recv(), if serial_enabled => {
                            zmodem_active.store(true, Ordering::Release);
                            let (rest, ended) = serial_modem::run(protocol, direction, &mut output_rx, pump_transport.as_ref(), &zmodem_tx).await;
                            zmodem_active.store(false, Ordering::Release);
                            if !rest.is_empty() { deferred.push_back(TransportOutput::Data(rest)); }
                            if let Some(ended) = ended { deferred.push_back(ended); }
                        }
                        _ = sync_tick.tick() => {
                            let retained = [detector.flush_if_idle(), trzsz_detector.flush_if_idle()];
                            for retained in retained.into_iter().flatten() {
                                let selected = TerminalEncoding::from_index(encoding.load(Ordering::Acquire));
                                let decoded = decoder.decode(selected, &retained, false);
                                    pump_recorder.record_output(&decoded);
                                pump_engine.feed_bytes(&decoded);
                                pump_dirty.store(true, Ordering::Release);
                                let _ = pump_wake.try_send(());
                            }
                            let protection_changed = output_protection.refresh();
                            let sync_flushed = pump_engine.check_sync_timeout();
                            if sync_flushed {
                                trace!(%id, "flushed DECSET 2026 sync update after 150ms safety cap");
                            }
                            let graphics_changed = pump_engine.poll_inline_graphics();
                            if sync_flushed || protection_changed || graphics_changed {
                                pump_dirty.store(true, Ordering::Release);
                                let _ = pump_wake.try_send(());
                            }
                        }
                    }
                }
            });
        }

        session
    }

    pub fn engine(&self) -> &Arc<TerminalEngine> {
        &self.engine
    }

    pub fn transport(&self) -> &Arc<dyn TerminalTransport> {
        &self.transport
    }

    pub fn start_serial_transfer(
        &self,
        protocol: zmodem::StreamProtocol,
        direction: zmodem::Direction,
    ) -> CoreResult<()> {
        if !matches!(
            protocol,
            zmodem::StreamProtocol::Xmodem | zmodem::StreamProtocol::Ymodem
        ) {
            return Err(CoreError::Unsupported(
                "unsupported serial file transfer protocol".into(),
            ));
        }
        let queue = self.serial_transfer.as_ref().ok_or_else(|| {
            CoreError::Unsupported("serial transfer requires a serial session".into())
        })?;
        if self.zmodem_active.load(Ordering::Acquire) {
            return Err(CoreError::Transport("a file transfer is active".into()));
        }
        queue
            .try_send((protocol, direction))
            .map_err(|_| CoreError::Transport("a serial transfer is pending or unavailable".into()))
    }

    pub fn take_zmodem_offers(&self) -> Option<tokio::sync::mpsc::Receiver<zmodem::Offer>> {
        self.zmodem_offers.lock().take()
    }

    /// Write raw input bytes to the session transport (low-latency independent write path).
    pub fn write(&self, data: &[u8]) -> CoreResult<()> {
        self.invalidate_shell_input();
        self.write_transport(data)
    }

    fn write_transport(&self, data: &[u8]) -> CoreResult<()> {
        if self.zmodem_active.load(Ordering::Acquire) {
            return Err(pipit_core::CoreError::Transport(
                "Zmodem owns this terminal until the transfer ends".into(),
            ));
        }
        self.transport.write(data)
    }

    pub fn encoding(&self) -> TerminalEncoding {
        TerminalEncoding::from_index(self.encoding.load(Ordering::Acquire))
    }

    pub fn set_encoding(&self, encoding: TerminalEncoding) {
        self.encoding.store(encoding as u8, Ordering::Release);
        self.mark_dirty();
    }

    /// User text is transcoded per target. Protocol frames and PTY replies retain
    /// the raw `write` path, including non-UTF-8 X10 mouse reports and transfers.
    pub fn write_input(&self, data: &[u8]) -> CoreResult<()> {
        let echo = self.engine.editable_shell_echo();
        let encoded = match std::str::from_utf8(data) {
            Ok(text) => self.encoding().encode(text)?,
            Err(_) => data.to_vec(),
        };
        self.set_scroll_paused(false);
        self.engine.clear_selection();
        if matches!(
            data,
            b"\x03" | b"\x04" | b"\x1b" | b"\x1b[A" | b"\x1b[B" | b"\t"
        ) {
            self.pending_submission.lock().take();
        }
        if matches!(data, b"\r" | b"\n")
            && self.transport.protocol_label() == "SSH"
            && !self.engine.modes().alt_screen
            && !self.zmodem_active.load(Ordering::Acquire)
            && let Some(context) = echo
                .as_ref()
                .and_then(|echo| self.shell_input.lock().confirmed(echo))
            && safe_command(&context.text)
            && let Some(capture) = self.command_capture.lock().as_ref()
        {
            *self.pending_submission.lock() = Some(CapturedCommand::Submitted {
                id: SubmissionId {
                    attempt_id: capture.attempt.id,
                    prompt_generation: context.prompt_generation,
                    sequence: 1,
                },
                command: SecretText::new(context.text.clone()),
                submitted_ms: pipit_core::now_ms().max(0) as u64,
                recording: self.recorder.anchor(),
            });
        }
        let result = self.write_transport(&encoded);
        if result.is_ok() {
            self.shell_input.lock().observe(echo.as_ref(), data);
        } else {
            self.pending_submission.lock().take();
            self.shell_input
                .lock()
                .invalidate(echo.as_ref().map(|e| e.generation));
        }
        result
    }

    pub fn editable_input_context(&self) -> Option<crate::ShellInputContext> {
        if self.zmodem_active.load(Ordering::Acquire) || self.output_protection_active() {
            return None;
        }
        self.shell_input
            .lock()
            .confirmed(&self.engine.editable_shell_echo()?)
    }

    pub fn invalidate_shell_input(&self) {
        let generation = self.engine.editable_shell_echo().map(|e| e.generation);
        self.shell_input.lock().invalidate(generation);
        self.pending_submission.lock().take();
        self.last_submission.lock().take();
    }

    pub fn set_command_capture(
        &self,
        attempt: ConnectionAttempt,
        callback: Option<CaptureCallback>,
    ) {
        let changed_attempt = self
            .capture_attempt
            .lock()
            .as_ref()
            .is_some_and(|previous| *previous != attempt);
        if changed_attempt {
            *self.shell_input.lock() = crate::shell_input::ShellInputTracker::default();
            self.pending_submission.lock().take();
            self.last_submission.lock().take();
        }
        *self.command_capture.lock() =
            callback.map(|callback| CommandCapture { attempt, callback });
        *self.capture_attempt.lock() = Some(attempt);
    }

    fn command_boundary(&self, generation: u64, mark: crate::CommandMark) {
        let event = match mark {
            crate::CommandMark::Output => {
                let pending = self.pending_submission.lock().take();
                if let Some(CapturedCommand::Submitted { id, command, .. }) = &pending {
                    if id.prompt_generation != generation
                        || self.engine.modes().alt_screen
                        || self
                            .engine
                            .copy_command_block(generation, false)
                            .as_deref()
                            .map(str::trim_end)
                            != Some(command.expose().trim_end())
                    {
                        return;
                    }
                    *self.last_submission.lock() = Some(*id);
                }
                pending
            }
            crate::CommandMark::Finished(exit_code) => self
                .last_submission
                .lock()
                .take()
                .filter(|id| id.prompt_generation == generation)
                .map(|id| CapturedCommand::Finished { id, exit_code }),
            crate::CommandMark::Prompt => {
                self.pending_submission.lock().take();
                None
            }
            crate::CommandMark::Input => None,
        };
        let callback = self
            .command_capture
            .lock()
            .as_ref()
            .map(|capture| capture.callback.clone());
        if let (Some(event), Some(callback)) = (event, callback) {
            callback(event);
        }
    }

    /// Used only when the user explicitly confirms a staged expansion. Ordinary
    /// Tab never clears the line or submits a command. ASCII input permits exact
    /// backward/forward deletes; uncertain Unicode line editing remains a draft.
    pub fn clear_shell_input(&self, expected: &crate::ShellInputContext) -> CoreResult<()> {
        let mut tracker = self.shell_input.lock();
        if !expected.text.is_ascii()
            || self.zmodem_active.load(Ordering::Acquire)
            || self
                .engine
                .editable_shell_echo()
                .and_then(|echo| tracker.confirmed(&echo))
                .as_ref()
                != Some(expected)
        {
            return Err(CoreError::Unsupported(
                "the source Shell input changed or cannot be safely replaced".into(),
            ));
        }
        let mut bytes = vec![0x7f; expected.cursor];
        for _ in expected.cursor..expected.text.len() {
            bytes.extend_from_slice(b"\x1b[3~");
        }
        self.write_transport(&bytes)?;
        tracker.replaced(expected, 0..expected.text.len(), "");
        self.mark_dirty();
        Ok(())
    }

    /// Replace an already echoed ASCII trigger in the source PTY without Enter.
    /// The context includes both prompt identity and every accepted input revision.
    pub fn replace_shell_token(
        &self,
        expected: &crate::ShellInputContext,
        range: std::ops::Range<usize>,
        replacement: &str,
    ) -> CoreResult<()> {
        self.replace_shell_token_with_cursor_left(expected, range, replacement, 0)
    }

    /// Replace an already echoed ASCII trigger in the source PTY and optionally move
    /// the cursor left by `cursor_left` Unicode scalar characters after pasting.
    pub fn replace_shell_token_with_cursor_left(
        &self,
        expected: &crate::ShellInputContext,
        range: std::ops::Range<usize>,
        replacement: &str,
        cursor_left: usize,
    ) -> CoreResult<()> {
        let replacement = replacement.replace("\r\n", "\n").replace('\r', "\n");
        let modes = self.engine.modes();
        if replacement.contains(['\n', '\t']) && !modes.bracketed_paste {
            return Err(CoreError::Unsupported(
                "this Shell has not enabled bracketed paste for multiline input".into(),
            ));
        }
        let mut tracker = self.shell_input.lock();
        let current = self
            .engine
            .editable_shell_echo()
            .and_then(|echo| tracker.confirmed(&echo));
        if self.zmodem_active.load(Ordering::Acquire)
            || current.as_ref() != Some(expected)
            || range.end != expected.cursor
            || range.start >= range.end
            || !expected.text.is_char_boundary(range.start)
            || !expected.text[range.clone()].is_ascii()
            || replacement
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            return Err(CoreError::Unsupported(
                "the Shell input changed; take the snippet again".into(),
            ));
        }
        let mut bytes = vec![0x7f; range.len()];
        bytes.extend(crate::encode_paste(&replacement, modes));
        for _ in 0..cursor_left {
            bytes.extend_from_slice(b"\x1b[D");
        }
        let encoded = self.encoding().encode(
            std::str::from_utf8(&bytes).map_err(|e| CoreError::Unsupported(e.to_string()))?,
        )?;
        self.write_transport(&encoded)?;
        tracker.replaced_with_cursor_left(expected, range, &replacement, cursor_left);
        self.set_scroll_paused(false);
        self.engine.clear_selection();
        self.mark_dirty();
        Ok(())
    }

    pub fn output_protection_active(&self) -> bool {
        self.output_protection.is_active()
    }
    pub fn scroll_paused(&self) -> bool {
        self.scroll_paused.load(Ordering::Acquire)
    }

    pub fn set_scroll_paused(&self, paused: bool) {
        self.scroll_paused.store(paused, Ordering::Release);
        if paused {
            self.engine.hold_scroll_if(&self.scroll_paused);
        } else {
            self.engine.scroll_to_bottom();
        }
        self.mark_dirty();
    }

    pub fn interrupt_output(&self) -> CoreResult<()> {
        self.output_protection.clear();
        self.set_scroll_paused(false);
        self.write(&[3])
    }

    /// Confirmed secrets bypass prediction, history and broadcast. Stop recording
    /// before writing so even a remote echo cannot enter a recording.
    pub fn write_sensitive(&self, data: &[u8]) -> CoreResult<()> {
        if self.zmodem_active.load(Ordering::Acquire) {
            return Err(CoreError::Transport(
                "Zmodem owns this terminal until the transfer ends".into(),
            ));
        }
        self.invalidate_shell_input();
        let encoded = Zeroizing::new(match std::str::from_utf8(data) {
            Ok(text) => self.encoding().encode(text)?,
            Err(_) => data.to_vec(),
        });
        self.stop_recording();
        self.transport.write(&encoded)
    }

    /// Resize both `TerminalEngine` and the underlying `TerminalTransport` if dimensions changed.
    pub fn resize(&self, size: TerminalSize, registry: &SessionRegistry) -> CoreResult<bool> {
        let changed = self.engine.resize(size);
        if changed {
            self.transport.resize(size)?;
            self.recorder.record_resize(size);
            let _ = registry.update_metadata(self.id, |m| {
                m.terminal_size = Some(size);
            });
            self.mark_dirty();
        }
        Ok(changed)
    }

    /// Every production entry point shares the same bounded recorder and random file names.
    pub fn start_recording(&self, path: PathBuf, _title: Option<String>) -> std::io::Result<()> {
        let snapshot = self.engine.snapshot(false);
        let initially_empty =
            snapshot.history_size == 0 && snapshot.cells.iter().flatten().all(|cell| cell.c == ' ');
        self.recorder
            .start(path, self.engine.size(), initially_empty)
    }

    pub fn stop_recording(&self) -> Option<PathBuf> {
        self.recorder
            .stop(Some("Recording stopped before the session ended".into()))
    }
    pub fn finish_recording(&self, incomplete: bool) -> Option<PathBuf> {
        self.recorder
            .stop(incomplete.then(|| "Connection ended unexpectedly".into()))
    }
    pub fn is_recording(&self) -> bool {
        self.recorder.is_recording()
    }
    pub fn recording_error(&self) -> Option<String> {
        self.recorder.last_error()
    }
    pub fn recording_index(&self) -> Option<SessionRecordingIndex> {
        self.recorder.index()
    }
    pub fn forget_recording(&self, attempt: ConnectionAttempt) {
        self.recorder.forget(attempt);
    }
    pub fn set_recording_capacity(&self, max_total_bytes: u64) {
        self.recorder.set_capacity(max_total_bytes);
    }
    pub fn configure_recording(&self, index: SessionRecordingIndex, elapsed_ms: u64) {
        self.recorder.bind(index, elapsed_ms);
    }
    pub fn recording_flush(&self) -> std::io::Result<tokio::sync::oneshot::Receiver<()>> {
        self.recorder.flush()
    }

    /// Signal attached GPUI observers that a redraw is needed (coalesced).
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        let _ = self.wake_tx.try_send(());
    }

    /// Clear and return whether the session has unrendered changes.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Cloneable receiver for the 1-slot coalesced wake channel.
    pub fn wake_receiver(&self) -> async_channel::Receiver<()> {
        self.wake_rx.clone()
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use tokio::sync::mpsc;
    use uuid::Uuid;

    use super::*;

    struct ManualShell {
        writes: Mutex<Vec<Vec<u8>>>,
    }
    impl TerminalTransport for ManualShell {
        fn write(&self, data: &[u8]) -> CoreResult<()> {
            self.writes.lock().push(data.to_vec());
            Ok(())
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
            None
        }
        fn close(&self) -> CoreResult<()> {
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
    }

    #[tokio::test]
    async fn multiline_replacement_is_one_bracketed_paste_without_submitting() {
        let transport = Arc::new(ManualShell {
            writes: Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            SessionId::new(),
            transport.clone(),
            TerminalSize::default(),
            100,
            Default::default(),
            Arc::new(SessionRegistry::new()),
            &TokioHandle::current(),
        );
        session
            .engine
            .feed_bytes(b"\x1b]133;A\x07host$ \x1b]133;B\x07");
        session.write_input(b"sysinfo").unwrap();
        session.engine.feed_bytes(b"sysinfo");
        let expected = session.editable_input_context().unwrap();
        let before = transport.writes.lock().len();
        assert!(
            session
                .replace_shell_token(&expected, 0..7, "echo first\necho second")
                .is_err()
        );
        assert_eq!(transport.writes.lock().len(), before);
        assert_eq!(session.editable_input_context(), Some(expected.clone()));
        session.engine.feed_bytes(b"\x1b[?2004h");
        for unsafe_text in [
            "echo first\x1b[201~\necho second",
            "echo first\x03\necho second",
        ] {
            assert!(
                session
                    .replace_shell_token(&expected, 0..7, unsafe_text)
                    .is_err()
            );
            assert_eq!(transport.writes.lock().len(), before);
        }
        session
            .replace_shell_token(&expected, 0..7, "echo first\r\n\techo second")
            .unwrap();
        let mut encoded = vec![0x7f; 7];
        encoded.extend_from_slice(b"\x1b[200~echo first\n\techo second\x1b[201~");
        assert_eq!(transport.writes.lock().last().unwrap(), &encoded);
        assert_eq!(transport.writes.lock().len(), before + 1);
        assert!(session.pending_submission.lock().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_and_zsh_native_completion_and_history_keep_input_editable() {
        use pipit_transport::{LocalPtyConfig, LocalPtyTransport};

        struct CloseShell(Arc<dyn TerminalTransport>);
        impl Drop for CloseShell {
            fn drop(&mut self) {
                let _ = self.0.close();
            }
        }
        async fn wait_for_echo(
            session: &TerminalSession,
            text: &str,
        ) -> crate::shell_input::ShellEcho {
            loop {
                if let Some(echo) = session.engine.editable_shell_echo()
                    && echo.prefix == text
                    && echo.suffix.is_empty()
                {
                    return echo;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        for program in ["/bin/bash", "/bin/zsh"] {
            if !std::path::Path::new(program).is_file() {
                continue;
            }
            let profile = tempfile::tempdir().unwrap();
            std::fs::write(profile.path().join(".bashrc"), "PS1='fixture$ '\n").unwrap();
            std::fs::write(
                profile.path().join(".zshrc"),
                "PROMPT='fixture$ '\nRPROMPT=''\nHISTSIZE=100\nSAVEHIST=0\nbindkey -e\n",
            )
            .unwrap();
            std::fs::write(profile.path().join("pipit-completion-fixture"), "").unwrap();
            for name in ["native-choice-one", "native-choice-two"] {
                std::fs::write(profile.path().join(name), "").unwrap();
            }
            let transport = Arc::new(
                LocalPtyTransport::spawn(
                    LocalPtyConfig::command(program, Vec::new())
                        .with_cwd(profile.path())
                        .with_env("HOME", profile.path().to_string_lossy())
                        .with_env("ZDOTDIR", profile.path().to_string_lossy())
                        .with_env("HISTFILE", profile.path().join("history").to_string_lossy())
                        .with_shell_integration(),
                )
                .unwrap(),
            );
            let _close = CloseShell(transport.clone());
            let session = TerminalSession::spawn(
                SessionId::new(),
                transport,
                TerminalSize::default(),
                100,
                Default::default(),
                Arc::new(SessionRegistry::new()),
                &TokioHandle::current(),
            );
            tokio::time::timeout(Duration::from_secs(5), async {
                let initial = wait_for_echo(&session, "").await;
                session.write_input(b": pipit-history-command").unwrap();
                wait_for_echo(&session, ": pipit-history-command").await;
                session.write_input(b"\r").unwrap();
                loop {
                    let echo = wait_for_echo(&session, "").await;
                    if echo.generation != initial.generation {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                session.write_input(b"\x1b[A").unwrap();
                wait_for_echo(&session, ": pipit-history-command").await;
                assert_eq!(
                    session.editable_input_context().unwrap().text,
                    ": pipit-history-command",
                    "{program}: history recall must restore the editable context"
                );
                session.write_input(b"\x1b[B").unwrap();
                wait_for_echo(&session, "").await;
                assert!(session.editable_input_context().is_some(), "{program}");
                session.write_input(b"cat pipit-comp").unwrap();
                wait_for_echo(&session, "cat pipit-comp").await;
                session.write_input(b"\t").unwrap();
                wait_for_echo(&session, "cat pipit-completion-fixture ").await;
                assert_eq!(
                    session.editable_input_context().unwrap().text,
                    "cat pipit-completion-fixture ",
                    "{program}: completion must restore the editable context"
                );
                session.write_input(b"\x15").unwrap();
                wait_for_echo(&session, "").await;
                session.write_input(b"cat native-choice-").unwrap();
                wait_for_echo(&session, "cat native-choice-").await;
                for _ in 0..2 {
                    let previous = session.engine.snapshot(true).output_revision;
                    session.write_input(b"\t").unwrap();
                    loop {
                        if let Some(echo) = session.engine.editable_shell_echo()
                            && echo.output_revision != previous
                            && echo.prefix.starts_with("cat native-choice-")
                            && echo.suffix.is_empty()
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    assert!(
                        session.editable_input_context().is_some(),
                        "{program}: listing native completions must keep input editable"
                    );
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "{program}: native line edit did not finish: {:?}",
                    session.engine.editable_shell_echo()
                )
            });
        }
    }

    #[tokio::test]
    async fn native_completion_and_history_restore_safe_snippet_replacement() {
        let transport = Arc::new(ManualShell {
            writes: Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            SessionId::new(),
            transport.clone(),
            TerminalSize::default(),
            100,
            Default::default(),
            Arc::new(SessionRegistry::new()),
            &TokioHandle::current(),
        );
        for key in [b"\t".as_slice(), b"\x1b[A", b"\x1b[B", b"\x1bOA", b"\x1bOB"] {
            session
                .engine
                .feed_bytes(b"\r\n\x1b]133;A\x07host$ \x1b]133;B\x07");
            session.write_input(b"d").unwrap();
            session.engine.feed_bytes(b"d");
            let old = session.editable_input_context().unwrap();
            session.write_input(key).unwrap();
            assert!(session.editable_input_context().is_none());
            assert_eq!(transport.writes.lock().last().unwrap(), key);
            session.engine.feed_bytes(b"\r\x1b[6C\x1b[K");
            // A UI frame can observe the cleared line before the next output chunk.
            let _ = session.editable_input_context();
            session.engine.feed_bytes(b"dlog");
            let recovered = session.editable_input_context().unwrap();
            assert_eq!(recovered.text, "dlog");
            assert_eq!(recovered.prompt_generation, old.prompt_generation);
            assert!(recovered.input_revision > old.input_revision);
            assert!(session.replace_shell_token(&old, 0..1, "wrong").is_err());
            session
                .replace_shell_token(&recovered, 0..4, "docker logs")
                .unwrap();
            assert_eq!(
                transport.writes.lock().last().unwrap(),
                b"\x7f\x7f\x7f\x7fdocker logs"
            );
            session.engine.feed_bytes(b"\r\x1b[6C\x1b[Kdocker logs");
            assert_eq!(
                session.editable_input_context().unwrap().text,
                "docker logs"
            );

            session.write_input(b"\t").unwrap();
            assert!(session.editable_input_context().is_none());
            session.engine.feed_bytes(b"\x07");
            assert_eq!(
                session.editable_input_context().unwrap().text,
                "docker logs"
            );
        }
    }

    #[tokio::test]
    async fn replace_shell_token_with_cursor_left_places_left_arrows_outside_paste() {
        let transport = Arc::new(ManualShell {
            writes: Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            SessionId::new(),
            transport.clone(),
            TerminalSize::default(),
            100,
            Default::default(),
            Arc::new(SessionRegistry::new()),
            &TokioHandle::current(),
        );
        // Single-line without bracketed paste
        session
            .engine
            .feed_bytes(b"\x1b]133;A\x07host$ \x1b]133;B\x07");
        session.write_input(b"gr").unwrap();
        session.engine.feed_bytes(b"gr");
        let expected = session.editable_input_context().unwrap();
        session
            .replace_shell_token_with_cursor_left(&expected, 0..2, "grep  中文", 3)
            .unwrap();
        let mut bytes = vec![0x7f; 2];
        bytes.extend_from_slice("grep  中文".as_bytes());
        bytes.extend_from_slice(b"\x1b[D\x1b[D\x1b[D");
        assert_eq!(transport.writes.lock().last().unwrap(), &bytes);

        // Tracker stays synchronized after cursor-left replacement (" 中文" is 5 display cols)
        session
            .engine
            .feed_bytes(b"\x08\x08grep  \xe4\xb8\xad\xe6\x96\x87\x1b[5D");
        let tracked = session.editable_input_context().unwrap();
        assert_eq!(tracked.text, "grep  中文");
        assert_eq!(tracked.cursor, "grep ".len());

        // Multiline with bracketed paste keeps \x1b[D outside \x1b[201~
        session
            .engine
            .feed_bytes(b"\r\n\x1b[?2004h\x1b]133;A\x07host$ \x1b]133;B\x07");
        session.write_input(b"ml").unwrap();
        session.engine.feed_bytes(b"ml");
        let expected_ml = session.editable_input_context().unwrap();
        session
            .replace_shell_token_with_cursor_left(&expected_ml, 0..2, "set -e\ngrep ok .log", 5)
            .unwrap();
        let mut ml_bytes = vec![0x7f; 2];
        ml_bytes.extend_from_slice(b"\x1b[200~set -e\ngrep ok .log\x1b[201~");
        for _ in 0..5 {
            ml_bytes.extend_from_slice(b"\x1b[D");
        }
        assert_eq!(transport.writes.lock().last().unwrap(), &ml_bytes);

        // cursor_left == 0 emits no arrow keys
        session
            .engine
            .feed_bytes(b"\r\n\x1b[?2004l\x1b]133;A\x07host$ \x1b]133;B\x07");
        session.write_input(b"ls").unwrap();
        session.engine.feed_bytes(b"ls");
        let expected_end = session.editable_input_context().unwrap();
        session
            .replace_shell_token_with_cursor_left(&expected_end, 0..2, "ls -la", 0)
            .unwrap();
        let mut end_bytes = vec![0x7f; 2];
        end_bytes.extend_from_slice(b"ls -la");
        assert_eq!(transport.writes.lock().last().unwrap(), &end_bytes);
    }

    #[tokio::test]
    async fn only_echo_verified_final_submissions_are_captured_once() {
        let transport = Arc::new(ManualShell {
            writes: Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            SessionId::new(),
            transport.clone(),
            TerminalSize::default(),
            100,
            TerminalPalette::default(),
            Arc::new(SessionRegistry::new()),
            &TokioHandle::current(),
        );
        let events = Arc::new(Mutex::new(Vec::new()));
        let capture = events.clone();
        session.set_command_capture(
            ConnectionAttempt {
                id: Uuid::new_v4(),
                generation: 1,
            },
            Some(Arc::new(move |event| capture.lock().push(event))),
        );
        session
            .engine
            .feed_bytes(b"\x1b]133;A\x07host$ \x1b]133;B\x07");
        tokio::task::yield_now().await;
        session.write_input(b"echo original").unwrap();
        session.engine.feed_bytes(b"echo original");
        session.write_input(b"\x7f").unwrap();
        session.engine.feed_bytes(b"\x08 \x08");
        session.write_input(b"X").unwrap();
        session.engine.feed_bytes(b"X");
        session.write_input(b"\r").unwrap();
        assert!(events.lock().is_empty());
        session
            .engine
            .feed_bytes(b"\r\n\x1b]133;C\x07output\r\n\x1b]133;C\x07\x1b]133;D;7\x07");
        tokio::task::yield_now().await;
        let captured = events.lock().clone();
        assert_eq!(captured.len(), 2);
        assert!(
            matches!(&captured[0],CapturedCommand::Submitted{command,..} if command.expose()=="echo originaX")
        );
        assert!(matches!(
            &captured[1],
            CapturedCommand::Finished {
                exit_code: Some(7),
                ..
            }
        ));
        for (input, echo, cancel, raw) in [
            ("echo mismatch", "echo different", false, false),
            (
                "TOKEN=private echo nope",
                "TOKEN=private echo nope",
                false,
                false,
            ),
            ("echo cancelled", "echo cancelled", true, false),
            ("echo probe", "echo probe", false, true),
        ] {
            session
                .engine
                .feed_bytes(b"\x1b]133;A\x07host$ \x1b]133;B\x07");
            tokio::task::yield_now().await;
            session.write_input(input.as_bytes()).unwrap();
            session.engine.feed_bytes(echo.as_bytes());
            if cancel {
                session.write_input(b"\x03").unwrap();
            }
            if raw {
                session.write(b"internal probe").unwrap();
            }
            session.write_input(b"\r").unwrap();
            session
                .engine
                .feed_bytes(b"\r\n\x1b]133;C\x07\x1b]133;D;0\x07");
            tokio::task::yield_now().await;
        }
        assert_eq!(events.lock().len(), 2);
    }

    struct EchoTransport {
        sender: mpsc::Sender<TransportOutput>,
        receiver: Mutex<Option<mpsc::Receiver<TransportOutput>>>,
        writes: Mutex<Vec<Vec<u8>>>,
    }

    impl TerminalTransport for EchoTransport {
        fn write(&self, data: &[u8]) -> CoreResult<()> {
            self.writes.lock().push(data.to_vec());
            let _ = self
                .sender
                .try_send(TransportOutput::Data(Bytes::copy_from_slice(data)));
            Ok(())
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
            self.receiver.lock().take()
        }
        fn close(&self) -> CoreResult<()> {
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
    }

    #[tokio::test]
    async fn confirmed_secret_is_sent_once_and_remote_echo_is_not_recorded() {
        let (sender, receiver) = mpsc::channel(4);
        let transport = Arc::new(EchoTransport {
            sender,
            receiver: Mutex::new(Some(receiver)),
            writes: Mutex::new(Vec::new()),
        });
        let registry = Arc::new(SessionRegistry::new());
        let session = TerminalSession::spawn(
            SessionId::new(),
            transport.clone(),
            TerminalSize::default(),
            100,
            TerminalPalette::default(),
            registry,
            &TokioHandle::current(),
        );
        let path =
            std::env::temp_dir().join(format!("pipit-secret-recording-{}.cast", Uuid::new_v4()));
        session.start_recording(path.clone(), None).unwrap();
        let secret = b"synthetic-secret-otp-998877";
        session.write_sensitive(secret).unwrap();
        session.recording_flush().unwrap().await.unwrap();
        assert_eq!(*transport.writes.lock(), vec![secret.to_vec()]);
        assert!(!session.is_recording());
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        let recording = std::fs::read(&path).unwrap();
        assert!(!recording.windows(secret.len()).any(|bytes| bytes == secret));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn legacy_input_and_output_are_scoped_to_each_session() {
        let registry = Arc::new(SessionRegistry::new());
        let spawn = || {
            let (sender, receiver) = mpsc::channel(8);
            let transport = Arc::new(EchoTransport {
                sender,
                receiver: Mutex::new(Some(receiver)),
                writes: Mutex::new(Vec::new()),
            });
            let session = TerminalSession::spawn(
                SessionId::new(),
                transport.clone(),
                TerminalSize::default(),
                100,
                TerminalPalette::default(),
                registry.clone(),
                &TokioHandle::current(),
            );
            (session, transport)
        };
        let (legacy, legacy_transport) = spawn();
        let (utf8, utf8_transport) = spawn();
        legacy.set_encoding(TerminalEncoding::Gbk);
        legacy.write_input("中文".as_bytes()).unwrap();
        utf8.write_input("中文".as_bytes()).unwrap();
        assert_eq!(
            legacy_transport.writes.lock()[0],
            TerminalEncoding::Gbk.encode("中文").unwrap()
        );
        assert_eq!(utf8_transport.writes.lock()[0], "中文".as_bytes());
        for session in [&legacy, &utf8] {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let snapshot = session.engine().snapshot(true);
                    let text: String = snapshot
                        .cells
                        .iter()
                        .flatten()
                        .filter(|cell| !cell.flags.wide_char_spacer)
                        .map(|cell| cell.c)
                        .collect();
                    if text.contains("中文") {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        assert_eq!(utf8.encoding(), TerminalEncoding::Utf8);
    }
}
