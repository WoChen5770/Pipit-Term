//! Custom GPUI terminal renderer (`TerminalView` and `TerminalElement`) for Pipit Term.

pub mod element;
pub mod fonts;
mod grid;
mod local_shell;
pub mod url;
pub mod view;

pub use element::{TERMINAL_PADDING_PX, TerminalElement, TerminalLayoutMetrics};
pub use url::{HoveredLink, LinkTarget, link_at};
pub use view::{
    BroadcastTargets, SharedHistorySnapshot, SharedSnippetIndex, SnippetExpansionRequest,
    TerminalView, TerminalViewEvent, count_paste_lines, dispatch_broadcast_bytes,
    is_multiline_paste,
};
