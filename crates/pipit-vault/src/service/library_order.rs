//! Per-device view order. Cross-folder moves commit the synced record and local
//! order together, without changing the revisions of unrelated records.
use super::*;
use VaultRecordKind::{Note, NoteFolder, Snippet, SnippetFolder};

const ORDER_KEY: &str = "library_order_v1";
pub(super) type Orders = HashMap<VaultRecordKind, LibraryOrder>;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct LibraryOrder {
    pub ids: Vec<Uuid>,
    pub version: u64,
}

pub(super) fn load(store: &VaultStore, dek: &[u8; KEY_LEN]) -> VaultResult<Orders> {
    let Some(blob) = store.get_local_secret(ORDER_KEY)? else {
        return Ok(Orders::new());
    };
    let bytes = VaultCrypto::decrypt_local_secret(dek, ORDER_KEY, &blob)?;
    decode_json(&bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LibraryEntry {
    pub kind: VaultRecordKind,
    pub id: Uuid,
    pub revision: u64,
    pub parent: Option<Uuid>,
}

#[derive(Clone, Copy)]
pub enum LibraryPlacement {
    Before(LibraryEntry),
    After(LibraryEntry),
    Into(LibraryEntry),
    Unfiled,
}

impl LibraryPlacement {
    pub fn accepts(self, source: LibraryEntry) -> bool {
        match self {
            Self::Before(target) | Self::After(target) => {
                source.kind == target.kind
                    && source.id != target.id
                    && (matches!(source.kind, Note | Snippet) || source.parent == target.parent)
            }
            Self::Into(folder) => matches!(
                (source.kind, folder.kind),
                (Note, NoteFolder) | (Snippet, SnippetFolder)
            ),
            Self::Unfiled => matches!(source.kind, Note | Snippet),
        }
    }

    pub fn parent(self) -> Option<Uuid> {
        match self {
            Self::Before(target) | Self::After(target) => target.parent,
            Self::Into(folder) => Some(folder.id),
            Self::Unfiled => None,
        }
    }
}

impl UnlockedState {
    fn check_entry(&self, entry: LibraryEntry) -> VaultResult<()> {
        let current = match entry.kind {
            Note => self.notes.get(&entry.id).map(|n| (&n.meta, n.folder_id)),
            Snippet => self.snippets.get(&entry.id).map(|s| (&s.meta, s.folder_id)),
            NoteFolder => self
                .note_folders
                .get(&entry.id)
                .map(|f| (&f.meta, f.parent_id)),
            SnippetFolder => self
                .snippet_folders
                .get(&entry.id)
                .map(|f| (&f.meta, f.parent_id)),
            _ => None,
        };
        if current.is_some_and(|(meta, parent)| {
            !meta.is_deleted() && meta.revision == entry.revision && parent == entry.parent
        }) {
            Ok(())
        } else {
            Err(VaultError::RecordChanged)
        }
    }
}

impl VaultService {
    pub fn library_order(&self, kind: VaultRecordKind) -> VaultResult<LibraryOrder> {
        let guard = self.unlocked.lock();
        let state = guard.as_ref().ok_or(VaultError::Locked)?;
        Ok(state.library_orders.get(&kind).cloned().unwrap_or_default())
    }

    /// The displayed sequence includes collapsed branches. Each sibling list is
    /// a projection of this sequence, so unrelated sibling lists stay in order.
    pub fn move_library_entry(
        &self,
        source: LibraryEntry,
        placement: LibraryPlacement,
        mut displayed: Vec<Uuid>,
        version: u64,
        epoch: u64,
    ) -> VaultResult<(Option<VaultRecordMeta>, u64)> {
        let mut guard = self.unlocked.lock();
        let state = guard.as_mut().ok_or(VaultError::Locked)?;
        if self.read_epoch.load(Ordering::Acquire) != epoch
            || state
                .library_orders
                .get(&source.kind)
                .map_or(0, |o| o.version)
                != version
            || !placement.accepts(source)
        {
            return Err(VaultError::RecordChanged);
        }
        state.check_entry(source)?;
        if let LibraryPlacement::Before(target)
        | LibraryPlacement::After(target)
        | LibraryPlacement::Into(target) = placement
        {
            state.check_entry(target)?;
        }
        displayed.retain(|id| *id != source.id);
        let index = match placement {
            LibraryPlacement::Before(target) | LibraryPlacement::After(target) => {
                let at = displayed
                    .iter()
                    .position(|id| *id == target.id)
                    .ok_or(VaultError::RecordChanged)?;
                at + usize::from(matches!(placement, LibraryPlacement::After(_)))
            }
            LibraryPlacement::Into(_) | LibraryPlacement::Unfiled => displayed.len(),
        };
        displayed.insert(index, source.id);
        let mut orders = state.library_orders.clone();
        orders.insert(
            source.kind,
            LibraryOrder {
                ids: displayed,
                version: version.wrapping_add(1),
            },
        );
        let bytes =
            serde_json::to_vec(&orders).map_err(|e| VaultError::Serialization(e.to_string()))?;
        let encrypted = VaultCrypto::encrypt_local_secret(&state.dek, ORDER_KEY, &bytes)?;
        let parent = placement.parent();
        let persist = |row: Option<&StoredRecordRow>| {
            self.store
                .lock()
                .put_library_order(ORDER_KEY, &encrypted, row)?;
            state.library_orders = orders;
            Ok::<_, VaultError>(())
        };
        if source.parent == parent {
            persist(None)?;
            return Ok((None, epoch));
        }
        let meta = match source.kind {
            Note => {
                if parent.is_some_and(|id| {
                    state
                        .note_folders
                        .get(&id)
                        .is_none_or(|f| f.meta.is_deleted())
                }) {
                    return Err(VaultError::RecordChanged);
                }
                let mut note = state.notes[&source.id].clone();
                note.folder_id = parent;
                note.meta.bump(state.header.device_id);
                persist(Some(&Self::encode_entity(
                    &state.dek, &note.meta, Note, &note,
                )?))?;
                let meta = note.meta.clone();
                state.notes.insert(source.id, note);
                meta
            }
            Snippet => {
                if parent.is_some_and(|id| {
                    state
                        .snippet_folders
                        .get(&id)
                        .is_none_or(|f| f.meta.is_deleted())
                }) {
                    return Err(VaultError::RecordChanged);
                }
                let mut snippet = state.snippets[&source.id].clone();
                snippet.folder_id = parent;
                snippet.group = None;
                snippet.meta.bump(state.header.device_id);
                persist(Some(&Self::encode_entity(
                    &state.dek,
                    &snippet.meta,
                    Snippet,
                    &snippet,
                )?))?;
                let meta = snippet.meta.clone();
                state.snippets.insert(source.id, snippet);
                self.read_epoch.fetch_add(2, Ordering::AcqRel);
                meta
            }
            _ => return Err(VaultError::RecordChanged),
        };
        let _ = self.events_tx.send(VaultEvent::RecordsChanged);
        Ok((Some(meta), self.read_epoch.load(Ordering::Acquire)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_drag_commits_order_and_folder_together_and_rejects_stale_moves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.db");
        let open = || {
            VaultService::open_with_options(
                VaultStore::open(&path).unwrap(),
                KdfParams::fast_for_test(),
                None,
            )
            .unwrap()
        };
        let vault = open();
        vault.initialize("fixture password").unwrap();
        let a = vault.save_snippet_folder("Alpha", None).unwrap();
        let b = vault.save_snippet_folder("Beta", None).unwrap();
        let folder = |meta: &VaultRecordMeta| LibraryEntry {
            kind: SnippetFolder,
            id: meta.id,
            parent: None,
            revision: meta.revision,
        };
        let record = vault
            .save_snippet(SnippetRecord::new("Example", "echo fixture"))
            .unwrap();
        let source = LibraryEntry {
            kind: Snippet,
            id: record.meta.id,
            parent: None,
            revision: record.meta.revision,
        };
        let epoch = vault.read_epoch().load(Ordering::Acquire);
        let reorder = || {
            vault.move_library_entry(
                folder(&a.meta),
                LibraryPlacement::After(folder(&b.meta)),
                vec![a.meta.id, b.meta.id],
                0,
                epoch,
            )
        };
        assert!(reorder().unwrap().0.is_none());
        assert!(matches!(reorder(), Err(VaultError::RecordChanged)));
        let move_item = || {
            vault.move_library_entry(
                source,
                LibraryPlacement::Into(folder(&a.meta)),
                vec![source.id],
                0,
                epoch,
            )
        };
        let database = rusqlite::Connection::open(&path).unwrap();
        database.execute_batch("CREATE TRIGGER fail_order BEFORE INSERT ON local_secrets BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
        assert!(matches!(move_item(), Err(VaultError::Storage(_))));
        assert_eq!(vault.list_snippets().unwrap(), [record.clone()]);
        assert!(vault.library_order(Snippet).unwrap().ids.is_empty());
        let reopened = open();
        reopened.unlock_with_password("fixture password").unwrap();
        assert_eq!(reopened.list_snippets().unwrap(), [record.clone()]);
        drop(reopened);
        database.execute_batch("DROP TRIGGER fail_order;").unwrap();
        let updated = move_item().unwrap().0.unwrap();
        assert_eq!(updated.revision, record.meta.revision + 1);
        assert!(matches!(move_item(), Err(VaultError::RecordChanged)));
        drop(vault);
        let vault = open();
        vault.unlock_with_password("fixture password").unwrap();
        assert_eq!(
            vault.library_order(SnippetFolder).unwrap().ids,
            [b.meta.id, a.meta.id]
        );
        assert_eq!(vault.library_order(Snippet).unwrap().ids, [source.id]);
        let saved = vault.export_sync_snapshot().unwrap();
        assert_eq!(saved.snippets[&source.id].folder_id, Some(a.meta.id));
        assert_eq!(saved.snippets[&source.id].body, record.body);
        assert_eq!(saved.snippet_folders[&a.meta.id].meta, a.meta);
    }
}
