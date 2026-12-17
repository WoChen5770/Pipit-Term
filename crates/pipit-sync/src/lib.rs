//! WebDAV Scheme B+ end-to-end encrypted synchronization engine (`pipit-sync`).
//!
//! Strictly UI-agnostic: depends ONLY on `pipit-core` and `pipit-vault`.

mod cloud_remote;
mod git_remote;
pub use cloud_remote::{CloudCredentials, cloud_remote, validate_destination};
pub use merger::{Decisions, FieldDiff, Resolution};
pub use remote::RemoteBlobStore as SyncRemote;
pub mod container;
pub mod engine;
pub mod error;
pub mod merger;
pub mod remote;

pub use container::{
    CONTAINER_FORMAT_VERSION, CONTAINER_MAGIC, ContainerHeader, VaultContainerCodec,
};
pub use engine::{SyncEngine, SyncReport};
pub use error::{SyncError, SyncResult};
pub use merger::{ConflictPolicy, MergeOutcome, SyncConflict, ThreeWayMerger};
pub use remote::{RemoteBlobMeta, RemoteBlobStore, WebDavBlobStore, normalize_etag};
