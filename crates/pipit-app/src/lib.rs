//! Application services injected into the presentation layer.

pub mod external_plugins;

#[cfg(any(windows, target_os = "macos"))]
pub mod external_handoff;
