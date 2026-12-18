//! Protected local handoff shared by the desktop app and independently built tools.
//! No command line or request payload is logged or written to disk by this crate.

mod binding;
mod reply;
mod wire;

#[cfg(windows)]
pub mod windows;

pub use binding::{
    BINDING_SCHEMA_VERSION, PluginBinding, VerifiedPluginBinding, read_verified_binding,
};
pub use reply::{HandoffRequest, ToolReply, ToolReplyState};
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
    #[error("The local workspace identity could not be verified.")]
    Identity,
    #[error("This tool is not a verified, registered installation.")]
    UntrustedPlugin,
    #[error("The bound application is missing or incompatible. Rebind the tool in Settings.")]
    Binding,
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
