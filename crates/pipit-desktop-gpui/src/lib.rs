//! Native GPUI remote desktop framebuffer renderer (`DesktopView`) for RDP and VNC.

pub mod view;

pub use view::{DesktopView, gpui_key_to_xt_scancode};
