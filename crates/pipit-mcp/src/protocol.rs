use pipit_core::ai_settings::McpAccessLevel;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub const MCP_INSTRUCTIONS: &str = "Tools to inspect and operate authorized terminal sessions, saved hosts, SFTP/ZMODEM/TRZSZ file transfers, remote host monitoring/containers/processes, workspace notes/snippets, and remote desktops in PipitTerm. \
Call list_sessions or list_hosts first to discover authorized targets. \
Most tools accept a unified target: {\"type\":\"session\",\"session_id\":\"...\"} or {\"type\":\"host\",\"host_id\":\"...\"} (or shorthand session_id). \
Mutating calls follow the user's PipitTerm MCP access level (Read-Only, Ask Every Time, AI Auto-Approve, or Allow All) and may wait for approval in the terminal right-rail queue. \
When output is truncated, use tool_output_read with the returned output_id instead of re-running commands. \
Use file_transfer_start for large/binary uploads and downloads rather than encoding bytes in JSON.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCategory {
    Core,
    Terminal,
    Files,
    RemoteOps,
    Workspace,
    Desktop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpCallOutput {
    pub content: Vec<McpContentBlock>,
    #[serde(default)]
    pub is_error: bool,
}

impl McpCallOutput {
    pub fn json(value: &Value) -> Self {
        Self {
            content: vec![McpContentBlock::Text {
                text: value.to_string(),
            }],
            is_error: false,
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![McpContentBlock::Text { text: text.into() }],
            is_error: false,
        }
    }

    pub fn image(
        mime_type: impl Into<String>,
        base64_data: String,
        caption: Option<String>,
    ) -> Self {
        let mut content = Vec::with_capacity(2);
        if let Some(caption) = caption {
            content.push(McpContentBlock::Text { text: caption });
        }
        content.push(McpContentBlock::Image {
            data: base64_data,
            mime_type: mime_type.into(),
        });
        Self {
            content,
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![McpContentBlock::Text {
                text: message.into(),
            }],
            is_error: true,
        }
    }

    pub fn to_mcp_result(&self) -> Value {
        if self.is_error {
            json!({
                "isError": true,
                "content": self.content,
            })
        } else {
            json!({
                "content": self.content,
            })
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpCall {
    ListTools,
    CallTool {
        name: String,
        arguments: Value,
        #[serde(default)]
        client_name: Option<String>,
        #[serde(default)]
        mcp_session_id: Option<String>,
    },
    ListResources,
    ListResourceTemplates,
    ReadResource {
        uri: String,
        #[serde(default)]
        client_name: Option<String>,
        #[serde(default)]
        mcp_session_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub category: ToolCategory,
    pub mutating: bool,
    pub headless_supported: bool,
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
    pub description: &'static str,
}

pub const ALL_TOOLS: &[ToolSpec] = &[
    // Core (4)
    ToolSpec {
        name: "list_sessions",
        category: ToolCategory::Core,
        mutating: false,
        headless_supported: false,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "List authorized live terminal, desktop, and file sessions with ids, titles, protocols, host ids, active flag, and supported capabilities. File sessions reuse their existing SFTP channel and do not support terminal commands.",
    },
    ToolSpec {
        name: "list_hosts",
        category: ToolCategory::Core,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "List saved hosts explicitly opened to MCP using safe metadata only (never exposes passwords, keys, or TOTP secrets).",
    },
    ToolSpec {
        name: "session_open",
        category: ToolCategory::Core,
        mutating: true,
        headless_supported: false,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Open or reuse an authorized saved host session. Prefer mode='reuse_or_create'; supply idempotency_key for safe retries.",
    },
    ToolSpec {
        name: "tool_output_read",
        category: ToolCategory::Core,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "Read a byte range of a retained redacted large tool output by output_id (expires after 10 minutes).",
    },
    // Terminal (7)
    ToolSpec {
        name: "terminal_read",
        category: ToolCategory::Terminal,
        mutating: false,
        headless_supported: false,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "Read redacted terminal output from visible screen, scrollback buffer, or structured OSC 133 command blocks.",
    },
    ToolSpec {
        name: "terminal_exec",
        category: ToolCategory::Terminal,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Run one command on an authorized session or saved host. Active sessions default to inline_pty; saved hosts default to ssh_exec. Transitions to a background job_id if still running after wait_ms.",
    },
    ToolSpec {
        name: "terminal_exec_many",
        category: ToolCategory::Terminal,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Run the same command concurrently across 2 to 16 authorized sessions or hosts with a single aggregated approval.",
    },
    ToolSpec {
        name: "terminal_start",
        category: ToolCategory::Terminal,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Start a long-running background command and return job_id immediately (supports idempotency_key and optional wait_ms).",
    },
    ToolSpec {
        name: "terminal_poll",
        category: ToolCategory::Terminal,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Read incremental redacted output since offset and check job/process state (running, exit_confirmed, unknown).",
    },
    ToolSpec {
        name: "terminal_stop",
        category: ToolCategory::Terminal,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Send an interrupt/stop signal to a running background job. Poll with terminal_poll to confirm process exit.",
    },
    ToolSpec {
        name: "terminal_send",
        category: ToolCategory::Terminal,
        mutating: true,
        headless_supported: false,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Send raw bytes or control keys (e.g. Ctrl-C '\\u0003', bare Enter) to a visible terminal or serial/Telnet console.",
    },
    // Files (6)
    ToolSpec {
        name: "sftp_list",
        category: ToolCategory::Files,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "List entries of a remote directory (or remote home when path is omitted) with type, size, permissions, and mtime.",
    },
    ToolSpec {
        name: "sftp_read",
        category: ToolCategory::Files,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Read a remote UTF-8 text file (up to 64 KiB, redacted, returns mtime) or static PNG/JPEG/WebP image (up to 1 MiB as inline MCP image).",
    },
    ToolSpec {
        name: "sftp_write",
        category: ToolCategory::Files,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Write a remote UTF-8 text file (up to 256 KiB) with overwrite and optional expected_mtime conflict check. Use file_transfer_start for large or binary uploads.",
    },
    ToolSpec {
        name: "sftp_manage",
        category: ToolCategory::Files,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Manage remote paths over SFTP: mkdir, rename, chmod, or delete.",
    },
    ToolSpec {
        name: "file_transfer_start",
        category: ToolCategory::Files,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Start a host-side streaming file upload or download over SFTP. For uploads pass direction='upload', an absolute local_path, and remote_path; set overwrite=true to replace an existing remote file. Poll with file_transfer_control.",
    },
    ToolSpec {
        name: "file_transfer_control",
        category: ToolCategory::Files,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Inspect progress, list recent transfers, or cancel an active streaming file transfer by transfer_id.",
    },
    // Remote Ops (4)
    ToolSpec {
        name: "remote_metrics",
        category: ToolCategory::RemoteOps,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Read structured host CPU, memory, disk, network telemetry and GPU/NPU accelerator metrics.",
    },
    ToolSpec {
        name: "remote_system",
        category: ToolCategory::RemoteOps,
        mutating: false,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Query remote processes, listening ports, process details, or send a guarded signal (TERM/HUP/KILL with stale-PID protection).",
    },
    ToolSpec {
        name: "remote_containers",
        category: ToolCategory::RemoteOps,
        mutating: false,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Inspect Docker/Podman container inventory, details, redacted logs, or perform start/stop/restart actions.",
    },
    ToolSpec {
        name: "tunnel_list",
        category: ToolCategory::RemoteOps,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "List configured SSH port-forwarding rules (Local, Remote, Dynamic) and active tunnel states.",
    },
    // Workspace (3)
    ToolSpec {
        name: "note_query",
        category: ToolCategory::Workspace,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "Search or read host-linked local Markdown notes, folders, and tags (returns optimistic concurrency revision).",
    },
    ToolSpec {
        name: "note_edit",
        category: ToolCategory::Workspace,
        mutating: true,
        headless_supported: true,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: false,
        description: "Create, update, or replace a local workspace note (requires expected_revision on edits).",
    },
    ToolSpec {
        name: "snippet_query",
        category: ToolCategory::Workspace,
        mutating: false,
        headless_supported: true,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
        description: "Search saved operational command snippets and folders by query or tag.",
    },
    // Desktop (2)
    ToolSpec {
        name: "desktop_screenshot",
        category: ToolCategory::Desktop,
        mutating: false,
        headless_supported: false,
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
        description: "Capture a screenshot from an authorized RDP or VNC desktop session (0..1000 normalized region, standard/high detail).",
    },
    ToolSpec {
        name: "desktop_act",
        category: ToolCategory::Desktop,
        mutating: true,
        headless_supported: false,
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: true,
        description: "Execute 1 to 12 mouse/keyboard steps on an authorized RDP/VNC session using 0..1000 coordinates; aborts immediately if human takeover is detected.",
    },
];

pub fn find_tool(name: &str) -> Option<&'static ToolSpec> {
    ALL_TOOLS.iter().find(|t| t.name == name)
}

/// Map legacy 6-tool names to the redesigned tool names and argument shapes.
pub fn normalize_legacy_tool_call(name: &str, args: Value) -> (String, Value) {
    match name {
        "read_output" => {
            let mut obj = args.as_object().cloned().unwrap_or_default();
            obj.entry("scope").or_insert_with(|| json!("scrollback"));
            ("terminal_read".into(), Value::Object(obj))
        }
        "host_status" => ("list_sessions".into(), args),
        "start_job" => ("terminal_start".into(), args),
        "job_status" => ("terminal_poll".into(), args),
        "stop_job" => ("terminal_stop".into(), args),
        other => (other.into(), args),
    }
}

pub fn visible_tools_json(access_level: McpAccessLevel, headless: bool) -> Vec<Value> {
    let read_only = access_level == McpAccessLevel::ReadOnly;
    ALL_TOOLS
        .iter()
        .filter(|spec| {
            if headless && !spec.headless_supported {
                return false;
            }
            if read_only && spec.mutating {
                return false;
            }
            true
        })
        .map(tool_to_json)
        .collect()
}

fn target_schema() -> Value {
    json!({
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "type": { "const": "session" },
                    "session_id": { "type": "string", "format": "uuid" }
                },
                "required": ["type", "session_id"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "type": { "const": "host" },
                    "host_id": { "type": "string", "format": "uuid" }
                },
                "required": ["type", "host_id"],
                "additionalProperties": false
            }
        ],
        "description": "Target live session or authorized saved host"
    })
}

fn tool_schema(name: &str) -> Value {
    let target = target_schema();
    let uuid_str = json!({"type": "string", "format": "uuid"});
    match name {
        "list_sessions" => json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["terminal", "desktop", "files"] },
                "session_id": uuid_str
            },
            "additionalProperties": false
        }),
        "list_hosts" => json!({
            "type": "object",
            "properties": {
                "group": { "type": "string" },
                "tag": { "type": "string" },
                "query": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "session_open" => json!({
            "type": "object",
            "properties": {
                "host_id": uuid_str,
                "mode": { "type": "string", "enum": ["reuse_or_create", "create"] },
                "idempotency_key": { "type": "string", "maxLength": 128 }
            },
            "required": ["host_id"],
            "additionalProperties": false
        }),
        "tool_output_read" => json!({
            "type": "object",
            "properties": {
                "output_id": { "type": "string" },
                "offset": { "type": "integer", "minimum": 0 },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": 65536 }
            },
            "required": ["output_id", "offset"],
            "additionalProperties": false
        }),
        "terminal_read" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "scope": { "type": "string", "enum": ["screen", "scrollback", "blocks"] },
                "lines": { "type": "integer", "minimum": 1, "maximum": 500 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                "search": { "type": "string", "maxLength": 256 }
            },
            "additionalProperties": false
        }),
        "terminal_exec" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "command": { "type": "string", "minLength": 1, "maxLength": 8192 },
                "execution_mode": { "type": "string", "enum": ["auto", "inline_pty", "ssh_exec"] },
                "wait_ms": { "type": "integer", "minimum": 0, "maximum": 30000 },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 600 },
                "idempotency_key": { "type": "string", "maxLength": 128 }
            },
            "required": ["command"],
            "additionalProperties": false
        }),
        "terminal_exec_many" => json!({
            "type": "object",
            "properties": {
                "targets": { "type": "array", "items": target, "minItems": 2, "maxItems": 16 },
                "command": { "type": "string", "minLength": 1, "maxLength": 8192 },
                "execution_mode": { "type": "string", "enum": ["auto", "inline_pty", "ssh_exec"] },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 300 }
            },
            "required": ["targets", "command"],
            "additionalProperties": false
        }),
        "terminal_start" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "command": { "type": "string", "minLength": 1, "maxLength": 8192 },
                "execution_mode": { "type": "string", "enum": ["auto", "inline_pty", "ssh_exec"] },
                "wait_ms": { "type": "integer", "minimum": 0, "maximum": 30000 },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 600 },
                "idempotency_key": { "type": "string", "maxLength": 128 }
            },
            "required": ["command"],
            "additionalProperties": false
        }),
        "terminal_poll" => json!({
            "type": "object",
            "properties": {
                "job_id": uuid_str,
                "offset": { "type": "integer", "minimum": 0 },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": 65536 }
            },
            "required": ["job_id"],
            "additionalProperties": false
        }),
        "terminal_stop" => json!({
            "type": "object",
            "properties": { "job_id": uuid_str },
            "required": ["job_id"],
            "additionalProperties": false
        }),
        "terminal_send" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "data": { "type": "string", "maxLength": 4096 },
                "enter": { "type": "boolean" }
            },
            "additionalProperties": false
        }),
        "sftp_list" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "path": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
            },
            "additionalProperties": false
        }),
        "sftp_read" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "path": { "type": "string" },
                "mode": { "type": "string", "enum": ["text", "image"] },
                "start_line": { "type": "integer", "minimum": 1 },
                "max_lines": { "type": "integer", "minimum": 1, "maximum": 2000 },
                "max_bytes": { "type": "integer", "minimum": 1, "maximum": 65536 }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
        "sftp_write" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "path": { "type": "string" },
                "content": { "type": "string", "maxLength": 262144 },
                "overwrite": { "type": "boolean" },
                "expected_mtime": { "type": "integer" },
                "create_parents": { "type": "boolean" }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        }),
        "sftp_manage" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "action": { "type": "string", "enum": ["mkdir", "rename", "chmod", "delete"] },
                "path": { "type": "string" },
                "new_path": { "type": "string" },
                "mode": { "type": "integer", "minimum": 0, "maximum": 4095 }
            },
            "required": ["action", "path"],
            "additionalProperties": false
        }),
        "file_transfer_start" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "protocol": { "type": "string", "enum": ["sftp", "zmodem", "trzsz"] },
                "direction": {
                    "type": "string",
                    "enum": ["upload", "download"],
                    "description": "Use 'upload' to send a local file to the remote host."
                },
                "local_path": {
                    "type": "string",
                    "description": "Absolute local file path."
                },
                "remote_path": {
                    "type": "string",
                    "description": "Destination path on the remote host."
                },
                "overwrite": {
                    "type": "boolean",
                    "description": "Set true to replace an existing remote file. When false, a conflict fails the upload with an actionable error."
                },
                "idempotency_key": { "type": "string", "maxLength": 128 }
            },
            "required": ["direction", "local_path", "remote_path"],
            "additionalProperties": false
        }),
        "file_transfer_control" => json!({
            "type": "object",
            "properties": {
                "transfer_id": {
                    "type": "string",
                    "description": "Transfer id to inspect or cancel. Not required when action is 'list'."
                },
                "action": { "type": "string", "enum": ["status", "list", "cancel"] }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        "remote_metrics" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str
            },
            "additionalProperties": false
        }),
        "remote_system" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "action": { "type": "string", "enum": ["processes", "ports", "process_detail", "signal"] },
                "pid": { "type": "integer", "minimum": 1 },
                "started": { "type": "string" },
                "signal": { "type": "string", "enum": ["TERM", "HUP", "INT", "KILL"] }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        "remote_containers" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str,
                "action": { "type": "string", "enum": ["inventory", "inspect", "logs", "start", "stop", "restart"] },
                "container_id": { "type": "string" },
                "tail": { "type": "integer", "minimum": 1, "maximum": 500 }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        "tunnel_list" => json!({
            "type": "object",
            "properties": {
                "target": target,
                "session_id": uuid_str
            },
            "additionalProperties": false
        }),
        "note_query" => json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["search", "read", "folders", "tags"] },
                "id": uuid_str,
                "query": { "type": "string" },
                "host_id": uuid_str,
                "tag": { "type": "string" },
                "offset": { "type": "integer", "minimum": 0 },
                "max_chars": { "type": "integer", "minimum": 1, "maximum": 8192 }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        "note_edit" => json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["create", "update", "replace", "folder_create"] },
                "id": uuid_str,
                "expected_revision": { "type": "integer", "minimum": 0 },
                "title": { "type": "string" },
                "body": { "type": "string" },
                "old_text": { "type": "string" },
                "new_text": { "type": "string" },
                "folder_id": uuid_str,
                "tags": { "type": "array", "items": { "type": "string" } },
                "linked_host_ids": { "type": "array", "items": uuid_str },
                "name": { "type": "string" },
                "parent_id": uuid_str
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        "snippet_query" => json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "tag": { "type": "string" },
                "folder": { "type": "string" }
            },
            "additionalProperties": false
        }),
        "desktop_screenshot" => json!({
            "type": "object",
            "properties": {
                "session_id": uuid_str,
                "detail": { "type": "string", "enum": ["standard", "high"] },
                "region": {
                    "type": "object",
                    "properties": {
                        "x": { "type": "integer", "minimum": 0, "maximum": 1000 },
                        "y": { "type": "integer", "minimum": 0, "maximum": 1000 },
                        "width": { "type": "integer", "minimum": 1, "maximum": 1000 },
                        "height": { "type": "integer", "minimum": 1, "maximum": 1000 }
                    },
                    "required": ["x", "y", "width", "height"],
                    "additionalProperties": false
                }
            },
            "required": ["session_id"],
            "additionalProperties": false
        }),
        "desktop_act" => json!({
            "type": "object",
            "properties": {
                "session_id": uuid_str,
                "actions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 12,
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": { "type": "string", "enum": ["click", "move", "drag", "scroll", "type", "key", "wait"] },
                            "x": { "type": "integer", "minimum": 0, "maximum": 1000 },
                            "y": { "type": "integer", "minimum": 0, "maximum": 1000 },
                            "to_x": { "type": "integer", "minimum": 0, "maximum": 1000 },
                            "to_y": { "type": "integer", "minimum": 0, "maximum": 1000 },
                            "button": { "type": "string", "enum": ["left", "middle", "right"] },
                            "count": { "type": "integer", "minimum": 1, "maximum": 3 },
                            "dx": { "type": "integer" },
                            "dy": { "type": "integer" },
                            "text": { "type": "string" },
                            "key": { "type": "string" },
                            "ms": { "type": "integer", "minimum": 10, "maximum": 5000 }
                        },
                        "required": ["type"],
                        "additionalProperties": false
                    }
                },
                "settle_ms": { "type": "integer", "minimum": 0, "maximum": 3000 },
                "detail": { "type": "string", "enum": ["standard", "high"] },
                "screenshot": { "type": "boolean" }
            },
            "required": ["session_id", "actions"],
            "additionalProperties": false
        }),
        _ => json!({ "type": "object", "properties": {}, "additionalProperties": true }),
    }
}

fn tool_to_json(spec: &ToolSpec) -> Value {
    json!({
        "name": spec.name,
        "description": spec.description,
        "inputSchema": tool_schema(spec.name),
        "annotations": {
            "readOnlyHint": spec.read_only_hint,
            "destructiveHint": spec.destructive_hint,
            "idempotentHint": spec.idempotent_hint,
            "openWorldHint": spec.open_world_hint
        }
    })
}

pub fn static_resources_json(headless: bool) -> Vec<Value> {
    let mut list = Vec::new();
    if !headless {
        list.push(json!({
            "uri": "pipit://sessions",
            "name": "Authorized Live Sessions",
            "description": "JSON list of active PipitTerm sessions authorized for MCP.",
            "mimeType": "application/json"
        }));
    }
    list.push(json!({
        "uri": "pipit://hosts",
        "name": "Authorized Saved Hosts",
        "description": "Safe metadata directory of saved hosts opened to MCP.",
        "mimeType": "application/json"
    }));
    list
}

pub fn resource_templates_json(headless: bool) -> Vec<Value> {
    let mut list = Vec::new();
    if !headless {
        list.push(json!({
            "uriTemplate": "pipit://sessions/{id}/screen",
            "name": "Session Visible Screen",
            "description": "Redacted plain text of the visible terminal viewport.",
            "mimeType": "text/plain"
        }));
        list.push(json!({
            "uriTemplate": "pipit://sessions/{id}/blocks/latest",
            "name": "Session Latest Command Blocks",
            "description": "Latest 10 OSC 133 structured command blocks with exit codes and redacted output.",
            "mimeType": "application/json"
        }));
    }
    list.push(json!({
        "uriTemplate": "pipit://notes/{id}",
        "name": "Workspace Note Body",
        "description": "Markdown body of a host-linked workspace note.",
        "mimeType": "text/markdown"
    }));
    list
}

pub fn initialize_result(suggested_version: &str, supports_list_changed: bool) -> Value {
    let version = PROTOCOL_VERSIONS
        .iter()
        .copied()
        .find(|&v| v == suggested_version)
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {
            "tools": { "listChanged": supports_list_changed },
            "resources": { "subscribe": false, "listChanged": false }
        },
        "serverInfo": {
            "name": "pipit-term",
            "title": "PipitTerm",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": MCP_INSTRUCTIONS
    })
}

pub fn jsonrpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

pub fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

pub fn sanitize_id(value: &Value) -> Value {
    if value.is_null() || value.is_number() || value.is_string() {
        value.clone()
    } else {
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialization_displays_the_brand_and_preserves_the_service_identity() {
        let result = initialize_result(PROTOCOL_VERSIONS[0], true);
        assert_eq!(result["serverInfo"]["name"], "pipit-term");
        assert_eq!(result["serverInfo"]["title"], "PipitTerm");
        assert_eq!(result["capabilities"]["tools"]["listChanged"], true);
    }

    #[test]
    fn tool_catalog_has_all_26_or_24_specs_and_filters_by_access_level() {
        assert_eq!(ALL_TOOLS.len(), 26);
        let full = visible_tools_json(McpAccessLevel::AskEveryTime, false);
        assert_eq!(full.len(), 26);
        let ro = visible_tools_json(McpAccessLevel::ReadOnly, false);
        assert!(
            ro.iter()
                .all(|t| t["name"] != "terminal_exec" && t["name"] != "sftp_write")
        );
        let headless = visible_tools_json(McpAccessLevel::AllowAll, true);
        assert!(
            headless
                .iter()
                .all(|t| t["name"] != "desktop_act" && t["name"] != "terminal_send")
        );
    }

    #[test]
    fn legacy_tool_aliases_map_to_new_names() {
        let (name, args) =
            normalize_legacy_tool_call("read_output", json!({"session_id": "abc", "lines": 50}));
        assert_eq!(name, "terminal_read");
        assert_eq!(args["scope"], "scrollback");
    }
}
