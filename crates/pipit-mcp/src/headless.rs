use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pipit_ai::{
    AuditEvent, AuditLog, CommandSource, McpActionKind, McpDecision, assess_mcp_action, redact,
};
use pipit_core::ai_settings::{McpAccessLevel, McpHeadlessMode, McpSettings};
use pipit_core::{
    HostProfile, NoteRecord, ProtocolConfig, SecretText, SessionId, SettingsStore, VaultRecordMeta,
    VaultStatus,
};
use pipit_remote_ops::{ContainerAction, Engine, RemoteOps, Signal};
use pipit_transport::{
    CommandError, CommandTarget, ConflictPolicy, LINUX_MONITOR_EXEC_CMD, MonitorRingBuffer,
    RemoteEditPolicy, TransferCopy, TransferError,
};
use pipit_vault::VaultService;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::host_pool::HostPool;
use crate::ipc::read_frame;
use crate::output_store::{IdempotencyCache, OutputStore, validate_local_transfer_path};
use crate::protocol::{
    McpCallOutput, initialize_result, jsonrpc_error, jsonrpc_ok, normalize_legacy_tool_call,
    resource_templates_json, sanitize_id, static_resources_json, visible_tools_json,
};

const MAX_INLINE_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_CAPTURE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct HeadlessConfig {
    pub mode: McpHeadlessMode,
    pub host_filters: Vec<String>,
    pub settings_path: PathBuf,
    pub vault_path: PathBuf,
}

struct BackgroundJob {
    id: Uuid,
    host_id: Uuid,
    state: String,
    output: String,
    exit_code: Option<i32>,
    cancel: CancellationToken,
}

struct TransferRecord {
    id: Uuid,
    direction: String,
    remote_path: String,
    local_path: String,
    bytes_done: Arc<AtomicU64>,
    bytes_total: u64,
    state: String,
    error: Option<String>,
    cancel: CancellationToken,
}

struct HeadlessRuntime {
    vault: Arc<VaultService>,
    pool: HostPool,
    audit: AuditLog,
    audit_retention_days: u32,
    effective_mode: McpHeadlessMode,
    allowed_host_ids: HashSet<Uuid>,
    outputs: OutputStore,
    idempotency: IdempotencyCache,
    jobs: Arc<Mutex<HashMap<Uuid, BackgroundJob>>>,
    transfers: Arc<Mutex<HashMap<Uuid, TransferRecord>>>,
    client_name: Mutex<Option<String>>,
}

impl HeadlessRuntime {
    fn access_level_for_catalog(&self) -> McpAccessLevel {
        match self.effective_mode {
            McpHeadlessMode::ReadOnly => McpAccessLevel::ReadOnly,
            McpHeadlessMode::LowRiskCommands => McpAccessLevel::AiApprove,
            McpHeadlessMode::AllowAll => McpAccessLevel::AllowAll,
        }
    }

    fn is_host_authorized(&self, host: &HostProfile) -> bool {
        !host.meta.is_deleted() && self.allowed_host_ids.contains(&host.meta.id)
    }

    fn resolve_target_host(&self, args: &Value) -> Result<HostProfile, String> {
        let host_str = args
            .get("target")
            .and_then(|t| {
                t.get("host_id")
                    .or_else(|| t.get("id"))
                    .and_then(|v| v.as_str())
            })
            .or_else(|| args.get("host_id").and_then(|v| v.as_str()))
            .ok_or_else(|| {
                "Headless mode requires target: {\"type\":\"host\",\"host_id\":\"<uuid>\"}"
                    .to_owned()
            })?;
        let hosts = self
            .vault
            .list_hosts()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        let found = if let Ok(uuid) = Uuid::parse_str(host_str) {
            hosts.into_iter().find(|h| h.meta.id == uuid)
        } else {
            hosts
                .into_iter()
                .find(|h| h.name.eq_ignore_ascii_case(host_str))
        };
        let host = found.ok_or_else(|| format!("Host '{host_str}' not found"))?;
        if !self.is_host_authorized(&host) {
            return Err(format!(
                "Host '{}' is outside authorized headless scope",
                host.name
            ));
        }
        Ok(host)
    }

    fn check_and_audit(
        &self,
        tool: &str,
        target_label: &str,
        summary: &str,
        kind: McpActionKind<'_>,
        is_mutating: bool,
    ) -> Result<(), String> {
        let assessment = assess_mcp_action(kind);
        let decision = assessment.headless_decision(self.effective_mode, is_mutating);
        let client = self.client_name.lock().clone();
        match decision {
            McpDecision::Allow => {
                if is_mutating {
                    let event = AuditEvent::new_mcp_action(
                        CommandSource::HeadlessMcp,
                        SessionId(Uuid::nil()),
                        client,
                        target_label,
                        tool,
                        summary,
                        assessment.level,
                        "headless-allowed",
                    );
                    let _ = self.audit.append(event, self.audit_retention_days);
                }
                Ok(())
            }
            McpDecision::Deny | McpDecision::Ask | McpDecision::AiReview => {
                let event = AuditEvent::new_mcp_action(
                    CommandSource::HeadlessMcp,
                    SessionId(Uuid::nil()),
                    client,
                    target_label,
                    tool,
                    summary,
                    assessment.level,
                    "headless-denied",
                );
                let _ = self.audit.append(event, self.audit_retention_days);
                Err(format!(
                    "Blocked in headless mode ({:?}): {} ({:?})",
                    self.effective_mode, assessment.reason, assessment.level
                ))
            }
        }
    }

    async fn handle_tool_call(&self, raw_name: &str, raw_args: Value) -> McpCallOutput {
        let (name, args) = normalize_legacy_tool_call(raw_name, raw_args);

        if let Some(key) = args.get("idempotency_key").and_then(|v| v.as_str()) {
            match self.idempotency.lookup("headless", &name, key, &args) {
                Ok(Some(cached)) => return McpCallOutput::json(&cached),
                Ok(None) => {}
                Err(err) => return McpCallOutput::error(err),
            }
        }

        let outcome: Result<Value, String> = match name.as_str() {
            "list_sessions" => Ok(json!({
                "sessions": [],
                "headless": true,
                "note": "No visible GUI terminal sessions in headless mode; call list_hosts."
            })),
            "list_hosts" => self.tool_list_hosts(&args),
            "tool_output_read" => self.tool_output_read(&args),
            "terminal_exec" => self.tool_terminal_exec(&args).await,
            "terminal_exec_many" => self.tool_terminal_exec_many(&args).await,
            "terminal_start" => self.tool_terminal_start(&args).await,
            "terminal_poll" => self.tool_terminal_poll(&args),
            "terminal_stop" => self.tool_terminal_stop(&args),
            "sftp_list" => self.tool_sftp_list(&args).await,
            "sftp_read" => self.tool_sftp_read(&args).await,
            "sftp_write" => self.tool_sftp_write(&args).await,
            "sftp_manage" => self.tool_sftp_manage(&args).await,
            "file_transfer_start" => self.tool_file_transfer_start(&args).await,
            "file_transfer_control" => self.tool_file_transfer_control(&args),
            "remote_metrics" => self.tool_remote_metrics(&args).await,
            "remote_system" => self.tool_remote_system(&args).await,
            "remote_containers" => self.tool_remote_containers(&args).await,
            "tunnel_list" => Ok(json!({ "tunnels": [] })),
            "note_query" => self.tool_note_query(&args),
            "note_edit" => self.tool_note_edit(&args),
            "snippet_query" => self.tool_snippet_query(&args),
            "terminal_read" | "terminal_send" | "desktop_screenshot" | "desktop_act"
            | "session_open" => Err(format!(
                "Tool '{name}' requires an active GUI session and is unavailable in headless mode"
            )),
            _ => Err(format!("Unknown MCP tool '{name}'")),
        };

        match outcome {
            Ok(val) => {
                if let Some(key) = args.get("idempotency_key").and_then(|v| v.as_str()) {
                    self.idempotency
                        .record("headless", &name, key, &args, val.clone());
                }
                McpCallOutput::json(&val)
            }
            Err(err) => McpCallOutput::error(err),
        }
    }

    fn tool_list_hosts(&self, args: &Value) -> Result<Value, String> {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let group_filter = args
            .get("group")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let groups: HashMap<Uuid, String> = self
            .vault
            .list_groups()
            .unwrap_or_default()
            .into_iter()
            .map(|g| (g.meta.id, g.name))
            .collect();
        let hosts = self
            .vault
            .list_hosts()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        let mut items = Vec::new();
        for host in hosts {
            if !self.is_host_authorized(&host) {
                continue;
            }
            let group_name = host.group_id.and_then(|gid| groups.get(&gid).cloned());
            if let Some(ref gf) = group_filter
                && group_name
                    .as_deref()
                    .map(|g| g.to_ascii_lowercase())
                    .as_deref()
                    != Some(gf.as_str())
            {
                continue;
            }
            let address = host.connection_address();
            if let Some(ref q) = query
                && !host.name.to_ascii_lowercase().contains(q)
                && !address.to_ascii_lowercase().contains(q)
                && !host.tags.iter().any(|t| t.to_ascii_lowercase().contains(q))
            {
                continue;
            }
            let protocol = match &host.protocol {
                ProtocolConfig::Ssh(_) => "ssh",
                ProtocolConfig::Mosh(_) => "mosh",
                ProtocolConfig::Rdp(_) => "rdp",
                ProtocolConfig::Vnc(_) => "vnc",
                ProtocolConfig::Telnet(_) => "telnet",
                ProtocolConfig::Serial(_) => "serial",
                ProtocolConfig::Adb(_) => "adb",
            };
            items.push(json!({
                "host_id": host.meta.id,
                "name": redact(&host.name).text,
                "protocol": protocol,
                "address": redact(&address).text,
                "group": group_name,
                "tags": host.tags,
            }));
        }
        Ok(json!({ "hosts": items, "count": items.len() }))
    }

    fn tool_output_read(&self, args: &Value) -> Result<Value, String> {
        let id = args
            .get("output_id")
            .and_then(|v| v.as_str())
            .ok_or("Missing output_id")?;
        let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let max_bytes = args
            .get("max_bytes")
            .and_then(|v| v.as_u64())
            .unwrap_or(MAX_INLINE_OUTPUT_BYTES as u64) as usize;
        let chunk = self.outputs.read(id, offset, max_bytes)?;
        serde_json::to_value(chunk).map_err(|e| e.to_string())
    }

    async fn tool_terminal_exec(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let command = args
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Missing command")?;
        let timeout_secs = args
            .get("timeout_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(30)
            .clamp(1, 120);
        self.check_and_audit(
            "terminal_exec",
            &format!("host:{}", host.meta.id),
            command,
            McpActionKind::Command(command),
            true,
        )?;
        let (_, conn) = self.pool.get_ssh(host.meta.id).await?;
        let current_conn = conn.clone();
        let started = Instant::now();
        let res = CommandTarget::Ssh(conn)
            .run_capped(
                command,
                Duration::from_secs(timeout_secs),
                CancellationToken::new(),
                MAX_CAPTURE_BYTES,
            )
            .await;
        match res {
            Ok(out) => {
                let raw_text = String::from_utf8_lossy(&out.output).into_owned();
                let redacted = redact(&raw_text).text;
                let (preview, output_id, next_offset, total_bytes) = self.page_or_inline(&redacted);
                Ok(json!({
                    "host_id": host.meta.id,
                    "exit_code": out.exit_code,
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "output": preview,
                    "truncated": out.truncated || output_id.is_some(),
                    "output_id": output_id,
                    "next_offset": next_offset,
                    "total_bytes": total_bytes,
                }))
            }
            Err(err) => {
                if matches!(err, CommandError::Failed) {
                    self.pool
                        .invalidate_if_current(host.meta.id, &current_conn)
                        .await;
                }
                Err(format!("Command failed: {err}"))
            }
        }
    }

    async fn tool_terminal_exec_many(&self, args: &Value) -> Result<Value, String> {
        let command = args
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Missing command")?;
        let timeout_secs = args
            .get("timeout_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(30)
            .clamp(1, 120);
        let targets = args
            .get("targets")
            .and_then(|v| v.as_array())
            .ok_or("Missing targets array")?;
        if targets.is_empty() || targets.len() > 8 {
            return Err("targets must contain between 1 and 8 hosts".into());
        }
        let mut hosts = Vec::with_capacity(targets.len());
        for t in targets {
            hosts.push(self.resolve_target_host(&json!({ "target": t }))?);
        }
        let target_label = hosts
            .iter()
            .map(|h| h.meta.id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        self.check_and_audit(
            "terminal_exec_many",
            &format!("hosts:{target_label}"),
            command,
            McpActionKind::Command(command),
            true,
        )?;

        let target_count = hosts.len();
        let mut tasks = tokio::task::JoinSet::new();
        let mut task_meta = HashMap::with_capacity(target_count);
        for (index, host) in hosts.into_iter().enumerate() {
            let pool = self.pool.clone();
            let cmd = command.to_owned();
            let timeout = Duration::from_secs(timeout_secs);
            let host_id = host.meta.id;
            let host_name = host.name;
            let task_host_name = host_name.clone();
            let abort = tasks.spawn(async move {
                let outcome = match pool.get_ssh(host_id).await {
                    Ok((_, conn)) => {
                        let current_conn = conn.clone();
                        match CommandTarget::Ssh(conn)
                            .run_capped(&cmd, timeout, CancellationToken::new(), MAX_CAPTURE_BYTES)
                            .await
                        {
                            Ok(out) => Ok(out),
                            Err(err) => {
                                if matches!(err, CommandError::Failed) {
                                    pool.invalidate_if_current(host_id, &current_conn).await;
                                }
                                Err(err.to_string())
                            }
                        }
                    }
                    Err(err) => Err(err),
                };
                (host_id, host_name, outcome)
            });
            task_meta.insert(abort.id(), (index, host_id, task_host_name));
        }

        let mut results: Vec<Option<Value>> = (0..target_count).map(|_| None).collect();
        while let Some(joined) = tasks.join_next_with_id().await {
            match joined {
                Ok((task_id, (host_id, host_name, Ok(out)))) => {
                    let redacted = redact(&String::from_utf8_lossy(&out.output)).text;
                    let (preview, output_id, next_offset, total_bytes) =
                        self.page_or_inline(&redacted);
                    let value = json!({
                        "host_id": host_id,
                        "host_name": host_name,
                        "ok": true,
                        "exit_code": out.exit_code,
                        "output": preview,
                        "output_id": output_id,
                        "next_offset": next_offset,
                        "total_bytes": total_bytes,
                    });
                    if let Some((index, _, _)) = task_meta.remove(&task_id) {
                        results[index] = Some(value);
                    } else {
                        results.push(Some(value));
                    }
                }
                Ok((task_id, (host_id, host_name, Err(err)))) => {
                    let value = json!({
                        "host_id": host_id,
                        "host_name": host_name,
                        "ok": false,
                        "error": err,
                    });
                    if let Some((index, _, _)) = task_meta.remove(&task_id) {
                        results[index] = Some(value);
                    } else {
                        results.push(Some(value));
                    }
                }
                Err(join_err) => {
                    let task_id = join_err.id();
                    let meta = task_meta.remove(&task_id);
                    let (host_id, host_name) = meta
                        .as_ref()
                        .map(|(_, host_id, host_name)| (*host_id, host_name.clone()))
                        .unwrap_or((Uuid::nil(), String::new()));
                    let value = json!({
                        "host_id": host_id,
                        "host_name": host_name,
                        "ok": false,
                        "error": format!("Execution task failed: {join_err}"),
                    });
                    if let Some((index, _, _)) = meta {
                        results[index] = Some(value);
                    } else {
                        results.push(Some(value));
                    }
                }
            }
        }
        Ok(json!({
            "results": results.into_iter().flatten().collect::<Vec<_>>(),
        }))
    }

    async fn tool_terminal_start(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let command = args
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Missing command")?
            .to_owned();
        let timeout_secs = args
            .get("timeout_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(600)
            .clamp(5, 3600);
        self.check_and_audit(
            "terminal_start",
            &format!("host:{}", host.meta.id),
            &command,
            McpActionKind::Command(&command),
            true,
        )?;
        {
            let mut jobs = self.jobs.lock();
            if jobs.len() >= 64 {
                jobs.retain(|_, j| j.state == "running");
                if jobs.len() >= 64 {
                    return Err("Too many concurrent background jobs (max 64)".into());
                }
            }
        }
        let (_, conn) = self.pool.get_ssh(host.meta.id).await?;
        let job_id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        self.jobs.lock().insert(
            job_id,
            BackgroundJob {
                id: job_id,
                host_id: host.meta.id,
                state: "running".into(),
                output: String::new(),
                exit_code: None,
                cancel: cancel.clone(),
            },
        );
        let jobs = Arc::clone(&self.jobs);
        tokio::spawn(async move {
            let result = CommandTarget::Ssh(conn)
                .run_capped(
                    &command,
                    Duration::from_secs(timeout_secs),
                    cancel,
                    MAX_CAPTURE_BYTES,
                )
                .await;
            if let Some(job) = jobs.lock().get_mut(&job_id) {
                match result {
                    Ok(out) => {
                        job.state = "completed".into();
                        job.exit_code = out.exit_code;
                        job.output = redact(&String::from_utf8_lossy(&out.output)).text;
                    }
                    Err(CommandError::Cancelled) => job.state = "cancelled".into(),
                    Err(CommandError::Timeout) => job.state = "timed_out".into(),
                    Err(CommandError::Failed) => job.state = "failed".into(),
                }
            }
        });
        Ok(json!({ "job_id": job_id, "state": "running", "host_id": host.meta.id }))
    }

    fn tool_terminal_poll(&self, args: &Value) -> Result<Value, String> {
        let id = args
            .get("job_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("Invalid or missing job_id")?;
        let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let max_bytes = args
            .get("max_bytes")
            .and_then(|v| v.as_u64())
            .unwrap_or(MAX_INLINE_OUTPUT_BYTES as u64) as usize;
        let guard = self.jobs.lock();
        let job = guard.get(&id).ok_or("Job not found")?;
        let bytes = job.output.as_bytes();
        let mut start = offset.min(bytes.len());
        while start < bytes.len() && !job.output.is_char_boundary(start) {
            start += 1;
        }
        let limit = max_bytes.clamp(1, 65536);
        let mut end = start.saturating_add(limit).min(bytes.len());
        while end > start && !job.output.is_char_boundary(end) {
            end -= 1;
        }
        if end == start && start < bytes.len() {
            end = job.output[start..]
                .chars()
                .next()
                .map_or(bytes.len(), |c| start + c.len_utf8());
        }
        let chunk = &job.output[start..end];
        Ok(json!({
            "job_id": job.id,
            "host_id": job.host_id,
            "state": job.state,
            "exit_code": job.exit_code,
            "output": chunk,
            "next_offset": end,
            "total_bytes": bytes.len(),
        }))
    }

    fn tool_terminal_stop(&self, args: &Value) -> Result<Value, String> {
        let id = args
            .get("job_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("Invalid or missing job_id")?;
        let guard = self.jobs.lock();
        let job = guard.get(&id).ok_or("Job not found")?;
        job.cancel.cancel();
        Ok(json!({ "job_id": id, "stop_requested": true }))
    }

    async fn tool_sftp_list(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let (_, sftp) = self.pool.get_sftp(host.meta.id).await?;
        let entries = sftp
            .list_dir(path)
            .await
            .map_err(|e| format!("sftp_list failed: {e}"))?;
        let items: Vec<Value> = entries
            .into_iter()
            .map(|e| {
                json!({
                    "name": e.name,
                    "path": e.path,
                    "is_dir": e.is_dir,
                    "size": e.size,
                    "permissions": e.permissions,
                    "mtime": e.mtime,
                })
            })
            .collect();
        Ok(json!({ "path": path, "entries": items, "count": items.len() }))
    }

    async fn tool_sftp_read(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("Missing path")?;
        let max_bytes = args
            .get("max_bytes")
            .and_then(|v| v.as_u64())
            .unwrap_or(64 * 1024)
            .min(256 * 1024) as usize;
        let (_, sftp) = self.pool.get_sftp(host.meta.id).await?;
        let remote = sftp
            .read_text(path)
            .await
            .map_err(|e| format!("sftp_read failed: {e}"))?;
        let redacted = redact(&remote.text).text;
        let mut end = redacted.len().min(max_bytes);
        while end > 0 && !redacted.is_char_boundary(end) {
            end -= 1;
        }
        let truncated = end < redacted.len();
        let output_id = truncated.then(|| self.outputs.put(redacted.clone()));
        Ok(json!({
            "path": path,
            "content": &redacted[..end],
            "truncated": truncated,
            "total_bytes": redacted.len(),
            "output_id": output_id,
        }))
    }

    async fn tool_sftp_write(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("Missing path")?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or("Missing content")?;
        let overwrite = args
            .get("overwrite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if content.len() > 262_144 {
            return Err("sftp_write content exceeds 256 KiB; use file_transfer_start".into());
        }
        self.check_and_audit(
            "sftp_write",
            &format!("host:{}", host.meta.id),
            &format!(
                "write {path} ({} bytes, overwrite={overwrite})",
                content.len()
            ),
            McpActionKind::SftpWrite { overwrite },
            true,
        )?;
        let (_, sftp) = self.pool.get_sftp(host.meta.id).await?;
        let policy = if overwrite {
            match sftp.read_text(path).await {
                Ok(existing) => RemoteEditPolicy::Replace(existing.revision),
                Err(_) => RemoteEditPolicy::Create,
            }
        } else {
            RemoteEditPolicy::Create
        };
        sftp.save_text(path, content, policy, CancellationToken::new())
            .await
            .map_err(|e| format!("sftp_write failed: {e}"))?;
        Ok(json!({ "path": path, "bytes_written": content.len(), "written": true }))
    }

    async fn tool_sftp_manage(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or("Missing action")?;
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("Missing path")?;
        self.check_and_audit(
            "sftp_manage",
            &format!("host:{}", host.meta.id),
            &format!("{action} {path}"),
            McpActionKind::SftpManage { action },
            true,
        )?;
        let (_, sftp) = self.pool.get_sftp(host.meta.id).await?;
        match action {
            "mkdir" => sftp
                .mkdir(path)
                .await
                .map_err(|e| format!("mkdir failed: {e}"))?,
            "rename" => {
                let new_path = args
                    .get("new_path")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing new_path for rename")?;
                sftp.rename(path, new_path)
                    .await
                    .map_err(|e| format!("rename failed: {e}"))?;
            }
            "chmod" => {
                let raw_mode = args
                    .get("mode")
                    .and_then(|v| v.as_u64())
                    .ok_or("Missing numeric mode for chmod")?;
                if raw_mode > 0o7777 {
                    return Err("Invalid chmod mode (must be between 0 and 4095)".into());
                }
                sftp.chmod(path, raw_mode as u32)
                    .await
                    .map_err(|e| format!("chmod failed: {e}"))?;
            }
            "delete" => {
                if sftp.remove_file(path).await.is_err() {
                    sftp.remove_dir(path)
                        .await
                        .map_err(|e| format!("delete failed: {e}"))?;
                }
            }
            _ => return Err(format!("Unsupported sftp_manage action '{action}'")),
        }
        Ok(json!({ "action": action, "path": path, "ok": true }))
    }

    async fn tool_file_transfer_start(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let direction = args
            .get("direction")
            .and_then(|v| v.as_str())
            .ok_or("Missing direction (upload/download)")?;
        let local_path = args
            .get("local_path")
            .and_then(|v| v.as_str())
            .ok_or("Missing local_path")?;
        let remote_path = args
            .get("remote_path")
            .and_then(|v| v.as_str())
            .ok_or("Missing remote_path")?
            .to_owned();
        let overwrite = args
            .get("overwrite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let is_upload = match direction {
            "upload" => true,
            "download" => false,
            other => return Err(format!("Unsupported transfer direction '{other}'")),
        };
        let validated_local = validate_local_transfer_path(local_path, is_upload)?;

        self.check_and_audit(
            "file_transfer_start",
            &format!("host:{}", host.meta.id),
            &format!(
                "{direction} {} <-> {remote_path}",
                validated_local.display()
            ),
            McpActionKind::FileTransfer {
                direction,
                overwrite,
            },
            true,
        )?;

        {
            let mut transfers = self.transfers.lock();
            if transfers.len() >= 64 {
                transfers.retain(|_, t| t.state == "transferring");
                if transfers.len() >= 64 {
                    return Err("Too many concurrent file transfers (max 64)".into());
                }
            }
        }
        let (_, sftp) = self.pool.get_sftp(host.meta.id).await?;
        let transfer_id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        let bytes_done = Arc::new(AtomicU64::new(0));
        let bytes_total = if is_upload {
            tokio::fs::metadata(&validated_local)
                .await
                .map(|metadata| metadata.len())
                .unwrap_or(0)
        } else {
            sftp.stat(&remote_path)
                .await
                .ok()
                .and_then(|entry| entry.size)
                .unwrap_or(0)
        };
        self.transfers.lock().insert(
            transfer_id,
            TransferRecord {
                id: transfer_id,
                direction: direction.into(),
                remote_path: remote_path.clone(),
                local_path: validated_local.to_string_lossy().into_owned(),
                bytes_done: Arc::clone(&bytes_done),
                bytes_total,
                state: "transferring".into(),
                error: None,
                cancel: cancel.clone(),
            },
        );
        let transfers = Arc::clone(&self.transfers);
        let conflict = if overwrite {
            ConflictPolicy::Overwrite
        } else {
            ConflictPolicy::Ask
        };
        tokio::spawn(async move {
            let options = TransferCopy::new(bytes_done, cancel, conflict);
            let result = if is_upload {
                sftp.upload(&validated_local, &remote_path, &options)
                    .await
                    .map(|_| ())
            } else {
                sftp.download(&remote_path, &validated_local, &options)
                    .await
                    .map(|_| ())
            };
            if let Some(rec) = transfers.lock().get_mut(&transfer_id) {
                match result {
                    Ok(()) => rec.state = "completed".into(),
                    Err(err) => {
                        rec.state = "failed".into();
                        rec.error = Some(if matches!(err, TransferError::Conflict) {
                            "destination already exists; retry with overwrite=true to replace it"
                                .into()
                        } else {
                            err.to_string()
                        });
                    }
                }
            }
        });
        Ok(json!({
            "transfer_id": transfer_id,
            "protocol": "sftp",
            "direction": direction,
            "bytes_total": bytes_total,
            "state": "transferring"
        }))
    }

    fn tool_file_transfer_control(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("status");
        let guard = self.transfers.lock();
        if action == "list" {
            let list: Vec<Value> = guard
                .values()
                .map(|t| {
                    json!({
                        "transfer_id": t.id,
                        "direction": t.direction,
                        "remote_path": t.remote_path,
                        "local_path": t.local_path,
                        "bytes_done": t.bytes_done.load(Ordering::Relaxed),
                        "bytes_total": t.bytes_total,
                        "state": t.state,
                        "error": t.error,
                    })
                })
                .collect();
            return Ok(json!({ "transfers": list }));
        }
        let id = args
            .get("transfer_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("Invalid or missing transfer_id")?;
        let rec = guard.get(&id).ok_or("Transfer not found")?;
        if action == "cancel" {
            rec.cancel.cancel();
            return Ok(json!({ "transfer_id": id, "cancel_requested": true }));
        }
        Ok(json!({
            "transfer_id": rec.id,
            "direction": rec.direction,
            "remote_path": rec.remote_path,
            "local_path": rec.local_path,
            "bytes_done": rec.bytes_done.load(Ordering::Relaxed),
            "bytes_total": rec.bytes_total,
            "state": rec.state,
            "error": rec.error,
        }))
    }

    async fn tool_remote_metrics(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let (_, conn) = self.pool.get_ssh(host.meta.id).await?;
        let first = conn
            .exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 64 * 1024)
            .await
            .map_err(|e| format!("Metrics probe failed: {e}"))?;
        let mut ring = MonitorRingBuffer::new(4);
        let first_sample = ring.push_from_proc_output(&first, 1.0);
        tokio::time::sleep(Duration::from_millis(250)).await;
        let second = conn
            .exec_stdout_capped(LINUX_MONITOR_EXEC_CMD, 64 * 1024)
            .await
            .ok();
        let sample = second
            .as_deref()
            .and_then(|s| ring.push_from_proc_output(s, 0.25))
            .or(first_sample)
            .ok_or("Remote host did not return parseable Linux /proc metrics")?;
        Ok(json!({
            "host_id": host.meta.id,
            "cpu_percent": sample.cpu_percent,
            "mem_used_mib": sample.mem_used_mib,
            "mem_total_mib": sample.mem_total_mib,
            "load_1m": sample.load_1m,
            "disk_used_percent": sample.disk_used_percent,
            "net_rx_bytes_per_sec": sample.net_rx_bytes_per_sec,
            "net_tx_bytes_per_sec": sample.net_tx_bytes_per_sec,
        }))
    }

    async fn tool_remote_system(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("processes");
        let (_, conn) = self.pool.get_ssh(host.meta.id).await?;
        let ops = RemoteOps(conn);
        let stop = CancellationToken::new();
        match action {
            "processes" => {
                let procs = ops.processes(&stop).await.map_err(|e| e.to_string())?;
                let list: Vec<Value> = procs
                    .into_iter()
                    .take(100)
                    .map(|p| {
                        json!({
                            "pid": p.pid,
                            "ppid": p.ppid,
                            "user": p.user,
                            "name": p.name,
                            "cpu_percent": p.cpu,
                            "memory_percent": p.memory,
                            "rss_kib": p.rss_kib,
                            "elapsed": p.elapsed,
                            "command": redact(&p.command).text,
                            "critical": p.critical(),
                        })
                    })
                    .collect();
                Ok(json!({ "processes": list, "count": list.len() }))
            }
            "ports" => {
                let ports = ops
                    .listening_ports(&stop)
                    .await
                    .map_err(|e| e.to_string())?;
                let list: Vec<Value> = ports
                    .into_iter()
                    .map(|p| {
                        json!({
                            "protocol": p.protocol,
                            "address": p.address,
                            "port": p.port,
                            "pid": p.pid,
                            "process": p.process,
                        })
                    })
                    .collect();
                Ok(json!({ "ports": list, "count": list.len() }))
            }
            "signal" => {
                let raw_pid = args
                    .get("pid")
                    .and_then(|v| v.as_u64())
                    .ok_or("Missing pid")?;
                let pid = u32::try_from(raw_pid)
                    .ok()
                    .filter(|&p| p >= 1)
                    .ok_or("Invalid pid (must be a positive 32-bit process ID)")?;
                let sig_str = args
                    .get("signal")
                    .and_then(|v| v.as_str())
                    .unwrap_or("TERM");
                let signal = match sig_str.to_ascii_uppercase().as_str() {
                    "TERM" | "SIGTERM" => Signal::Terminate,
                    "KILL" | "SIGKILL" => Signal::Kill,
                    other => {
                        return Err(format!(
                            "Unsupported signal '{other}' (expected TERM or KILL)"
                        ));
                    }
                };
                self.check_and_audit(
                    "remote_system",
                    &format!("host:{}", host.meta.id),
                    &format!("signal {sig_str} pid={pid}"),
                    McpActionKind::ProcessSignal { signal: sig_str },
                    true,
                )?;
                let details = ops
                    .process_details(pid, &stop)
                    .await
                    .map_err(|e| e.to_string())?;
                ops.signal(&details, signal, &stop)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "pid": pid, "signal": sig_str, "sent": true }))
            }
            other => Err(format!("Unsupported remote_system action '{other}'")),
        }
    }

    async fn tool_remote_containers(&self, args: &Value) -> Result<Value, String> {
        let host = self.resolve_target_host(args)?;
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("inventory");
        let (_, conn) = self.pool.get_ssh(host.meta.id).await?;
        let ops = RemoteOps(conn);
        let stop = CancellationToken::new();
        let engine = match ops.detect_engine(&stop).await.map_err(|e| e.to_string())? {
            pipit_remote_ops::Availability::Ready(e, _) => e,
            other => return Err(format!("Container engine unavailable: {other:?}")),
        };
        match action {
            "inventory" | "list" => {
                let inv = ops
                    .inventory(engine, &stop)
                    .await
                    .map_err(|e| e.to_string())?;
                let list: Vec<Value> = inv
                    .containers
                    .into_iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "name": c.name,
                            "image": c.image,
                            "state": c.state,
                            "project": c.project,
                            "service": c.service,
                        })
                    })
                    .collect();
                Ok(json!({
                    "engine": match engine { Engine::Docker => "docker", Engine::Podman => "podman" },
                    "containers": list,
                }))
            }
            "inspect" => {
                let cid = args
                    .get("container_id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing container_id")?;
                let details = ops
                    .inspect_container(engine, cid, &stop)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "id": cid,
                    "environment": details.environment.iter().map(|e| redact(e).text).collect::<Vec<_>>(),
                    "mounts": details.mounts.iter().map(ToString::to_string).collect::<Vec<_>>(),
                }))
            }
            "start" | "stop" | "restart" => {
                let cid = args
                    .get("container_id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing container_id")?;
                let c_action = match action {
                    "start" => ContainerAction::Start,
                    "stop" => ContainerAction::Stop,
                    _ => ContainerAction::Restart,
                };
                self.check_and_audit(
                    "remote_containers",
                    &format!("host:{}", host.meta.id),
                    &format!("container {action} {cid}"),
                    McpActionKind::ContainerAction { action },
                    true,
                )?;
                ops.container_action(engine, Some(cid), c_action, &stop)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "container_id": cid, "action": action, "ok": true }))
            }
            other => Err(format!("Unsupported remote_containers action '{other}'")),
        }
    }

    fn tool_note_query(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("search");
        let notes = self
            .vault
            .list_notes()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        if action == "read" {
            let id = args
                .get("note_id")
                .or_else(|| args.get("id"))
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("Missing note_id")?;
            let note = notes
                .into_iter()
                .find(|n| n.meta.id == id && !n.meta.is_deleted())
                .ok_or("Note not found")?;
            return Ok(json!({
                "id": note.meta.id,
                "revision": note.meta.revision,
                "title": note.title,
                "tags": note.tags,
                "linked_host_ids": note.linked_host_ids,
                "body": redact(note.body_markdown.expose()).text,
            }));
        }
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let list: Vec<Value> = notes
            .into_iter()
            .filter(|n| !n.meta.is_deleted())
            .filter(|n| {
                query.as_ref().is_none_or(|q| {
                    n.title.to_ascii_lowercase().contains(q)
                        || n.tags.iter().any(|t| t.to_ascii_lowercase().contains(q))
                })
            })
            .take(50)
            .map(|n| {
                json!({
                    "id": n.meta.id,
                    "revision": n.meta.revision,
                    "title": n.title,
                    "tags": n.tags,
                    "linked_host_ids": n.linked_host_ids,
                })
            })
            .collect();
        Ok(json!({ "notes": list, "count": list.len() }))
    }

    fn tool_note_edit(&self, args: &Value) -> Result<Value, String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or("Missing action (create/update/replace)")?;
        self.check_and_audit(
            "note_edit",
            "workspace:notes",
            &format!("note_edit {action}"),
            McpActionKind::NoteEdit,
            true,
        )?;
        match action {
            "create" => {
                let title = args
                    .get("title")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing title")?
                    .to_owned();
                let body = args
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let tags: Vec<String> = args
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let record = NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title,
                    folder_id: None,
                    tags,
                    linked_host_ids: Vec::new(),
                    body_markdown: SecretText::new(body),
                };
                let saved = self
                    .vault
                    .save_note(record, None)
                    .map_err(|e| format!("Failed to save note: {e}"))?;
                Ok(json!({ "id": saved.meta.id, "revision": saved.meta.revision, "created": true }))
            }
            "update" | "replace" => {
                let id = args
                    .get("note_id")
                    .or_else(|| args.get("id"))
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or("Missing note_id")?;
                let revision = args
                    .get("expected_revision")
                    .or_else(|| args.get("revision"))
                    .and_then(|v| v.as_u64())
                    .ok_or("Missing expected_revision")?;
                let mut note = self
                    .vault
                    .list_notes()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|n| n.meta.id == id && !n.meta.is_deleted())
                    .ok_or("Note not found")?;
                if action == "update" {
                    if let Some(t) = args.get("title").and_then(|v| v.as_str()) {
                        note.title = t.to_owned();
                    }
                    if let Some(b) = args.get("body").and_then(|v| v.as_str()) {
                        note.body_markdown = SecretText::new(b.to_owned());
                    }
                } else {
                    let old_text = args
                        .get("old_text")
                        .and_then(|v| v.as_str())
                        .ok_or("Missing old_text")?;
                    let new_text = args
                        .get("new_text")
                        .and_then(|v| v.as_str())
                        .ok_or("Missing new_text")?;
                    let current = note.body_markdown.expose();
                    let matches = current.matches(old_text).count();
                    if matches != 1 {
                        return Err(format!(
                            "replace requires old_text to match exactly once (found {matches})"
                        ));
                    }
                    note.body_markdown = SecretText::new(current.replacen(old_text, new_text, 1));
                }
                let saved = self
                    .vault
                    .save_note(note, Some(revision))
                    .map_err(|e| format!("Failed to update note: {e}"))?;
                Ok(json!({ "id": saved.meta.id, "revision": saved.meta.revision, "updated": true }))
            }
            other => Err(format!("Unsupported note_edit action '{other}'")),
        }
    }

    fn tool_snippet_query(&self, args: &Value) -> Result<Value, String> {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        let snippets = self
            .vault
            .list_snippets()
            .map_err(|e| format!("Vault unavailable: {e}"))?;
        let list: Vec<Value> = snippets
            .into_iter()
            .filter(|s| !s.meta.is_deleted())
            .filter(|s| {
                query.as_ref().is_none_or(|q| {
                    s.name.to_ascii_lowercase().contains(q)
                        || s.body.to_ascii_lowercase().contains(q)
                        || s.tags.iter().any(|t| t.to_ascii_lowercase().contains(q))
                })
            })
            .take(50)
            .map(|s| {
                json!({
                    "id": s.meta.id,
                    "name": s.name,
                    "description": s.description,
                    "tags": s.tags,
                    "body": redact(&s.body).text,
                })
            })
            .collect();
        Ok(json!({ "snippets": list, "count": list.len() }))
    }

    fn read_resource(&self, uri: &str) -> Result<Value, String> {
        if uri == "pipit://hosts" {
            let val = self.tool_list_hosts(&json!({}))?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": val.to_string(),
                }]
            }));
        }
        if let Some(id_str) = uri.strip_prefix("pipit://notes/") {
            let note = self.tool_note_query(&json!({ "action": "read", "note_id": id_str }))?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": note["body"].as_str().unwrap_or(""),
                }]
            }));
        }
        Err(format!("Resource '{uri}' is unavailable in headless mode"))
    }

    fn page_or_inline(&self, text: &str) -> (String, Option<String>, Option<usize>, usize) {
        let total = text.len();
        if total <= MAX_INLINE_OUTPUT_BYTES {
            return (text.to_owned(), None, None, total);
        }
        let mut end = MAX_INLINE_OUTPUT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let output_id = self.outputs.put(text.to_owned());
        (text[..end].to_owned(), Some(output_id), Some(end), total)
    }
}

fn resolve_allowed_hosts(
    vault: &VaultService,
    mcp: &McpSettings,
    cli_filters: &[String],
) -> Result<HashSet<Uuid>, String> {
    let hosts = vault
        .list_hosts()
        .map_err(|e| format!("Failed to list saved hosts: {e}"))?;
    let base: HashSet<Uuid> = match mcp.authorization_scope() {
        pipit_core::ai_settings::McpAuthorizationScope::AllHosts => hosts
            .iter()
            .filter(|h| !h.meta.is_deleted())
            .map(|h| h.meta.id)
            .collect(),
        pipit_core::ai_settings::McpAuthorizationScope::AllConnectedHosts => {
            // Headless mode has no GUI connected sessions.
            HashSet::new()
        }
        pipit_core::ai_settings::McpAuthorizationScope::SelectedHosts => hosts
            .iter()
            .filter(|h| !h.meta.is_deleted() && mcp.allowed_hosts.contains(&h.meta.id))
            .map(|h| h.meta.id)
            .collect(),
    };

    if cli_filters.is_empty() {
        return Ok(base);
    }

    let mut narrowed = HashSet::new();
    for filter in cli_filters {
        for host in &hosts {
            if !base.contains(&host.meta.id) {
                continue;
            }
            if host.meta.id.to_string().eq_ignore_ascii_case(filter)
                || host.name.eq_ignore_ascii_case(filter)
            {
                narrowed.insert(host.meta.id);
            }
        }
    }
    Ok(narrowed)
}

fn unlock_vault_headless(vault: &VaultService) -> Result<(), String> {
    if vault.status() == VaultStatus::Unlocked {
        return Ok(());
    }
    if let Ok(password) = std::env::var("PIPIT_VAULT_PASSWORD")
        && !password.is_empty()
    {
        return vault
            .unlock_with_password(&password)
            .map_err(|e| format!("Failed to unlock Vault with PIPIT_VAULT_PASSWORD: {e}"));
    }
    if vault.has_biometric_unlock() {
        let attempt = vault.begin_unlock_attempt();
        if let Ok(prepared) = vault.prepare_unlock_with_biometric(attempt)
            && vault.complete_unlock(prepared).is_ok()
        {
            return Ok(());
        }
    }
    Err("Vault is locked. Enable Keychain/biometric unlock in Pipit Term or pass PIPIT_VAULT_PASSWORD via environment.".into())
}

pub async fn run_headless(config: HeadlessConfig) -> Result<(), String> {
    let store = SettingsStore::open(config.settings_path.clone());
    let settings = store.snapshot();
    if !settings.mcp.headless.enabled {
        return Err(
            "Headless MCP CLI (`pipit-mcp serve`) is disabled in Pipit Term Settings. Enable it first in Settings -> AI & MCP.".into(),
        );
    }

    let audit = AuditLog::beside(&config.settings_path);
    audit
        .verify_writable()
        .map_err(|e| format!("Refusing to start headless MCP: audit log is not writable ({e})"))?;

    let vault = Arc::new(VaultService::open(&config.vault_path).map_err(|e| {
        format!(
            "Failed to open Vault at {}: {e}",
            config.vault_path.display()
        )
    })?);
    unlock_vault_headless(&vault)?;

    let effective_mode = config.mode.clamp(settings.mcp.headless.max_mode);
    let allowed_host_ids = resolve_allowed_hosts(&vault, &settings.mcp, &config.host_filters)?;

    let runtime = Arc::new(HeadlessRuntime {
        pool: HostPool::new(Arc::clone(&vault)),
        vault,
        audit,
        audit_retention_days: settings.ai.audit_retention_days,
        effective_mode,
        allowed_host_ids,
        outputs: OutputStore::new(),
        idempotency: IdempotencyCache::new(),
        jobs: Arc::new(Mutex::new(HashMap::new())),
        transfers: Arc::new(Mutex::new(HashMap::new())),
        client_name: Mutex::new(None),
    });

    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();

    loop {
        let frame = match read_frame(&mut stdin).await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("Headless stdin read error: {e}");
                break;
            }
        };
        let Ok(msg) = serde_json::from_slice::<Value>(&frame) else {
            let reply = jsonrpc_error(Value::Null, -32700, "Parse error");
            write_line(&mut stdout, &reply).await;
            continue;
        };
        let id = msg.get("id").map(sanitize_id);
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        let reply = match method {
            "initialize" => {
                if let Some(name) = params
                    .get("clientInfo")
                    .and_then(|c| c.get("name"))
                    .and_then(|v| v.as_str())
                {
                    *runtime.client_name.lock() = Some(name.to_owned());
                }
                let suggested = params
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("2025-11-25");
                id.map(|id| jsonrpc_ok(id, initialize_result(suggested, false)))
            }
            "notifications/initialized" | "notifications/cancelled" => None,
            "ping" => id.map(|id| jsonrpc_ok(id, json!({}))),
            "tools/list" => {
                let tools = visible_tools_json(runtime.access_level_for_catalog(), true);
                id.map(|id| jsonrpc_ok(id, json!({ "tools": tools })))
            }
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let output = runtime.handle_tool_call(name, args).await;
                id.map(|id| jsonrpc_ok(id, output.to_mcp_result()))
            }
            "resources/list" => {
                id.map(|id| jsonrpc_ok(id, json!({ "resources": static_resources_json(true) })))
            }
            "resources/templates/list" => id.map(|id| {
                jsonrpc_ok(
                    id,
                    json!({ "resourceTemplates": resource_templates_json(true) }),
                )
            }),
            "resources/read" => {
                let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                let result = match runtime.read_resource(uri) {
                    Ok(v) => id.map(|id| jsonrpc_ok(id, v)),
                    Err(e) => id.map(|id| jsonrpc_error(id, -32002, &e)),
                };
                result
            }
            _ => id.map(|id| jsonrpc_error(id, -32601, &format!("Method not found: {method}"))),
        };

        if let Some(response) = reply {
            write_line(&mut stdout, &response).await;
        }
    }

    for job in runtime.jobs.lock().values() {
        job.cancel.cancel();
    }
    for transfer in runtime.transfers.lock().values() {
        transfer.cancel.cancel();
    }
    runtime.pool.disconnect_all().await;
    Ok(())
}

async fn write_line(stdout: &mut tokio::io::Stdout, value: &Value) {
    if let Ok(mut bytes) = serde_json::to_vec(value) {
        bytes.push(b'\n');
        let _ = stdout.write_all(&bytes).await;
        let _ = stdout.flush().await;
    }
}
