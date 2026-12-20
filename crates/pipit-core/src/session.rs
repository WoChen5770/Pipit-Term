use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Globally unique identifier for a live session in `SessionRegistry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// High-level session family distinguishing byte-stream terminals from graphical desktops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionKind {
    /// Byte-stream terminal protocols (Local PTY, SSH, Serial, Telnet, Mosh).
    Terminal,
    /// Graphical framebuffer protocols (RDP via ironrdp, VNC) reserved for Wave 5.
    Desktop,
    /// Independent file workspace without a byte-stream terminal.
    Files,
}

/// Lifecycle state of any registered session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    Connecting,
    Running,
    Disconnected { reason: Option<String> },
    Exited { code: Option<i32> },
}

impl SessionState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Connecting | Self::Running)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Connecting => "Connecting",
            Self::Running => "Running",
            Self::Disconnected { .. } => "Disconnected",
            Self::Exited { .. } => "Exited",
        }
    }
}

/// Terminal grid dimensions in cells and optional cell pixel dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl TerminalSize {
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cell_width: 0,
            cell_height: 0,
        }
    }

    pub const fn with_cell_pixels(cols: u16, rows: u16, cell_width: u16, cell_height: u16) -> Self {
        Self {
            cols,
            rows,
            cell_width,
            cell_height,
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::new(80, 24)
    }
}

/// Unified metadata for both Terminal and Desktop sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: SessionId,
    pub kind: SessionKind,
    pub title: String,
    #[serde(default)]
    pub tab_title: Option<String>,
    #[serde(default)]
    pub tab_color: Option<crate::RgbColor>,
    pub group: Option<String>,
    pub protocol_label: String,
    #[serde(default)]
    pub destination_identity: Option<String>,
    pub state: SessionState,
    pub cwd: Option<String>,
    pub terminal_size: Option<TerminalSize>,
    #[serde(default)]
    pub destination: Option<SessionDestination>,
    /// Temporary external identities must not enter history or restoration.
    #[serde(default)]
    pub ephemeral: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDestination {
    pub host_profile_id: Option<Uuid>,
    pub address: String,
    #[serde(default)]
    pub temporary_ssh: bool,
}

impl SessionMetadata {
    pub fn display_title(&self) -> &str {
        self.tab_title.as_deref().unwrap_or(&self.title)
    }

    pub fn new_terminal(
        id: SessionId,
        title: impl Into<String>,
        protocol_label: impl Into<String>,
    ) -> Self {
        Self {
            id,
            kind: SessionKind::Terminal,
            title: title.into(),
            tab_title: None,
            tab_color: None,
            group: None,
            protocol_label: protocol_label.into(),
            destination_identity: None,
            state: SessionState::Running,
            cwd: None,
            terminal_size: Some(TerminalSize::default()),
            destination: None,
            ephemeral: false,
        }
    }

    pub fn new_desktop(
        id: SessionId,
        title: impl Into<String>,
        protocol_label: impl Into<String>,
    ) -> Self {
        Self {
            id,
            kind: SessionKind::Desktop,
            title: title.into(),
            tab_title: None,
            tab_color: None,
            group: None,
            protocol_label: protocol_label.into(),
            state: SessionState::Connecting,
            destination_identity: None,
            cwd: None,
            terminal_size: None,
            destination: None,
            ephemeral: false,
        }
    }

    pub fn new_files(id: SessionId, title: impl Into<String>) -> Self {
        let mut metadata = Self::new_desktop(id, title, "SFTP");
        metadata.kind = SessionKind::Files;
        metadata
    }
}

/// Broadcast events emitted by `SessionRegistry` to UI subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Registered(SessionMetadata),
    MetadataUpdated(SessionMetadata),
    StateChanged { id: SessionId, state: SessionState },
    Closed { id: SessionId },
}
