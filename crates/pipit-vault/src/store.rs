use std::path::Path;

use pipit_core::VaultRecordKind;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::crypto::VaultHeader;
use crate::error::{VaultError, VaultResult};

/// Local-only WebDAV sync state (never uploaded to remote container).
#[derive(Debug, Clone, Default)]
pub struct LocalSyncState {
    pub last_synced_etag: Option<String>,
    pub base_snapshot_ciphertext: Option<Vec<u8>>,
}

/// Encrypted row persisted in SQLite with zero plaintext user data.
#[derive(Debug, Clone)]
pub struct StoredRecordRow {
    pub id: Uuid,
    pub kind: VaultRecordKind,
    pub revision: u64,
    pub updated_at_ms: i64,
    pub deleted_at_ms: Option<i64>,
    pub ciphertext: Vec<u8>,
}

/// Crash-safe SQLite persistence layer for `pipit-vault` (WAL mode, opaque ciphertext blobs).
pub struct VaultStore {
    conn: Connection,
}

impl VaultStore {
    /// Open or create a SQLite vault database on disk.
    pub fn open(path: &Path) -> VaultResult<Self> {
        if let Some(parent) = path.parent() {
            #[cfg(unix)]
            let parent_existed = parent.exists();
            std::fs::create_dir_all(parent)
                .map_err(|e| VaultError::Storage(format!("create vault dir failed: {e}")))?;
            #[cfg(unix)]
            if !parent_existed {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let conn = Connection::open(path)
            .map_err(|e| VaultError::Storage(format!("open sqlite failed: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let store = Self { conn };
        store.init_schema()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for suffix in ["-wal", "-shm"] {
                let mut sibling = path.as_os_str().to_os_string();
                sibling.push(suffix);
                let sibling_path = std::path::PathBuf::from(sibling);
                if sibling_path.exists() {
                    let _ = std::fs::set_permissions(
                        &sibling_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
            }
        }
        Ok(store)
    }

    /// Open an in-memory SQLite vault (for unit tests).
    pub fn open_in_memory() -> VaultResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| VaultError::Storage(format!("open in-memory sqlite failed: {e}")))?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> VaultResult<()> {
        self.conn
            .execute_batch(
                "
                PRAGMA busy_timeout = 5000;
                PRAGMA journal_mode = WAL;
                PRAGMA synchronous = FULL;
                CREATE TABLE IF NOT EXISTS vault_header (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    header_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS vault_records (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    updated_at_ms INTEGER NOT NULL,
                    deleted_at_ms INTEGER,
                    ciphertext BLOB NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_vault_records_kind ON vault_records(kind);
                CREATE TABLE IF NOT EXISTS sync_state (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    last_synced_etag TEXT,
                    base_snapshot_ciphertext BLOB
                );
                CREATE TABLE IF NOT EXISTS local_secrets (
                    name TEXT PRIMARY KEY,
                    ciphertext BLOB NOT NULL
                );
                ",
            )
            .map_err(|e| VaultError::Storage(format!("schema init failed: {e}")))
    }

    pub fn load_header(&self) -> VaultResult<Option<VaultHeader>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT header_json FROM vault_header WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| VaultError::Storage(format!("load header failed: {e}")))?;

        match json {
            Some(s) => {
                let header = serde_json::from_str(&s)
                    .map_err(|e| VaultError::Serialization(format!("decode header failed: {e}")))?;
                Ok(Some(header))
            }
            None => Ok(None),
        }
    }

    pub fn save_header(&self, header: &VaultHeader) -> VaultResult<()> {
        let json = serde_json::to_string(header)
            .map_err(|e| VaultError::Serialization(format!("encode header failed: {e}")))?;
        self.conn
            .execute(
                "INSERT INTO vault_header (id, header_json) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET header_json = excluded.header_json",
                params![json],
            )
            .map_err(|e| VaultError::Storage(format!("save header failed: {e}")))?;
        Ok(())
    }

    pub fn put_record(&self, row: &StoredRecordRow) -> VaultResult<()> {
        self.conn
            .execute(
                "INSERT INTO vault_records (id, kind, revision, updated_at_ms, deleted_at_ms, ciphertext)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                   kind = excluded.kind,
                   revision = excluded.revision,
                   updated_at_ms = excluded.updated_at_ms,
                   deleted_at_ms = excluded.deleted_at_ms,
                   ciphertext = excluded.ciphertext",
                params![
                    row.id.to_string(),
                    row.kind.as_str(),
                    row.revision as i64,
                    row.updated_at_ms,
                    row.deleted_at_ms,
                    row.ciphertext,
                ],
            )
            .map_err(|e| VaultError::Storage(format!("put record failed: {e}")))?;
        Ok(())
    }

    pub(crate) fn put_records(&self, records: &[StoredRecordRow]) -> VaultResult<()> {
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| VaultError::Storage(e.to_string()))?;
        for row in records {
            self.put_record(row)?;
        }
        tx.commit().map_err(|e| VaultError::Storage(e.to_string()))
    }

    pub(crate) fn put_library_order(
        &self,
        name: &str,
        ciphertext: &[u8],
        moved: Option<&StoredRecordRow>,
    ) -> VaultResult<()> {
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| VaultError::Storage(e.to_string()))?;
        if let Some(row) = moved {
            self.put_record(row)?;
        }
        self.put_local_secret(name, ciphertext)?;
        tx.commit().map_err(|e| VaultError::Storage(e.to_string()))
    }

    pub fn replace_records(&self, records: &[StoredRecordRow]) -> VaultResult<()> {
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| VaultError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM vault_records", [])
            .map_err(|e| VaultError::Storage(e.to_string()))?;
        for row in records {
            self.put_record(row)?;
        }
        tx.commit().map_err(|e| VaultError::Storage(e.to_string()))
    }

    pub fn replace_records_and_local_secrets(
        &self,
        records: &[StoredRecordRow],
        secret_upserts: &[(String, Vec<u8>)],
        secret_deletes: &[String],
    ) -> VaultResult<()> {
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| VaultError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM vault_records", [])
            .map_err(|e| VaultError::Storage(e.to_string()))?;
        for row in records {
            self.put_record(row)?;
        }
        for (name, ciphertext) in secret_upserts {
            self.put_local_secret(name, ciphertext)?;
        }
        for name in secret_deletes {
            self.delete_local_secret(name)?;
        }
        tx.commit().map_err(|e| VaultError::Storage(e.to_string()))
    }

    pub fn load_all_records(&self) -> VaultResult<Vec<StoredRecordRow>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, revision, updated_at_ms, deleted_at_ms, ciphertext
                 FROM vault_records",
            )
            .map_err(|e| VaultError::Storage(format!("prepare load_all_records failed: {e}")))?;

        let rows = stmt
            .query_map([], |row| {
                let id_str: String = row.get(0)?;
                let kind_str: String = row.get(1)?;
                let revision: i64 = row.get(2)?;
                let updated_at_ms: i64 = row.get(3)?;
                let deleted_at_ms: Option<i64> = row.get(4)?;
                let ciphertext: Vec<u8> = row.get(5)?;
                Ok((
                    id_str,
                    kind_str,
                    revision,
                    updated_at_ms,
                    deleted_at_ms,
                    ciphertext,
                ))
            })
            .map_err(|e| VaultError::Storage(format!("query records failed: {e}")))?;

        let mut out = Vec::new();
        for item in rows {
            let (id_str, kind_str, revision, updated_at_ms, deleted_at_ms, ciphertext) =
                item.map_err(|e| VaultError::Storage(format!("read record row failed: {e}")))?;
            let id = Uuid::parse_str(&id_str)
                .map_err(|e| VaultError::Storage(format!("invalid record uuid: {e}")))?;
            let kind = VaultRecordKind::parse(&kind_str)
                .ok_or_else(|| VaultError::Storage(format!("unknown record kind: {kind_str}")))?;
            out.push(StoredRecordRow {
                id,
                kind,
                revision: revision.max(0) as u64,
                updated_at_ms,
                deleted_at_ms,
                ciphertext,
            });
        }
        Ok(out)
    }

    pub fn put_local_secret(&self, name: &str, ciphertext: &[u8]) -> VaultResult<()> {
        self.conn
            .execute(
                "INSERT INTO local_secrets (name, ciphertext) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET ciphertext = excluded.ciphertext",
                params![name, ciphertext],
            )
            .map_err(|e| VaultError::Storage(format!("put local secret failed: {e}")))?;
        Ok(())
    }

    pub fn get_local_secret(&self, name: &str) -> VaultResult<Option<Vec<u8>>> {
        self.conn
            .query_row(
                "SELECT ciphertext FROM local_secrets WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| VaultError::Storage(format!("read local secret failed: {e}")))
    }

    pub fn list_local_secrets(&self) -> VaultResult<Vec<(String, Vec<u8>)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, ciphertext FROM local_secrets ORDER BY name")
            .map_err(|e| VaultError::Storage(format!("prepare list local secrets failed: {e}")))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| VaultError::Storage(format!("query local secrets failed: {e}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| VaultError::Storage(format!("read local secrets failed: {e}")))
    }

    pub fn delete_local_secret(&self, name: &str) -> VaultResult<()> {
        self.conn
            .execute("DELETE FROM local_secrets WHERE name = ?1", [name])
            .map_err(|e| VaultError::Storage(format!("delete local secret failed: {e}")))?;
        Ok(())
    }

    pub fn load_sync_state(&self) -> VaultResult<LocalSyncState> {
        let row: Option<(Option<String>, Option<Vec<u8>>)> = self
            .conn
            .query_row(
                "SELECT last_synced_etag, base_snapshot_ciphertext FROM sync_state WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| VaultError::Storage(format!("load sync_state failed: {e}")))?;

        Ok(match row {
            Some((etag, blob)) => LocalSyncState {
                last_synced_etag: etag,
                base_snapshot_ciphertext: blob,
            },
            None => LocalSyncState::default(),
        })
    }

    pub fn save_sync_state(&self, state: &LocalSyncState) -> VaultResult<()> {
        self.conn
            .execute(
                "INSERT INTO sync_state (id, last_synced_etag, base_snapshot_ciphertext)
                 VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET
                   last_synced_etag = excluded.last_synced_etag,
                   base_snapshot_ciphertext = excluded.base_snapshot_ciphertext",
                params![state.last_synced_etag, state.base_snapshot_ciphertext],
            )
            .map_err(|e| VaultError::Storage(format!("save sync_state failed: {e}")))?;
        Ok(())
    }
}
