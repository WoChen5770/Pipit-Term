//! UI-agnostic graphical remote desktop engines (RDP & VNC) and BGRA8888 framebuffer.
//!
//! Strictly UI-agnostic: MUST NOT depend on GPUI or `gpui-kit`.

pub mod des;
pub mod framebuffer;
pub mod rdp;
pub mod rdp_clipboard;
pub mod vnc;

pub use framebuffer::{DesktopFrameBuffer, FrameBufferSnapshot, clamp_pointer};
pub use rdp::{RDP_TLS_KEY_TYPE, RdpCertVerifier, RdpServerCert, RdpSession};
pub use vnc::{DesktopStateCallback, VncSession};
