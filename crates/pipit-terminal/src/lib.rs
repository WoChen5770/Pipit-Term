//! UI-agnostic terminal emulator engine wrapping `alacritty_terminal`.
//!
//! All `alacritty_terminal` types are strictly encapsulated inside this crate.
//! Higher crates consume `RenderSnapshot`, `RenderCell`, `TerminalEvent`, `TerminalEngine`,
//! and `TerminalSession`.

mod anchors;
mod command_blocks;
mod encoding;
pub mod engine;
pub mod events;
mod graphics;
pub mod highlight;
pub mod input;
mod managed_recording;
pub mod osc;
mod output;
pub mod prediction;
pub mod recording;
mod row_timestamps;
mod serial_modem;
pub mod session;
mod shell_input;
mod sixel;
pub mod snapshot;
mod trzsz;

pub use command_blocks::{CommandBlock, CommandMark};
pub use encoding::TerminalEncoding;

pub use engine::{CommandBlockSummary, SYNC_UPDATE_SAFETY_TIMEOUT, TerminalEngine};
pub use events::TerminalEvent;
pub use graphics::{InlineImage, InlinePlacement};
pub use highlight::{HighlightMatcher, readable_highlight_fg};
pub use input::{
    KeyCode, Modifiers, MouseAction, MouseButton, encode_key, encode_mouse, encode_paste,
};
pub use managed_recording::cleanup_managed_recordings;
pub use managed_recording::recover_interrupted_recordings;
pub use managed_recording::{
    RecordedSegment, RecordingCoordinator, SessionRecordingIndex, delete_recording_index,
    load_recording_indexes,
};
pub use prediction::{PredictedGlyph, PredictionOverlay};
pub use recording::{AsciicastEvent, AsciicastHeader, RecordingPlayer, SessionRecorder};
pub use session::{CapturedCommand, TerminalSession, default_recordings_dir};
pub use shell_input::ShellInputContext;
pub use snapshot::{
    CellFlags, CursorState, CursorStyle, GridPoint, RenderCell, RenderSnapshot, SearchMatch,
    SelectionKind, SelectionRange, TerminalModes, ViewportPoint,
};
pub mod zmodem;
