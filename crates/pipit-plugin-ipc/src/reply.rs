use std::sync::{Arc, Mutex};

use pipit_core::external_tools::{ExternalToolRequest, ToolResult, ToolResultCode};
use tokio::sync::watch;
use uuid::Uuid;

use crate::now_ms;

pub struct HandoffRequest {
    pub request: ExternalToolRequest,
    pub reply: ToolReply,
}

impl std::fmt::Debug for HandoffRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandoffRequest")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct ToolReplyState {
    pub confirmed: bool,
    pub cancelled: bool,
    pub result: Option<ToolResult>,
}

struct ReplyState {
    request_id: Uuid,
    expires_at_ms: i64,
    snapshot: Mutex<ToolReplyState>,
    changes: watch::Sender<ToolReplyState>,
    use_lease: Mutex<Option<Box<dyn Send>>>,
}

/// A request-specific completion and cancellation channel; it never owns a secret.
#[derive(Clone)]
pub struct ToolReply(Arc<ReplyState>);

impl ToolReply {
    pub fn new(request_id: Uuid, expires_at_ms: i64) -> Self {
        let snapshot = ToolReplyState {
            confirmed: false,
            cancelled: false,
            result: None,
        };
        let (changes, _) = watch::channel(snapshot.clone());
        Self(Arc::new(ReplyState {
            request_id,
            expires_at_ms,
            snapshot: Mutex::new(snapshot),
            changes,
            use_lease: Mutex::new(None),
        }))
    }

    pub fn request_id(&self) -> Uuid {
        self.0.request_id
    }
    pub fn expires_at_ms(&self) -> i64 {
        self.0.expires_at_ms
    }

    /// The lease follows the last UI/session handle, including asynchronous disconnect cleanup.
    pub fn hold_use_lease(&self, lease: Box<dyn Send>) {
        *self
            .0
            .use_lease
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(lease);
    }

    /// The UI must call this after unlock and explicit consent, before any DNS/network I/O.
    pub fn mark_confirmed(&self) -> bool {
        self.mark_confirmed_at(now_ms())
    }

    fn mark_confirmed_at(&self, now: i64) -> bool {
        let mut state = self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.cancelled
            || state.confirmed
            || state.result.is_some()
            || now >= self.0.expires_at_ms
        {
            return false;
        }
        if !state.confirmed {
            state.confirmed = true;
            self.0.changes.send_replace(state.clone());
        }
        true
    }

    pub fn is_cancelled(&self) -> bool {
        let state = self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.cancelled || (!state.confirmed && now_ms() >= self.0.expires_at_ms)
    }

    /// True only while the caller has not consented to a session. Once the user
    /// confirms, losing the launcher must not cancel the established session.
    pub fn is_abandoned(&self) -> bool {
        let state = self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        !state.confirmed && now_ms() >= self.0.expires_at_ms
    }

    pub fn finish(&self, code: ToolResultCode, session_id: Option<Uuid>) -> bool {
        let mut state = self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.result.is_some() {
            return false;
        }
        let mut result = ToolResult::new(self.0.request_id, code);
        result.session_id = session_id;
        state.result = Some(result);
        self.0.changes.send_replace(state.clone());
        true
    }

    pub fn cancel(&self, code: ToolResultCode) {
        let mut state = self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.cancelled = true;
        if state.result.is_none() {
            state.result = Some(ToolResult::new(self.0.request_id, code));
        }
        self.0.changes.send_replace(state.clone());
    }

    pub async fn cancelled(&self) {
        let mut changes = self.subscribe();
        loop {
            if changes.borrow().cancelled {
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Resolves only when the caller abandons the request before consent.
    /// After confirmation this future stays pending so the session survives a
    /// closed adapter window or a terminated launcher process.
    pub async fn abandoned(&self) {
        let mut changes = self.subscribe();
        loop {
            let state = changes.borrow_and_update().clone();
            if state.confirmed {
                std::future::pending::<()>().await;
            }
            if now_ms() >= self.0.expires_at_ms {
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<ToolReplyState> {
        self.0.changes.subscribe()
    }
    pub fn snapshot(&self) -> ToolReplyState {
        self.0
            .snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl std::fmt::Debug for ToolReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolReply")
            .field("request_id", &self.request_id())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_cannot_revive_expired_or_disconnected_requests() {
        let expired = ToolReply::new(Uuid::new_v4(), 100);
        assert!(!expired.mark_confirmed_at(100));
        let disconnected = ToolReply::new(Uuid::new_v4(), i64::MAX);
        disconnected.cancel(ToolResultCode::CallerDisconnected);
        assert!(!disconnected.mark_confirmed());
        assert!(disconnected.is_cancelled());
    }

    #[test]
    fn two_callers_have_isolated_results_and_only_one_completion() {
        let first = ToolReply::new(Uuid::new_v4(), i64::MAX);
        let second = ToolReply::new(Uuid::new_v4(), i64::MAX);
        assert!(first.mark_confirmed());
        assert!(second.mark_confirmed());
        assert!(first.finish(ToolResultCode::Completed, Some(Uuid::new_v4())));
        assert!(!first.finish(ToolResultCode::Rejected, None));
        assert!(second.snapshot().result.is_none());
        second.cancel(ToolResultCode::CallerDisconnected);
        assert!(!first.is_cancelled());
        assert!(second.is_cancelled());
    }

    #[test]
    fn a_disconnected_caller_keeps_the_lease_until_ui_cleanup_finishes() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Lease(Arc<AtomicBool>);
        impl Drop for Lease {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let released = Arc::new(AtomicBool::new(false));
        let server = ToolReply::new(Uuid::new_v4(), i64::MAX);
        server.hold_use_lease(Box::new(Lease(released.clone())));
        let ui = server.clone();
        server.cancel(ToolResultCode::CallerDisconnected);
        drop(server);
        assert!(!released.load(Ordering::SeqCst));
        drop(ui);
        assert!(released.load(Ordering::SeqCst));
    }
}
