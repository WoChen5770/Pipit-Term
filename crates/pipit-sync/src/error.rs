use pipit_vault::VaultError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("vault error: {0}")]
    Vault(#[from] VaultError),

    #[error("container codec error: {0}")]
    Codec(String),

    #[error("remote storage error: {0}")]
    Remote(String),

    #[error("the remote container revision changed")]
    PreconditionFailed,

    #[error("the local or remote conflict changed since review; synchronize again")]
    StaleReview,

    #[error("new ciphertext could not be verified; the previous remote container was restored")]
    RotationReverted,

    #[error(
        "rotation was interrupted and the remote revision could not be verified; retain both passphrases"
    )]
    RotationUncertain,

    #[error("sync conflict detected on {0} record(s)")]
    Conflict(usize),

    #[error("sync configuration invalid: {0}")]
    Config(String),
}

pub type SyncResult<T> = Result<T, SyncError>;
