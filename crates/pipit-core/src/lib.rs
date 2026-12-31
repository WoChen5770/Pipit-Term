//! Core domain types, transport contracts, and global session registry for PipitTerm.
//!
//! This crate is strictly UI-agnostic and MUST NOT depend on GPUI or platform GUI frameworks.

pub mod adb;
pub use adb::{AdbConfig, AdbSettings, AdbTarget, valid_adb_serial};
pub mod ai_settings;
pub mod cloud;
pub mod deep_link;
pub mod error;
pub mod external_plugin_service;
pub mod external_tools;
pub mod online_plugin_registry;
pub use deep_link::{ExternalConnection, LinkProtocol, parse_external_connection};
pub mod importers;
pub mod notes;
pub mod snippets;
pub use notes::{NoteFolder, NoteRecord};
pub use snippets::{
    LineEnding, SnippetSendAction, SnippetSendPlan, SnippetTriggerError, SnippetTriggerIndex,
    TerminalExpansionPlan, byte_offset_to_utf16, is_multiline, normalize_snippet_trigger,
    snippet_token_before_cursor, terminal_expansion_plan, utf16_offset_to_byte,
};
pub mod command_history;
mod portable;
pub mod privacy;
pub mod quick_connect;
pub mod registry;
pub mod session;
pub mod session_history;
pub mod settings;
pub mod transport;
pub mod vault_types;
pub mod wave3_types;
pub mod wave4_types;
pub mod wave5_types;

pub use error::{CoreError, CoreResult};
pub use external_tools::{
    ExternalToolRequest, ExternalToolValidationError, PluginManifest, TemporaryCredential, ToolId,
    ToolProtocol, ToolResult, ToolResultCode,
};
pub use importers::{
    ConfigImporter, DuplicatePolicy, ImportAction, ImportInputMode, ImportOptions, ImportPlan,
    ImportReport, ImportSourceKind, ImportSourceSpec, ImportTarget, ImportTextEncoding,
    ImportWarning, MobaXtermImporter, RdmImporter, TabbyImporter, TermiusImporter, WinScpImporter,
    WindTermImporter, XshellImporter, decode_text_with_bom, host_has_password, import_from_bytes,
    import_from_path, import_hosts_match, resolve_import_duplicates, strip_host_password,
};
pub use portable::{PortableBundle, PortableHost};
pub use privacy::{privacy_mask_connection_address, privacy_mask_host, privacy_mask_username};
pub use quick_connect::{
    AdhocSshTarget, QuickConnectTarget, connection_address, fuzzy_score, parse_temporary_ssh,
};
pub use registry::{FileSessionControl, SessionHandle, SessionPayload, SessionRegistry};
pub use session::{
    SessionDestination, SessionEvent, SessionId, SessionKind, SessionMetadata, SessionState,
    TerminalSize,
};
pub use settings::{
    AppLanguage, AppSettings, AppearanceMode, BellMode, CornerStyle, DirectoryArchiveMode,
    HighlightingSettings, HostsTelemetrySettings, HostsViewMode, MiddleClickAction, OptionAsMeta,
    ResolvedLanguage, RdpDefaultsSettings, RgbColor, RightClickAction, SETTINGS_SCHEMA_VERSION,
    SettingsEvent,
    SettingsStore, SftpColumnsSettings, SidebarMode, SshDefaultsSettings, TerminalCursorStyle,
    TerminalPalette, UiDensity, VaultSecuritySettings, WebDavSyncMetadata, default_settings_path,
    default_themes_dir, detect_system_language,
};
pub use transport::{
    DesktopClipboardChannelState, DesktopClipboardDirection, DesktopClipboardEvent,
    DesktopClipboardNoticeSeverity, DesktopClipboardStatus, DesktopClipboardTransferPhase,
    DesktopClipboardTransferState, DesktopControl, DesktopFrameFormat, DesktopFrameUpdate,
    DesktopGeometry, DesktopInputEvent, DesktopSessionHandle, DesktopTransport, TerminalTransport,
    TransportOutput,
};
pub use vault_types::{
    AuthMethod, AuthPromptKind, AuthPromptRequest, AuthPromptResponse, CredentialRecord,
    HostAppearance, HostColor, HostGroup, HostKeyChallenge, HostKeyDecision, HostOs, HostProfile,
    KnownHostRecord, ProtocolConfig, SecretText, SshAlgorithms, SshFileTransferProtocol,
    SshHostConfig, VaultEvent, VaultRecordKind, VaultRecordMeta, VaultStatus, now_ms,
};
pub use wave3_types::{
    ProxyJumpSpec, SnippetExecutionMode, SnippetFolder, SnippetRecord, SshProxyConfig, SyncStatus,
    ThemeSpec, TotpConfig, TunnelDirection, TunnelRule, WebDavSyncConfig,
};
pub use wave4_types::{HighlightRule, HighlightRuleSet};
pub use wave5_types::{
    DesktopScalingMode, MoshConfig, MoshPredictionPolicy, RdpClipboardFileMode, RdpClipboardMode,
    RdpConfig, ResolvedRdpClipboardPolicy, SerialConfig, SerialFlowControl, SerialParity,
    TelnetConfig, VncConfig,
};
