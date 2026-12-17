use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;

use crate::GridPoint;
use crate::anchors::{AnchorId, Anchors};

/// Each Alacritty grid row keeps its backing allocation as it moves into scrollback.
/// A content hash guards against a cleared or recycled row inheriting an old label.
pub(crate) struct RowTimestamps {
    capacity: usize,
    stamps: HashMap<usize, (u64, u64)>,
    order: VecDeque<usize>,
}

pub(crate) struct RowTimestampAnchor {
    start: AnchorId,
    end: AnchorId,
    timestamp: u64,
}

impl RowTimestamps {
    pub fn new(scrollback: usize) -> Self {
        Self {
            capacity: scrollback.saturating_add(1024).min(250_000),
            stamps: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn clear(&mut self) {
        self.stamps.clear();
        self.order.clear();
    }

    pub fn before_resize<T: EventListener>(
        &self,
        term: &Term<T>,
        anchors: &mut Anchors,
    ) -> Vec<RowTimestampAnchor> {
        let mut tracked = Vec::new();
        for line in -(term.grid().history_size() as i32)..term.screen_lines() as i32 {
            let Some(timestamp) = self.at(term, Line(line)) else {
                continue;
            };
            let row = &term.grid()[Line(line)];
            let mut text_columns =
                (0..term.columns()).filter(|&col| !row[Column(col)].c.is_whitespace());
            let Some(first) = text_columns.next() else {
                continue;
            };
            let last = text_columns.next_back().unwrap_or(first);
            tracked.push(RowTimestampAnchor {
                start: anchors.insert(GridPoint {
                    line,
                    col: first + 1,
                }),
                end: anchors.insert(GridPoint {
                    line,
                    col: last + 1,
                }),
                timestamp,
            });
        }
        tracked
    }

    pub fn after_resize<T: EventListener>(
        &mut self,
        term: &Term<T>,
        anchors: &mut Anchors,
        tracked: Vec<RowTimestampAnchor>,
    ) {
        self.clear();
        for stamp in tracked {
            let start = anchors.get(stamp.start);
            let end = anchors.get(stamp.end);
            anchors.remove(stamp.start);
            anchors.remove(stamp.end);
            let (start, end) = match (start, end) {
                (Some(start), Some(end)) => (start.line, end.line),
                (None, Some(end)) => (-(term.grid().history_size() as i32), end.line),
                (Some(start), None) => (start.line, term.screen_lines() as i32 - 1),
                (None, None) => continue,
            };
            for line in start..=end {
                if let Some((identity, fingerprint)) = row_identity(term, Line(line)) {
                    // Reflow may merge previously separate rows; keep the latest timestamp.
                    let timestamp = self
                        .stamps
                        .get(&identity)
                        .map_or(stamp.timestamp, |&(_, time)| time.max(stamp.timestamp));
                    self.insert(identity, fingerprint, timestamp);
                }
            }
        }
    }

    pub fn advance<T: EventListener>(
        &mut self,
        parser: &mut Processor,
        term: &mut Term<T>,
        bytes: &[u8],
        received_at: u64,
    ) {
        // Observe completed lines before a newline scrolls them out of the viewport.
        for chunk in bytes.split_inclusive(|byte| *byte == b'\n') {
            let text = chunk.strip_suffix(b"\n").unwrap_or(chunk);
            parser.advance(term, text);
            if !term.mode().contains(TermMode::ALT_SCREEN)
                && let Some((identity, fingerprint)) =
                    row_identity(term, term.grid().cursor.point.line)
            {
                if self
                    .stamps
                    .get(&identity)
                    .is_none_or(|&(recorded, _)| recorded != fingerprint)
                {
                    self.insert(identity, fingerprint, received_at);
                }
            }
            if text.len() != chunk.len() {
                parser.advance(term, b"\n");
            }
        }
    }

    pub fn at<T: EventListener>(&self, term: &Term<T>, line: Line) -> Option<u64> {
        let (identity, fingerprint) = row_identity(term, line)?;
        let &(recorded, time) = self.stamps.get(&identity)?;
        (recorded == fingerprint).then_some(time)
    }

    fn insert(&mut self, identity: usize, fingerprint: u64, timestamp: u64) {
        if self
            .stamps
            .insert(identity, (fingerprint, timestamp))
            .is_none()
        {
            self.order.push_back(identity);
        }
        if self.order.len() > self.capacity
            && let Some(old) = self.order.pop_front()
        {
            self.stamps.remove(&old);
        }
    }
}

fn row_identity<T: EventListener>(term: &Term<T>, line: Line) -> Option<(usize, u64)> {
    let row = &term.grid()[line];
    let identity = (&raw const row[Column(0)]) as usize;
    let mut has_text = false;
    let mut hash = DefaultHasher::new();
    for column in 0..term.columns() {
        let cell = &row[Column(column)];
        has_text |= !cell.c.is_whitespace();
        cell.c.hash(&mut hash);
        cell.zerowidth().hash(&mut hash);
    }
    has_text.then(|| (identity, hash.finish()))
}
