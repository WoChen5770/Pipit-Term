/// Structured events emitted by `TerminalEngine` without exposing raw escape sequences to UI crates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    CommandBoundary {
        generation: u64,
        mark: crate::CommandMark,
    },
    /// OSC 0 or OSC 2 window/tab title change.
    TitleChanged(String),
    /// OSC 7 working directory change (decoded path).
    CwdChanged(String),
    /// OSC 8 hyperlink observed.
    Hyperlink(String),
    /// OSC 52 clipboard write request (when permitted by settings).
    ClipboardStore(String),
    /// Terminal bell (BEL / 0x07).
    Bell,
    /// Underlying transport exited with optional exit code.
    Exited(Option<i32>),
    /// Terminal grid changed and needs redraw.
    Wakeup,
}
