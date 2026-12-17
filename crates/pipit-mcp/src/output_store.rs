use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const ENTRY_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_OUTPUT_ENTRIES: usize = 256;
const MAX_SINGLE_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_IDEMPOTENCY_ENTRIES: usize = 512;

#[derive(Debug, Clone, Serialize)]
pub struct PagedOutputChunk {
    pub output_id: String,
    pub offset: usize,
    pub next_offset: usize,
    pub total_bytes: usize,
    pub eof: bool,
    pub chunk: String,
}

struct StoredOutput {
    bytes: String,
    created: Instant,
}

#[derive(Default)]
pub struct OutputStore {
    entries: Mutex<HashMap<String, StoredOutput>>,
}

impl OutputStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&self, text: String) -> String {
        let mut map = self.entries.lock();
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created) < ENTRY_TTL);
        if map.len() >= MAX_OUTPUT_ENTRIES {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.created)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        let capped = if text.len() > MAX_SINGLE_OUTPUT_BYTES {
            let mut end = MAX_SINGLE_OUTPUT_BYTES;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].to_owned()
        } else {
            text
        };
        let id = format!("out-{}", &Uuid::new_v4().simple().to_string()[..12]);
        map.insert(
            id.clone(),
            StoredOutput {
                bytes: capped,
                created: now,
            },
        );
        id
    }

    pub fn read(
        &self,
        output_id: &str,
        offset: usize,
        max_bytes: usize,
    ) -> Result<PagedOutputChunk, String> {
        let mut map = self.entries.lock();
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created) < ENTRY_TTL);
        let entry = map
            .get(output_id)
            .ok_or_else(|| "Output ID not found or expired (retained for 10 minutes)".to_owned())?;
        let total_bytes = entry.bytes.len();
        if offset >= total_bytes {
            return Ok(PagedOutputChunk {
                output_id: output_id.to_owned(),
                offset,
                next_offset: total_bytes,
                total_bytes,
                eof: true,
                chunk: String::new(),
            });
        }
        let mut start = offset;
        while start < total_bytes && !entry.bytes.is_char_boundary(start) {
            start += 1;
        }
        let limit = max_bytes.clamp(1, 65536);
        let mut end = start.saturating_add(limit).min(total_bytes);
        while end > start && !entry.bytes.is_char_boundary(end) {
            end -= 1;
        }
        if end == start && start < total_bytes {
            end = entry.bytes[start..]
                .chars()
                .next()
                .map_or(total_bytes, |c| start + c.len_utf8());
        }
        Ok(PagedOutputChunk {
            output_id: output_id.to_owned(),
            offset: start,
            next_offset: end,
            total_bytes,
            eof: end >= total_bytes,
            chunk: entry.bytes[start..end].to_owned(),
        })
    }

    pub fn clear(&self) {
        self.entries.lock().clear();
    }
}

struct IdempotencyEntry {
    payload_hash: [u8; 32],
    response: Value,
    created: Instant,
}

#[derive(Default)]
pub struct IdempotencyCache {
    entries: Mutex<HashMap<String, IdempotencyEntry>>,
}

impl IdempotencyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup(
        &self,
        scope: &str,
        tool: &str,
        key: &str,
        payload: &Value,
    ) -> Result<Option<Value>, String> {
        let full_key = format!("{scope}:{tool}:{key}");
        let hash = hash_value(payload);
        let mut map = self.entries.lock();
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created) < ENTRY_TTL);
        if let Some(entry) = map.get(&full_key) {
            if entry.payload_hash == hash {
                return Ok(Some(entry.response.clone()));
            }
            return Err(
                "idempotency_conflict: the same idempotency_key was reused with different arguments"
                    .to_owned(),
            );
        }
        Ok(None)
    }

    pub fn record(&self, scope: &str, tool: &str, key: &str, payload: &Value, response: Value) {
        let full_key = format!("{scope}:{tool}:{key}");
        let hash = hash_value(payload);
        let mut map = self.entries.lock();
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created) < ENTRY_TTL);
        if map.len() >= MAX_IDEMPOTENCY_ENTRIES {
            if let Some(oldest) = map
                .iter()
                .min_by_key(|(_, v)| v.created)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(
            full_key,
            IdempotencyEntry {
                payload_hash: hash,
                response,
                created: now,
            },
        );
    }

    pub fn clear(&self) {
        self.entries.lock().clear();
    }
}

fn hash_value(value: &Value) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(value.to_string().as_bytes());
    hasher.finalize().into()
}

/// Validate that a local transfer path is absolute, inside one of the user-approved
/// transfer root directories, and does not traverse or point to a symlink or directory.
pub fn validate_local_transfer_path(
    raw_path: &str,
    allowed_roots: &[String],
    for_upload: bool,
) -> Result<PathBuf, String> {
    let path = Path::new(raw_path);
    if !path.is_absolute() {
        return Err("invalid_local_path: local_path must be an absolute file path".to_owned());
    }
    if allowed_roots.is_empty() {
        return Err(
            "transfer_root_required: configure at least one allowed local transfer directory in MCP settings"
                .to_owned(),
        );
    }
    let parent = path
        .parent()
        .ok_or_else(|| "invalid_local_path: missing parent directory".to_owned())?;
    let file_name = path.file_name().ok_or_else(|| {
        "invalid_local_path: path must refer to a file, not a directory".to_owned()
    })?;
    if !parent.exists() {
        return Err("invalid_local_path: local parent directory does not exist".to_owned());
    }
    let canon_parent = std::fs::canonicalize(parent)
        .map_err(|_| "invalid_local_path: cannot resolve parent directory".to_owned())?;

    let mut permitted = false;
    for root in allowed_roots {
        let root_path = Path::new(root);
        if !root_path.is_absolute() {
            continue;
        }
        if let Ok(canon_root) = std::fs::canonicalize(root_path) {
            if canon_parent == canon_root || canon_parent.starts_with(&canon_root) {
                permitted = true;
                break;
            }
        }
    }
    if !permitted {
        return Err(
            "local_path_not_allowed: path is outside the configured allowed transfer roots"
                .to_owned(),
        );
    }

    let resolved = canon_parent.join(file_name);
    if for_upload {
        let meta = std::fs::symlink_metadata(&resolved)
            .map_err(|_| "local_file_unavailable: source file does not exist".to_owned())?;
        if meta.file_type().is_symlink() {
            return Err("invalid_local_file: symlink sources are rejected".to_owned());
        }
        if !meta.file_type().is_file() {
            return Err("invalid_local_file: source must be a regular file".to_owned());
        }
    } else if let Ok(meta) = std::fs::symlink_metadata(&resolved) {
        if meta.file_type().is_symlink() {
            return Err("invalid_local_file: symlink destinations are rejected".to_owned());
        }
        if meta.file_type().is_dir() {
            return Err(
                "invalid_local_file: destination must be a file path, not a directory".to_owned(),
            );
        }
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_store_pages_utf8_cleanly() {
        let store = OutputStore::new();
        let id = store.put("你好世界hello".into());
        let p1 = store.read(&id, 0, 5).unwrap();
        assert!(!p1.eof);
        let p2 = store.read(&id, p1.next_offset, 64).unwrap();
        assert!(p2.eof);
        assert_eq!(format!("{}{}", p1.chunk, p2.chunk), "你好世界hello");
    }

    #[test]
    fn idempotency_cache_detects_conflicts() {
        let cache = IdempotencyCache::new();
        let req = serde_json::json!({"command": "uptime"});
        let res = serde_json::json!({"job_id": "1"});
        cache.record("c1", "terminal_start", "k1", &req, res.clone());
        assert_eq!(
            cache.lookup("c1", "terminal_start", "k1", &req).unwrap(),
            Some(res)
        );
        assert!(
            cache
                .lookup(
                    "c1",
                    "terminal_start",
                    "k1",
                    &serde_json::json!({"command": "ls"})
                )
                .unwrap_err()
                .contains("idempotency_conflict")
        );
    }

    #[test]
    fn local_transfer_path_blocks_outside_roots_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ok.txt");
        std::fs::write(&file, b"hello").unwrap();
        let roots = vec![dir.path().to_string_lossy().into_owned()];
        assert!(validate_local_transfer_path(&file.to_string_lossy(), &roots, true).is_ok());
        assert!(validate_local_transfer_path("/etc/passwd", &roots, true).is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("sym.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(validate_local_transfer_path(&link.to_string_lossy(), &roots, true).is_err());
        }
    }
}
