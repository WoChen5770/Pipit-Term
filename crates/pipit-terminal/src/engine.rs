use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as AlacrittyEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags as AlacrittyFlags;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    Color as AnsiColor, CursorShape as AlacrittyCursorShape, NamedColor, Processor, Rgb,
};
use parking_lot::{FairMutex, Mutex};
use pipit_core::{RgbColor, TerminalPalette, TerminalSize};
use regex::{Regex, RegexBuilder};
use tokio::sync::broadcast;

use crate::CommandBlock;
use crate::anchors::{self, Anchors};
use crate::command_blocks::{self, CommandBlocks};
use crate::events::TerminalEvent;
use crate::graphics::Graphics;
use crate::highlight::HighlightMatcher;
use crate::osc::{SidebandScanner, SidebandSignal};
use crate::row_timestamps::RowTimestamps;
use crate::snapshot::{
    CellFlags, CursorState, CursorStyle, GridPoint, RenderCell, RenderSnapshot, SearchMatch,
    SelectionKind, SelectionRange, TerminalModes,
};

/// Safety timeout for DECSET 2026 synchronized update mode if `?2026l` is never sent.
pub const SYNC_UPDATE_SAFETY_TIMEOUT: Duration = Duration::from_millis(150);

/// Dimensions adapter implementing `alacritty_terminal::grid::Dimensions`.
#[derive(Debug, Clone, Copy)]
struct TermDimensions {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

type PtyWriteCallback = Arc<Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>>;

/// Internal event proxy bridging `alacritty_terminal` events into `pipit-terminal`.
#[derive(Clone)]
struct EventProxy {
    events_tx: broadcast::Sender<TerminalEvent>,
    pty_write_cb: PtyWriteCallback,
    allow_osc52: Arc<AtomicBool>,
}

const MAX_OSC52_BYTES: usize = 1024 * 1024;
const MAX_TITLE_CHARS: usize = 256;
const MAX_SEARCH_MATCHES: usize = 100_000;

impl EventListener for EventProxy {
    fn send_event(&self, event: AlacrittyEvent) {
        match event {
            AlacrittyEvent::Title(title) => {
                let sanitized: String = title
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(MAX_TITLE_CHARS)
                    .collect();
                let _ = self.events_tx.send(TerminalEvent::TitleChanged(sanitized));
            }
            AlacrittyEvent::ResetTitle => {
                let _ = self
                    .events_tx
                    .send(TerminalEvent::TitleChanged(String::new()));
            }
            AlacrittyEvent::ClipboardStore(_, text) => {
                if self.allow_osc52.load(Ordering::Relaxed) && text.len() <= MAX_OSC52_BYTES {
                    let _ = self.events_tx.send(TerminalEvent::ClipboardStore(text));
                }
            }
            AlacrittyEvent::Bell => {
                let _ = self.events_tx.send(TerminalEvent::Bell);
            }
            AlacrittyEvent::Wakeup => {
                let _ = self.events_tx.send(TerminalEvent::Wakeup);
            }
            AlacrittyEvent::PtyWrite(text) => {
                if let Some(cb) = self.pty_write_cb.lock().as_ref() {
                    cb(text);
                }
            }
            AlacrittyEvent::Exit => {
                let _ = self.events_tx.send(TerminalEvent::Exited(None));
            }
            _ => {}
        }
    }
}

/// Search state maintained inside `TerminalEngine`.
#[derive(Debug, Default)]
struct SearchState {
    query: String,
    case_sensitive: bool,
    use_regex: bool,
    matches: Vec<SearchMatch>,
    active_index: Option<usize>,
}

/// Internal synchronized update tracking (DECSET 2026).
#[derive(Debug, Default)]
struct SyncUpdateState {
    active: bool,
    started_at: Option<Instant>,
    pending_flush: bool,
}

fn advance_annotations(
    parser: &mut Processor,
    term: &mut Term<EventProxy>,
    timestamps: Option<&mut RowTimestamps>,
    annotations: &mut Annotations,
    bytes: &[u8],
) {
    if bytes.is_empty() {
        return;
    }
    let tracking = !annotations.anchors.is_empty() && !term.mode().contains(TermMode::ALT_SCREEN);
    let old = tracking.then(|| {
        (
            anchors::row_address(term.grid(), 0),
            term.grid().history_size(),
        )
    });
    if let Some(timestamps) = timestamps {
        timestamps.advance(parser, term, bytes, pipit_core::now_ms().max(0) as u64);
    } else {
        parser.advance(term, bytes);
    }
    if let Some((row, history)) = old
        && !term.mode().contains(TermMode::ALT_SCREEN)
    {
        let distance = anchors::scroll_distance(term.grid(), row, history);
        if distance != 0 || term.grid().history_size() < history {
            annotations
                .anchors
                .scroll(distance, term.grid().history_size());
            annotations.blocks.prune(&mut annotations.anchors);
        }
    }
}

/// UI-agnostic terminal emulator engine wrapping `alacritty_terminal::Term` behind `FairMutex`.
pub struct TerminalEngine {
    term: FairMutex<Term<EventProxy>>,
    parser: Mutex<Processor>,
    sideband: Mutex<SidebandScanner>,
    sync_state: Mutex<SyncUpdateState>,
    palette: Mutex<TerminalPalette>,
    selection: Mutex<Option<SelectionRange>>,
    search: Mutex<SearchState>,
    highlighter: Mutex<Option<Arc<HighlightMatcher>>>,
    cursor_style_override: Mutex<Option<CursorStyle>>,
    events_tx: broadcast::Sender<TerminalEvent>,
    pty_write_cb: PtyWriteCallback,
    allow_osc52: Arc<AtomicBool>,
    timestamp_rows: Mutex<Option<RowTimestamps>>,
    annotations: Mutex<Annotations>,
    output_revision: AtomicU64,
    scrollback_lines: usize,
    offline: bool,
}

#[derive(Default)]
struct Annotations {
    anchors: Anchors,
    blocks: CommandBlocks,
    graphics: Graphics,
    execution_revision: u64,
}

impl Annotations {
    fn clear(&mut self) {
        self.execution_revision = self.execution_revision.wrapping_add(1);
        self.graphics.clear(&mut self.anchors);
        self.anchors.clear();
        self.blocks = CommandBlocks::default();
    }
}

impl TerminalEngine {
    /// Offline engines permanently reject external effects, even if a caller tries to enable them.
    pub fn new_offline(
        size: TerminalSize,
        scrollback_lines: usize,
        palette: TerminalPalette,
    ) -> Self {
        let mut engine = Self::new(size, scrollback_lines, palette);
        engine.offline = true;
        engine.allow_osc52.store(false, Ordering::Release);
        engine
    }
    /// Create a new `TerminalEngine` with given initial size, scrollback history, and palette.
    pub fn new(size: TerminalSize, scrollback_lines: usize, palette: TerminalPalette) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let pty_write_cb: PtyWriteCallback = Arc::new(Mutex::new(None));
        let allow_osc52 = Arc::new(AtomicBool::new(true));

        let proxy = EventProxy {
            events_tx: events_tx.clone(),
            pty_write_cb: Arc::clone(&pty_write_cb),
            allow_osc52: Arc::clone(&allow_osc52),
        };

        let dims = TermDimensions {
            cols: usize::from(size.cols.max(1)),
            rows: usize::from(size.rows.max(1)),
        };

        let config = TermConfig {
            scrolling_history: scrollback_lines,
            ..TermConfig::default()
        };

        let term = Term::new(config, &dims, proxy);

        Self {
            term: FairMutex::new(term),
            parser: Mutex::new(Processor::new()),
            sideband: Mutex::new(SidebandScanner::default()),
            sync_state: Mutex::new(SyncUpdateState::default()),
            palette: Mutex::new(palette),
            selection: Mutex::new(None),
            search: Mutex::new(SearchState::default()),
            highlighter: Mutex::new(None),
            cursor_style_override: Mutex::new(None),
            events_tx,
            pty_write_cb,
            allow_osc52,
            timestamp_rows: Mutex::new(None),
            annotations: Mutex::new(Annotations::default()),
            output_revision: AtomicU64::new(0),
            scrollback_lines,
            offline: false,
        }
    }

    /// Subscribe to structured terminal events (title, cwd, bell, clipboard, hyperlink, exit).
    pub fn subscribe_events(&self) -> broadcast::Receiver<TerminalEvent> {
        self.events_tx.subscribe()
    }

    /// Register a callback for terminal-initiated PTY responses (e.g. DSR cursor queries).
    pub fn set_pty_write_callback<F>(&self, cb: F)
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        if !self.offline {
            *self.pty_write_cb.lock() = Some(Box::new(cb));
        }
    }

    /// Configure whether OSC 52 clipboard writes are emitted.
    pub fn set_allow_osc52(&self, allow: bool) {
        self.allow_osc52
            .store(allow && !self.offline, Ordering::Relaxed);
    }

    /// Update the active terminal color palette.
    pub fn set_palette(&self, palette: TerminalPalette) {
        *self.palette.lock() = palette;
    }

    /// Install or clear a viewport keyword highlighter (Wave 4).
    pub fn set_highlighter(&self, matcher: Option<Arc<HighlightMatcher>>) {
        *self.highlighter.lock() = matcher;
    }

    /// Set a user-preferred default cursor style override (`Block` / `Beam` / `Underline`).
    pub fn set_cursor_style_override(&self, style: Option<CursorStyle>) {
        *self.cursor_style_override.lock() = style;
    }

    pub fn set_timestamp_rows(&self, enabled: bool) {
        let mut timestamps = self.timestamp_rows.lock();
        if enabled {
            timestamps.get_or_insert_with(|| RowTimestamps::new(self.scrollback_lines));
        } else {
            *timestamps = None;
        }
    }

    /// Clear scrollback history lines above the active viewport.
    pub fn clear_scrollback(&self) {
        let mut term = self.term.lock();
        term.grid_mut().clear_history();
        let mut annotations = self.annotations.lock();
        let Annotations {
            anchors, blocks, ..
        } = &mut *annotations;
        anchors.scroll(0, 0);
        blocks.prune(anchors);
        if let Some(timestamps) = self.timestamp_rows.lock().as_mut() {
            timestamps.clear();
        }
    }

    /// Feed raw bytes from a transport into the VT/ANSI parser.
    ///
    /// Returns `true` if the UI should be notified of a frame update, or `false` if
    /// DECSET 2026 synchronized update mode is currently deferring redraws.
    pub fn feed_bytes(&self, bytes: &[u8]) -> bool {
        let mut parser = self.parser.lock();
        let mut sideband = self.sideband.lock();
        let signals = sideband.scan(bytes);
        let mut notifications = Vec::new();
        let mut replies = Vec::new();
        let mut boundaries = Vec::new();
        {
            let mut term = self.term.lock();
            let mut timestamps = self.timestamp_rows.lock();
            let mut annotations = self.annotations.lock();
            let mut start = 0;
            for (end, signal) in signals {
                if !matches!(
                    signal,
                    SidebandSignal::Command(_) | SidebandSignal::Image(_) | SidebandSignal::Reset
                ) {
                    notifications.push(signal);
                    continue;
                }
                advance_annotations(
                    &mut parser,
                    &mut term,
                    timestamps.as_mut(),
                    &mut annotations,
                    &bytes[start..end],
                );
                start = end;
                match signal {
                    SidebandSignal::Reset => annotations.clear(),
                    _ if term.mode().contains(TermMode::ALT_SCREEN) => {}
                    SidebandSignal::Command(mark) => {
                        if matches!(
                            mark,
                            crate::CommandMark::Output | crate::CommandMark::Finished(_)
                        ) {
                            annotations.execution_revision =
                                annotations.execution_revision.wrapping_add(1);
                        }
                        let Annotations {
                            anchors, blocks, ..
                        } = &mut *annotations;
                        let previous = blocks.blocks(anchors).next_back();
                        blocks.mark(mark, anchors::cursor(term.grid()), anchors);
                        let current = blocks.blocks(anchors).next_back();
                        if previous != current
                            && !self.offline
                            && let Some(block) = current
                        {
                            boundaries.push(TerminalEvent::CommandBoundary {
                                generation: block.id,
                                mark,
                            });
                        }
                    }
                    SidebandSignal::Image(wire) => {
                        let Annotations {
                            anchors, graphics, ..
                        } = &mut *annotations;
                        replies.extend(graphics.receive(
                            wire,
                            anchors::cursor(term.grid()),
                            anchors,
                        ));
                    }
                    _ => unreachable!(),
                }
            }
            advance_annotations(
                &mut parser,
                &mut term,
                timestamps.as_mut(),
                &mut annotations,
                &bytes[start..],
            );
            if !bytes.is_empty() {
                self.output_revision.fetch_add(1, Ordering::Release);
            }
        }
        drop(sideband);
        for boundary in boundaries {
            let _ = self.events_tx.send(boundary);
        }
        for reply in replies {
            self.send_pty_reply(reply);
        }

        let mut should_notify = true;
        {
            let mut sync = self.sync_state.lock();
            for sig in notifications {
                match sig {
                    SidebandSignal::SyncUpdateStart => {
                        sync.active = true;
                        sync.started_at = Some(Instant::now());
                        sync.pending_flush = true;
                    }
                    SidebandSignal::SyncUpdateEnd => {
                        sync.active = false;
                        sync.started_at = None;
                        sync.pending_flush = false;
                    }
                    SidebandSignal::CwdChanged(path) => {
                        if !self.offline {
                            let _ = self.events_tx.send(TerminalEvent::CwdChanged(path));
                        }
                    }
                    SidebandSignal::Hyperlink(uri) => {
                        if !self.offline {
                            let _ = self.events_tx.send(TerminalEvent::Hyperlink(uri));
                        }
                    }
                    _ => unreachable!(),
                }
            }

            if sync.active {
                if let Some(started) = sync.started_at
                    && started.elapsed() >= SYNC_UPDATE_SAFETY_TIMEOUT
                {
                    // Safety timeout: force flush so a misbehaving app cannot freeze display.
                    sync.active = false;
                    sync.started_at = None;
                    sync.pending_flush = false;
                    should_notify = true;
                } else {
                    sync.pending_flush = true;
                    should_notify = false;
                }
            }
        }

        should_notify
    }

    fn send_pty_reply(&self, reply: String) {
        if let Some(callback) = self.pty_write_cb.lock().as_ref() {
            callback(reply);
        }
    }

    pub(crate) fn poll_inline_graphics(&self) -> bool {
        let (changed, replies) = {
            let mut annotations = self.annotations.lock();
            let Annotations {
                anchors, graphics, ..
            } = &mut *annotations;
            graphics.poll(anchors)
        };
        for reply in replies {
            self.send_pty_reply(reply);
        }
        changed
    }

    pub fn command_block_at(&self, viewport_row: usize) -> Option<CommandBlock> {
        let term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let line = viewport_row as i32 - term.grid().display_offset() as i32;
        let annotations = self.annotations.lock();
        annotations
            .blocks
            .blocks(&annotations.anchors)
            .rev()
            .find(|block| {
                block.output.is_some()
                    && block.prompt.line <= line
                    && block.end.is_none_or(|end| end.line >= line)
            })
    }

    /// Only the latest OSC 133 input mark on the visible primary screen can
    /// identify an editable Shell prompt. Wrapped or unmarked input is rejected.
    pub(crate) fn editable_shell_echo(&self) -> Option<crate::shell_input::ShellEcho> {
        let term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) || term.grid().display_offset() != 0 {
            return None;
        }
        let annotations = self.annotations.lock();
        let block = annotations
            .blocks
            .blocks(&annotations.anchors)
            .next_back()?;
        if block.output.is_some() || block.end.is_some() {
            return None;
        }
        let input = block.input?;
        let cursor = anchors::cursor(term.grid());
        if input.line != cursor.line || cursor.col < input.col {
            return None;
        }
        let text = |start, end| {
            let mut text = String::new();
            for column in start..end {
                let cell = &term.grid()[Line(input.line)][Column(column)];
                if cell.flags.intersects(
                    AlacrittyFlags::WIDE_CHAR_SPACER | AlacrittyFlags::LEADING_WIDE_CHAR_SPACER,
                ) {
                    continue;
                }
                text.push(cell.c);
                if let Some(marks) = cell.zerowidth() {
                    text.extend(marks);
                }
            }
            text
        };
        Some(crate::shell_input::ShellEcho {
            generation: block.id,
            output_revision: self.output_revision.load(Ordering::Acquire),
            execution_revision: annotations.execution_revision,
            prefix: text(input.col, cursor.col),
            suffix: text(cursor.col, term.grid().columns())
                .trim_end_matches(' ')
                .to_owned(),
        })
    }

    pub fn jump_command_block(&self, previous: bool, current: Option<u64>) -> Option<u64> {
        let mut term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let annotations = self.annotations.lock();
        let blocks = annotations.blocks.blocks(&annotations.anchors);
        let current_position = current.and_then(|id| annotations.anchors.get(id));
        let viewport_top = -(term.grid().display_offset() as i32);
        let target = if previous {
            blocks.rev().find(|block| {
                block.output.is_some()
                    && current_position.map_or_else(
                        || viewport_top == 0 || block.prompt.line < viewport_top,
                        |point| block.prompt < point,
                    )
            })
        } else {
            blocks.into_iter().find(|block| {
                block.output.is_some()
                    && current_position.map_or_else(
                        || block.prompt.line > viewport_top,
                        |point| block.prompt > point,
                    )
            })
        }?;
        let target_offset = -target.prompt.line.min(0);
        term.scroll_display(Scroll::Delta(target_offset + viewport_top));
        Some(target.id)
    }

    /// Stable within one deterministic reconstruction, including an unfinished input block.
    pub fn latest_command_block_id(&self) -> Option<u64> {
        let annotations = self.annotations.lock();
        annotations
            .blocks
            .blocks(&annotations.anchors)
            .next_back()
            .map(|block| block.id)
    }

    pub fn scroll_to_command_block(&self, id: u64) -> bool {
        let mut term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return false;
        }
        let annotations = self.annotations.lock();
        let Some(block) = annotations
            .blocks
            .blocks(&annotations.anchors)
            .find(|block| block.id == id)
        else {
            return false;
        };
        let target_offset = -block.prompt.line.min(0);
        let current_offset = term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(target_offset - current_offset));
        true
    }

    /// Return the most recent OSC 133 structured command blocks (newest last).
    pub fn recent_command_blocks(&self, limit: usize) -> Vec<CommandBlockSummary> {
        let term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) || limit == 0 {
            return Vec::new();
        }
        let annotations = self.annotations.lock();
        let grid = term.grid();
        let mut out: Vec<CommandBlockSummary> = annotations
            .blocks
            .blocks(&annotations.anchors)
            .rev()
            .take(limit.clamp(1, 50))
            .map(|block| {
                let command = match (block.input, block.output) {
                    (Some(start), Some(end)) => {
                        command_blocks::text_range(grid, start, end).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let output = match (block.output, block.end) {
                    (Some(start), Some(end)) => {
                        command_blocks::text_range(grid, start, end).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                CommandBlockSummary {
                    id: block.id,
                    command: command.trim().to_owned(),
                    output,
                    exit_code: block.exit_code,
                }
            })
            .collect();
        out.reverse();
        out
    }

    pub fn copy_command_block(&self, id: u64, output: bool) -> Option<String> {
        let term = self.term.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return None;
        }
        let annotations = self.annotations.lock();
        let block = annotations
            .blocks
            .blocks(&annotations.anchors)
            .find(|block| block.id == id)?;
        let start = if output { block.output? } else { block.input? };
        let end = if output { block.end? } else { block.output? };
        command_blocks::text_range(term.grid(), start, end)
    }

    /// Check whether a deferred DECSET 2026 frame has exceeded the 150ms safety cap.
    pub fn check_sync_timeout(&self) -> bool {
        let mut sync = self.sync_state.lock();
        if sync.active
            && let Some(started) = sync.started_at
            && started.elapsed() >= SYNC_UPDATE_SAFETY_TIMEOUT
        {
            sync.active = false;
            sync.started_at = None;
            let had_pending = sync.pending_flush;
            sync.pending_flush = false;
            return had_pending;
        }
        false
    }

    /// End a transport generation with a complete final synchronized frame.
    pub fn flush_pending_output(&self) {
        let mut sync = self.sync_state.lock();
        sync.active = false;
        sync.started_at = None;
        sync.pending_flush = false;
    }

    /// Whether DECSET 2026 synchronized update mode is currently active.
    pub fn is_sync_update_active(&self) -> bool {
        self.sync_state.lock().active
    }

    /// Resize the terminal grid. Returns `true` if dimensions actually changed.
    pub fn resize(&self, size: TerminalSize) -> bool {
        let cols = usize::from(size.cols.max(1));
        let rows = usize::from(size.rows.max(1));
        let mut term = self.term.lock();
        if term.columns() == cols && term.screen_lines() == rows {
            return false;
        }
        let mut timestamps = self.timestamp_rows.lock();
        let mut annotations = self.annotations.lock();
        if term.mode().contains(TermMode::ALT_SCREEN) {
            annotations.clear();
            term.resize(TermDimensions { cols, rows });
            if let Some(timestamps) = timestamps.as_mut() {
                timestamps.clear();
            }
        } else {
            let tracked = timestamps
                .as_ref()
                .map(|timestamps| timestamps.before_resize(&term, &mut annotations.anchors))
                .unwrap_or_default();
            let markers = (!annotations.anchors.is_empty())
                .then(|| annotations.anchors.before_resize(term.grid_mut()));
            term.resize(TermDimensions { cols, rows });
            let Annotations {
                anchors, blocks, ..
            } = &mut *annotations;
            if let Some(markers) = markers {
                anchors.after_resize(term.grid_mut(), markers);
            }
            if let Some(timestamps) = timestamps.as_mut() {
                timestamps.after_resize(&term, anchors, tracked);
            }
            blocks.prune(anchors);
        }
        true
    }

    /// Current terminal grid dimensions (`cols`, `rows`).
    pub fn size(&self) -> TerminalSize {
        let term = self.term.lock();
        TerminalSize::new(term.columns() as u16, term.screen_lines() as u16)
    }

    /// Current terminal input/reporting modes.
    pub fn modes(&self) -> TerminalModes {
        let term = self.term.lock();
        extract_modes(*term.mode())
    }

    /// Lightweight scrollbar geometry metrics `(history_size, rows, display_offset, alt_screen)`
    /// without copying viewport cells or running highlight regexes.
    pub fn scroll_metrics(&self) -> (usize, usize, usize, bool) {
        let term = self.term.lock();
        let grid = term.grid();
        (
            grid.history_size(),
            term.screen_lines(),
            grid.display_offset(),
            term.mode().contains(TermMode::ALT_SCREEN),
        )
    }

    /// Read up to `count` visible rows ending at the cursor row (cursor row first, walking upward)
    /// without cloning the viewport grid or running syntax highlighting.
    pub fn cursor_prompt_lines(&self, count: usize) -> Vec<String> {
        if count == 0 {
            return Vec::new();
        }
        let term = self.term.lock();
        let grid = term.grid();
        let cols = term.columns();
        let rows = term.screen_lines();
        if rows == 0 || cols == 0 {
            return Vec::new();
        }
        let display_offset = grid.display_offset();
        let cursor_viewport_row = (grid.cursor.point.line.0 + display_offset as i32)
            .clamp(0, rows.saturating_sub(1) as i32) as usize;
        let mut lines = Vec::with_capacity(count.min(cursor_viewport_row + 1));
        for offset in 0..count {
            let Some(row_idx) = cursor_viewport_row.checked_sub(offset) else {
                break;
            };
            let line_idx = Line(row_idx as i32 - display_offset as i32);
            let grid_row = &grid[line_idx];
            let mut line = String::with_capacity(cols);
            for col_idx in 0..cols {
                line.push(grid_row[Column(col_idx)].c);
            }
            lines.push(line);
        }
        lines
    }

    /// Scroll the viewport by `delta` lines (positive scrolls up into history, negative scrolls down).
    pub fn scroll_display(&self, delta: i32) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Delta(delta));
    }

    /// Scroll directly to the bottom (live output).
    pub fn scroll_to_bottom(&self) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
    }

    pub fn hold_scroll_if(&self, paused: &AtomicBool) {
        let mut term = self.term.lock();
        if paused.load(Ordering::Acquire)
            && !term.mode().contains(TermMode::ALT_SCREEN)
            && term.grid().display_offset() == 0
        {
            term.scroll_display(Scroll::Delta(1));
        }
    }

    /// Copy ONLY the visible viewport into a lock-free `RenderSnapshot` under a brief `FairMutex` lock.
    pub fn snapshot(&self, focused: bool) -> RenderSnapshot {
        let palette = self.palette.lock().clone();
        let selection = *self.selection.lock();
        let search_guard = self.search.lock();

        let term = self.term.lock();
        let grid = term.grid();
        let cols = term.columns();
        let rows = term.screen_lines();
        let display_offset = grid.display_offset();
        let history_size = grid.history_size();
        let modes = extract_modes(*term.mode());
        let row_timestamps = self
            .timestamp_rows
            .lock()
            .as_ref()
            .filter(|_| !modes.alt_screen)
            .map(|timestamps| {
                (0..rows)
                    .map(|row| timestamps.at(&term, Line(row as i32 - display_offset as i32)))
                    .collect()
            })
            .unwrap_or_default();

        // Compute visible search matches in viewport row coordinates via binary search
        // (`collect_matches` appends in non-decreasing line order).
        let mut visible_search_matches = Vec::new();
        let top_visible_line = -(display_offset as i32);
        let bottom_visible_line = (rows as i32) - 1 - (display_offset as i32);
        let start_idx = search_guard
            .matches
            .partition_point(|m| m.line < top_visible_line);
        for (offset, m) in search_guard.matches[start_idx..].iter().enumerate() {
            if m.line > bottom_visible_line {
                break;
            }
            let idx = start_idx + offset;
            let row = (m.line - top_visible_line) as usize;
            let is_active = search_guard.active_index == Some(idx);
            visible_search_matches.push((row, m.start_col, m.end_col, is_active));
        }
        drop(search_guard);

        let mut cells = Vec::with_capacity(rows);
        for row_idx in 0..rows {
            let line_idx = Line(row_idx as i32 - display_offset as i32);
            let grid_row = &grid[line_idx];
            let mut row_cells = Vec::with_capacity(cols);
            for col_idx in 0..cols {
                let cell = &grid_row[Column(col_idx)];
                let aflags = cell.flags;
                let mut fg =
                    resolve_color(cell.fg, &palette, aflags.contains(AlacrittyFlags::BOLD));
                let mut bg = resolve_color(cell.bg, &palette, false);
                if aflags.contains(AlacrittyFlags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if aflags.contains(AlacrittyFlags::DIM) {
                    fg = dim_color(fg);
                }

                let flags = CellFlags {
                    bold: aflags.contains(AlacrittyFlags::BOLD),
                    italic: aflags.contains(AlacrittyFlags::ITALIC),
                    underline: aflags.intersects(
                        AlacrittyFlags::UNDERLINE
                            | AlacrittyFlags::DOUBLE_UNDERLINE
                            | AlacrittyFlags::UNDERCURL
                            | AlacrittyFlags::DOTTED_UNDERLINE
                            | AlacrittyFlags::DASHED_UNDERLINE,
                    ),
                    strikethrough: aflags.contains(AlacrittyFlags::STRIKEOUT),
                    dim: aflags.contains(AlacrittyFlags::DIM),
                    inverse: aflags.contains(AlacrittyFlags::INVERSE),
                    wide_char: aflags.contains(AlacrittyFlags::WIDE_CHAR),
                    wide_char_spacer: aflags.contains(AlacrittyFlags::WIDE_CHAR_SPACER),
                    wrapped: aflags.contains(AlacrittyFlags::WRAPLINE),
                };

                let zerowidth = cell.zerowidth().map(|zw| zw.to_vec()).unwrap_or_default();
                let hyperlink = cell.hyperlink().map(|h| h.uri().to_string());

                row_cells.push(RenderCell {
                    c: cell.c,
                    zerowidth,
                    fg,
                    bg,
                    flags,
                    hyperlink,
                });
            }
            cells.push(row_cells);
        }

        // Cursor state
        let cursor_point = grid.cursor.point;
        let cursor_viewport_row = cursor_point.line.0 + display_offset as i32;
        let show_cursor_mode = term.mode().contains(TermMode::SHOW_CURSOR);
        let cursor_visible =
            show_cursor_mode && cursor_viewport_row >= 0 && (cursor_viewport_row as usize) < rows;

        let raw_shape = term.cursor_style().shape;
        let style_override = *self.cursor_style_override.lock();
        let style = if !cursor_visible {
            CursorStyle::Hidden
        } else if !focused {
            CursorStyle::HollowBlock
        } else {
            match raw_shape {
                AlacrittyCursorShape::Block => style_override.unwrap_or(CursorStyle::Block),
                AlacrittyCursorShape::Underline => CursorStyle::Underline,
                AlacrittyCursorShape::Beam => CursorStyle::Beam,
                AlacrittyCursorShape::HollowBlock => CursorStyle::HollowBlock,
                AlacrittyCursorShape::Hidden => CursorStyle::Hidden,
            }
        };

        let cursor = CursorState {
            row: cursor_viewport_row.clamp(0, rows.saturating_sub(1) as i32) as usize,
            col: cursor_point.column.0.min(cols.saturating_sub(1)),
            style,
            visible: cursor_visible,
        };

        let (command_blocks, inline_images, cached_image_ids) = {
            let mut annotations = self.annotations.lock();
            let Annotations {
                anchors,
                blocks,
                graphics,
                ..
            } = &mut *annotations;
            let top = -(display_offset as i32);
            let bottom = top + rows as i32;
            let (images, ids) = graphics.placements(anchors, top..bottom);
            if modes.alt_screen {
                (Vec::new(), Vec::new(), ids)
            } else {
                let visible = blocks
                    .blocks(anchors)
                    .filter(|block| {
                        block.prompt.line < bottom && block.end.is_none_or(|end| end.line >= top)
                    })
                    .collect();
                (visible, images, ids)
            }
        };

        // Release FairMutex before running regex highlighting on copied viewport cells
        // so background PTY/SSH reader threads are not blocked by frame highlighting.
        let output_revision = self.output_revision.load(Ordering::Acquire);
        drop(term);

        let matcher = self.highlighter.lock().clone();
        if let Some(matcher) = matcher {
            matcher.apply_to_rows(&mut cells);
        }

        RenderSnapshot {
            output_revision,
            cols,
            rows,
            display_offset,
            history_size,
            default_bg: palette.background,
            default_fg: palette.foreground,
            cursor_color: palette.cursor,
            selection_bg: palette.selection_bg,
            search_match_bg: palette.search_match_bg,
            search_active_bg: palette.search_active_bg,
            cursor,
            cells,
            row_timestamps,
            command_blocks,
            inline_images,
            cached_image_ids,
            selection,
            visible_search_matches,
            modes,
        }
    }

    // -----------------------------------------------------------------------
    // Selection API (Character / Word / Line / Block + soft-wrap-aware copy)
    // -----------------------------------------------------------------------

    /// Start a selection at a visible viewport coordinate `(row, col)`.
    pub fn start_selection(&self, viewport_row: usize, viewport_col: usize, kind: SelectionKind) {
        let term = self.term.lock();
        let display_offset = term.grid().display_offset();
        let cols = term.columns();
        let col = viewport_col.min(cols.saturating_sub(1));
        let abs_line = viewport_row as i32 - display_offset as i32;

        let range = match kind {
            SelectionKind::Word => {
                let (w_start, w_end) = find_word_bounds(&term, Line(abs_line), col);
                SelectionRange {
                    start: GridPoint {
                        line: abs_line,
                        col: w_start,
                    },
                    end: GridPoint {
                        line: abs_line,
                        col: w_end,
                    },
                    kind,
                }
            }
            SelectionKind::Line => SelectionRange {
                start: GridPoint {
                    line: abs_line,
                    col: 0,
                },
                end: GridPoint {
                    line: abs_line,
                    col: cols.saturating_sub(1),
                },
                kind,
            },
            SelectionKind::Character | SelectionKind::Block => SelectionRange {
                start: GridPoint {
                    line: abs_line,
                    col,
                },
                end: GridPoint {
                    line: abs_line,
                    col,
                },
                kind,
            },
        };

        *self.selection.lock() = Some(range);
    }

    /// Update the active selection endpoint to a visible viewport coordinate.
    pub fn update_selection(&self, viewport_row: usize, viewport_col: usize) {
        let term = self.term.lock();
        let display_offset = term.grid().display_offset();
        let cols = term.columns();
        let col = viewport_col.min(cols.saturating_sub(1));
        let abs_line = viewport_row as i32 - display_offset as i32;

        if let Some(sel) = self.selection.lock().as_mut() {
            match sel.kind {
                SelectionKind::Line => {
                    sel.end = GridPoint {
                        line: abs_line,
                        col: cols.saturating_sub(1),
                    };
                }
                _ => {
                    sel.end = GridPoint {
                        line: abs_line,
                        col,
                    };
                }
            }
        }
    }

    /// Directly set a selection in absolute grid coordinates (useful for programmatic/test selection).
    pub fn set_selection(&self, range: Option<SelectionRange>) {
        *self.selection.lock() = range;
    }

    /// Clear any active selection.
    pub fn clear_selection(&self) {
        *self.selection.lock() = None;
    }

    /// Return plain text of the currently visible viewport rows without changing scroll position.
    pub fn visible_screen_text(&self) -> String {
        let terminal = self.term.lock();
        let grid = terminal.grid();
        let columns = terminal.columns();
        let rows = terminal.screen_lines() as i32;
        let display_offset = grid.display_offset() as i32;
        let top = -display_offset;
        let bottom = top + rows - 1;
        let mut text = String::new();
        for row_idx in top..=bottom {
            let row = &grid[Line(row_idx)];
            let begin = text.len();
            for column in 0..columns {
                let cell = &row[Column(column)];
                if !cell.flags.contains(AlacrittyFlags::WIDE_CHAR_SPACER) {
                    text.push(cell.c);
                    if let Some(marks) = cell.zerowidth() {
                        text.extend(marks);
                    }
                }
            }
            if columns != 0
                && !row[Column(columns - 1)]
                    .flags
                    .contains(AlacrittyFlags::WRAPLINE)
            {
                let end = begin + text[begin..].trim_end_matches(' ').len();
                text.truncate(end);
                text.push('\n');
            }
        }
        text.trim_end_matches('\n').to_owned()
    }

    /// Copy the tail of the terminal without altering selection or scroll position.
    pub fn recent_text(&self, max_lines: usize) -> String {
        const MAX_BYTES: usize = 192 * 1024;
        let terminal = self.term.lock();
        let grid = terminal.grid();
        let columns = terminal.columns();
        let end = grid.cursor.point.line.0;
        let start = (end + 1 - max_lines.clamp(1, 1200) as i32).max(-(grid.history_size() as i32));
        let mut text = String::new();
        for row in start..=end {
            let row = &grid[Line(row)];
            let begin = text.len();
            for column in 0..columns {
                let cell = &row[Column(column)];
                if !cell.flags.contains(AlacrittyFlags::WIDE_CHAR_SPACER) {
                    text.push(cell.c);
                    if let Some(marks) = cell.zerowidth() {
                        text.extend(marks);
                    }
                }
            }
            if columns != 0
                && !row[Column(columns - 1)]
                    .flags
                    .contains(AlacrittyFlags::WRAPLINE)
            {
                let end = begin + text[begin..].trim_end_matches(' ').len();
                text.truncate(end);
                text.push('\n');
            }
            if text.len() > 2 * MAX_BYTES {
                let first = text.ceil_char_boundary(text.len() - MAX_BYTES);
                text.drain(..first);
            }
        }
        if text.len() > MAX_BYTES {
            let first = text.ceil_char_boundary(text.len() - MAX_BYTES);
            text.drain(..first);
        }
        text.trim_end_matches('\n').to_owned()
    }

    /// Extract selected text, seamlessly joining soft-wrapped rows (`WRAPLINE`) while preserving hard breaks.
    pub fn selected_text(&self) -> Option<String> {
        let sel = (*self.selection.lock())?;
        let term = self.term.lock();
        let grid = term.grid();
        let cols = term.columns();
        let min_line = -(grid.history_size() as i32);
        let max_line = (term.screen_lines() as i32) - 1;

        let (start, end) = sel.normalized();
        let from_line = start.line.clamp(min_line, max_line);
        let to_line = end.line.clamp(min_line, max_line);

        let mut out = String::new();
        for line_i in from_line..=to_line {
            let row = &grid[Line(line_i)];
            let (col_start, col_end) = match sel.kind {
                SelectionKind::Block => {
                    let lo = sel.start.col.min(sel.end.col).min(cols.saturating_sub(1));
                    let hi = sel.start.col.max(sel.end.col).min(cols.saturating_sub(1));
                    (lo, hi)
                }
                SelectionKind::Line => (0, cols.saturating_sub(1)),
                SelectionKind::Character | SelectionKind::Word => {
                    let lo = if line_i == from_line {
                        start.col.min(cols.saturating_sub(1))
                    } else {
                        0
                    };
                    let hi = if line_i == to_line {
                        end.col.min(cols.saturating_sub(1))
                    } else {
                        cols.saturating_sub(1)
                    };
                    (lo, hi)
                }
            };

            let mut line_str = String::new();
            for col in col_start..=col_end {
                let cell = &row[Column(col)];
                if cell.flags.contains(AlacrittyFlags::WIDE_CHAR_SPACER) {
                    continue;
                }
                line_str.push(cell.c);
                if let Some(zw) = cell.zerowidth() {
                    for &ch in zw {
                        line_str.push(ch);
                    }
                }
            }

            let row_wrapped = row[Column(cols.saturating_sub(1))]
                .flags
                .contains(AlacrittyFlags::WRAPLINE);

            if matches!(sel.kind, SelectionKind::Block) || !row_wrapped || line_i == to_line {
                let trimmed = line_str.trim_end_matches(' ');
                out.push_str(trimmed);
            } else {
                // Soft-wrapped row: keep exact characters up to wrap boundary without inserting newline.
                out.push_str(&line_str);
            }

            if line_i < to_line && (matches!(sel.kind, SelectionKind::Block) || !row_wrapped) {
                out.push('\n');
            }
        }

        Some(out)
    }

    // -----------------------------------------------------------------------
    // Scrollback Search API (case-insensitive & regex)
    // -----------------------------------------------------------------------

    /// Execute a search across the entire scrollback history and visible screen.
    ///
    /// Returns `(total_matches, active_index)`.
    pub fn search(
        &self,
        query: &str,
        case_sensitive: bool,
        use_regex: bool,
    ) -> (usize, Option<usize>) {
        if query.is_empty() {
            let mut s = self.search.lock();
            s.query.clear();
            s.matches.clear();
            s.active_index = None;
            return (0, None);
        }

        let pattern = if use_regex {
            query.to_string()
        } else {
            regex::escape(query)
        };

        let Ok(re) = RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .size_limit(2 * 1024 * 1024)
            .dfa_size_limit(2 * 1024 * 1024)
            .build()
        else {
            let mut s = self.search.lock();
            s.matches.clear();
            s.active_index = None;
            return (0, None);
        };

        let matches = self.collect_matches(&re);
        let active = (!matches.is_empty()).then_some(0);
        let total = matches.len();

        {
            let mut s = self.search.lock();
            s.query = query.to_string();
            s.case_sensitive = case_sensitive;
            s.use_regex = use_regex;
            s.matches = matches;
            s.active_index = active;
        }

        if active.is_some() {
            self.scroll_to_active_match();
        }

        (total, active)
    }

    /// Move to the next search match and scroll the viewport to bring it into view.
    ///
    /// Returns `(active_match, active_index, total_matches, new_display_offset)`.
    pub fn next_match(&self) -> Option<(SearchMatch, usize, usize, usize)> {
        let (m, idx, total) = {
            let mut s = self.search.lock();
            if s.matches.is_empty() {
                return None;
            }
            let next = match s.active_index {
                Some(i) => (i + 1) % s.matches.len(),
                None => 0,
            };
            s.active_index = Some(next);
            (s.matches[next], next, s.matches.len())
        };
        let offset = self.scroll_line_into_view(m.line);
        Some((m, idx, total, offset))
    }

    /// Move to the previous search match and scroll the viewport to bring it into view.
    pub fn prev_match(&self) -> Option<(SearchMatch, usize, usize, usize)> {
        let (m, idx, total) = {
            let mut s = self.search.lock();
            if s.matches.is_empty() {
                return None;
            }
            let prev = match s.active_index {
                Some(0) | None => s.matches.len() - 1,
                Some(i) => i - 1,
            };
            s.active_index = Some(prev);
            (s.matches[prev], prev, s.matches.len())
        };
        let offset = self.scroll_line_into_view(m.line);
        Some((m, idx, total, offset))
    }

    /// Clear active search query and highlights.
    pub fn clear_search(&self) {
        let mut s = self.search.lock();
        s.query.clear();
        s.matches.clear();
        s.active_index = None;
    }

    /// Inspect current search results `(total, active_index, matches)`.
    pub fn search_results(&self) -> (usize, Option<usize>, Vec<SearchMatch>) {
        let s = self.search.lock();
        (s.matches.len(), s.active_index, s.matches.clone())
    }

    fn collect_matches(&self, re: &Regex) -> Vec<SearchMatch> {
        let term = self.term.lock();
        let grid = term.grid();
        let cols = term.columns();
        let min_line = -(grid.history_size() as i32);
        let max_line = (term.screen_lines() as i32) - 1;

        let mut matches = Vec::new();
        for line_i in min_line..=max_line {
            let row = &grid[Line(line_i)];
            let mut text = String::with_capacity(cols);
            let mut byte_to_col = Vec::with_capacity(cols);

            for col in 0..cols {
                let cell = &row[Column(col)];
                if cell.flags.contains(AlacrittyFlags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let start_byte = text.len();
                text.push(cell.c);
                for _ in start_byte..text.len() {
                    byte_to_col.push(col);
                }
            }

            for m in re.find_iter(&text) {
                if m.start() < byte_to_col.len() && m.end() > m.start() {
                    let start_col = byte_to_col[m.start()];
                    let mut end_col = byte_to_col[(m.end() - 1).min(byte_to_col.len() - 1)];
                    if row[Column(end_col)]
                        .flags
                        .contains(AlacrittyFlags::WIDE_CHAR)
                        && end_col + 1 < cols
                        && row[Column(end_col + 1)]
                            .flags
                            .contains(AlacrittyFlags::WIDE_CHAR_SPACER)
                    {
                        end_col += 1;
                    }
                    matches.push(SearchMatch {
                        line: line_i,
                        start_col,
                        end_col,
                    });
                    if matches.len() >= MAX_SEARCH_MATCHES {
                        return matches;
                    }
                }
            }
        }
        matches
    }

    fn scroll_to_active_match(&self) -> Option<usize> {
        let line = {
            let s = self.search.lock();
            let idx = s.active_index?;
            s.matches.get(idx)?.line
        };
        Some(self.scroll_line_into_view(line))
    }

    /// Scroll viewport so that absolute `target_line` is visible, returning the new `display_offset`.
    fn scroll_line_into_view(&self, target_line: i32) -> usize {
        let mut term = self.term.lock();
        let rows = term.screen_lines() as i32;
        let current_offset = term.grid().display_offset() as i32;
        let top_visible = -current_offset;
        let bottom_visible = rows - 1 - current_offset;

        if target_line < top_visible || target_line > bottom_visible {
            // Center target_line in viewport where possible.
            let desired_offset = (rows / 2 - target_line).max(0);
            let max_offset = term.grid().history_size() as i32;
            let clamped = desired_offset.clamp(0, max_offset);
            let delta = clamped - current_offset;
            if delta != 0 {
                term.scroll_display(Scroll::Delta(delta));
            }
        }
        term.grid().display_offset()
    }
}

fn extract_modes(mode: TermMode) -> TerminalModes {
    TerminalModes {
        app_cursor: mode.contains(TermMode::APP_CURSOR),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        mouse_report_click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
        mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
        mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
        sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
        alt_screen: mode.contains(TermMode::ALT_SCREEN),
    }
}

fn find_word_bounds(term: &Term<EventProxy>, line: Line, col: usize) -> (usize, usize) {
    let grid = term.grid();
    let cols = term.columns();
    if cols == 0 {
        return (0, 0);
    }
    let row = &grid[line];
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':');

    let c0 = row[Column(col)].c;
    if !is_word(c0) {
        return (col, col);
    }

    let mut start = col;
    while start > 0 && is_word(row[Column(start - 1)].c) {
        start -= 1;
    }

    let mut end = col;
    while end + 1 < cols && is_word(row[Column(end + 1)].c) {
        end += 1;
    }
    (start, end)
}

fn resolve_color(color: AnsiColor, palette: &TerminalPalette, bold: bool) -> RgbColor {
    match color {
        AnsiColor::Spec(Rgb { r, g, b }) => RgbColor::new(r, g, b),
        AnsiColor::Indexed(idx) => indexed_to_rgb(idx, palette),
        AnsiColor::Named(named) => match named {
            NamedColor::Black => palette.ansi[if bold { 8 } else { 0 }],
            NamedColor::Red => palette.ansi[if bold { 9 } else { 1 }],
            NamedColor::Green => palette.ansi[if bold { 10 } else { 2 }],
            NamedColor::Yellow => palette.ansi[if bold { 11 } else { 3 }],
            NamedColor::Blue => palette.ansi[if bold { 12 } else { 4 }],
            NamedColor::Magenta => palette.ansi[if bold { 13 } else { 5 }],
            NamedColor::Cyan => palette.ansi[if bold { 14 } else { 6 }],
            NamedColor::White => palette.ansi[if bold { 15 } else { 7 }],
            NamedColor::BrightBlack => palette.ansi[8],
            NamedColor::BrightRed => palette.ansi[9],
            NamedColor::BrightGreen => palette.ansi[10],
            NamedColor::BrightYellow => palette.ansi[11],
            NamedColor::BrightBlue => palette.ansi[12],
            NamedColor::BrightMagenta => palette.ansi[13],
            NamedColor::BrightCyan => palette.ansi[14],
            NamedColor::BrightWhite => palette.ansi[15],
            NamedColor::Foreground | NamedColor::BrightForeground => palette.foreground,
            NamedColor::DimForeground => dim_color(palette.foreground),
            NamedColor::Background => palette.background,
            NamedColor::Cursor => palette.cursor,
            NamedColor::DimBlack => dim_color(palette.ansi[0]),
            NamedColor::DimRed => dim_color(palette.ansi[1]),
            NamedColor::DimGreen => dim_color(palette.ansi[2]),
            NamedColor::DimYellow => dim_color(palette.ansi[3]),
            NamedColor::DimBlue => dim_color(palette.ansi[4]),
            NamedColor::DimMagenta => dim_color(palette.ansi[5]),
            NamedColor::DimCyan => dim_color(palette.ansi[6]),
            NamedColor::DimWhite => dim_color(palette.ansi[7]),
        },
    }
}

fn indexed_to_rgb(idx: u8, palette: &TerminalPalette) -> RgbColor {
    match idx {
        0..=15 => palette.ansi[idx as usize],
        16..=231 => {
            let n = idx - 16;
            let r = n / 36;
            let g = (n % 36) / 6;
            let b = n % 6;
            let to_u8 = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            RgbColor::new(to_u8(r), to_u8(g), to_u8(b))
        }
        232..=255 => {
            let gray = 8 + (idx - 232) * 10;
            RgbColor::new(gray, gray, gray)
        }
    }
}

fn dim_color(c: RgbColor) -> RgbColor {
    RgbColor::new(
        ((c.r as u16 * 2) / 3) as u8,
        ((c.g as u16 * 2) / 3) as u8,
        ((c.b as u16 * 2) / 3) as u8,
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use pipit_core::{OptionAsMeta, TerminalPalette, TerminalSize};

    use super::*;
    use crate::input::{
        KeyCode, Modifiers, MouseAction, MouseButton, encode_key, encode_mouse, encode_paste,
    };

    fn make_engine(cols: u16, rows: u16) -> TerminalEngine {
        TerminalEngine::new(
            TerminalSize::new(cols, rows),
            10_000,
            TerminalPalette::default(),
        )
    }

    #[test]
    fn semantic_markers_track_scrollback_and_reflow_without_copying_prompts() {
        let engine = make_engine(32, 3);
        engine.set_timestamp_rows(true);
        engine.feed_bytes(b"\x1b]133;A");
        engine.feed_bytes(b"\x07server$ \x1b]133;B\x1b\\printf example\r\n");
        engine.feed_bytes(
            b"\x1b]133;C\x07very long output with several words\r\nsecond line\r\n\x1b]133;D;0\x07",
        );
        engine.feed_bytes(
            b"\x1b]133;A\x07server$ \x1b]133;B\x07false\r\n\x1b]133;C\x07\x1b]133;D;1\x07",
        );
        let last = engine.jump_command_block(true, None).unwrap();
        let first = engine.jump_command_block(true, Some(last)).unwrap();
        assert_eq!(
            engine.copy_command_block(first, false).as_deref(),
            Some("printf example")
        );
        assert_eq!(
            engine.copy_command_block(first, true).as_deref(),
            Some("very long output with several words\nsecond line")
        );
        engine.resize(TerminalSize::new(13, 5));
        assert_eq!(
            engine.copy_command_block(first, false).as_deref(),
            Some("printf example")
        );
        assert_eq!(
            engine.copy_command_block(first, true).as_deref(),
            Some("very long output with several words\nsecond line")
        );
        assert_eq!(engine.jump_command_block(false, Some(first)), Some(last));
        assert_eq!(
            engine
                .snapshot(true)
                .command_blocks
                .iter()
                .find(|block| block.id == last)
                .unwrap()
                .exit_code,
            Some(1)
        );
    }

    #[test]
    fn kitty_iterm_and_sixel_wire_images_decode_in_the_background() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let engine = make_engine(20, 3);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let encoded = STANDARD.encode(png.into_inner());
        let iterm = format!("\x1b]1337;File=inline=1;width=2;height=2:{encoded}\x07");
        let graphics = [
            b"\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1,i=7,m=1;AQ\x1b\\\x1b_Gm=0;ID/w==\x1b\\".as_slice(),
            iterm.as_bytes(),
            b"\x1bP0;1q#1;2;100;0;0!2@\x1b\\",
        ];
        for (index, data) in graphics.iter().enumerate() {
            for chunk in data.chunks(7) {
                engine.feed_bytes(chunk);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while engine.snapshot(true).inline_images.len() <= index {
                assert!(Instant::now() < deadline, "image was not decoded");
                std::thread::sleep(Duration::from_millis(1));
                engine.poll_inline_graphics();
            }
        }
        let snapshot = engine.snapshot(true);
        assert_eq!(&snapshot.inline_images[0].image.bgra, &[3, 2, 1, 255]);
        assert_eq!(
            &snapshot.inline_images[1].image.bgra[..4],
            &[30, 20, 10, 255]
        );
        assert_eq!(
            &snapshot.inline_images[2].image.bgra[..4],
            &[0, 0, 255, 255]
        );
        assert_eq!(snapshot.inline_images[1].rows, Some(2));
        engine.feed_bytes(b"\x1b[3J");
        assert!(engine.snapshot(true).inline_images.is_empty());
    }

    #[test]
    fn ansi_truecolor_and_style_flags() {
        let engine = make_engine(80, 24);
        // Bold + Italic + RGB fg(12, 34, 56) + RGB bg(200, 100, 50)
        engine.feed_bytes(b"\x1b[1;3;38;2;12;34;56;48;2;200;100;50mHi");
        let snap = engine.snapshot(true);

        assert_eq!(snap.cells[0][0].c, 'H');
        assert_eq!(snap.cells[0][1].c, 'i');
        assert_eq!(snap.cells[0][0].fg, RgbColor::new(12, 34, 56));
        assert_eq!(snap.cells[0][0].bg, RgbColor::new(200, 100, 50));
        assert!(snap.cells[0][0].flags.bold);
        assert!(snap.cells[0][0].flags.italic);
    }

    #[test]
    fn alternate_screen_preserves_primary_buffer() {
        let engine = make_engine(80, 24);
        engine.feed_bytes(b"PRIMARY_CONTENT");
        // Enter alternate screen (?1049h), clear, write TUI content
        engine.feed_bytes(b"\x1b[?1049h\x1b[2J\x1b[HALT_TUI");
        let alt_snap = engine.snapshot(true);
        assert!(alt_snap.modes.alt_screen);
        assert_eq!(alt_snap.cells[0][0].c, 'A');

        // Leave alternate screen (?1049l)
        engine.feed_bytes(b"\x1b[?1049l");
        let restored = engine.snapshot(true);
        assert!(!restored.modes.alt_screen);
        let row0: String = restored.cells[0].iter().take(15).map(|c| c.c).collect();
        assert_eq!(row0, "PRIMARY_CONTENT");
    }

    #[test]
    fn decset_2026_synchronized_update_batching() {
        let engine = make_engine(80, 24);
        let notify1 = engine.feed_bytes(b"\x1b[?2026hFrame part 1");
        assert!(!notify1, "should defer frame flush during DECSET 2026");
        assert!(engine.is_sync_update_active());

        let notify2 = engine.feed_bytes(b" + Frame part 2\x1b[?2026l");
        assert!(notify2, "should flush frame when ?2026l arrives");
        assert!(!engine.is_sync_update_active());
    }

    #[test]
    fn osc_2_title_and_osc_7_cwd_emit_structured_events() {
        let engine = make_engine(80, 24);
        let mut rx = engine.subscribe_events();

        engine.feed_bytes(b"\x1b]2;prod-api-01\x07\x1b]7;file://macbook/var/log%20dir\x07");

        let mut saw_title = None;
        let mut saw_cwd = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TerminalEvent::TitleChanged(t) => saw_title = Some(t),
                TerminalEvent::CwdChanged(p) => saw_cwd = Some(p),
                _ => {}
            }
        }
        assert_eq!(saw_title.as_deref(), Some("prod-api-01"));
        assert_eq!(saw_cwd.as_deref(), Some("/var/log dir"));
    }

    #[test]
    fn bracketed_paste_and_application_cursor_encoding() {
        let engine = make_engine(80, 24);
        // Enable bracketed paste (?2004h) and application cursor mode (?1h)
        engine.feed_bytes(b"\x1b[?2004h\x1b[?1h");
        let modes = engine.modes();
        assert!(modes.bracketed_paste);
        assert!(modes.app_cursor);

        let pasted = encode_paste("line1\nline2", modes);
        assert_eq!(pasted, b"\x1b[200~line1\nline2\x1b[201~");

        let up = encode_key(
            &KeyCode::Up,
            Modifiers::default(),
            modes,
            OptionAsMeta::None,
        )
        .unwrap();
        assert_eq!(up, b"\x1bOA");

        // Disable DECCKM -> normal cursor CSI sequence
        engine.feed_bytes(b"\x1b[?1l");
        let up_normal = encode_key(
            &KeyCode::Up,
            Modifiers::default(),
            engine.modes(),
            OptionAsMeta::None,
        )
        .unwrap();
        assert_eq!(up_normal, b"\x1b[A");

        // SGR 1006 mouse encoding
        engine.feed_bytes(b"\x1b[?1000h\x1b[?1006h");
        let click = encode_mouse(
            MouseButton::Left,
            MouseAction::Press,
            4,
            2,
            Modifiers::default(),
            engine.modes(),
        )
        .unwrap();
        assert_eq!(click, b"\x1b[<0;5;3M");
    }

    #[test]
    fn soft_wrapped_selection_joins_without_spurious_newline() {
        let engine = make_engine(10, 5);
        // 15 characters wraps across row 0 (10 chars) and row 1 (5 chars), then hard newline + "NEXT"
        engine.feed_bytes(b"ABCDEFGHIJKLMNO\r\nNEXT");

        engine.set_selection(Some(SelectionRange {
            start: GridPoint { line: 0, col: 0 },
            end: GridPoint { line: 2, col: 3 },
            kind: SelectionKind::Character,
        }));

        let text = engine.selected_text().expect("selection text");
        assert_eq!(text, "ABCDEFGHIJKLMNO\nNEXT");
    }

    #[test]
    fn scrollback_search_finds_and_navigates_matches() {
        let engine = make_engine(40, 10);
        for i in 0..200 {
            if i == 10 || i == 90 || i == 180 {
                engine.feed_bytes(format!("line {i}: ERROR happened\r\n").as_bytes());
            } else {
                engine.feed_bytes(format!("line {i}: ok\r\n").as_bytes());
            }
        }

        let (total, active) = engine.search("error", false, false);
        assert_eq!(total, 3);
        assert_eq!(active, Some(0));

        let (m1, idx1, tot1, offset1) = engine.next_match().expect("second match");
        assert_eq!(idx1, 1);
        assert_eq!(tot1, 3);
        assert!(
            offset1 > 0,
            "expected viewport to scroll into history for line {}",
            m1.line
        );

        let (_m2, idx2, _, _) = engine.next_match().expect("third match");
        assert_eq!(idx2, 2);

        let (_m1_again, idx_prev, _, _) = engine.prev_match().expect("prev back to 1");
        assert_eq!(idx_prev, 1);
    }

    #[test]
    fn high_throughput_feed_benchmark() {
        let engine = make_engine(120, 40);
        let chunk =
            b"\x1b[32mINFO\x1b[0m 2026-12-05 pipit-term high-throughput test line 0123456789\r\n"
                .repeat(100);

        let start = Instant::now();
        for _ in 0..100 {
            engine.feed_bytes(&chunk);
        }
        let elapsed = start.elapsed();
        let snap = engine.snapshot(true);
        assert_eq!(snap.cols, 120);
        assert_eq!(snap.rows, 40);
        // 10,000 lines should parse well under 2 seconds even in debug builds.
        assert!(
            elapsed < Duration::from_secs(5),
            "10k lines took too long: {elapsed:?}"
        );
    }

    #[test]
    fn cursor_style_override_applies_to_focused_snapshot() {
        let engine = make_engine(80, 24);
        assert_eq!(engine.snapshot(true).cursor.style, CursorStyle::Block);

        engine.set_cursor_style_override(Some(CursorStyle::Beam));
        assert_eq!(engine.snapshot(true).cursor.style, CursorStyle::Beam);
        // Unfocused terminal always renders hollow block
        assert_eq!(
            engine.snapshot(false).cursor.style,
            CursorStyle::HollowBlock
        );

        engine.set_cursor_style_override(Some(CursorStyle::Underline));
        assert_eq!(engine.snapshot(true).cursor.style, CursorStyle::Underline);
    }

    #[test]
    fn seq_100k_lines_preserves_final_lines_and_prompt() {
        let engine = make_engine(80, 24);
        let mut buf = String::with_capacity(64 * 1024);
        for i in 1..=100_000 {
            use std::fmt::Write as _;
            let _ = write!(buf, "{i}\r\n");
            if buf.len() >= 16 * 1024 {
                engine.feed_bytes(buf.as_bytes());
                buf.clear();
            }
        }
        buf.push_str("% ");
        engine.feed_bytes(buf.as_bytes());

        let snap = engine.snapshot(true);
        assert_eq!(snap.display_offset, 0);
        let row_str = |r: usize| -> String {
            snap.cells[r]
                .iter()
                .map(|c| c.c)
                .collect::<String>()
                .trim_end()
                .to_string()
        };
        assert_eq!(row_str(22), "100000");
        assert_eq!(row_str(23), "%");
    }

    #[test]
    fn line_timestamps_follow_rows_into_scrollback_without_changing_copied_text() {
        let engine = make_engine(80, 3);
        engine.set_timestamp_rows(true);
        engine.feed_bytes("first\r\n第二行\r\nthird\r\nfourth\r\n".as_bytes());
        engine.scroll_display(2);
        let snap = engine.snapshot(true);
        assert_eq!(snap.cells[0][0].c, 'f');
        assert_eq!(snap.cells[1][0].c, '第');
        assert!(snap.row_timestamps.iter().all(Option::is_some));
        engine.start_selection(1, 0, SelectionKind::Line);
        assert_eq!(engine.selected_text().unwrap().trim_end(), "第二行");
        engine.set_timestamp_rows(false);
        assert!(engine.snapshot(true).row_timestamps.is_empty());
    }

    #[test]
    fn line_timestamps_survive_tab_layout_resize() {
        let engine = make_engine(80, 6);
        engine.set_timestamp_rows(true);
        engine.feed_bytes("first\r\n第二行\r\nthird\r\nserver$ ".as_bytes());
        let original = engine.snapshot(true);
        let expected = original.row_timestamps[..4].to_vec();
        assert!(expected.iter().all(Option::is_some));

        for size in [
            TerminalSize::new(40, 4),
            TerminalSize::new(120, 8),
            TerminalSize::new(80, 6),
        ] {
            assert!(engine.resize(size));
            let snapshot = engine.snapshot(true);
            assert_eq!(snapshot.row_timestamps[..4], expected);
        }

        engine.feed_bytes(b"echo next\r\nnext\r\nserver$ ");
        let snapshot = engine.snapshot(true);
        assert_eq!(snapshot.row_timestamps[..3], expected[..3]);
        assert!(snapshot.row_timestamps.iter().all(Option::is_some));
    }

    #[test]
    fn line_timestamps_follow_reflowed_content_into_scrollback() {
        let engine = make_engine(40, 4);
        engine.set_timestamp_rows(true);
        engine.feed_bytes(b"abcdefghijklmnopqrstuvwx\r\nsecond\r\nthird\r\nserver$ ");
        let original = engine.snapshot(true).row_timestamps;

        engine.resize(TerminalSize::new(12, 4));
        engine.scroll_display(1);
        let snapshot = engine.snapshot(true);
        assert_eq!(snapshot.cells[0][0].c, 'a');
        assert_eq!(snapshot.cells[1][0].c, 'm');
        assert_eq!(
            snapshot.row_timestamps,
            vec![original[0], original[0], original[1], original[2]]
        );

        engine.resize(TerminalSize::new(40, 4));
        engine.scroll_to_bottom();
        assert_eq!(engine.snapshot(true).row_timestamps, original);
    }
}

/// Serializable summary of an OSC 133 structured command block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBlockSummary {
    pub id: u64,
    pub command: String,
    pub output: String,
    pub exit_code: Option<i32>,
}
