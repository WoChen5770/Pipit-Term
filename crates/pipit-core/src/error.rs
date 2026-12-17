use thiserror::Error;

/// Core error type shared across Pipit Term crates.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("session not found: {0}")]
    SessionNotFound(String),

    #[error("session already exists: {0}")]
    SessionAlreadyExists(String),

    #[error("transport I/O error: {0}")]
    Transport(String),

    #[error("transport is closed")]
    TransportClosed,

    #[error("invalid terminal dimensions: {cols}x{rows}")]
    InvalidDimensions { cols: u16, rows: u16 },

    #[error("operation not supported: {0}")]
    Unsupported(String),

    #[error("settings persistence error: {0}")]
    Settings(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
