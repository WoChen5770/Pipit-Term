use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::mpsc;

use crate::error::CoreResult;
use crate::session::TerminalSize;

/// Output items produced by a `TerminalTransport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportOutput {
    /// Raw UTF-8 / VT byte chunk from the remote or local PTY.
    Data(Bytes),
    /// A shell ended while the terminal view remains available for reconnect.
    Detached,
    /// Transport reached EOF / process terminated with optional exit code.
    Exited(Option<i32>),
}

pub type StreamWrite<'a> = Pin<Box<dyn Future<Output = CoreResult<()>> + Send + 'a>>;

/// Protocol-agnostic byte-stream transport contract.
///
/// Implemented by Local PTY (`pipit-transport`), and in future waves by
/// SSH (`russh`), Serial, Telnet, and Mosh without changing `pipit-terminal` or `pipit-ui`.
pub trait TerminalTransport: Send + Sync {
    /// Write raw input bytes to the transport without blocking behind read backpressure.
    fn write(&self, data: &[u8]) -> CoreResult<()>;

    /// Queue file protocol bytes with backpressure when the transport supports it.
    fn write_stream<'a>(&'a self, data: &'a [u8]) -> StreamWrite<'a> {
        Box::pin(async move { self.write(data) })
    }

    /// Capture the current endpoint before a file protocol starts on a reconnectable transport.
    fn stream_endpoint(&self) -> Option<Arc<dyn TerminalTransport>> {
        None
    }

    /// Propagate terminal grid dimensions (and optional cell pixel sizes) to the backend.
    fn resize(&self, size: TerminalSize) -> CoreResult<()>;

    /// Take the bounded output receiver stream for the terminal pump task.
    ///
    /// Returns `None` if the output receiver has already been claimed.
    fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>>;

    /// Gracefully close the transport and release underlying OS/network resources.
    fn close(&self) -> CoreResult<()>;

    /// Human-readable protocol badge (e.g., `"Local PTY"`, `"SSH"`, `"Mosh"`).
    fn protocol_label(&self) -> &'static str;

    fn connection_identity(&self) -> Option<String> {
        None
    }

    fn local_shell_program(&self) -> Option<&str> {
        None
    }

    fn local_shell_is_foreground(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Future-ready Graphical Desktop Session Seam (Wave 5: RDP / VNC)
// ---------------------------------------------------------------------------

/// Pixel format for graphical desktop framebuffer updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopFrameFormat {
    Rgba8,
    Bgra8,
}

/// Framebuffer dimensions for a remote desktop session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopGeometry {
    pub width: u32,
    pub height: u32,
    pub scale_factor: u16,
}

/// Dirty rectangle framebuffer update emitted by a `DesktopTransport`.
#[derive(Debug, Clone)]
pub struct DesktopFrameUpdate {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub format: DesktopFrameFormat,
    pub pixels: Bytes,
}

/// Pointer, keyboard, and clipboard input events for remote desktop sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopInputEvent {
    PointerMove {
        x: i32,
        y: i32,
    },
    PointerButton {
        button: u8,
        pressed: bool,
        x: i32,
        y: i32,
    },
    PointerScroll {
        delta_x: i32,
        delta_y: i32,
    },
    Key {
        scancode: u32,
        pressed: bool,
    },
    ClipboardText(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopControl {
    Back,
    Home,
    Recents,
    Power,
    VolumeDown,
    VolumeUp,
}

/// Protocol-agnostic remote desktop transport contract (RDP via `ironrdp`, VNC via `vnc`).
pub trait DesktopTransport: Send + Sync {
    fn controls(&self) -> &'static [DesktopControl] {
        &[]
    }

    fn activate_control(&self, _control: DesktopControl) -> CoreResult<()> {
        Err(crate::CoreError::Unsupported("desktop control".into()))
    }

    /// Current framebuffer geometry.
    fn geometry(&self) -> DesktopGeometry;

    /// Request a remote desktop resolution resize.
    fn resize(&self, geometry: DesktopGeometry) -> CoreResult<()>;

    /// Dispatch pointer, keyboard, or clipboard input to the remote desktop.
    fn send_input(&self, event: DesktopInputEvent) -> CoreResult<()>;

    /// Take the bounded frame update receiver stream.
    fn take_frame_rx(&self) -> Option<mpsc::Receiver<DesktopFrameUpdate>>;

    /// Close the graphical desktop session and release resources.
    fn close(&self) -> CoreResult<()>;

    /// Human-readable protocol badge (e.g., `"RDP"`, `"VNC"`).
    fn protocol_label(&self) -> &'static str;
}

/// Cloneable handle wrapping a `DesktopTransport` stored inside `SessionRegistry`.
#[derive(Clone)]
pub struct DesktopSessionHandle {
    transport: Arc<dyn DesktopTransport>,
}

impl DesktopSessionHandle {
    pub fn new(transport: Arc<dyn DesktopTransport>) -> Self {
        Self { transport }
    }

    pub fn transport(&self) -> &Arc<dyn DesktopTransport> {
        &self.transport
    }

    pub fn geometry(&self) -> DesktopGeometry {
        self.transport.geometry()
    }

    pub fn send_input(&self, event: DesktopInputEvent) -> CoreResult<()> {
        self.transport.send_input(event)
    }

    pub fn close(&self) -> CoreResult<()> {
        self.transport.close()
    }
}

impl std::fmt::Debug for DesktopSessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopSessionHandle")
            .field("protocol", &self.transport.protocol_label())
            .field("geometry", &self.transport.geometry())
            .finish()
    }
}
