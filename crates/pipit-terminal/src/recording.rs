use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pipit_core::{TerminalPalette, TerminalSize};
use serde::{Deserialize, Serialize};

use crate::engine::TerminalEngine;

/// asciicast v2 header (first JSON line of a `.cast` file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsciicastHeader {
    pub version: u8,
    pub width: u16,
    pub height: u16,
    pub timestamp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// asciicast v2 event (`[time_secs, "o" | "r", payload]`).
#[derive(Debug, Clone, PartialEq)]
pub struct AsciicastEvent {
    pub time_secs: f64,
    pub kind: String,
    pub data: String,
}

/// Records terminal output (`"o"`) and resize (`"r"`) events in standard `asciicast v2` format.
/// Never records raw keyboard stdin to prevent capturing typed passwords.
pub struct SessionRecorder {
    path: PathBuf,
    writer: BufWriter<File>,
    started_at: Instant,
    bytes_written: u64,
    byte_limit: u64,
}

const MAX_RECORDING_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RECORDING_EVENTS: usize = 1_000_000;
const MAX_REPLAY_COLS: u16 = 512;
const MAX_REPLAY_ROWS: u16 = 256;

impl SessionRecorder {
    pub fn start(
        path: PathBuf,
        size: TerminalSize,
        title: Option<String>,
    ) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            #[cfg(unix)]
            let existed = parent.exists();
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            if !existed {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let mut open = OpenOptions::new();
        open.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let file = open.open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        let mut writer = BufWriter::new(file);

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let header = AsciicastHeader {
            version: 2,
            width: size.cols.max(1),
            height: size.rows.max(1),
            timestamp,
            title,
        };
        let header_line = serde_json::to_string(&header)?;
        writer.write_all(header_line.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        let bytes_written = (header_line.len() + 1) as u64;

        Ok(Self {
            path,
            writer,
            started_at: Instant::now(),
            bytes_written,
            byte_limit: MAX_RECORDING_BYTES,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let needed = (line.len() + 1) as u64;
        if self.bytes_written.saturating_add(needed) > self.byte_limit {
            return Err(std::io::Error::other(
                "recording reached maximum supported size (64 MiB)",
            ));
        }
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.bytes_written += needed;
        Ok(())
    }

    pub(crate) fn set_byte_limit(&mut self, limit: u64) {
        self.byte_limit = limit.min(MAX_RECORDING_BYTES);
    }
    pub(crate) fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()
    }

    pub fn record_output(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let elapsed = self.started_at.elapsed().as_secs_f64();
        self.record_output_at(bytes, elapsed)
    }

    pub(crate) fn record_output_at(&mut self, bytes: &[u8], elapsed: f64) -> std::io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        let line = serde_json::to_string(&(elapsed, "o", text.as_ref()))?;
        self.write_line(&line)
    }

    pub fn record_resize(&mut self, size: TerminalSize) -> std::io::Result<()> {
        let elapsed = self.started_at.elapsed().as_secs_f64();
        self.record_resize_at(size, elapsed)
    }

    pub(crate) fn record_resize_at(
        &mut self,
        size: TerminalSize,
        elapsed: f64,
    ) -> std::io::Result<()> {
        let dim = format!("{}x{}", size.cols, size.rows);
        let line = serde_json::to_string(&(elapsed, "r", dim))?;
        self.write_line(&line)
    }

    pub fn finish(mut self) -> std::io::Result<PathBuf> {
        self.writer.flush()?;
        Ok(self.path)
    }
}

/// Offline `asciicast v2` player feeding recorded events into a `TerminalEngine` with timeline scrubbing.
pub struct RecordingPlayer {
    pub header: AsciicastHeader,
    pub events: Vec<AsciicastEvent>,
    pub incomplete: bool,
    checkpoints:
        parking_lot::Mutex<std::collections::VecDeque<(u64, std::sync::Arc<TerminalEngine>)>>,
}

impl RecordingPlayer {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if meta.len() > MAX_RECORDING_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "recording exceeds maximum supported size (64 MiB)",
            ));
        }
        let mut lines = BufReader::new(file).lines();
        let first = lines.next().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "empty cast file")
        })??;
        let mut header: AsciicastHeader = serde_json::from_str(&first)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        header.width = header.width.clamp(1, MAX_REPLAY_COLS);
        header.height = header.height.clamp(1, MAX_REPLAY_ROWS);

        let mut events = Vec::new();
        let mut incomplete = false;
        if header.version != 2 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unsupported asciicast version",
            ));
        }
        for line in lines {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if events.len() >= MAX_RECORDING_EVENTS {
                incomplete = true;
                break;
            }
            if let Ok((time_secs, kind, data)) =
                serde_json::from_str::<(f64, String, String)>(&line)
                && time_secs.is_finite()
                && time_secs >= 0.0
                && events
                    .last()
                    .is_none_or(|event: &AsciicastEvent| event.time_secs <= time_secs)
                && matches!(kind.as_str(), "o" | "r")
            {
                events.push(AsciicastEvent {
                    time_secs,
                    kind,
                    data,
                });
            } else {
                incomplete = true;
            }
        }
        Ok(Self {
            header,
            events,
            incomplete,
            checkpoints: Default::default(),
        })
    }

    pub fn duration_secs(&self) -> f64 {
        self.events.last().map(|e| e.time_secs).unwrap_or(0.0)
    }

    /// Keep two complete immutable time checkpoints; pagination and repeat command seeks reuse them.
    /// General ANSI reconstruction remains bounded by the normal event and scrollback limits.
    pub fn rebuild_cached(&self, target_secs: f64) -> std::sync::Arc<TerminalEngine> {
        let target = if target_secs.is_finite() {
            target_secs.clamp(0., self.duration_secs())
        } else {
            0.
        };
        let key = (target * 1_000_000.) as u64;
        if let Some((_, engine)) = self
            .checkpoints
            .lock()
            .iter()
            .find(|(time, _)| *time == key)
        {
            return engine.clone();
        }
        let engine = std::sync::Arc::new(self.scrub_to(target));
        let mut checkpoints = self.checkpoints.lock();
        checkpoints.push_back((key, engine.clone()));
        while checkpoints.len() > 2 {
            checkpoints.pop_front();
        }
        engine
    }

    /// Reading keeps subsequent output available; playback alone stops at the target time.
    /// If the block has left bounded scrollback, reconstruct an overlapping earlier page.
    pub fn read_at(&self, target_secs: f64) -> (std::sync::Arc<TerminalEngine>, bool) {
        let target = if target_secs.is_finite() {
            target_secs.clamp(0., self.duration_secs())
        } else {
            0.
        };
        let engine = self.scrub_to(target);
        let block = engine.latest_command_block_id();
        for event in self.events.iter().filter(|event| event.time_secs > target) {
            Self::apply_event(&engine, event);
        }
        if target == self.duration_secs() {
            engine.scroll_to_bottom();
            return (std::sync::Arc::new(engine), true);
        }
        if block.is_some_and(|id| engine.scroll_to_command_block(id)) {
            return (std::sync::Arc::new(engine), true);
        }
        let mut end = target;
        let mut rows = 0usize;
        for event in self
            .events
            .iter()
            .filter(|event| event.time_secs > target)
            .take(128)
        {
            rows = rows.saturating_add(
                event.data.len() / usize::from(self.header.width)
                    + event.data.matches('\n').count(),
            );
            if rows > 1_000 {
                break;
            }
            end = event.time_secs;
        }
        let page = self.scrub_to(end);
        if let Some(id) = block {
            page.scroll_to_command_block(id);
        }
        (std::sync::Arc::new(page), false)
    }

    /// Page by recorded events and approximate rows, rather than skipping a fixed duration.
    pub fn earlier_page_time(&self, target_secs: f64) -> f64 {
        let mut rows = 0usize;
        let mut target = 0.;
        for event in self
            .events
            .iter()
            .rev()
            .filter(|event| event.time_secs < target_secs)
            .take(256)
        {
            target = event.time_secs;
            rows = rows.saturating_add(
                event.data.len() / usize::from(self.header.width)
                    + event.data.matches('\n').count(),
            );
            if rows >= 1_000 {
                break;
            }
        }
        target
    }

    fn apply_event(engine: &TerminalEngine, event: &AsciicastEvent) {
        match event.kind.as_str() {
            "o" => {
                engine.feed_bytes(event.data.as_bytes());
            }
            "r" => {
                if let Some((columns, rows)) = event.data.split_once('x')
                    && let (Ok(columns), Ok(rows)) = (columns.parse::<u16>(), rows.parse::<u16>())
                {
                    engine.resize(TerminalSize::new(
                        columns.clamp(1, MAX_REPLAY_COLS),
                        rows.clamp(1, MAX_REPLAY_ROWS),
                    ));
                }
            }
            _ => {}
        }
    }

    /// Incrementally feed recorded events in `(from_secs, to_secs]` into an existing
    /// `TerminalEngine`, coalescing any tightly-spaced redraw burst (e.g. `top` / TUI
    /// clear-and-repaint frames within 12ms) so playback never flashes half-drawn frames.
    /// Returns the effective timestamp reached.
    pub fn advance_engine(&self, engine: &TerminalEngine, from_secs: f64, to_secs: f64) -> f64 {
        let to = if to_secs.is_finite() {
            to_secs.clamp(0., self.duration_secs())
        } else {
            0.
        };
        let from = if from_secs.is_finite() {
            from_secs.max(0.)
        } else {
            0.
        };
        if to <= from || self.events.is_empty() {
            return to;
        }
        let start_idx = self.events.partition_point(|ev| ev.time_secs <= from);
        let mut last_applied: Option<f64> = None;
        for ev in &self.events[start_idx..] {
            if ev.time_secs <= to {
                Self::apply_event(engine, ev);
                last_applied = Some(ev.time_secs);
            } else if let Some(prev) = last_applied
                && ev.time_secs - prev <= 0.012
                && ev.time_secs - to <= 0.025
            {
                Self::apply_event(engine, ev);
                last_applied = Some(ev.time_secs);
            } else {
                break;
            }
        }
        last_applied.map_or(to, |t| t.max(to))
    }

    /// Deterministically reconstruct terminal state at `target_secs` into a fresh `TerminalEngine`.
    pub fn scrub_to(&self, target_secs: f64) -> TerminalEngine {
        let engine = TerminalEngine::new_offline(
            TerminalSize::new(
                self.header.width.clamp(1, MAX_REPLAY_COLS),
                self.header.height.clamp(1, MAX_REPLAY_ROWS),
            ),
            10_000,
            TerminalPalette::default(),
        );
        let mut last_applied: Option<f64> = None;
        for ev in &self.events {
            if ev.time_secs <= target_secs {
                Self::apply_event(&engine, ev);
                last_applied = Some(ev.time_secs);
            } else if let Some(prev) = last_applied
                && ev.time_secs - prev <= 0.012
                && ev.time_secs - target_secs <= 0.025
            {
                Self::apply_event(&engine, ev);
                last_applied = Some(ev.time_secs);
            } else {
                break;
            }
        }
        engine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_command_keeps_following_output_while_playback_stops_at_time() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("commands.cast");
        let mut recorder =
            SessionRecorder::start(path.clone(), TerminalSize::new(40, 4), None).unwrap();
        recorder
            .record_output_at(
                b"\x1b]133;A\x07$ \x1b]133;B\x07echo first\r\n\x1b]133;C\x07",
                1.,
            )
            .unwrap();
        recorder
            .record_output_at(b"FIRST OUTPUT\r\n\x1b]133;D;0\x07", 2.)
            .unwrap();
        recorder
            .record_output_at(
                b"\x1b]133;A\x07$ \x1b]133;B\x07echo second\r\n\x1b]133;C\x07",
                3.,
            )
            .unwrap();
        recorder
            .record_output_at(b"SECOND OUTPUT\r\n\x1b]133;D;0\x07", 4.)
            .unwrap();
        recorder.finish().unwrap();
        let player = RecordingPlayer::load(&path).unwrap();
        let (reading, located) = player.read_at(1.);
        assert!(located);
        assert!(reading.snapshot(false).display_offset > 0);
        assert!(reading.recent_text(20).contains("SECOND OUTPUT"));
        let block = reading.command_block_at(0).unwrap();
        assert_eq!(
            reading.copy_command_block(block.id, true).as_deref(),
            Some("FIRST OUTPUT")
        );
        assert!(!player.scrub_to(1.).recent_text(20).contains("FIRST OUTPUT"));
        let second = player.read_at(3.).0;
        assert!(!std::sync::Arc::ptr_eq(&reading, &second));
        assert!(second.recent_text(20).contains("SECOND OUTPUT"));
    }

    #[test]
    fn dense_output_pages_overlap_and_pruned_command_has_explicit_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("dense.cast");
        let mut recorder =
            SessionRecorder::start(path.clone(), TerminalSize::new(80, 4), None).unwrap();
        recorder
            .record_output_at(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07", 0.)
            .unwrap();
        for row in 0..11_000 {
            recorder
                .record_output_at(
                    format!("OUTPUT {row}\r\n").as_bytes(),
                    row as f64 / 1000. + 0.001,
                )
                .unwrap();
        }
        recorder.finish().unwrap();
        let player = RecordingPlayer::load(&path).unwrap();
        let (page, located) = player.read_at(0.);
        assert!(!located);
        assert!(page.recent_text(1200).contains("OUTPUT 0"));
        let earlier = player.earlier_page_time(player.duration_secs());
        assert!(earlier > 9. && earlier < 11.);
        let engine = player.scrub_to(earlier);
        assert!(engine.recent_text(1200).contains("OUTPUT 9999"));
        assert!(engine.snapshot(false).history_size <= 10_000);
    }

    #[test]
    fn offline_ansi_resize_scrollback_and_untrusted_osc_have_no_external_effects() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("offline.cast");
        let mut recorder =
            SessionRecorder::start(path.clone(), TerminalSize::new(40, 4), None).unwrap();
        recorder
            .record_output(
                b"\x1b[31mFIRST\x1b[0m\r\nsecond\r\nthird\r\nfourth\r\nfifth\r\nsixth\r\n",
            )
            .unwrap();
        recorder.record_resize(TerminalSize::new(50, 6)).unwrap();
        recorder
            .record_output(b"\x1b]52;c;c2VjcmV0\x07\x1b[6n\x1b]8;;https://example.invalid\x07LAST")
            .unwrap();
        recorder.finish().unwrap();
        let player = RecordingPlayer::load(&path).unwrap();
        let engine = player.scrub_to(player.duration_secs());
        let replies = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = replies.clone();
        engine.set_pty_write_callback(move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        engine.set_allow_osc52(true);
        let mut events = engine.subscribe_events();
        engine.feed_bytes(b"\x1b]52;c;c2VjcmV0\x07\x1b[6n\x1b]8;;https://example.invalid\x07");
        assert_eq!(replies.load(std::sync::atomic::Ordering::SeqCst), 0);
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(
                event,
                crate::TerminalEvent::ClipboardStore(_)
                    | crate::TerminalEvent::Hyperlink(_)
                    | crate::TerminalEvent::CommandBoundary { .. }
            ));
        }
        engine.scroll_display(1000);
        assert_eq!(engine.size(), TerminalSize::new(50, 6));
        assert!(
            engine
                .snapshot(false)
                .cells
                .iter()
                .flatten()
                .any(|cell| cell.c == 'F')
        );
        engine.set_selection(Some(crate::SelectionRange {
            start: crate::GridPoint {
                line: -(engine.snapshot(false).history_size as i32),
                col: 0,
            },
            end: crate::GridPoint { line: 5, col: 10 },
            kind: crate::SelectionKind::Character,
        }));
        let text = engine.selected_text().unwrap();
        assert!(text.contains("FIRST"));
        assert!(text.contains("LAST"));
    }

    #[test]
    fn corrupt_events_limits_and_unknown_input_remain_explicitly_partial() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("partial.cast");
        std::fs::write(&path,"{\"version\":2,\"width\":80,\"height\":24,\"timestamp\":1}\n[1,\"o\",\"valid\\r\\n\"]\n[0,\"o\",\"out of order\"]\n[2,\"i\",\"never replay input\"]\nbroken\n").unwrap();
        let player = RecordingPlayer::load(&path).unwrap();
        assert!(player.incomplete);
        assert_eq!(player.events.len(), 1);
        assert!(
            !player
                .scrub_to(100.)
                .recent_text(10)
                .contains("never replay")
        );
        let mut recorder = SessionRecorder::start(
            directory.path().join("limit.cast"),
            TerminalSize::default(),
            None,
        )
        .unwrap();
        recorder.bytes_written = MAX_RECORDING_BYTES - 1;
        assert!(recorder.record_output(b"over capacity").is_err());
        assert!(recorder.finish().is_ok());
    }

    #[test]
    fn asciicast_v2_record_resize_and_deterministic_scrub() {
        let tmp = std::env::temp_dir().join(format!("pipit-rec-{}.cast", uuid::Uuid::new_v4()));
        let mut rec =
            SessionRecorder::start(tmp.clone(), TerminalSize::new(80, 24), Some("demo".into()))
                .unwrap();
        rec.record_output(b"STEP_ONE\r\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        rec.record_resize(TerminalSize::new(100, 30)).unwrap();
        rec.record_output(b"STEP_TWO\r\n").unwrap();
        let saved = rec.finish().unwrap();

        let player = RecordingPlayer::load(&saved).unwrap();
        assert_eq!(player.header.version, 2);
        assert_eq!(player.header.width, 80);
        assert_eq!(player.events.len(), 3);

        // Scrub to full duration -> sees resized 100x30 and both lines
        let eng = player.scrub_to(player.duration_secs() + 1.0);
        assert_eq!(eng.size(), TerminalSize::new(100, 30));
        let snap = eng.snapshot(true);
        let row0: String = snap.cells[0].iter().take(8).map(|c| c.c).collect();
        let row1: String = snap.cells[1].iter().take(8).map(|c| c.c).collect();
        assert_eq!(row0, "STEP_ONE");
        assert_eq!(row1, "STEP_TWO");

        let _ = std::fs::remove_file(saved);
    }
}
