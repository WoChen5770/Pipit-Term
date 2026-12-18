use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pipit_core::{
    CoreResult, FileSessionControl, SessionId, SessionKind, SessionMetadata, SessionRegistry,
};

struct FileLifetime(Arc<AtomicUsize>);
impl FileSessionControl for FileLifetime {
    fn close(&self) -> CoreResult<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn file_views_have_no_terminal_and_only_registry_close_ends_the_connection() {
    let registry = SessionRegistry::new();
    let id = SessionId::new();
    let closed = Arc::new(AtomicUsize::new(0));
    registry
        .register_files(
            SessionMetadata::new_files(id, "one-time files"),
            Arc::new(FileLifetime(closed.clone())),
        )
        .unwrap();
    let first_view = registry.get(id).unwrap();
    let moved_view = first_view.clone();
    assert_eq!(moved_view.kind(), SessionKind::Files);
    assert!(moved_view.transport().is_none());
    assert!(moved_view.desktop_handle().is_none());
    drop(first_view);
    drop(moved_view);
    assert_eq!(closed.load(Ordering::SeqCst), 0);
    assert!(registry.get(id).is_some());
    registry.close_session(id).unwrap();
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert!(registry.get(id).is_none());
}

#[test]
fn existing_metadata_without_ephemeral_flag_keeps_its_original_lifetime() {
    let metadata = SessionMetadata::new_terminal(SessionId::new(), "saved SSH", "SSH");
    let mut old_metadata = serde_json::to_value(&metadata).unwrap();
    old_metadata.as_object_mut().unwrap().remove("ephemeral");
    let restored: SessionMetadata = serde_json::from_value(old_metadata).unwrap();
    assert_eq!(restored, metadata);
    assert!(!restored.ephemeral);
}
