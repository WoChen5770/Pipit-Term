use std::ffi::OsString;
use std::path::PathBuf;

use pipit_core::ai_settings::McpHeadlessMode;
use pipit_core::default_settings_path;
use pipit_vault::default_vault_path;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};

use crate::{HeadlessConfig, descriptor_path, jsonrpc_error, read_frame, response, run_headless};

enum CliCommand {
    StdioIpc { descriptor: PathBuf },
    StdioHttpBridge { url: String },
    HeadlessServe(HeadlessConfig),
    Help,
}

fn parse_args<I>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(CliCommand::StdioIpc {
            descriptor: descriptor_path(&default_settings_path()),
        });
    };

    let first_str = first.to_string_lossy();
    if first_str == "-h" || first_str == "--help" {
        return Ok(CliCommand::Help);
    }

    if first_str == "serve" {
        let mut mode = McpHeadlessMode::ReadOnly;
        let mut host_filters = Vec::new();
        let mut settings_path = default_settings_path();
        let mut vault_path = default_vault_path();

        while let Some(arg) = args.next() {
            let flag = arg.to_string_lossy();
            match flag.as_ref() {
                "-h" | "--help" => return Ok(CliCommand::Help),
                "--mode" => {
                    let val = args
                        .next()
                        .ok_or("Missing value for --mode (read-only | low-risk | allow-all)")?;
                    mode = match val.to_string_lossy().as_ref() {
                        "read-only" | "read_only" | "observe" => McpHeadlessMode::ReadOnly,
                        "low-risk" | "low_risk" | "low-risk-commands" | "commands"
                        | "safe-write" => McpHeadlessMode::LowRiskCommands,
                        "allow-all" | "allow_all" | "full" => McpHeadlessMode::AllowAll,
                        other => {
                            return Err(format!(
                                "Unknown --mode '{other}'. Expected read-only, low-risk, or allow-all."
                            ));
                        }
                    };
                }
                "--host" => {
                    let val = args.next().ok_or("Missing value for --host")?;
                    host_filters.push(val.to_string_lossy().into_owned());
                }
                "--transfer-root" => {
                    // Accepted for backwards compatibility; all local directories are now allowed.
                    let _ = args.next().ok_or("Missing value for --transfer-root")?;
                }
                "--settings" => {
                    let val = args.next().ok_or("Missing value for --settings")?;
                    settings_path = PathBuf::from(val);
                }
                "--vault" => {
                    let val = args.next().ok_or("Missing value for --vault")?;
                    vault_path = PathBuf::from(val);
                }
                other => return Err(format!("Unknown serve flag: {other}")),
            }
        }

        return Ok(CliCommand::HeadlessServe(HeadlessConfig {
            mode,
            host_filters,
            settings_path,
            vault_path,
        }));
    }

    let mut descriptor = descriptor_path(&default_settings_path());
    let mut url: Option<String> = None;
    let mut pending: Vec<OsString> = vec![first];
    pending.extend(args);
    let mut iter = pending.into_iter();
    while let Some(arg) = iter.next() {
        let flag = arg.to_string_lossy();
        match flag.as_ref() {
            "--descriptor" => {
                let val = iter.next().ok_or("Missing value for --descriptor")?;
                descriptor = PathBuf::from(val);
            }
            "--url" => {
                let val = iter.next().ok_or("Missing value for --url")?;
                url = Some(val.to_string_lossy().into_owned());
            }
            "-h" | "--help" => return Ok(CliCommand::Help),
            other => return Err(format!("Unknown argument: {other}")),
        }
    }

    if let Some(url) = url {
        Ok(CliCommand::StdioHttpBridge { url })
    } else {
        Ok(CliCommand::StdioIpc { descriptor })
    }
}

fn print_help() {
    eprintln!(
        "pipit-mcp — Pipit Term MCP bridge & headless server\n\n\
         USAGE:\n\
         \tpipit-mcp [--descriptor <path>]               Stdio bridge to running Pipit Term IPC\n\
         \tpipit-mcp --url <http://127.0.0.1:19222/mcp>  Stdio bridge to Streamable HTTP (reads PIPIT_MCP_TOKEN)\n\
         \tpipit-mcp serve [OPTIONS]                     Headless direct-connect MCP server\n\n\
         SERVE OPTIONS:\n\
         \t--mode <read-only|low-risk|allow-all>         Requested ceiling (clamped by settings.json)\n\
         \t--host <uuid-or-name>                         Narrow authorized hosts (repeatable)\n\
         \t--settings <path>                             Override settings.json path\n\
         \t--vault <path>                                Override vault.db path"
    );
}

async fn run_stdio_ipc(descriptor: PathBuf) -> Result<(), String> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    while let Some(frame) = read_frame(&mut stdin)
        .await
        .map_err(|e| format!("stdin read failed: {e}"))?
    {
        if let Some(reply) = response(&frame, &descriptor).await {
            let mut bytes = serde_json::to_vec(&reply).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            stdout
                .write_all(&bytes)
                .await
                .map_err(|e| format!("stdout write failed: {e}"))?;
            stdout
                .flush()
                .await
                .map_err(|e| format!("stdout flush failed: {e}"))?;
        }
    }
    Ok(())
}

async fn run_stdio_http_bridge(url: String) -> Result<(), String> {
    let token = std::env::var("PIPIT_MCP_TOKEN").unwrap_or_default();
    if token.is_empty() {
        return Err(
            "PIPIT_MCP_TOKEN environment variable is required for --url bridge mode".into(),
        );
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let mut session_id: Option<String> = None;
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();

    while let Some(frame) = read_frame(&mut stdin)
        .await
        .map_err(|e| format!("stdin read failed: {e}"))?
    {
        let mut req = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(ref sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = match req.body(frame).send().await {
            Ok(r) => r,
            Err(err) => {
                let err_json = jsonrpc_error(
                    Value::Null,
                    -32000,
                    &format!("Bridge HTTP request failed: {err}"),
                );
                write_json_line(&mut stdout, &err_json).await?;
                continue;
            }
        };
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
        {
            session_id = Some(sid.to_owned());
        }
        let status = resp.status();
        let body = resp.bytes().await.unwrap_or_default();
        if status.as_u16() == 202 || body.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_slice::<Value>(&body) {
            write_json_line(&mut stdout, &val).await?;
        }
    }
    Ok(())
}

async fn write_json_line(stdout: &mut tokio::io::Stdout, value: &Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    stdout
        .write_all(&bytes)
        .await
        .map_err(|e| format!("stdout write failed: {e}"))?;
    stdout
        .flush()
        .await
        .map_err(|e| format!("stdout flush failed: {e}"))?;
    Ok(())
}

pub fn run_cli<I>(args: I) -> i32
where
    I: IntoIterator<Item = OsString>,
{
    let command = match parse_args(args) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("pipit-mcp: {err}");
            return 2;
        }
    };

    if matches!(command, CliCommand::Help) {
        print_help();
        return 0;
    }

    if let Err(error) = pipit_updater::hold_application_lock() {
        eprintln!("pipit-mcp: could not acquire application maintenance lock: {error}");
        return 1;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("pipit-mcp: failed to initialize runtime: {err}");
            return 1;
        }
    };

    let result = runtime.block_on(async move {
        match command {
            CliCommand::Help => Ok(()),
            CliCommand::StdioIpc { descriptor } => run_stdio_ipc(descriptor).await,
            CliCommand::StdioHttpBridge { url } => run_stdio_http_bridge(url).await,
            CliCommand::HeadlessServe(cfg) => run_headless(cfg).await,
        }
    });

    if let Err(err) = result {
        eprintln!("pipit-mcp: {err}");
        return 1;
    }
    0
}
