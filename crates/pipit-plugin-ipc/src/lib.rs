//! Protected local handoff shared by the desktop app and independently built tools.
//! No command line or request payload is logged or written to disk by this crate.

mod layout;
mod path;
mod reply;
mod state;
mod wire;

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod windows;

pub use layout::{
    APP_EXECUTABLE_NAME, PLUGINS_DIR_NAME, STATE_FILE_NAME, ToolLayout, plugin_root,
    tool_directory, tool_executable_path, tool_layout_from_executable, tool_state_path,
};
pub use path::ensure_plain_path;
pub use reply::{HandoffRequest, ToolReply, ToolReplyState};
pub use state::{MAX_STATE_BYTES, PLUGIN_STATE_SCHEMA_VERSION, PluginState, read_plugin_state};
pub use wire::{
    MAX_CONTROL_BYTES, PeerHello, PeerRole, ServerHello, WorkbenchControl, read_frame,
    read_frame_bytes, write_frame, write_frame_bytes,
};

use std::time::{SystemTime, UNIX_EPOCH};

/// Only fixed, non-sensitive messages may cross the launcher error boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandoffError {
    #[error("The local workspace is unavailable.")]
    Unavailable,
    #[error(
        "The tool plugin is disabled or unavailable. Enable or reimport it in Plugin Management."
    )]
    PluginUnavailable,
    #[error("The local workspace identity could not be verified.")]
    Identity,
    #[error("The local communication version is incompatible.")]
    ProtocolMismatch,
    #[error("The local request is invalid or exceeds its limit.")]
    InvalidRequest,
    #[error("The local request timed out.")]
    Timeout,
    #[error("The workspace already has too many requests.")]
    QueueFull,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}
