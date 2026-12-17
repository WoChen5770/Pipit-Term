use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{SecretText, VaultRecordMeta};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFolder {
    pub meta: VaultRecordMeta,
    pub name: String,
    pub parent_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRecord {
    pub meta: VaultRecordMeta,
    pub title: String,
    pub folder_id: Option<Uuid>,
    pub tags: Vec<String>,
    pub linked_host_ids: Vec<Uuid>,
    pub body_markdown: SecretText,
}
