use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::MAX_FRAME;
use crate::protocol::{
    McpCall, McpCallOutput, initialize_result, jsonrpc_error, jsonrpc_ok,
    normalize_legacy_tool_call, sanitize_id,
};

#[derive(Serialize, Deserialize)]
struct Descriptor {
    endpoint: String,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct IpcRequest {
    token: String,
    call: McpCall,
}

pub struct Incoming {
    pub call: McpCall,
    pub reply: oneshot::Sender<Result<McpCallOutput, String>>,
}

pub fn descriptor_path(settings: &Path) -> PathBuf {
    settings.with_file_name("mcp-endpoint.json")
}

pub struct IpcServer {
    cancel: CancellationToken,
}

pub type Server = IpcServer;

impl IpcServer {
    pub fn start(
        path: PathBuf,
        runtime: &Handle,
        events: mpsc::Sender<Incoming>,
    ) -> io::Result<Self> {
        let cancel = CancellationToken::new();
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        #[cfg(unix)]
        let (listener, endpoint, directory) = {
            use std::os::unix::fs::PermissionsExt;
            let directory = tempfile::Builder::new().prefix("pipit-mcp-").tempdir()?;
            let endpoint = directory.path().join("rpc.sock");
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
            let guard = runtime.enter();
            let listener = tokio::net::UnixListener::bind(&endpoint)?;
            drop(guard);
            std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600))?;
            (listener, endpoint.to_string_lossy().into_owned(), directory)
        };
        #[cfg(windows)]
        let (listener, endpoint) = {
            let endpoint = format!(r"\\.\pipe\pipit-term-{}", Uuid::new_v4().simple());
            let guard = runtime.enter();
            let listener = pipe(&endpoint, true)?;
            drop(guard);
            (listener, endpoint)
        };
        save_descriptor(
            &path,
            &Descriptor {
                endpoint: endpoint.clone(),
                token: token.clone(),
            },
        )?;
        let state = Arc::new(Listener {
            cancel: cancel.clone(),
            request_slots: Semaphore::new(32),
            token,
            events,
        });
        runtime.spawn(async move {
            #[cfg(unix)]
            {
                let _directory = directory;
                loop {
                    let stream = tokio::select! {
                        _ = state.cancel.cancelled() => break,
                        connection = listener.accept() => connection.map(|(stream, _)| stream),
                    };
                    let stream = match stream {
                        Ok(stream) => stream,
                        Err(err) => {
                            tracing::warn!("MCP IPC listener accept error: {err}");
                            tokio::select! {
                                _ = state.cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                            }
                        }
                    };
                    accept(state.clone(), stream);
                }
            }
            #[cfg(windows)]
            {
                let mut server = listener;
                loop {
                    tokio::select! {
                        _ = state.cancel.cancelled() => break,
                        result = server.connect() => if result.is_err() { break; },
                    }
                    let Ok(next) = pipe(&endpoint, false) else {
                        break;
                    };
                    accept(state.clone(), std::mem::replace(&mut server, next));
                }
            }
            state.cancel.cancel();
            if load_descriptor(&path).is_ok_and(|active| active.token == state.token) {
                let _ = std::fs::remove_file(&path);
            }
        });
        Ok(Self { cancel })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Listener {
    cancel: CancellationToken,
    request_slots: Semaphore,
    token: String,
    events: mpsc::Sender<Incoming>,
}

fn accept(state: Arc<Listener>, stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) {
    tokio::spawn(async move {
        let Ok(_slot) = state.request_slots.try_acquire() else {
            return;
        };
        tokio::select! {
            _ = state.cancel.cancelled() => {},
            _ = tokio::time::timeout(Duration::from_secs(300), exchange(stream, &state)) => {},
        }
    });
}

async fn exchange(stream: impl AsyncRead + AsyncWrite + Unpin, state: &Listener) -> io::Result<()> {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let result = match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut reader)).await {
        Ok(Ok(Some(data))) => match serde_json::from_slice::<IpcRequest>(&data) {
            Ok(data) if equal_token(&data.token, &state.token) => {
                let (reply, result) = oneshot::channel();
                match state.events.try_send(Incoming {
                    call: data.call,
                    reply,
                }) {
                    Ok(()) => tokio::select! {
                        data = result => data.unwrap_or_else(|_| Err("MCP request was cancelled".into())),
                        _ = reader.fill_buf() => return Err(io::Error::other("MCP client disconnected")),
                    },
                    Err(_) => Err("MCP host is busy".into()),
                }
            }
            _ => Err("MCP authentication failed".into()),
        },
        _ => return Err(io::Error::other("Invalid MCP frame")),
    };
    send(&mut writer, &result).await
}

pub fn equal_token(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .as_bytes()
            .iter()
            .zip(right.as_bytes())
            .fold(0, |diff, (&a, &b)| diff | (a ^ b))
            == 0
}

fn save_descriptor(path: &Path, descriptor: &Descriptor) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer(&mut temp, descriptor)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn load_descriptor(path: &Path) -> io::Result<Descriptor> {
    let file = std::fs::File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("MCP endpoint descriptor is not private"));
        }
    }
    if file.metadata()?.len() > 8192 {
        return Err(io::Error::other("Invalid MCP descriptor"));
    }
    Ok(serde_json::from_reader(file)?)
}

#[cfg(windows)]
fn pipe(name: &str, first: bool) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .create(name)
}

pub async fn call(path: &Path, call: McpCall) -> Result<McpCallOutput, String> {
    let descriptor = load_descriptor(path)
        .map_err(|_| "MCP is disabled or Pipit Term is not running".to_owned())?;
    tokio::time::timeout(Duration::from_secs(290), async {
        #[cfg(unix)]
        let stream = tokio::net::UnixStream::connect(&descriptor.endpoint)
            .await
            .map_err(|_| "MCP is disabled or Pipit Term is not running".to_owned())?;
        #[cfg(windows)]
        let stream = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&descriptor.endpoint)
            .map_err(|_| "MCP is disabled or the named pipe is unavailable".to_owned())?;
        let (read, mut write) = tokio::io::split(stream);
        let data = IpcRequest {
            token: descriptor.token,
            call,
        };
        send(&mut write, &data)
            .await
            .map_err(|_| "MCP connection was interrupted".to_owned())?;
        let mut read = BufReader::new(read);
        let result = read_frame(&mut read)
            .await
            .map_err(|_| "Invalid MCP host response".to_owned())?
            .ok_or_else(|| "MCP connection was closed".to_owned())?;
        serde_json::from_slice::<Result<McpCallOutput, String>>(&result)
            .map_err(|_| "Invalid MCP host response".to_owned())?
    })
    .await
    .map_err(|_| "MCP request timed out".to_owned())?
}

/// Handle one JSON-RPC stdio frame by forwarding tool/resource operations over local IPC.
pub async fn response(frame: &[u8], descriptor: &Path) -> Option<Value> {
    let input: Value = match serde_json::from_slice(frame) {
        Ok(value) => value,
        Err(_) => return Some(jsonrpc_error(Value::Null, -32700, "Parse error")),
    };
    if input["jsonrpc"] != "2.0" || !input["method"].is_string() {
        return Some(jsonrpc_error(
            sanitize_id(&input["id"]),
            -32600,
            "Invalid Request",
        ));
    }
    let id = input.get("id")?.clone();
    if !id.is_null() && !id.is_number() && !id.is_string() {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let result = match input["method"].as_str() {
        Some("initialize") => {
            let suggested = input["params"]["protocolVersion"]
                .as_str()
                .unwrap_or_default();
            initialize_result(suggested, false)
        }
        Some("ping") => json!({}),
        Some("tools/list") => match call(descriptor, McpCall::ListTools).await {
            Ok(out) => serde_json::from_str::<Value>(
                out.content
                    .first()
                    .and_then(|b| match b {
                        crate::protocol::McpContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .unwrap_or("{\"tools\":[]}"),
            )
            .unwrap_or_else(|_| json!({"tools": []})),
            Err(_) => json!({
                "tools": crate::protocol::visible_tools_json(
                    pipit_core::ai_settings::McpAccessLevel::AskEveryTime,
                    false
                )
            }),
        },
        Some("tools/call") => {
            let Some(raw_name) = input["params"]["name"].as_str() else {
                return Some(jsonrpc_error(id, -32602, "Missing tool name"));
            };
            let raw_args = input["params"]
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (name, arguments) = normalize_legacy_tool_call(raw_name, raw_args);
            match call(
                descriptor,
                McpCall::CallTool {
                    name,
                    arguments,
                    client_name: Some("Stdio Client".into()),
                    mcp_session_id: None,
                },
            )
            .await
            {
                Ok(out) => out.to_mcp_result(),
                Err(reason) => McpCallOutput::error(reason).to_mcp_result(),
            }
        }
        Some("resources/list") => match call(descriptor, McpCall::ListResources).await {
            Ok(out) => parse_json_output(out, json!({"resources": []})),
            Err(_) => json!({"resources": crate::protocol::static_resources_json(false)}),
        },
        Some("resources/templates/list") => {
            match call(descriptor, McpCall::ListResourceTemplates).await {
                Ok(out) => parse_json_output(out, json!({"resourceTemplates": []})),
                Err(_) => {
                    json!({"resourceTemplates": crate::protocol::resource_templates_json(false)})
                }
            }
        }
        Some("resources/read") => {
            let Some(uri) = input["params"]["uri"].as_str() else {
                return Some(jsonrpc_error(id, -32602, "Missing resource uri"));
            };
            match call(
                descriptor,
                McpCall::ReadResource {
                    uri: uri.to_owned(),
                    client_name: Some("Stdio Client".into()),
                    mcp_session_id: None,
                },
            )
            .await
            {
                Ok(out) => parse_json_output(out, json!({"contents": []})),
                Err(reason) => return Some(jsonrpc_error(id, -32002, &reason)),
            }
        }
        _ => return Some(jsonrpc_error(id, -32601, "Method not found")),
    };
    Some(jsonrpc_ok(id, result))
}

fn parse_json_output(out: McpCallOutput, fallback: Value) -> Value {
    out.content
        .first()
        .and_then(|b| match b {
            crate::protocol::McpContentBlock::Text { text } => serde_json::from_str(text).ok(),
            _ => None,
        })
        .unwrap_or(fallback)
}

async fn send(writer: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> io::Result<()> {
    let mut data = serde_json::to_vec(value)?;
    if data.len() + 1 > MAX_FRAME {
        return Err(io::Error::other("MCP frame is too large"));
    }
    data.push(b'\n');
    writer.write_all(&data).await?;
    writer.flush().await
}

pub async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    let n = reader
        .take(MAX_FRAME as u64)
        .read_until(b'\n', &mut frame)
        .await?;
    if n == 0 {
        return Ok(None);
    }
    if frame.last() != Some(&b'\n') {
        return Err(io::Error::other(
            "MCP frame exceeds the limit or is incomplete",
        ));
    }
    Ok(Some(frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ipc_authentication_and_disable_are_enforced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mcp.json");
        assert!(
            call(&path, McpCall::ListTools)
                .await
                .unwrap_err()
                .contains("disabled")
        );
        let (tx, mut events) = mpsc::channel(4);
        let server = IpcServer::start(path.clone(), &Handle::current(), tx).unwrap();
        let saved = load_descriptor(&path).unwrap();
        save_descriptor(
            &path,
            &Descriptor {
                token: "wrong token".into(),
                endpoint: saved.endpoint.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            call(&path, McpCall::ListTools).await.unwrap_err(),
            "MCP authentication failed"
        );
        assert!(events.try_recv().is_err());
        save_descriptor(&path, &saved).unwrap();
        let listen = async {
            let message = events.recv().await.unwrap();
            assert!(matches!(message.call, McpCall::ListTools));
            message
                .reply
                .send(Ok(McpCallOutput::json(&json!({"tools": []}))))
                .unwrap();
        };
        let (value, ()) = tokio::join!(call(&path, McpCall::ListTools), listen);
        assert!(!value.unwrap().is_error);
        drop(server);
        tokio::time::timeout(Duration::from_secs(1), async {
            while path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(call(&path, McpCall::ListTools).await.is_err());
    }
}
