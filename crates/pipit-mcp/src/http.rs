use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, SemaphorePermit, broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::ipc::Incoming;
use crate::protocol::{
    McpCall, McpCallOutput, McpContentBlock, initialize_result, jsonrpc_error, jsonrpc_ok,
    normalize_legacy_tool_call, sanitize_id,
};

pub const MCP_HTTP_PATH: &str = "/mcp";
pub const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;
pub const MAX_HTTP_BATCH: usize = 16;
pub const MAX_HTTP_SESSIONS: usize = 64;
const SESSION_IDLE_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpStartError {
    PortInUse(u16),
    BindFailed(String),
}

impl std::fmt::Display for HttpStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PortInUse(port) => write!(f, "Port {port} is already in use"),
            Self::BindFailed(msg) => write!(f, "Failed to bind MCP HTTP server: {msg}"),
        }
    }
}

struct SessionEntry {
    client_name: Option<String>,
    last_active: Instant,
}

struct HttpState {
    port: u16,
    token_hash: [u8; 32],
    allowed_origins: Mutex<Vec<String>>,
    sessions: Mutex<HashMap<String, SessionEntry>>,
    events: mpsc::Sender<Incoming>,
    sse_tx: broadcast::Sender<String>,
    cancel: CancellationToken,
    request_slots: Semaphore,
    sse_slots: Semaphore,
}

pub struct HttpServer {
    state: Arc<HttpState>,
}

impl HttpServer {
    /// Start the built-in Streamable HTTP MCP server strictly bound to `127.0.0.1:<port>/mcp`.
    /// Never silently falls back to another port on conflict.
    pub fn start(
        port: u16,
        token: &str,
        allowed_origins: Vec<String>,
        runtime: &Handle,
        events: mpsc::Sender<Incoming>,
    ) -> Result<Self, HttpStartError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let std_listener = std::net::TcpListener::bind(addr).map_err(|err| {
            if err.kind() == io::ErrorKind::AddrInUse {
                HttpStartError::PortInUse(port)
            } else {
                HttpStartError::BindFailed(err.to_string())
            }
        })?;
        std_listener
            .set_nonblocking(true)
            .map_err(|e| HttpStartError::BindFailed(e.to_string()))?;
        let guard = runtime.enter();
        let listener = TcpListener::from_std(std_listener)
            .map_err(|e| HttpStartError::BindFailed(e.to_string()))?;
        drop(guard);

        let (sse_tx, _) = broadcast::channel(64);
        let state = Arc::new(HttpState {
            port,
            token_hash: sha256_bytes(token.as_bytes()),
            allowed_origins: Mutex::new(sanitize_origins(allowed_origins)),
            sessions: Mutex::new(HashMap::new()),
            events,
            sse_tx,
            cancel: CancellationToken::new(),
            request_slots: Semaphore::new(64),
            sse_slots: Semaphore::new(32),
        });

        let accept_state = Arc::clone(&state);
        runtime.spawn(async move {
            loop {
                let conn = tokio::select! {
                    _ = accept_state.cancel.cancelled() => break,
                    res = listener.accept() => res,
                };
                let (stream, _) = match conn {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::warn!("MCP HTTP listener accept error: {err}");
                        tokio::select! {
                            _ = accept_state.cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                        }
                    }
                };
                let s = Arc::clone(&accept_state);
                tokio::spawn(async move {
                    let Ok(permit) = s.request_slots.try_acquire() else {
                        return;
                    };
                    let _ = handle_connection(stream, &s, permit).await;
                });
            }
        });

        Ok(Self { state })
    }

    pub fn port(&self) -> u16 {
        self.state.port
    }

    pub fn update_allowed_origins(&self, origins: Vec<String>) {
        *self.state.allowed_origins.lock() = sanitize_origins(origins);
    }

    pub fn notify_tools_list_changed(&self) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        })
        .to_string();
        let _ = self.state.sse_tx.send(payload);
    }

    pub fn revoke_all_sessions(&self) {
        self.state.sessions.lock().clear();
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.state.cancel.cancel();
        self.state.sessions.lock().clear();
    }
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(input);
    h.finalize().into()
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

pub fn sanitize_origins(origins: Vec<String>) -> Vec<String> {
    origins
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| is_valid_exact_origin(s))
        .collect()
}

pub fn is_valid_exact_origin(origin: &str) -> bool {
    if origin.is_empty() || origin == "null" || origin.contains('*') {
        return false;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    !rest.is_empty() && !rest.contains('/') && !rest.contains('?') && !rest.contains('#')
}

pub fn is_valid_loopback_host(host_header: &str, port: u16) -> bool {
    let lower = host_header.trim().to_ascii_lowercase();
    lower == format!("127.0.0.1:{port}")
        || lower == format!("localhost:{port}")
        || lower == format!("[::1]:{port}")
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(15);

async fn read_bounded_line(
    reader: &mut BufReader<tokio::net::tcp::ReadHalf<'_>>,
) -> io::Result<Option<String>> {
    let mut line = String::new();
    let n = reader
        .take((MAX_HEADER_LINE_BYTES + 1) as u64)
        .read_line(&mut line)
        .await?;
    if n == 0 {
        return Ok(None);
    }
    if line.len() > MAX_HEADER_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "header line too long",
        ));
    }
    Ok(Some(line))
}

async fn read_http_request(
    reader: &mut BufReader<tokio::net::tcp::ReadHalf<'_>>,
) -> io::Result<Option<ParsedHttpRequest>> {
    tokio::time::timeout(HTTP_READ_TIMEOUT, async {
        let Some(req_line) = read_bounded_line(reader).await? else {
            return Ok(None);
        };
        let parts: Vec<&str> = req_line
            .trim_end_matches(['\r', '\n'])
            .split_whitespace()
            .collect();
        if parts.len() < 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed request line",
            ));
        }
        let method = parts[0].to_owned();
        let path = parts[1].split('?').next().unwrap_or(parts[1]).to_owned();

        let mut headers = HashMap::new();
        let mut header_count = 0usize;
        loop {
            let Some(line) = read_bounded_line(reader).await? else {
                break;
            };
            if line == "\r\n" || line == "\n" {
                break;
            }
            header_count += 1;
            if header_count > 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many headers",
                ));
            }
            if let Some((k, v)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }

        if headers.contains_key("transfer-encoding") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported transfer-encoding",
            ));
        }
        let content_length = match headers.get("content-length") {
            Some(v) => v.parse::<usize>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid content-length")
            })?,
            None => 0,
        };
        if content_length > MAX_HTTP_BODY {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).await?;
        }

        Ok(Some(ParsedHttpRequest {
            method,
            path,
            headers,
            body,
        }))
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "http request read timeout"))?
}

async fn write_response(
    writer: &mut tokio::net::tcp::WriteHalf<'_>,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        writer.write_all(body).await?;
    }
    writer.flush().await
}

async fn handle_connection(
    mut stream: TcpStream,
    state: &HttpState,
    request_permit: SemaphorePermit<'_>,
) -> io::Result<()> {
    let (read_half, mut write_half) = stream.split();
    let mut reader = BufReader::new(read_half);

    let req = match read_http_request(&mut reader).await {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(()),
        Err(e) if e.to_string().contains("body too large") => {
            return write_response(
                &mut write_half,
                413,
                "Payload Too Large",
                &[],
                b"Payload too large",
            )
            .await;
        }
        Err(_) => {
            return write_response(&mut write_half, 400, "Bad Request", &[], b"Bad request").await;
        }
    };

    // 1. Strict Host header check (DNS Rebinding protection)
    let Some(host) = req.headers.get("host") else {
        return write_response(
            &mut write_half,
            403,
            "Forbidden",
            &[],
            b"Missing Host header",
        )
        .await;
    };
    if !is_valid_loopback_host(host, state.port) {
        return write_response(
            &mut write_half,
            403,
            "Forbidden",
            &[],
            b"Invalid Host header",
        )
        .await;
    }

    // 2. Fixed path check
    if req.path != MCP_HTTP_PATH {
        return write_response(&mut write_half, 404, "Not Found", &[], b"Not found").await;
    }

    // 3. Strict browser Origin allowlist check
    let mut cors_headers: Vec<(&str, String)> = Vec::new();
    if let Some(origin) = req.headers.get("origin") {
        let allowed = state.allowed_origins.lock().iter().any(|o| o == origin);
        if !allowed {
            return write_response(
                &mut write_half,
                403,
                "Forbidden",
                &[],
                b"Origin not allowed",
            )
            .await;
        }
        cors_headers.push(("Access-Control-Allow-Origin", origin.clone()));
        cors_headers.push(("Vary", "Origin".into()));
        cors_headers.push(("Access-Control-Expose-Headers", "Mcp-Session-Id".into()));
    }

    // 4. OPTIONS preflight (only after Host + Origin validation)
    if req.method == "OPTIONS" {
        cors_headers.push((
            "Access-Control-Allow-Methods",
            "POST, GET, DELETE, OPTIONS".into(),
        ));
        cors_headers.push((
            "Access-Control-Allow-Headers",
            "Authorization, Content-Type, Mcp-Session-Id, Mcp-Protocol-Version".into(),
        ));
        return write_response(&mut write_half, 204, "No Content", &cors_headers, b"").await;
    }

    // 5. Constant-time SHA-256 Bearer token check
    let authorized = req
        .headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|tok| constant_time_eq_32(&sha256_bytes(tok.as_bytes()), &state.token_hash));
    if !authorized {
        let mut h = cors_headers;
        h.push(("WWW-Authenticate", "Bearer".into()));
        return write_response(&mut write_half, 401, "Unauthorized", &h, b"Unauthorized").await;
    }

    match req.method.as_str() {
        "DELETE" => {
            if let Some(sid) = req.headers.get("mcp-session-id") {
                state.sessions.lock().remove(sid);
            }
            write_response(&mut write_half, 204, "No Content", &cors_headers, b"").await
        }
        "GET" => {
            drop(request_permit);
            handle_sse(&req, &mut write_half, state, &cors_headers).await
        }
        "POST" => handle_post(&req, &mut write_half, state, &cors_headers).await,
        _ => {
            write_response(
                &mut write_half,
                405,
                "Method Not Allowed",
                &cors_headers,
                b"",
            )
            .await
        }
    }
}

async fn handle_sse(
    req: &ParsedHttpRequest,
    writer: &mut tokio::net::tcp::WriteHalf<'_>,
    state: &HttpState,
    cors_headers: &[(&str, String)],
) -> io::Result<()> {
    let Ok(_sse_permit) = state.sse_slots.try_acquire() else {
        return write_response(
            writer,
            503,
            "Service Unavailable",
            cors_headers,
            b"Too many active SSE streams",
        )
        .await;
    };
    let Some(sid) = req.headers.get("mcp-session-id") else {
        return write_response(
            writer,
            400,
            "Bad Request",
            cors_headers,
            b"Missing Mcp-Session-Id",
        )
        .await;
    };
    if !touch_session(state, sid) {
        let body = jsonrpc_error(Value::Null, -32001, "Session not found").to_string();
        let mut h = cors_headers.to_vec();
        h.push(("Content-Type", "application/json".into()));
        return write_response(writer, 404, "Not Found", &h, body.as_bytes()).await;
    }

    let mut head = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n",
    );
    for (k, v) in cors_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n: connected\n\n");
    writer.write_all(head.as_bytes()).await?;
    writer.flush().await?;

    let mut rx = state.sse_tx.subscribe();
    let mut keepalive = tokio::time::interval(Duration::from_secs(20));
    loop {
        tokio::select! {
            _ = state.cancel.cancelled() => break,
            _ = keepalive.tick() => {
                if !is_session_active(state, sid) {
                    break;
                }
                if writer.write_all(b": keepalive\n\n").await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
            msg = rx.recv() => match msg {
                Ok(data) => {
                    if !is_session_active(state, sid) {
                        break;
                    }
                    let frame = format!("event: message\ndata: {data}\n\n");
                    if writer.write_all(frame.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = writer.flush().await;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    Ok(())
}

async fn handle_post(
    req: &ParsedHttpRequest,
    writer: &mut tokio::net::tcp::WriteHalf<'_>,
    state: &HttpState,
    cors_headers: &[(&str, String)],
) -> io::Result<()> {
    let payload: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => {
            let err = jsonrpc_error(Value::Null, -32700, "Parse error").to_string();
            let mut h = cors_headers.to_vec();
            h.push(("Content-Type", "application/json".into()));
            return write_response(writer, 400, "Bad Request", &h, err.as_bytes()).await;
        }
    };

    let (items, is_batch) = match payload {
        Value::Array(arr) => {
            if arr.is_empty() || arr.len() > MAX_HTTP_BATCH {
                let err = jsonrpc_error(Value::Null, -32600, "Invalid batch size").to_string();
                let mut h = cors_headers.to_vec();
                h.push(("Content-Type", "application/json".into()));
                return write_response(writer, 400, "Bad Request", &h, err.as_bytes()).await;
            }
            (arr, true)
        }
        other => (vec![other], false),
    };

    let has_initialize = items
        .iter()
        .any(|item| item.get("method").and_then(Value::as_str) == Some("initialize"));
    let is_ping_only = items
        .iter()
        .all(|item| item.get("method").and_then(Value::as_str) == Some("ping"));

    let mut response_headers = cors_headers.to_vec();
    let session_id = if has_initialize {
        let client_name = items
            .iter()
            .find(|item| item.get("method").and_then(Value::as_str) == Some("initialize"))
            .and_then(|item| item["params"]["clientInfo"]["name"].as_str())
            .map(ToOwned::to_owned);
        let Some(sid) = create_session(state, client_name) else {
            return write_response(
                writer,
                503,
                "Service Unavailable",
                cors_headers,
                b"Too many active MCP sessions",
            )
            .await;
        };
        response_headers.push(("Mcp-Session-Id", sid.clone()));
        Some(sid)
    } else if let Some(sid) = req.headers.get("mcp-session-id") {
        if !touch_session(state, sid) {
            let err = jsonrpc_error(Value::Null, -32001, "Session not found").to_string();
            response_headers.push(("Content-Type", "application/json".into()));
            return write_response(writer, 404, "Not Found", &response_headers, err.as_bytes())
                .await;
        }
        Some(sid.clone())
    } else if is_ping_only {
        None
    } else {
        let err = jsonrpc_error(Value::Null, -32001, "Missing Mcp-Session-Id").to_string();
        response_headers.push(("Content-Type", "application/json".into()));
        return write_response(
            writer,
            400,
            "Bad Request",
            &response_headers,
            err.as_bytes(),
        )
        .await;
    };

    let client_name = session_id.as_deref().and_then(|sid| {
        state
            .sessions
            .lock()
            .get(sid)
            .and_then(|s| s.client_name.clone())
    });

    let mut replies = Vec::with_capacity(items.len());
    for item in items {
        if let Some(reply) =
            dispatch_jsonrpc(item, state, client_name.clone(), session_id.clone()).await
        {
            replies.push(reply);
        }
    }

    if replies.is_empty() {
        return write_response(writer, 202, "Accepted", &response_headers, b"").await;
    }

    let body = if is_batch {
        Value::Array(replies).to_string()
    } else {
        replies.remove(0).to_string()
    };
    response_headers.push(("Content-Type", "application/json".into()));
    write_response(writer, 200, "OK", &response_headers, body.as_bytes()).await
}

fn create_session(state: &HttpState, client_name: Option<String>) -> Option<String> {
    let mut map = state.sessions.lock();
    let now = Instant::now();
    map.retain(|_, v| now.duration_since(v.last_active) < SESSION_IDLE_TTL);
    if map.len() >= MAX_HTTP_SESSIONS {
        return None;
    }
    let sid = Uuid::new_v4().to_string();
    map.insert(
        sid.clone(),
        SessionEntry {
            client_name,
            last_active: now,
        },
    );
    Some(sid)
}

fn is_session_active(state: &HttpState, sid: &str) -> bool {
    let mut map = state.sessions.lock();
    let now = Instant::now();
    map.retain(|_, v| now.duration_since(v.last_active) < SESSION_IDLE_TTL);
    map.contains_key(sid)
}

fn touch_session(state: &HttpState, sid: &str) -> bool {
    let mut map = state.sessions.lock();
    let now = Instant::now();
    map.retain(|_, v| now.duration_since(v.last_active) < SESSION_IDLE_TTL);
    if let Some(entry) = map.get_mut(sid) {
        entry.last_active = now;
        true
    } else {
        false
    }
}

async fn send_to_host(state: &HttpState, call: McpCall) -> Result<McpCallOutput, String> {
    let (reply_tx, reply_rx) = oneshot::channel();
    state
        .events
        .try_send(Incoming {
            call,
            reply: reply_tx,
        })
        .map_err(|_| "MCP host is busy".to_owned())?;
    tokio::select! {
        _ = state.cancel.cancelled() => Err("MCP server stopped".into()),
        res = tokio::time::timeout(Duration::from_secs(290), reply_rx) => match res {
            Ok(Ok(inner)) => inner,
            Ok(Err(_)) => Err("MCP request was cancelled".into()),
            Err(_) => Err("MCP request timed out".into()),
        }
    }
}

async fn dispatch_jsonrpc(
    input: Value,
    state: &HttpState,
    client_name: Option<String>,
    mcp_session_id: Option<String>,
) -> Option<Value> {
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
            initialize_result(suggested, true)
        }
        Some("ping") => json!({}),
        Some("tools/list") => match send_to_host(state, McpCall::ListTools).await {
            Ok(out) => extract_json(out, json!({"tools": []})),
            Err(err) => return Some(jsonrpc_error(id, -32000, &err)),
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
            match send_to_host(
                state,
                McpCall::CallTool {
                    name,
                    arguments,
                    client_name,
                    mcp_session_id,
                },
            )
            .await
            {
                Ok(out) => out.to_mcp_result(),
                Err(reason) => McpCallOutput::error(reason).to_mcp_result(),
            }
        }
        Some("resources/list") => match send_to_host(state, McpCall::ListResources).await {
            Ok(out) => extract_json(out, json!({"resources": []})),
            Err(err) => return Some(jsonrpc_error(id, -32000, &err)),
        },
        Some("resources/templates/list") => {
            match send_to_host(state, McpCall::ListResourceTemplates).await {
                Ok(out) => extract_json(out, json!({"resourceTemplates": []})),
                Err(err) => return Some(jsonrpc_error(id, -32000, &err)),
            }
        }
        Some("resources/read") => {
            let Some(uri) = input["params"]["uri"].as_str() else {
                return Some(jsonrpc_error(id, -32602, "Missing resource uri"));
            };
            match send_to_host(
                state,
                McpCall::ReadResource {
                    uri: uri.to_owned(),
                    client_name,
                    mcp_session_id,
                },
            )
            .await
            {
                Ok(out) => extract_json(out, json!({"contents": []})),
                Err(reason) => return Some(jsonrpc_error(id, -32002, &reason)),
            }
        }
        _ => return Some(jsonrpc_error(id, -32601, "Method not found")),
    };
    Some(jsonrpc_ok(id, result))
}

fn extract_json(out: McpCallOutput, fallback: Value) -> Value {
    out.content
        .first()
        .and_then(|b| match b {
            McpContentBlock::Text { text } => serde_json::from_str(text).ok(),
            _ => None,
        })
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_exact_origins_and_loopback_hosts() {
        assert!(is_valid_exact_origin("http://localhost:5173"));
        assert!(is_valid_exact_origin("https://local.dev:8443"));
        assert!(!is_valid_exact_origin("*"));
        assert!(!is_valid_exact_origin("null"));
        assert!(!is_valid_exact_origin("http://localhost:5173/path"));
        assert!(!is_valid_exact_origin("ftp://localhost:21"));

        assert!(is_valid_loopback_host("127.0.0.1:19222", 19222));
        assert!(is_valid_loopback_host("localhost:19222", 19222));
        assert!(!is_valid_loopback_host("evil.com:19222", 19222));
        assert!(!is_valid_loopback_host("127.0.0.1:8002", 19222));
    }

    #[tokio::test]
    async fn streamable_http_auth_origin_port_conflict_and_dispatch() {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let (tx, mut rx) = mpsc::channel::<Incoming>(16);
        let token = "pipit_test_token_0123456789abcdef0123456789abcdef";
        let server = HttpServer::start(
            port,
            token,
            vec!["http://localhost:5173".into()],
            &tokio::runtime::Handle::current(),
            tx.clone(),
        )
        .unwrap();

        // Port conflict must return PortInUse without silent fallback
        let conflict =
            HttpServer::start(port, token, vec![], &tokio::runtime::Handle::current(), tx);
        assert!(matches!(conflict, Err(HttpStartError::PortInUse(p)) if p == port));

        tokio::spawn(async move {
            while let Some(inc) = rx.recv().await {
                match inc.call {
                    McpCall::ListTools => {
                        let _ = inc.reply.send(Ok(McpCallOutput::json(&json!({
                            "tools": [{"name": "list_sessions"}]
                        }))));
                    }
                    _ => {
                        let _ = inc
                            .reply
                            .send(Ok(McpCallOutput::json(&json!({"ok": true}))));
                    }
                }
            }
        });

        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/mcp");

        // 1. Missing Bearer token -> 401
        let unauth = client
            .post(&url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. Disallowed Origin -> 403
        let bad_origin = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Origin", "https://evil.example")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status().as_u16(), 403);

        // 3. Valid initialize -> 200 + Mcp-Session-Id
        let init = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Origin", "http://localhost:5173")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25", "clientInfo": {"name": "test"}}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(init.status().as_u16(), 200);
        let sid = init
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let init_body: Value = init.json().await.unwrap();
        assert_eq!(init_body["result"]["protocolVersion"], "2025-11-25");

        // 4. Valid tools/list with session id -> dispatches to host
        let tools = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Mcp-Session-Id", &sid)
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(tools.status().as_u16(), 200);
        let tools_body: Value = tools.json().await.unwrap();
        assert_eq!(tools_body["result"]["tools"][0]["name"], "list_sessions");

        drop(server);
    }
}
