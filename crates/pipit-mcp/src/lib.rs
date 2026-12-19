pub mod cli;
pub mod config_export;
pub mod headless;
pub mod host_pool;
pub mod http;
pub mod ipc;
pub mod output_store;
pub mod protocol;
pub mod screenshot;

pub use cli::run_cli;
pub use config_export::{
    config_snippets, endpoint_url, export_client_config, generate_token, mask_token,
};
pub use headless::{HeadlessConfig, run_headless};
pub use host_pool::{HostPool, PooledHostInfo, VaultKnownHostStore};
pub use http::{
    HttpServer, HttpStartError, MAX_HTTP_BATCH, MAX_HTTP_BODY, MAX_HTTP_SESSIONS, MCP_HTTP_PATH,
    is_valid_exact_origin, is_valid_loopback_host, sanitize_origins,
};
pub use ipc::{
    Incoming, IpcServer, Server, call, descriptor_path, equal_token, read_frame, response,
};
pub use output_store::{
    IdempotencyCache, OutputStore, PagedOutputChunk, validate_local_transfer_path,
};
pub use protocol::{
    ALL_TOOLS, MCP_INSTRUCTIONS, McpCall, McpCallOutput, McpContentBlock, PROTOCOL_VERSIONS,
    ToolCategory, ToolSpec, initialize_result, jsonrpc_error, jsonrpc_ok,
    normalize_legacy_tool_call, resource_templates_json, sanitize_id, static_resources_json,
    visible_tools_json,
};
pub use screenshot::encode_bgra_png;

pub const MAX_FRAME: usize = 2 * 1024 * 1024;
