//! UI-agnostic RDP `CLIPRDR` (`[MS-RDPECLIP]`) clipboard engine.
//!
//! Implements policy-gated bidirectional UTF-8 text, PNG/DIB image sync, and delayed-rendering
//! file/folder copy-paste (`FileGroupDescriptorW`, `clipDataId`, chunked `FileContents`),
//! runtime policy downgrades, echo-loop suppression, path safety guards, ephemeral `0700`
//! staging cleanup, and cross-platform OS clipboard bridges.

pub mod backend;
pub mod bridge;
pub mod formats;
pub mod path_guard;
pub mod platform;
pub mod policy;
pub mod staging;

pub use backend::{
    BackendAction, ClipboardCommand, ClipboardSharedState, LocalFileSnapshot, PendingRemoteFormat,
    PipitCliprdrBackend, ValidatingCliprdrClient, file_list_fingerprint_bytes,
};
pub use bridge::{
    BridgeError, BridgeFuture, ClipboardChangeNotification, ClipboardWatcherGuard,
    LocalClipboardPayload, LocalClipboardSnapshot, MockClipboardBridge, RdpClipboardBridge,
    RemoteClipboardContent, default_platform_bridge,
};
pub use formats::{
    FORMAT_NAME_PNG, FormatError, LOCAL_FORMAT_ID_PNG, PayloadKind, compute_payload_fingerprint,
    decode_cf_unicodetext, dib_to_png, encode_cf_unicodetext, normalize_newlines_to_crlf,
    normalize_newlines_to_lf, png_to_dib, tiff_to_png,
};
pub use path_guard::{
    FILE_CONTENTS_CHUNK_SIZE, FileSafetyError, FileTransferLimits, LocalFileEntry,
    MAX_WIRE_FILENAME_CHARS, SafeRelativePath, StreamingByteBudget, ValidatedRemoteFileEntry,
    collect_local_file_descriptors, validate_remote_file_descriptors,
};
pub use platform::{format_uri_list, parse_uri_list};
pub use policy::{ClipboardPolicyFilter, ECHO_SUPPRESSION_TTL};
pub use staging::{
    STAGING_DIR_PREFIX, StagingSessionDir, cleanup_orphaned_staging_dirs,
    cleanup_orphaned_staging_dirs_in, cleanup_orphaned_staging_dirs_once,
    default_staging_base_dir,
};
