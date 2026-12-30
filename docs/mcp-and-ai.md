# MCP Server & AI Assistant Guide

English · [简体中文](zh/mcp-and-ai.md) · [Back to README](../README.md)

PipitTerm integrates AI across two complementary surfaces—an **in-app AI Assistant** for interactive troubleshooting and a **native 26-tool Model Context Protocol (MCP) server** so external coding agents can operate authorized infrastructure under strict safety guardrails.

---

## In-App AI Assistant

Open the AI Assistant directly from the top-right title bar (beside **MCP Tasks**), both from active sessions and from the Hosts Home view.

- **Multi-Provider Management**: Configure multiple providers across **OpenAI Chat / Compatible**, **OpenAI Responses**, **Anthropic**, **Gemini**, **DeepSeek**, and local **Ollama**. Discover remote models, toggle enabled models per provider, and configure system/direct/custom proxies, timeouts, and custom HTTP headers.
- **Encrypted Secret Storage**: Provider API keys and custom headers are stored inside the Argon2id + AES-256-GCM Vault and automatically purged if a provider is removed.
- **Multi-Tab Conversations**: Run parallel chat tabs scoped to the active terminal session (or standalone chats without a linked terminal), with an **All Chats** overflow menu for switching across hosts.

---

## Defense-in-Depth Safety Model

Both the built-in AI Assistant and the MCP bridge enforce the same local security controls:

1. **Automatic Secret Redaction**: Terminal output, file reads, container logs, and audit entries are scrubbed for private keys, tokens, and credential patterns before leaving the machine.
2. **Four-Tier Risk Classification**: Commands are scored from `Low` to `Critical` before execution.
3. **Host-Scoped Authorization & Policies**: Choose exactly which saved hosts and sessions MCP may access, paired with four workspace policies:
   - **Read-Only**: Observe output, files, metrics, and metadata only.
   - **Ask Every Time**: Queue every mutating or execution call for explicit user approval in **MCP Tasks**.
   - **AI Auto-Approve**: Automatically permit low-risk operations while escalating risky commands for review.
   - **Allow All**: Execute without interactive prompts on explicitly authorized hosts.
4. **Local Audit Logs**: Retain structured local audit trails recording the caller, target host/session, redacted command, and outcome.

---

## MCP Tool Reference (26 Tools)

| Category | Tool | Capability |
| :--- | :--- | :--- |
| **Core** | `list_sessions` | List authorized live terminal, desktop, and file sessions with protocols and capabilities. |
| | `list_hosts` | List MCP-authorized saved hosts (safe metadata only—never exposes passwords, keys, or TOTP secrets). |
| | `session_open` | Open or reuse an authorized saved host session (`mode='reuse_or_create'`, supports `idempotency_key`). |
| | `tool_output_read` | Read byte ranges from retained redacted large tool outputs by `output_id` (10-minute TTL). |
| **Terminal** | `terminal_read` | Read redacted visible screen, scrollback buffer, or structured OSC 133 command blocks. |
| | `terminal_exec` | Run one command (`inline_pty` on live sessions or `ssh_exec` on saved hosts); transitions to a `job_id` if still running past `wait_ms`. |
| | `terminal_exec_many` | Run the same command concurrently across 2–16 authorized sessions/hosts with a single aggregated approval. |
| | `terminal_start` | Start a long-running background command and return `job_id` immediately. |
| | `terminal_poll` | Read incremental redacted output since an offset and inspect job state (`running`, `exit_confirmed`, `unknown`). |
| | `terminal_stop` | Send an interrupt/stop signal to a running background job. |
| | `terminal_send` | Send raw bytes or control keys (e.g., Ctrl-C `\u0003`, bare Enter) to a live terminal, Serial, or Telnet console. |
| **Files & Transfers** | `sftp_list` | List remote directory entries with type, size, permissions, and mtime. |
| | `sftp_read` | Read redacted UTF-8 text files (up to 64 KiB) or static PNG/JPEG/WebP images (up to 1 MiB as inline MCP images). |
| | `sftp_write` | Write UTF-8 text files (up to 256 KiB) with optional `expected_mtime` optimistic concurrency check. |
| | `sftp_manage` | Manage remote paths over SFTP (`mkdir`, `rename`, `chmod`, `delete`). |
| | `file_transfer_start` | Start a streaming SFTP upload or download (accepts any absolute local path; rejects relative paths, directories, and symlinks). |
| | `file_transfer_control` | Check progress, list recent transfers, or cancel an active transfer by `transfer_id`. |
| **Remote Ops** | `remote_metrics` | Read structured CPU, memory, disk, network, and GPU/NPU accelerator telemetry. |
| | `remote_system` | Query remote processes, listening ports, process details, or send guarded signals (`TERM`/`HUP`/`KILL` with stale-PID protection). |
| | `remote_containers` | Inspect Docker/Podman containers, details, redacted logs, or perform `start`/`stop`/`restart`. |
| | `tunnel_list` | List configured SSH port-forwarding rules (Local, Remote, Dynamic) and live tunnel states. |
| **Workspace** | `note_query` | Search or read host-linked Markdown notes, folders, and tags (returns revision metadata). |
| | `note_edit` | Create, update, or replace workspace notes (requires `expected_revision` on edits). |
| | `snippet_query` | Search saved command snippets and folders by query or tag. |
| **Remote Desktop** | `desktop_screenshot` | Capture a screenshot from an authorized RDP or VNC session (0..1000 normalized region, standard/high detail). |
| | `desktop_act` | Run 1–12 mouse/keyboard steps using 0..1000 coordinates; aborts immediately if human takeover is detected. |

---

## Connecting MCP Clients

Enable the local bridge under **Preferences → MCP Service**. PipitTerm exposes a loopback Streamable HTTP server at `http://127.0.0.1:19222/mcp` protected by a rotatable 256-bit Bearer token, and generates one-click config snippets for **Claude Code**, **Codex CLI**, **Cursor**, **VS Code**, **Windsurf**, and **OpenCode**.

### Claude Code (Streamable HTTP)

```bash
claude mcp add --transport http \
  --header "Authorization: Bearer <your-pipit-token>" \
  pipit-term http://127.0.0.1:19222/mcp
```

### Codex CLI (`~/.codex/config.toml`)

```toml
[mcp_servers.pipit-term]
url = "http://127.0.0.1:19222/mcp"
http_headers = { Authorization = "Bearer <your-pipit-token>" }
```

### Cursor / VS Code / Windsurf / Claude Desktop (Stdio Bridge)

```json
{
  "mcpServers": {
    "pipit-term": {
      "command": "/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp",
      "args": []
    }
  }
}
```

### Headless Server Mode (`pipit-mcp serve`)

Run `pipit-mcp` without launching the desktop GUI for CI/automation or CLI-only workflows:

```json
{
  "mcpServers": {
    "pipit-term-headless": {
      "command": "/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp",
      "args": ["serve", "--mode", "read-only"]
    }
  }
}
```

The stdio examples use the macOS helper path. On Windows, use `pipit-mcp.exe` from the actual PipitTerm installation directory or export the configuration from Preferences.

Supported `serve` flags:

- `--mode <read-only | low-risk | allow-all>`: Execution safety tier (`read_only`, `low_risk_commands`, and `allow_all` aliases are also accepted).
- `--host <filter>`: Restrict headless access to matching host IDs/names (repeatable).
- `--settings <path>` / `--vault <path>`: Override default settings or Vault database locations.

> [!NOTE]
> Interactive GUI-only tools (`terminal_read`, `terminal_send`, `session_open`, `desktop_screenshot`, `desktop_act`) require a running desktop workbench and are unavailable in headless mode.
