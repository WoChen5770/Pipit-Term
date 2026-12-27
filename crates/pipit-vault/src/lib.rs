//! Local zero-knowledge encrypted Vault (`Argon2id` + Envelope Encryption + `AES-256-GCM`)
//! with sync-ready tombstones and encrypted local-only secrets.
//!
//! Strictly UI-agnostic: MUST NOT depend on GPUI or `russh`.

pub mod biometric;
pub mod crypto;
pub mod device_unlock;
pub mod error;
pub mod history;
pub mod service;
pub mod store;

pub use biometric::{BiometricStore, biometric_label, biometric_platform_supported};
pub use crypto::{KdfParams, VAULT_HEADER_VERSION, VaultCrypto, VaultHeader};
pub use device_unlock::{DeviceUnlockStore, SystemDeviceUnlockStore};
pub use error::{VaultError, VaultResult};
pub use history::{HistoryDelete, HistoryDeleteResult, LocalHistoryStore};
pub use service::{
    MIN_MASTER_PASSWORD_CHARS, PreparedVaultUnlock, SyncedSecret, VaultImportRequest,
    VaultImportSummary, VaultService, VaultSyncSnapshot, VaultUnlockAttempt, default_vault_path,
};
pub use store::{LocalSyncState, StoredRecordRow, VaultStore};
