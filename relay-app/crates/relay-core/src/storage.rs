use crate::protocol::{sha256_hex, ArchiveEntryMeta};
use chrono::Utc;
use directories::BaseDirs;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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

    pub fn from_str(s: &str) -> Self {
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
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub preview_text: String,
    pub thumb_png: Option<Vec<u8>>,
    pub blob_sha256: String,
    pub manifest: Vec<ArchiveEntryMeta>,
    pub unchecked_paths: Vec<String>,
}

fn default_sidebar_width() -> f32 {
    318.0
}

fn default_tree_pane_height() -> f32 {
    248.0
}

fn default_font_scale_preset() -> String {
    "standard".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelaySettings {
    pub dark_mode: bool,
    #[serde(default)]
    pub theme_mode: Option<String>,
    pub auto_capture: bool,
    pub always_on_top: bool,
    pub max_items: usize,
    pub max_total_mb: usize,
    pub max_archive_mb: usize,
    pub chunk_size_mb: usize,
    pub exclude_sensitive_by_default: bool,
    pub window_width: f32,
    pub window_height: f32,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_tree_pane_height")]
    pub tree_pane_height: f32,
    #[serde(default)]
    pub preview_word_wrap: bool,
    #[serde(default = "default_font_scale_preset")]
    pub font_scale_preset: String,
    pub filter_kind: String,
    pub selected_item_id: Option<String>,
}

impl Default for RelaySettings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            theme_mode: None,
            auto_capture: false,
            always_on_top: false,
            max_items: DEFAULT_MAX_ITEMS,
            max_total_mb: DEFAULT_MAX_TOTAL_MB,
            max_archive_mb: DEFAULT_MAX_ARCHIVE_MB,
            chunk_size_mb: DEFAULT_CHUNK_SIZE_MB,
            exclude_sensitive_by_default: true,
            window_width: 960.0,
            window_height: 660.0,
            sidebar_width: default_sidebar_width(),
            tree_pane_height: default_tree_pane_height(),
            preview_word_wrap: false,
            font_scale_preset: default_font_scale_preset(),
            filter_kind: "all".to_string(),
            selected_item_id: None,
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
    pub preview_text: String,
    pub thumb_png: Option<Vec<u8>>,
    pub manifest: Vec<ArchiveEntryMeta>,
    pub unchecked_paths: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct StorageStats {
    pub total_items: usize,
    pub pinned_items: usize,
    pub total_raw_bytes: usize,
    pub total_stored_bytes: usize,
}

pub fn default_db_path() -> PathBuf {
    if let Some(base) = BaseDirs::new() {
        // On Windows BaseDirs::config_dir() resolves to %APPDATA% (Roaming), matching C:\Users\<user>\AppData\Roaming\clip-relay\relay.db
        return base.config_dir().join("clip-relay").join("relay.db");
    }
    PathBuf::from("clip-relay").join("relay.db")
}

pub struct RelayDb {
    conn: Connection,
    path: PathBuf,
}

impl RelayDb {
    pub fn open_default() -> Result<Self, String> {
        Self::open_path(default_db_path())
    }

    pub fn open_path(path: impl AsRef<Path>) -> Result<Self, String> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating DB directory {}: {e}", parent.display()))?;
        }
        let conn = Connection::open(&path_buf)
            .map_err(|e| format!("Failed opening SQLite DB {}: {e}", path_buf.display()))?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));

        conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 67108864;
            PRAGMA cache_size = -16384;
            PRAGMA foreign_keys = ON;
            PRAGMA auto_vacuum = INCREMENTAL;

            CREATE TABLE IF NOT EXISTS blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );

            CREATE TABLE IF NOT EXISTS items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]',
                unchecked_json TEXT NOT NULL DEFAULT '[]',
                deleted_at INTEGER DEFAULT NULL,
                delete_batch_id TEXT DEFAULT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_items_order ON items(pinned DESC, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_items_blob ON items(blob_sha256);

            CREATE TABLE IF NOT EXISTS app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )
        .map_err(|e| format!("Failed initializing SQLite schema: {e}"))?;

        Self::migrate_soft_delete_columns(&conn)?;

        Ok(Self {
            conn,
            path: path_buf,
        })
    }

    fn migrate_soft_delete_columns(conn: &Connection) -> Result<(), String> {
        let mut stmt = conn
            .prepare("PRAGMA table_info(items)")
            .map_err(|e| format!("Inspect items schema failed: {e}"))?;
        let cols: HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| format!("Query items columns failed: {e}"))?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(|e| format!("Read items columns failed: {e}"))?;
        drop(stmt);

        if !cols.contains("deleted_at") {
            conn.execute("ALTER TABLE items ADD COLUMN deleted_at INTEGER DEFAULT NULL", [])
                .map_err(|e| format!("Migrate items.deleted_at failed: {e}"))?;
        }
        if !cols.contains("delete_batch_id") {
            conn.execute(
                "ALTER TABLE items ADD COLUMN delete_batch_id TEXT DEFAULT NULL",
                [],
            )
            .map_err(|e| format!("Migrate items.delete_batch_id failed: {e}"))?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_items_deleted_at ON items(deleted_at)",
            [],
        )
        .map_err(|e| format!("Create idx_items_deleted_at failed: {e}"))?;
        Ok(())
    }

    pub fn db_path(&self) -> &Path {
        &self.path
    }

    pub fn load_settings(&self) -> RelaySettings {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'settings_v1'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        raw.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &RelaySettings) -> Result<(), String> {
        let json = serde_json::to_string(settings).map_err(|e| format!("Serialize settings: {e}"))?;
        self.conn
            .execute(
                "INSERT INTO app_state(key, value) VALUES ('settings_v1', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![json],
            )
            .map_err(|e| format!("Save settings failed: {e}"))?;
        Ok(())
    }

    pub fn insert_item(&mut self, input: NewItemInput) -> Result<RelayItemMeta, String> {
        let sha256 = sha256_hex(&input.raw_bytes);
        let raw_size = input.raw_bytes.len();
        let now = Utc::now().timestamp_millis();

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin transaction failed: {e}"))?;

        // Check if identical blob already exists in CAS table
        let blob_exists: bool = tx
            .query_row(
                "SELECT 1 FROM blobs WHERE sha256 = ?1",
                params![&sha256],
                |_| Ok(true),
            )
            .optional()
            .map_err(|e| format!("Blob check failed: {e}"))?
            .unwrap_or(false);

        if !blob_exists {
            let skip_zstd = matches!(
                input.mime.as_str(),
                "application/zip" | "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "application/pdf"
            ) || raw_size < 256;

            let (compression, stored_bytes): (&str, std::borrow::Cow<'_, [u8]>) = if skip_zstd {
                ("none", std::borrow::Cow::Borrowed(&input.raw_bytes))
            } else {
                match zstd::bulk::compress(&input.raw_bytes, 3) {
                    Ok(compressed) if compressed.len() < raw_size => {
                        ("zstd", std::borrow::Cow::Owned(compressed))
                    }
                    _ => ("none", std::borrow::Cow::Borrowed(&input.raw_bytes)),
                }
            };

            tx.execute(
                "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, ?2, ?3, ?4)",
                params![&sha256, compression, raw_size as i64, stored_bytes.as_ref()],
            )
            .map_err(|e| format!("Insert blob failed: {e}"))?;
        }

        // If the most recent active item has identical kind + blob_sha256 + title, bump updated_at instead of cluttering duplicates
        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM items WHERE blob_sha256 = ?1 AND kind = ?2 AND title = ?3 AND deleted_at IS NULL ORDER BY updated_at DESC LIMIT 1",
                params![&sha256, input.kind.as_str(), &input.title],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("Check existing item failed: {e}"))?;

        let item_id = if let Some(eid) = existing_id {
            tx.execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![now, &eid],
            )
            .map_err(|e| format!("Bump existing item failed: {e}"))?;
            eid
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            let manifest_json =
                serde_json::to_string(&input.manifest).unwrap_or_else(|_| "[]".to_string());
            let unchecked_json =
                serde_json::to_string(&input.unchecked_paths).unwrap_or_else(|_| "[]".to_string());

            tx.execute(
                "INSERT INTO items(
                    id, kind, title, mime, raw_size, file_count, media_count,
                    pinned, created_at, updated_at, preview_text, thumb_png,
                    blob_sha256, manifest_json, unchecked_json
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    &id,
                    input.kind.as_str(),
                    &input.title,
                    &input.mime,
                    raw_size as i64,
                    input.file_count as i64,
                    input.media_count as i64,
                    now,
                    now,
                    &input.preview_text,
                    &input.thumb_png,
                    &sha256,
                    &manifest_json,
                    &unchecked_json,
                ],
            )
            .map_err(|e| format!("Insert item failed: {e}"))?;
            id
        };

        tx.commit().map_err(|e| format!("Commit insert failed: {e}"))?;

        self.get_item_meta(&item_id)?
            .ok_or_else(|| "Inserted item disappeared".to_string())
    }

    pub fn get_item_meta(&self, id: &str) -> Result<Option<RelayItemMeta>, String> {
        let row = self
            .conn
            .query_row(
                "SELECT id, kind, title, mime, raw_size, file_count, media_count,
                        pinned, created_at, updated_at, preview_text, thumb_png,
                        blob_sha256, manifest_json, unchecked_json
                 FROM items WHERE id = ?1 AND deleted_at IS NULL",
                params![id],
                Self::map_meta_row,
            )
            .optional()
            .map_err(|e| format!("Query item meta failed: {e}"))?;
        Ok(row)
    }

    pub fn list_items(&self) -> Result<Vec<RelayItemMeta>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, title, mime, raw_size, file_count, media_count,
                        pinned, created_at, updated_at, preview_text, thumb_png,
                        blob_sha256, manifest_json, unchecked_json
                 FROM items
                 WHERE deleted_at IS NULL
                 ORDER BY pinned DESC, updated_at DESC",
            )
            .map_err(|e| format!("Prepare list_items failed: {e}"))?;

        let rows = stmt
            .query_map([], Self::map_meta_row)
            .map_err(|e| format!("Query list_items failed: {e}"))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| format!("Read item row failed: {e}"))?);
        }
        Ok(out)
    }

    fn map_meta_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RelayItemMeta> {
        let kind_str: String = row.get(1)?;
        let manifest_json: String = row.get(13)?;
        let unchecked_json: String = row.get(14)?;
        Ok(RelayItemMeta {
            id: row.get(0)?,
            kind: ItemKind::from_str(&kind_str),
            title: row.get(2)?,
            mime: row.get(3)?,
            raw_size: row.get::<_, i64>(4)?.max(0) as usize,
            file_count: row.get::<_, i64>(5)?.max(0) as usize,
            media_count: row.get::<_, i64>(6)?.max(0) as usize,
            pinned: row.get::<_, i64>(7)? != 0,
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
            preview_text: row.get(10)?,
            thumb_png: row.get(11)?,
            blob_sha256: row.get(12)?,
            manifest: serde_json::from_str(&manifest_json).unwrap_or_default(),
            unchecked_paths: serde_json::from_str(&unchecked_json).unwrap_or_default(),
        })
    }

    pub fn get_blob_by_sha256(&self, sha256: &str) -> Result<Vec<u8>, String> {
        let (compression, raw_size, data): (String, i64, Vec<u8>) = self
            .conn
            .query_row(
                "SELECT compression, raw_size, data FROM blobs WHERE sha256 = ?1",
                params![sha256],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| format!("Load blob {sha256} failed: {e}"))?;

        if compression == "zstd" {
            // Must stay >= max UI archive limit (500 MB) and aligned with MAX_REASSEMBLY_RAW_BYTES (512 MB)
            const MAX_DECOMPRESSED_BLOB_BYTES: usize = 512 * 1024 * 1024 + 1024;
            let bound = (raw_size.max(0) as usize)
                .saturating_add(1024)
                .min(MAX_DECOMPRESSED_BLOB_BYTES);
            zstd::bulk::decompress(&data, bound)
                .map_err(|e| format!("Zstd decompress failed: {e}"))
        } else {
            Ok(data)
        }
    }

    pub fn get_item_bytes(&self, item_id: &str) -> Result<Vec<u8>, String> {
        let sha: String = self
            .conn
            .query_row(
                "SELECT blob_sha256 FROM items WHERE id = ?1 AND deleted_at IS NULL",
                params![item_id],
                |row| row.get(0),
            )
            .map_err(|e| format!("Lookup item {item_id} failed: {e}"))?;
        self.get_blob_by_sha256(&sha)
    }

    pub fn set_pinned(&self, item_id: &str, pinned: bool) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE items SET pinned = ?1 WHERE id = ?2",
                params![if pinned { 1 } else { 0 }, item_id],
            )
            .map_err(|e| format!("Update pinned failed: {e}"))?;
        Ok(())
    }

    pub fn set_unchecked_paths(&self, item_id: &str, unchecked: &[String]) -> Result<(), String> {
        let json = serde_json::to_string(unchecked).unwrap_or_else(|_| "[]".to_string());
        self.conn
            .execute(
                "UPDATE items SET unchecked_json = ?1 WHERE id = ?2",
                params![json, item_id],
            )
            .map_err(|e| format!("Update unchecked_paths failed: {e}"))?;
        Ok(())
    }

    pub fn soft_delete_item(&mut self, item_id: &str) -> Result<Option<String>, String> {
        let now = Utc::now().timestamp_millis();
        let batch_id = uuid::Uuid::new_v4().to_string();
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin soft delete tx failed: {e}"))?;
        let purged_prev = tx
            .execute("DELETE FROM items WHERE deleted_at IS NOT NULL", [])
            .map_err(|e| format!("Purge previous soft-deleted rows failed: {e}"))?;
        let marked = tx
            .execute(
                "UPDATE items SET deleted_at = ?1, delete_batch_id = ?2 WHERE id = ?3 AND deleted_at IS NULL",
                params![now, &batch_id, item_id],
            )
            .map_err(|e| format!("Soft delete item failed: {e}"))?;
        if purged_prev > 0 {
            Self::gc_orphan_blobs(&tx)?;
        }
        tx.commit()
            .map_err(|e| format!("Commit soft delete failed: {e}"))?;
        if purged_prev > 0 {
            self.reclaim_space();
        }
        Ok(if marked > 0 { Some(batch_id) } else { None })
    }

    pub fn soft_clear_unpinned(&mut self) -> Result<(usize, Option<String>), String> {
        let now = Utc::now().timestamp_millis();
        let batch_id = uuid::Uuid::new_v4().to_string();
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin soft clear tx failed: {e}"))?;
        let purged_prev = tx
            .execute("DELETE FROM items WHERE deleted_at IS NOT NULL", [])
            .map_err(|e| format!("Purge previous soft-deleted rows failed: {e}"))?;
        let marked = tx
            .execute(
                "UPDATE items SET deleted_at = ?1, delete_batch_id = ?2 WHERE pinned = 0 AND deleted_at IS NULL",
                params![now, &batch_id],
            )
            .map_err(|e| format!("Soft clear unpinned failed: {e}"))?;
        if purged_prev > 0 {
            Self::gc_orphan_blobs(&tx)?;
        }
        tx.commit()
            .map_err(|e| format!("Commit soft clear failed: {e}"))?;
        if purged_prev > 0 {
            self.reclaim_space();
        }
        Ok((marked, if marked > 0 { Some(batch_id) } else { None }))
    }

    pub fn restore_deleted_batch(&mut self, batch_id: &str) -> Result<Vec<String>, String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin restore tx failed: {e}"))?;
        let mut restored_ids = Vec::new();
        {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM items
                     WHERE delete_batch_id = ?1 AND deleted_at IS NOT NULL
                     ORDER BY pinned DESC, updated_at DESC",
                )
                .map_err(|e| format!("Prepare restore lookup failed: {e}"))?;
            let rows = stmt
                .query_map(params![batch_id], |row| row.get::<_, String>(0))
                .map_err(|e| format!("Query restore lookup failed: {e}"))?;
            for r in rows {
                restored_ids.push(r.map_err(|e| format!("Read restore id failed: {e}"))?);
            }
        }
        if !restored_ids.is_empty() {
            tx.execute(
                "UPDATE items SET deleted_at = NULL, delete_batch_id = NULL WHERE delete_batch_id = ?1 AND deleted_at IS NOT NULL",
                params![batch_id],
            )
            .map_err(|e| format!("Restore deleted batch failed: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("Commit restore failed: {e}"))?;
        Ok(restored_ids)
    }

    pub fn purge_deleted_batch(&mut self, batch_id: Option<&str>) -> Result<usize, String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin purge tx failed: {e}"))?;
        let purged = if let Some(bid) = batch_id {
            tx.execute(
                "DELETE FROM items WHERE delete_batch_id = ?1 AND deleted_at IS NOT NULL",
                params![bid],
            )
            .map_err(|e| format!("Purge deleted batch failed: {e}"))?
        } else {
            tx.execute("DELETE FROM items WHERE deleted_at IS NOT NULL", [])
                .map_err(|e| format!("Purge all deleted items failed: {e}"))?
        };
        if purged > 0 {
            Self::gc_orphan_blobs(&tx)?;
        }
        tx.commit()
            .map_err(|e| format!("Commit purge failed: {e}"))?;
        if purged > 0 {
            self.reclaim_space();
        }
        Ok(purged)
    }

    pub fn delete_item(&mut self, item_id: &str) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin delete tx failed: {e}"))?;
        tx.execute("DELETE FROM items WHERE id = ?1", params![item_id])
            .map_err(|e| format!("Delete item failed: {e}"))?;
        Self::gc_orphan_blobs(&tx)?;
        tx.commit().map_err(|e| format!("Commit delete failed: {e}"))?;
        self.reclaim_space();
        Ok(())
    }

    pub fn clear_unpinned(&mut self) -> Result<usize, String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin clear tx failed: {e}"))?;
        let deleted = tx
            .execute("DELETE FROM items WHERE pinned = 0", [])
            .map_err(|e| format!("Clear unpinned failed: {e}"))?;
        Self::gc_orphan_blobs(&tx)?;
        tx.commit().map_err(|e| format!("Commit clear failed: {e}"))?;
        self.reclaim_space();
        Ok(deleted)
    }

    pub fn enforce_retention(&mut self, max_items: usize, max_total_mb: usize) -> Result<usize, String> {
        self.enforce_retention_protecting(max_items, max_total_mb, None)
    }

    pub fn enforce_retention_protecting(
        &mut self,
        max_items: usize,
        max_total_mb: usize,
        protect_id: Option<&str>,
    ) -> Result<usize, String> {
        let max_bytes = max_total_mb.saturating_mul(1024 * 1024);

        // Lightweight scalar query: avoids deserializing manifest_json & thumb_png for every item
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, pinned, updated_at, raw_size
                 FROM items
                 WHERE deleted_at IS NULL
                 ORDER BY pinned DESC, updated_at DESC",
            )
            .map_err(|e| format!("Prepare retention query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?.max(0) as usize,
                ))
            })
            .map_err(|e| format!("Query retention rows failed: {e}"))?;

        let mut pinned_count = 0usize;
        let mut pinned_bytes = 0usize;
        let mut unpinned: Vec<(String, i64, usize)> = Vec::new();
        for r in rows {
            let (id, pinned, updated_at, raw_size) =
                r.map_err(|e| format!("Read retention row failed: {e}"))?;
            if pinned {
                pinned_count += 1;
                pinned_bytes = pinned_bytes.saturating_add(raw_size);
            } else {
                unpinned.push((id, updated_at, raw_size));
            }
        }
        drop(stmt);

        unpinned.sort_by(|a, b| b.1.cmp(&a.1));

        let mut to_delete: HashSet<String> = HashSet::new();
        let mut kept_count = pinned_count;
        let mut kept_unpinned_count = 0usize;
        let mut kept_bytes = pinned_bytes;

        for (id, _, raw_size) in unpinned {
            if protect_id == Some(id.as_str()) {
                kept_count += 1;
                kept_unpinned_count += 1;
                kept_bytes = kept_bytes.saturating_add(raw_size);
                continue;
            }
            let exceeds_count = kept_count >= max_items;
            let exceeds_bytes = max_bytes > 0
                && kept_bytes.saturating_add(raw_size) > max_bytes
                && kept_unpinned_count > 0;
            if exceeds_count || exceeds_bytes {
                to_delete.insert(id);
            } else {
                kept_count += 1;
                kept_unpinned_count += 1;
                kept_bytes = kept_bytes.saturating_add(raw_size);
            }
        }

        if to_delete.is_empty() {
            return Ok(0);
        }

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin retention tx failed: {e}"))?;
        for id in &to_delete {
            tx.execute("DELETE FROM items WHERE id = ?1", params![id])
                .map_err(|e| format!("Retention delete failed: {e}"))?;
        }
        Self::gc_orphan_blobs(&tx)?;
        tx.commit()
            .map_err(|e| format!("Commit retention failed: {e}"))?;
        self.reclaim_space();
        Ok(to_delete.len())
    }

    /// Reclaim freed database pages and truncate the WAL file so deleting/clearing
    /// large entries immediately frees disk space instead of leaving a bloated `-wal`.
    pub fn reclaim_space(&self) {
        let remaining: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
            .unwrap_or(1);
        if remaining == 0 {
            let _ = self.conn.execute_batch("VACUUM;");
        } else {
            let _ = self.conn.execute_batch("PRAGMA incremental_vacuum;");
        }
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    /// Flush & shrink free space (only when freed pages actually exist) and truncate WAL
    /// before explicitly dropping the connection.
    /// Dropping the final `RelayDb` right afterward triggers `sqlite3_close`, which removes
    /// the `-wal` and `-shm` sidecar files so only a compact `relay.db` remains on disk.
    pub fn prepare_clean_close(&self) {
        let purged = self
            .conn
            .execute("DELETE FROM items WHERE deleted_at IS NOT NULL", [])
            .unwrap_or(0);
        if purged > 0 {
            let _ = self.conn.execute(
                "DELETE FROM blobs WHERE sha256 NOT IN (SELECT DISTINCT blob_sha256 FROM items)",
                [],
            );
        }
        let freelist: i64 = self
            .conn
            .query_row("PRAGMA freelist_count;", [], |row| row.get(0))
            .unwrap_or(0);
        if purged > 0 || freelist > 0 {
            self.reclaim_space();
        } else {
            let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    fn gc_orphan_blobs(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
        tx.execute(
            "DELETE FROM blobs WHERE sha256 NOT IN (SELECT DISTINCT blob_sha256 FROM items)",
            [],
        )
        .map_err(|e| format!("GC orphan blobs failed: {e}"))?;
        Ok(())
    }

    pub fn stats(&self) -> Result<StorageStats, String> {
        let (total_items, pinned_items, total_raw_bytes): (i64, i64, i64) = self
            .conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(pinned), 0), COALESCE(SUM(raw_size), 0) FROM items WHERE deleted_at IS NULL",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| format!("Query items stats failed: {e}"))?;

        let total_stored_bytes: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(data)), 0) FROM blobs",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("Query blobs stats failed: {e}"))?;

        Ok(StorageStats {
            total_items: total_items.max(0) as usize,
            pinned_items: pinned_items.max(0) as usize,
            total_raw_bytes: total_raw_bytes.max(0) as usize,
            total_stored_bytes: total_stored_bytes.max(0) as usize,
        })
    }
}
