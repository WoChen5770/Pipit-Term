use std::path::Path;

use base64::Engine as _;
use pipit_core::ai_settings::{McpClientExport, McpExportTransport, McpHeadlessMode};
use rand::RngCore;
use serde_json::json;

/// Generate a cryptographically random 256-bit URL-safe Bearer token.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!(
        "pterm_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

/// Mask a Bearer token for UI preview while keeping short prefix/suffix hints.
pub fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 14 {
        return "••••••••••••".to_owned();
    }
    let prefix: String = chars[..10].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••••••••••••••{suffix}")
}

pub fn endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// Export a ready-to-paste client configuration snippet for any supported MCP client.
pub fn export_client_config(
    client: McpClientExport,
    transport: McpExportTransport,
    port: u16,
    token: &str,
    masked: bool,
    binary: &Path,
    headless_mode: McpHeadlessMode,
) -> String {
    let bin = binary.to_string_lossy();
    let display_token = if masked {
        mask_token(token)
    } else {
        token.to_owned()
    };
    let url = endpoint_url(port);

    match transport {
        McpExportTransport::Headless => {
            let mode = match headless_mode {
                McpHeadlessMode::ReadOnly => "read_only",
                McpHeadlessMode::LowRiskCommands => "low_risk_commands",
                McpHeadlessMode::AllowAll => "allow_all",
            };
            match client {
                McpClientExport::Codex => format!(
                    "[mcp_servers.pipit-term-headless]\ncommand = {}\nargs = [\"serve\", \"--mode\", \"{mode}\"]\n",
                    json!(bin)
                ),
                McpClientExport::VsCode => serde_json::to_string_pretty(&json!({
                    "servers": {
                        "pipit-term-headless": {
                            "type": "stdio",
                            "command": bin,
                            "args": ["serve", "--mode", mode]
                        }
                    }
                }))
                .unwrap_or_default(),
                _ => serde_json::to_string_pretty(&json!({
                    "mcpServers": {
                        "pipit-term-headless": {
                            "command": bin,
                            "args": ["serve", "--mode", mode]
                        }
                    }
                }))
                .unwrap_or_default(),
            }
        }
        McpExportTransport::Stdio => match client {
            McpClientExport::Codex => {
                format!(
                    "[mcp_servers.pipit-term]\ncommand = {}\nargs = []\n",
                    json!(bin)
                )
            }
            McpClientExport::VsCode => serde_json::to_string_pretty(&json!({
                "servers": {
                    "pipit-term": {
                        "type": "stdio",
                        "command": bin,
                        "args": []
                    }
                }
            }))
            .unwrap_or_default(),
            _ => serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "pipit-term": {
                        "command": bin,
                        "args": []
                    }
                }
            }))
            .unwrap_or_default(),
        },
        McpExportTransport::Http => {
            let auth = format!("Bearer {display_token}");
            match client {
                McpClientExport::Codex => format!(
                    "[mcp_servers.pipit-term]\nurl = {}\nhttp_headers = {{ Authorization = {} }}\n",
                    json!(url),
                    json!(auth)
                ),
                McpClientExport::ClaudeCode => format!(
                    "claude mcp add --transport http --header \"Authorization: {auth}\" pipit-term {url}"
                ),
                McpClientExport::Cursor => serde_json::to_string_pretty(&json!({
                    "mcpServers": {
                        "pipit-term": {
                            "url": url,
                            "headers": { "Authorization": auth }
                        }
                    }
                }))
                .unwrap_or_default(),
                McpClientExport::VsCode => serde_json::to_string_pretty(&json!({
                    "servers": {
                        "pipit-term": {
                            "type": "http",
                            "url": url,
                            "headers": { "Authorization": auth }
                        }
                    }
                }))
                .unwrap_or_default(),
                McpClientExport::Windsurf => serde_json::to_string_pretty(&json!({
                    "mcpServers": {
                        "pipit-term": {
                            "serverUrl": url,
                            "headers": { "Authorization": auth }
                        }
                    }
                }))
                .unwrap_or_default(),
                McpClientExport::OpenCode => serde_json::to_string_pretty(&json!({
                    "mcp": {
                        "pipit-term": {
                            "type": "remote",
                            "url": url,
                            "enabled": true,
                            "oauth": false,
                            "headers": { "Authorization": auth }
                        }
                    }
                }))
                .unwrap_or_default(),
                McpClientExport::CherryStudio => serde_json::to_string_pretty(&json!({
                    "mcpServers": {
                        "pipit-term": {
                            "name": "PipitTerm",
                            "type": "streamableHttp",
                            "baseUrl": url,
                            "headers": { "Authorization": auth }
                        }
                    }
                }))
                .unwrap_or_default(),
                McpClientExport::GenericHttp => format!(
                    "Endpoint: {url}\nTransport: Streamable HTTP (POST / GET SSE / DELETE)\nHeader: Authorization: {auth}\n"
                ),
            }
        }
    }
}

/// Legacy helper retained for existing callers.
pub fn config_snippets(binary: &Path) -> (String, String) {
    let codex = export_client_config(
        McpClientExport::Codex,
        McpExportTransport::Stdio,
        19222,
        "",
        false,
        binary,
        McpHeadlessMode::ReadOnly,
    );
    let json = export_client_config(
        McpClientExport::Cursor,
        McpExportTransport::Stdio,
        19222,
        "",
        false,
        binary,
        McpHeadlessMode::ReadOnly,
    );
    (codex, json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdio_exports_use_the_new_bundle_path_and_keep_service_ids_and_modes() {
        let binary = Path::new("/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp");
        for client in [McpClientExport::Cursor, McpClientExport::VsCode] {
            for transport in [McpExportTransport::Stdio, McpExportTransport::Headless] {
                let config = export_client_config(
                    client,
                    transport,
                    19222,
                    "fixture-token",
                    false,
                    binary,
                    McpHeadlessMode::ReadOnly,
                );
                let config: serde_json::Value = serde_json::from_str(&config).unwrap();
                let servers = if client == McpClientExport::VsCode {
                    &config["servers"]
                } else {
                    &config["mcpServers"]
                };
                let (service, args) = if transport == McpExportTransport::Headless {
                    (
                        "pipit-term-headless",
                        json!(["serve", "--mode", "read_only"]),
                    )
                } else {
                    ("pipit-term", json!([]))
                };
                assert_eq!(
                    servers[service]["command"],
                    binary.to_string_lossy().as_ref()
                );
                assert_eq!(servers[service]["args"], args);
            }
        }
    }

    #[test]
    fn generates_long_tokens_and_masks_previews() {
        let tok = generate_token();
        assert!(tok.len() >= 40);
        let masked = mask_token(&tok);
        assert!(!masked.contains(&tok[12..24]));
        let cfg = export_client_config(
            McpClientExport::Codex,
            McpExportTransport::Http,
            19222,
            &tok,
            true,
            Path::new("/Applications/PipitTerm.app/Contents/MacOS/pipit-mcp"),
            McpHeadlessMode::ReadOnly,
        );
        assert!(cfg.contains("http://127.0.0.1:19222/mcp"));
        assert!(!cfg.contains(&tok));
    }
}
