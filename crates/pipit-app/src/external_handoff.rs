//! The Windows workbench endpoint. Authentication precedes secret-bearing frames.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pipit_core::external_tools::{ToolId, ToolResultCode};
pub use pipit_plugin_ipc::WorkbenchControl;
use pipit_plugin_ipc::{HandoffError, HandoffRequest};
use tokio::sync::mpsc;
use uuid::Uuid;

pub type PluginVerifier =
    dyn Fn(ToolId, &Path) -> Result<Box<dyn Send>, HandoffError> + Send + Sync;

#[derive(Clone)]
pub struct ServiceConfig {
    pub main_path: PathBuf,
    pub installation_id: Uuid,
    /// Check the registered executable signature/path/binding and hold a use lease.
    pub verify_plugin: Arc<PluginVerifier>,
    pub control_tx: mpsc::Sender<WorkbenchControl>,
}

struct Record {
    expires_at_ms: i64,
    active: bool,
}

#[derive(Default)]
struct Deduplicator(Mutex<HashMap<Uuid, Record>>);

impl Deduplicator {
    fn reserve(
        self: &Arc<Self>,
        id: Uuid,
        expires_at_ms: i64,
        now: i64,
    ) -> Result<Reservation, ToolResultCode> {
        let mut records = self.0.lock().unwrap_or_else(|error| error.into_inner());
        records.retain(|_, record| record.active || record.expires_at_ms > now);
        if records.contains_key(&id) {
            return Err(ToolResultCode::InvalidRequest);
        }
        if records.len() >= 4096 {
            return Err(ToolResultCode::QueueFull);
        }
        records.insert(
            id,
            Record {
                expires_at_ms,
                active: true,
            },
        );
        Ok(Reservation {
            owner: Arc::clone(self),
            id,
        })
    }
}

struct Reservation {
    owner: Arc<Deduplicator>,
    id: Uuid,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(record) = self
            .owner
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(&self.id)
        {
            record.active = false;
        }
    }
}

#[cfg(windows)]
pub use platform::{StartOutcome, WorkbenchInstance, forward_control, start};

#[cfg(windows)]
mod platform {
    use super::*;
    use std::time::Duration;

    use pipit_core::external_tools::{
        ExternalToolRequest, ExternalToolValidationError, MAX_REQUEST_BYTES,
        TOOL_COMMUNICATION_VERSION, ToolResult,
    };
    use pipit_plugin_ipc::windows::{Endpoint, InstanceMutex, same_path};
    use pipit_plugin_ipc::{
        MAX_CONTROL_BYTES, PeerHello, PeerRole, ServerHello, ToolReply, now_ms, read_frame,
        read_frame_bytes, write_frame,
    };
    use tokio::io::AsyncReadExt;
    use tokio::net::windows::named_pipe::NamedPipeServer;
    use tokio::runtime::Handle;
    use tokio::sync::{Semaphore, watch};
    use tokio::task::{JoinHandle, JoinSet};

    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

    pub enum StartOutcome {
        Primary(WorkbenchInstance),
        Existing,
    }

    pub struct WorkbenchInstance {
        _instance: InstanceMutex,
        stop: watch::Sender<bool>,
        listener: JoinHandle<()>,
    }

    impl Drop for WorkbenchInstance {
        fn drop(&mut self) {
            self.stop.send_replace(true);
            self.listener.abort();
        }
    }

    /// Call on every Windows launch, including ordinary starts, before opening a window.
    pub fn start(
        runtime: &Handle,
        config: ServiceConfig,
        inbox: mpsc::Sender<HandoffRequest>,
    ) -> Result<StartOutcome, HandoffError> {
        let endpoint = Endpoint::new(&config.main_path, config.installation_id)?;
        let Some(instance) = endpoint.acquire_instance()? else {
            return Ok(StartOutcome::Existing);
        };
        let _entered = runtime.enter();
        let first = endpoint.create_server(true)?;
        let (stop, stopped) = watch::channel(false);
        let listener = runtime.spawn(accept_loop(endpoint, first, config, inbox, stopped));
        Ok(StartOutcome::Primary(WorkbenchInstance {
            _instance: instance,
            stop,
            listener,
        }))
    }

    async fn accept_loop(
        endpoint: Endpoint,
        mut pipe: NamedPipeServer,
        config: ServiceConfig,
        inbox: mpsc::Sender<HandoffRequest>,
        mut stopped: watch::Receiver<bool>,
    ) {
        let deduplicator = Arc::new(Deduplicator::default());
        let semaphore = Arc::new(Semaphore::new(32));
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                result = pipe.connect() => { if result.is_err() { break; } },
                _ = stopped.changed() => break,
                Some(_) = clients.join_next(), if !clients.is_empty() => continue,
            }
            // Reserve the next listening instance before dispatching this client.
            let Ok(next) = endpoint.create_server(false) else {
                break;
            };
            let connected = std::mem::replace(&mut pipe, next);
            let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                drop(connected);
                continue;
            };
            let endpoint = endpoint.clone();
            let config = config.clone();
            let inbox = inbox.clone();
            let deduplicator = Arc::clone(&deduplicator);
            let stopped = stopped.clone();
            clients.spawn(async move {
                let _permit = permit;
                // Error variants intentionally contain no raw peer data or request bytes.
                let _ =
                    serve_client(endpoint, connected, config, inbox, deduplicator, stopped).await;
            });
        }
        clients.abort_all();
    }

    async fn serve_client(
        endpoint: Endpoint,
        mut pipe: NamedPipeServer,
        config: ServiceConfig,
        inbox: mpsc::Sender<HandoffRequest>,
        deduplicator: Arc<Deduplicator>,
        mut stopped: watch::Receiver<bool>,
    ) -> Result<(), HandoffError> {
        // The token, login session and PID are checked before reading any client payload.
        let peer = endpoint.verify_client(&pipe)?;
        let hello: PeerHello = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut pipe, 1024))
            .await
            .map_err(|_| HandoffError::Timeout)??;
        if let Err(error) = hello.validate() {
            let _ = write_frame(
                &mut pipe,
                &ServerHello {
                    communication_version: TOOL_COMMUNICATION_VERSION,
                    accepted: false,
                },
            )
            .await;
            return Err(error);
        }
        let lease: Option<Box<dyn Send>> = match hello.role {
            PeerRole::Workbench => {
                if !same_path(&peer.path, &endpoint.main_path) {
                    return Err(HandoffError::Identity);
                }
                None
            }
            PeerRole::Tool(tool) => {
                let verifier = Arc::clone(&config.verify_plugin);
                let path = peer.path.clone();
                let lease = tokio::time::timeout(
                    HANDSHAKE_TIMEOUT,
                    tokio::task::spawn_blocking(move || verifier(tool, &path)),
                )
                .await
                .map_err(|_| HandoffError::Timeout)?
                .map_err(|_| HandoffError::UntrustedPlugin)??;
                Some(lease)
            }
        };
        // The launcher sends a credential-bearing request only after this acknowledgement.
        write_frame(
            &mut pipe,
            &ServerHello {
                communication_version: TOOL_COMMUNICATION_VERSION,
                accepted: true,
            },
        )
        .await?;
        if hello.role == PeerRole::Workbench {
            let control: WorkbenchControl =
                tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut pipe, MAX_CONTROL_BYTES))
                    .await
                    .map_err(|_| HandoffError::Timeout)??;
            control.validate()?;
            let code = match config.control_tx.try_send(control) {
                Ok(()) => ToolResultCode::Completed,
                Err(mpsc::error::TrySendError::Full(_)) => ToolResultCode::QueueFull,
                Err(mpsc::error::TrySendError::Closed(_)) => ToolResultCode::WorkspaceExited,
            };
            return write_frame(&mut pipe, &ToolResult::new(hello.request_id, code)).await;
        }
        let bytes = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            read_frame_bytes(&mut pipe, MAX_REQUEST_BYTES),
        )
        .await
        .map_err(|_| HandoffError::Timeout)??;
        let request = match ExternalToolRequest::decode_wire(&bytes, now_ms()) {
            Ok(request)
                if request.request_id == hello.request_id
                    && hello.role == PeerRole::Tool(request.tool_id) =>
            {
                request
            }
            Err(ExternalToolValidationError::Expired) => {
                return write_frame(
                    &mut pipe,
                    &ToolResult::new(hello.request_id, ToolResultCode::Expired),
                )
                .await;
            }
            Err(ExternalToolValidationError::UnsupportedCommunicationVersion) => {
                return write_frame(
                    &mut pipe,
                    &ToolResult::new(hello.request_id, ToolResultCode::ProtocolMismatch),
                )
                .await;
            }
            _ => {
                return write_frame(
                    &mut pipe,
                    &ToolResult::new(hello.request_id, ToolResultCode::InvalidRequest),
                )
                .await;
            }
        };
        // Drop and zeroize the encoded secret immediately after producing the one-use model.
        drop(bytes);
        let _reservation =
            match deduplicator.reserve(request.request_id, request.expires_at_ms, now_ms()) {
                Ok(reservation) => reservation,
                Err(code) => {
                    return write_frame(&mut pipe, &ToolResult::new(request.request_id, code))
                        .await;
                }
            };
        let reply = ToolReply::new(request.request_id, request.expires_at_ms);
        if let Some(lease) = lease {
            reply.hold_use_lease(lease);
        }
        let delivered = HandoffRequest {
            request,
            reply: reply.clone(),
        };
        match inbox.try_send(delivered) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                reply.finish(ToolResultCode::QueueFull, None);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                reply.finish(ToolResultCode::WorkspaceExited, None);
            }
        }
        let mut changes = reply.subscribe();
        let mut unexpected = [0u8; 1];
        loop {
            let state = reply.snapshot();
            if let Some(result) = state.result {
                return tokio::time::timeout(HANDSHAKE_TIMEOUT, write_frame(&mut pipe, &result))
                    .await
                    .map_err(|_| HandoffError::Timeout)?;
            }
            let until_expiry =
                Duration::from_millis(reply.expires_at_ms().saturating_sub(now_ms()).max(0) as u64);
            tokio::select! {
                _ = changes.changed() => {},
                _ = tokio::time::sleep(until_expiry), if !state.confirmed => reply.cancel(ToolResultCode::Expired),
                _ = pipe.read(&mut unexpected) => { reply.cancel(ToolResultCode::CallerDisconnected); return Err(HandoffError::Unavailable); },
                _ = stopped.changed() => { reply.cancel(ToolResultCode::WorkspaceExited); },
            }
        }
    }

    /// Forward a normal URL/activation from another authentic instance of this app.
    pub async fn forward_control(
        config: &ServiceConfig,
        control: WorkbenchControl,
    ) -> Result<(), HandoffError> {
        control.validate()?;
        let endpoint = Endpoint::new(&config.main_path, config.installation_id)?;
        let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
        let mut pipe = loop {
            if let Ok(pipe) = endpoint.open_client() {
                break pipe;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(HandoffError::Timeout);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let _peer = endpoint.verify_server(&pipe)?;
        let request_id = Uuid::new_v4();
        write_frame(
            &mut pipe,
            &PeerHello {
                communication_version: TOOL_COMMUNICATION_VERSION,
                request_id,
                role: PeerRole::Workbench,
            },
        )
        .await?;
        let hello: ServerHello =
            tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut pipe, 1024))
                .await
                .map_err(|_| HandoffError::Timeout)??;
        if !hello.accepted || hello.communication_version != TOOL_COMMUNICATION_VERSION {
            return Err(HandoffError::ProtocolMismatch);
        }
        write_frame(&mut pipe, &control).await?;
        let result: ToolResult =
            tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut pipe, 1024))
                .await
                .map_err(|_| HandoffError::Timeout)??;
        result
            .validate()
            .map_err(|_| HandoffError::InvalidRequest)?;
        if result.request_id != request_id || result.code != ToolResultCode::Completed {
            return Err(HandoffError::Unavailable);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_ids_do_not_create_another_session_and_real_clicks_stay_independent() {
        let dedup = Arc::new(Deduplicator::default());
        let first = Uuid::new_v4();
        let reservation = dedup.reserve(first, 200, 100).unwrap();
        assert!(matches!(
            dedup.reserve(first, 200, 100),
            Err(ToolResultCode::InvalidRequest)
        ));
        assert!(dedup.reserve(Uuid::new_v4(), 200, 100).is_ok());
        drop(reservation);
        assert!(matches!(
            dedup.reserve(first, 200, 199),
            Err(ToolResultCode::InvalidRequest)
        ));
        assert!(dedup.reserve(first, 400, 201).is_ok());
    }
}

#[cfg(all(test, windows))]
#[path = "external_handoff/runtime_tests.rs"]
mod runtime_tests;
