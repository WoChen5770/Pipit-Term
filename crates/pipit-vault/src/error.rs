use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("invalid master password")]
    InvalidPassword,

    #[error("vault is locked")]
    Locked,

    #[error("vault authentication was canceled")]
    Canceled,

    #[error("biometric verification is unavailable or was canceled; use your master password")]
    BiometricUnavailable,

    #[error("vault is not initialized")]
    Uninitialized,

    #[error("vault is already initialized")]
    AlreadyInitialized,

    #[error("record not found: {0}")]
    NotFound(String),

    #[error(
        "the trusted host key changed after review; reconnect to review the current fingerprint"
    )]
    KnownHostChanged,

    #[error("the record changed since it was opened")]
    RecordChanged,

    #[error("multiple hosts match an import row, choose the overwrite target first")]
    ImportConflict,

    #[error("cannot resolve the saved jump host for {0} in this import")]
    InvalidImportJump(String),

    #[error("a group cannot be moved into itself or its descendants")]
    InvalidGroupHierarchy,

    #[error("invalid note: {0}")]
    InvalidNote(&'static str),

    #[error("invalid snippet: {0}")]
    InvalidSnippet(&'static str),

    #[error(
        "invalid trigger: use 1–32 ASCII characters, starting with a letter or _, followed by letters, digits, _, . or -"
    )]
    InvalidSnippetTrigger,

    #[error("this trigger is already used by another snippet; choose a different trigger")]
    DuplicateSnippetTrigger,

    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("serialization error: {0}")]
    Serialization(String),
}

pub type VaultResult<T> = Result<T, VaultError>;
