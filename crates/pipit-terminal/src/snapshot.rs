use pipit_core::RgbColor;

/// Zero-based grid coordinate relative to the visible viewport (`row: 0..rows`, `col: 0..cols`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewportPoint {
    pub row: usize,
    pub col: usize,
}

/// Absolute grid coordinate across scrollback + screen.
/// `line` uses alacritty's convention: negative lines are scrollback history, `0..rows` are screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GridPoint {
    pub line: i32,
    pub col: usize,
}

/// Visual style flags for a single terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellFlags {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub dim: bool,
    pub inverse: bool,
    pub wide_char: bool,
    pub wide_char_spacer: bool,
    pub wrapped: bool,
}

/// Self-contained, lock-free cell representation copied during `RenderSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCell {
    pub c: char,
    pub zerowidth: Vec<char>,
    pub fg: RgbColor,
    pub bg: RgbColor,
    pub flags: CellFlags,
    pub hyperlink: Option<String>,
}

/// Cursor visual style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorStyle {
    #[default]
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

/// Cursor position and appearance inside the visible viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorState {
    pub row: usize,
    pub col: usize,
    pub style: CursorStyle,
    pub visible: bool,
}

/// Selection granularity mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Character,
    Word,
    Line,
    Block,
}

/// Active text selection in absolute grid coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionRange {
    pub start: GridPoint,
    pub end: GridPoint,
    pub kind: SelectionKind,
}

impl SelectionRange {
    pub fn normalized(&self) -> (GridPoint, GridPoint) {
        if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }
}

/// A search match span on a single absolute grid line (`start_col..=end_col`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: i32,
    pub start_col: usize,
    pub end_col: usize,
}

/// Snapshot of active terminal input modes needed by UI input handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalModes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub mouse_report_click: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub sgr_mouse: bool,
    pub alt_screen: bool,
}

impl TerminalModes {
    pub fn mouse_reporting_active(&self) -> bool {
        self.mouse_report_click || self.mouse_drag || self.mouse_motion
    }
}

/// Self-contained immutable snapshot of the visible terminal viewport for GPUI painting.
#[derive(Debug, Clone)]
pub struct RenderSnapshot {
    /// Transport output revision captured with these cells under the grid lock.
    pub output_revision: u64,
    pub cols: usize,
    pub rows: usize,
    pub display_offset: usize,
    pub history_size: usize,
    pub default_bg: RgbColor,
    pub default_fg: RgbColor,
    pub cursor_color: RgbColor,
    pub selection_bg: RgbColor,
    pub search_match_bg: RgbColor,
    pub search_active_bg: RgbColor,
    pub cursor: CursorState,
    /// Row-major cells (`rows` vectors each of length `cols`).
    pub cells: Vec<Vec<RenderCell>>,
    /// UTC Unix milliseconds for visible rows with captured timestamps.
    pub row_timestamps: Vec<Option<u64>>,
    pub command_blocks: Vec<crate::CommandBlock>,
    pub inline_images: Vec<crate::InlinePlacement>,
    pub cached_image_ids: Vec<u64>,
    /// Selection normalized into visible viewport coordinates if visible.
    pub selection: Option<SelectionRange>,
    /// Visible search matches (`(row, start_col, end_col, is_active)`).
    pub visible_search_matches: Vec<(usize, usize, usize, bool)>,
    pub modes: TerminalModes,
}

impl RenderSnapshot {
    /// Check whether a visible cell `(row, col)` falls inside the active selection.
    pub fn is_selected(&self, row: usize, col: usize) -> bool {
        let Some(sel) = self.selection else {
            return false;
        };
        let abs_line = row as i32 - self.display_offset as i32;
        let (start, end) = sel.normalized();
        match sel.kind {
            SelectionKind::Block => {
                let min_col = sel.start.col.min(sel.end.col);
                let max_col = sel.start.col.max(sel.end.col);
                abs_line >= start.line && abs_line <= end.line && col >= min_col && col <= max_col
            }
            SelectionKind::Line => abs_line >= start.line && abs_line <= end.line,
            SelectionKind::Character | SelectionKind::Word => {
                let pt = GridPoint {
                    line: abs_line,
                    col,
                };
                pt >= start && pt <= end
            }
        }
    }
}
