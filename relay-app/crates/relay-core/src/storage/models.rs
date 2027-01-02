use crate::protocol::ArchiveEntryMeta;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_ITEMS: usize = 200;
pub const DEFAULT_MAX_TOTAL_MB: usize = 500;
pub const DEFAULT_MAX_ARCHIVE_MB: usize = 50;
pub const DEFAULT_CHUNK_SIZE_MB: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Archive,
    Code,
    Image,
    File,
    Text,
}

impl ItemKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ItemKind::Archive => "archive",
            ItemKind::Code => "code",
            ItemKind::Image => "image",
            ItemKind::File => "file",
            ItemKind::Text => "text",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "archive" => ItemKind::Archive,
            "code" => ItemKind::Code,
            "image" => ItemKind::Image,
            "file" => ItemKind::File,
            _ => ItemKind::Text,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayItemMeta {
    pub id: String,
    pub kind: ItemKind,
    pub title: String,
    pub mime: String,
    pub raw_size: usize,
    pub file_count: usize,
    pub media_count: usize,
    #[serde(default)]
    pub estimated_tokens: usize,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub preview_text: String,
    pub thumb_png: Option<Vec<u8>>,
    pub blob_sha256: String,
    pub manifest: Vec<ArchiveEntryMeta>,
    pub unchecked_paths: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemBlobRef {
    pub kind: ItemKind,
    pub blob_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayItemSummary {
    pub id: String,
    pub kind: ItemKind,
    pub title: String,
    pub mime: String,
    pub raw_size: usize,
    pub file_count: usize,
    pub media_count: usize,
    #[serde(default)]
    pub estimated_tokens: usize,
    #[serde(default)]
    pub plain_text_secret_excluded: bool,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub preview_text: String,
    pub blob_sha256: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PaginatedItemSummaries {
    pub items: Vec<RelayItemSummary>,
    pub total_matched: usize,
}

impl From<RelayItemMeta> for RelayItemSummary {
    fn from(m: RelayItemMeta) -> Self {
        let plain_text_secret_excluded = m.kind == ItemKind::Text
            && !m.unchecked_paths.is_empty()
            && (m.manifest.is_empty()
                || m.manifest
                    .iter()
                    .all(|e| m.unchecked_paths.iter().any(|u| u == &e.path)));
        Self {
            id: m.id,
            kind: m.kind,
            title: m.title,
            mime: m.mime,
            raw_size: m.raw_size,
            file_count: m.file_count,
            media_count: m.media_count,
            estimated_tokens: m.estimated_tokens,
            plain_text_secret_excluded,
            pinned: m.pinned,
            created_at: m.created_at,
            updated_at: m.updated_at,
            preview_text: m.preview_text,
            blob_sha256: m.blob_sha256,
            tags: m.tags,
        }
    }
}

impl From<&RelayItemMeta> for RelayItemSummary {
    fn from(m: &RelayItemMeta) -> Self {
        let plain_text_secret_excluded = m.kind == ItemKind::Text
            && !m.unchecked_paths.is_empty()
            && (m.manifest.is_empty()
                || m.manifest
                    .iter()
                    .all(|e| m.unchecked_paths.iter().any(|u| u == &e.path)));
        Self {
            id: m.id.clone(),
            kind: m.kind,
            title: m.title.clone(),
            mime: m.mime.clone(),
            raw_size: m.raw_size,
            file_count: m.file_count,
            media_count: m.media_count,
            estimated_tokens: m.estimated_tokens,
            plain_text_secret_excluded,
            pinned: m.pinned,
            created_at: m.created_at,
            updated_at: m.updated_at,
            preview_text: m.preview_text.clone(),
            blob_sha256: m.blob_sha256.clone(),
            tags: m.tags.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewItemInput {
    pub kind: ItemKind,
    pub title: String,
    pub mime: String,
    pub raw_bytes: Vec<u8>,
    pub file_count: usize,
    pub media_count: usize,
    pub estimated_tokens: usize,
    pub preview_text: String,
    pub thumb_png: Option<Vec<u8>>,
    pub manifest: Vec<ArchiveEntryMeta>,
    pub unchecked_paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageStats {
    pub total_items: usize,
    pub pinned_items: usize,
    pub total_raw_bytes: usize,
    pub total_stored_bytes: usize,
}
