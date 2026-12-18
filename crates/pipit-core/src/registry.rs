use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::broadcast;

use crate::error::{CoreError, CoreResult};
use crate::session::{SessionEvent, SessionId, SessionKind, SessionMetadata, SessionState};
use crate::transport::{DesktopSessionHandle, TerminalTransport};

/// Registry-owned lifetime of a file workspace; it cannot execute terminal input.
pub trait FileSessionControl: Send + Sync {
    fn close(&self) -> CoreResult<()>;
}

/// Session family payload owned by `SessionRegistry`.
#[derive(Clone)]
pub enum SessionPayload {
    Terminal {
        transport: Arc<dyn TerminalTransport>,
        /// Optional type-erased runtime handle (e.g., `Arc<TerminalSession>` from `pipit-terminal`)
        /// allowing UI views to resolve the live terminal engine by `SessionId`.
        runtime: Option<Arc<dyn Any + Send + Sync>>,
    },
    Desktop {
        handle: DesktopSessionHandle,
    },
    Files {
        control: Arc<dyn FileSessionControl>,
    },
}

impl SessionPayload {
    pub fn kind(&self) -> SessionKind {
        match self {
            Self::Terminal { .. } => SessionKind::Terminal,
            Self::Desktop { .. } => SessionKind::Desktop,
            Self::Files { .. } => SessionKind::Files,
        }
    }

    pub fn transport(&self) -> Option<Arc<dyn TerminalTransport>> {
        match self {
            Self::Terminal { transport, .. } => Some(Arc::clone(transport)),
            Self::Desktop { .. } | Self::Files { .. } => None,
        }
    }

    pub fn runtime_as<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        match self {
            Self::Terminal {
                runtime: Some(rt), ..
            } => Arc::clone(rt).downcast::<T>().ok(),
            _ => None,
        }
    }

    pub fn desktop_handle(&self) -> Option<DesktopSessionHandle> {
        match self {
            Self::Desktop { handle } => Some(handle.clone()),
            Self::Terminal { .. } | Self::Files { .. } => None,
        }
    }

    pub fn close(&self) -> CoreResult<()> {
        match self {
            Self::Terminal { transport, .. } => transport.close(),
            Self::Desktop { handle } => handle.close(),
            Self::Files { control } => control.close(),
        }
    }
}

/// Cloneable handle returned when resolving a session from `SessionRegistry`.
///
/// Dropping a `SessionHandle` in a UI view does NOT terminate or remove the session;
/// the session remains owned by `SessionRegistry` until `close_session` is called.
#[derive(Clone)]
pub struct SessionHandle {
    metadata: Arc<RwLock<SessionMetadata>>,
    payload: SessionPayload,
}

impl SessionHandle {
    pub fn id(&self) -> SessionId {
        self.metadata.read().id
    }

    pub fn kind(&self) -> SessionKind {
        self.payload.kind()
    }

    pub fn metadata(&self) -> SessionMetadata {
        self.metadata.read().clone()
    }

    pub fn payload(&self) -> &SessionPayload {
        &self.payload
    }

    pub fn transport(&self) -> Option<Arc<dyn TerminalTransport>> {
        self.payload.transport()
    }

    pub fn runtime_as<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.payload.runtime_as::<T>()
    }

    pub fn desktop_handle(&self) -> Option<DesktopSessionHandle> {
        self.payload.desktop_handle()
    }
}

struct SessionEntry {
    metadata: Arc<RwLock<SessionMetadata>>,
    payload: SessionPayload,
}

/// Global thread-safe owner of all live Terminal and Desktop sessions.
///
/// UI views and `DockArea` panels store only lightweight `SessionId` values and resolve
/// handles from `SessionRegistry`, guaranteeing zero disconnects during layout changes.
pub struct SessionRegistry {
    entries: RwLock<HashMap<SessionId, SessionEntry>>,
    order: RwLock<Vec<SessionId>>,
    events_tx: broadcast::Sender<SessionEvent>,
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionRegistry {
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            entries: RwLock::new(HashMap::new()),
            order: RwLock::new(Vec::new()),
            events_tx,
        }
    }

    /// Subscribe to registry lifecycle and metadata broadcast events.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    /// Register a new live terminal or desktop session and return its `SessionId`.
    pub fn register(
        &self,
        metadata: SessionMetadata,
        payload: SessionPayload,
    ) -> CoreResult<SessionId> {
        let id = metadata.id;
        {
            let mut entries = self.entries.write();
            if entries.contains_key(&id) {
                return Err(CoreError::SessionAlreadyExists(id.to_string()));
            }
            entries.insert(
                id,
                SessionEntry {
                    metadata: Arc::new(RwLock::new(metadata.clone())),
                    payload,
                },
            );
            self.order.write().push(id);
        }
        let _ = self.events_tx.send(SessionEvent::Registered(metadata));
        Ok(id)
    }

    /// Convenience helper to register a `Terminal` session.
    pub fn register_terminal(
        &self,
        metadata: SessionMetadata,
        transport: Arc<dyn TerminalTransport>,
        runtime: Option<Arc<dyn Any + Send + Sync>>,
    ) -> CoreResult<SessionId> {
        self.register(metadata, SessionPayload::Terminal { transport, runtime })
    }

    /// Convenience helper to register a `Desktop` session (Wave 5 seam).
    pub fn register_desktop(
        &self,
        metadata: SessionMetadata,
        handle: DesktopSessionHandle,
    ) -> CoreResult<SessionId> {
        self.register(metadata, SessionPayload::Desktop { handle })
    }

    pub fn register_files(
        &self,
        metadata: SessionMetadata,
        control: Arc<dyn FileSessionControl>,
    ) -> CoreResult<SessionId> {
        self.register(metadata, SessionPayload::Files { control })
    }

    /// Resolve a live session handle by `SessionId` without taking ownership.
    pub fn get(&self, id: SessionId) -> Option<SessionHandle> {
        let entries = self.entries.read();
        entries.get(&id).map(|entry| SessionHandle {
            metadata: Arc::clone(&entry.metadata),
            payload: entry.payload.clone(),
        })
    }

    /// List metadata for all currently registered sessions in registration order.
    pub fn list(&self) -> Vec<SessionMetadata> {
        let entries = self.entries.read();
        let order = self.order.read();
        order
            .iter()
            .filter_map(|id| entries.get(id).map(|e| e.metadata.read().clone()))
            .collect()
    }

    /// Number of active entries currently owned by the registry.
    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }

    /// Mutate metadata for an existing session and broadcast `MetadataUpdated`
    /// (and `StateChanged` if `state` changed).
    pub fn update_metadata<F>(&self, id: SessionId, mutate: F) -> CoreResult<SessionMetadata>
    where
        F: FnOnce(&mut SessionMetadata),
    {
        let (updated, state_changed) = {
            let entries = self.entries.read();
            let entry = entries
                .get(&id)
                .ok_or_else(|| CoreError::SessionNotFound(id.to_string()))?;
            let mut meta = entry.metadata.write();
            let old_state = meta.state.clone();
            mutate(&mut meta);
            let new_state = meta.state.clone();
            (meta.clone(), (old_state != new_state).then_some(new_state))
        };

        if let Some(state) = state_changed {
            let _ = self
                .events_tx
                .send(SessionEvent::StateChanged { id, state });
        }
        let _ = self
            .events_tx
            .send(SessionEvent::MetadataUpdated(updated.clone()));
        Ok(updated)
    }

    /// Update only the lifecycle state of an existing session.
    pub fn set_state(&self, id: SessionId, state: SessionState) -> CoreResult<()> {
        self.update_metadata(id, |meta| {
            meta.state = state;
        })?;
        Ok(())
    }

    /// Explicitly terminate and remove a session from the registry.
    pub fn close_session(&self, id: SessionId) -> CoreResult<()> {
        let entry = {
            let mut entries = self.entries.write();
            let entry = entries
                .remove(&id)
                .ok_or_else(|| CoreError::SessionNotFound(id.to_string()))?;
            self.order.write().retain(|existing| *existing != id);
            entry
        };

        // Signal underlying transport to close.
        let close_result = entry.payload.close();

        // Transition metadata state to Exited if not already exited.
        let new_state = {
            let mut meta = entry.metadata.write();
            if !matches!(meta.state, SessionState::Exited { .. }) {
                meta.state = SessionState::Exited { code: None };
            }
            meta.state.clone()
        };

        let _ = self.events_tx.send(SessionEvent::StateChanged {
            id,
            state: new_state,
        });
        let _ = self.events_tx.send(SessionEvent::Closed { id });

        close_result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use tokio::sync::mpsc;

    use super::*;
    use crate::session::TerminalSize;
    use crate::transport::{
        DesktopFrameUpdate, DesktopGeometry, DesktopInputEvent, DesktopTransport, TransportOutput,
    };

    struct MockTerminalTransport {
        closed: AtomicBool,
    }

    impl MockTerminalTransport {
        fn new() -> Self {
            Self {
                closed: AtomicBool::new(false),
            }
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }
    }

    impl TerminalTransport for MockTerminalTransport {
        fn write(&self, _data: &[u8]) -> CoreResult<()> {
            if self.is_closed() {
                return Err(CoreError::TransportClosed);
            }
            Ok(())
        }

        fn resize(&self, _size: TerminalSize) -> CoreResult<()> {
            Ok(())
        }

        fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
            None
        }

        fn close(&self) -> CoreResult<()> {
            self.closed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn protocol_label(&self) -> &'static str {
            "Mock PTY"
        }
    }

    struct MockDesktopTransport {
        closed: AtomicBool,
        geometry: RwLock<DesktopGeometry>,
        inputs: RwLock<Vec<DesktopInputEvent>>,
    }

    impl MockDesktopTransport {
        fn new() -> Self {
            Self {
                closed: AtomicBool::new(false),
                geometry: RwLock::new(DesktopGeometry {
                    width: 1920,
                    height: 1080,
                    scale_factor: 2,
                }),
                inputs: RwLock::new(Vec::new()),
            }
        }
    }

    impl DesktopTransport for MockDesktopTransport {
        fn geometry(&self) -> DesktopGeometry {
            *self.geometry.read()
        }

        fn resize(&self, geometry: DesktopGeometry) -> CoreResult<()> {
            *self.geometry.write() = geometry;
            Ok(())
        }

        fn send_input(&self, event: DesktopInputEvent) -> CoreResult<()> {
            self.inputs.write().push(event);
            Ok(())
        }

        fn take_frame_rx(&self) -> Option<mpsc::Receiver<DesktopFrameUpdate>> {
            None
        }

        fn close(&self) -> CoreResult<()> {
            self.closed.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn protocol_label(&self) -> &'static str {
            "RDP"
        }
    }

    #[test]
    fn register_retrieve_and_detach_view_without_disconnect() {
        let registry = SessionRegistry::new();
        let transport = Arc::new(MockTerminalTransport::new());
        let id = SessionId::new();
        let meta = SessionMetadata::new_terminal(id, "zsh", "Local PTY");

        let registered_id = registry
            .register_terminal(meta, transport.clone(), Some(Arc::new(42_u64)))
            .expect("register terminal");
        assert_eq!(registered_id, id);

        // Simulate a UI view resolving a handle and then unmounting (dropping handle).
        {
            let view_handle = registry.get(id).expect("session must exist");
            assert_eq!(view_handle.kind(), SessionKind::Terminal);
            assert_eq!(view_handle.metadata().title, "zsh");
            assert_eq!(*view_handle.runtime_as::<u64>().unwrap(), 42);
        }

        // After view detach, session is still alive and transport is not closed.
        assert!(!transport.is_closed());
        assert_eq!(registry.len(), 1);
        assert!(registry.get(id).is_some());
    }

    #[test]
    fn lifecycle_transitions_and_explicit_cleanup() {
        let registry = SessionRegistry::new();
        let mut rx = registry.subscribe();
        let transport = Arc::new(MockTerminalTransport::new());
        let id = SessionId::new();
        let meta = SessionMetadata::new_terminal(id, "prod-01", "Local PTY");

        registry
            .register_terminal(meta, transport.clone(), None)
            .unwrap();

        // Registered event
        assert!(matches!(rx.try_recv(), Ok(SessionEvent::Registered(_))));

        // Natural exit transition
        registry
            .set_state(id, SessionState::Exited { code: Some(0) })
            .unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(SessionEvent::StateChanged {
                state: SessionState::Exited { code: Some(0) },
                ..
            })
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(SessionEvent::MetadataUpdated(_))
        ));

        // Explicit close removes session and closes transport
        registry.close_session(id).unwrap();
        assert!(transport.is_closed());
        assert!(registry.is_empty());
        assert!(registry.get(id).is_none());

        // Drain events and ensure Closed was emitted
        let mut saw_closed = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, SessionEvent::Closed { id: closed_id } if closed_id == id) {
                saw_closed = true;
            }
        }
        assert!(saw_closed, "expected SessionEvent::Closed");
    }

    #[test]
    fn desktop_session_seam_registers_and_dispatches_input() {
        let registry = SessionRegistry::new();
        let desktop_transport = Arc::new(MockDesktopTransport::new());
        let id = SessionId::new();
        let mut meta = SessionMetadata::new_desktop(id, "win-bastion", "RDP");
        meta.group = Some("Production".to_string());

        registry
            .register_desktop(meta, DesktopSessionHandle::new(desktop_transport.clone()))
            .unwrap();

        let handle = registry.get(id).expect("desktop session exists");
        assert_eq!(handle.kind(), SessionKind::Desktop);
        assert_eq!(handle.metadata().protocol_label, "RDP");
        assert_eq!(handle.metadata().group.as_deref(), Some("Production"));

        let desktop = handle.desktop_handle().expect("desktop handle");
        assert_eq!(desktop.geometry().width, 1920);
        desktop
            .send_input(DesktopInputEvent::PointerMove { x: 100, y: 200 })
            .unwrap();
        assert_eq!(desktop_transport.inputs.read().len(), 1);

        registry.close_session(id).unwrap();
        assert!(desktop_transport.closed.load(Ordering::SeqCst));
    }
}
