use super::models::{ItemBlobRef, ItemKind, NewItemInput, RelayItemMeta, RelayItemSummary};
use super::search::{
    extract_manifest_paths_from_entries, truncate_utf8_bytes, MAX_FTS_INDEX_BYTES,
};
use super::RelayDb;
use crate::protocol::sha256_hex;
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Transaction};

pub(super) fn decompress_blob(
    compression: &str,
    raw_size: i64,
    data: Vec<u8>,
) -> Result<Vec<u8>, String> {
    if compression == "zstd" {
        // Must stay >= max UI archive limit (500 MB) and aligned with MAX_REASSEMBLY_RAW_BYTES (512 MB)
        const MAX_DECOMPRESSED_BLOB_BYTES: usize = 512 * 1024 * 1024 + 1024;
        let bound = (raw_size.max(0) as usize)
            .saturating_add(1024)
            .min(MAX_DECOMPRESSED_BLOB_BYTES);
        zstd::bulk::decompress(&data, bound).map_err(|e| format!("Zstd decompress failed: {e}"))
    } else {
        Ok(data)
    }
}

fn insert_blob_if_missing(
    tx: &Transaction<'_>,
    sha256: &str,
    mime: &str,
    raw_size: usize,
    raw_bytes: &[u8],
) -> Result<(), String> {
    // Check if identical blob already exists in CAS table
    let blob_exists: bool = tx
        .query_row("SELECT 1 FROM blobs WHERE sha256 = ?1", params![sha256], |_| Ok(true))
        .optional()
        .map_err(|e| format!("Blob check failed: {e}"))?
        .unwrap_or(false);
    if blob_exists {
        return Ok(());
    }

    let skip_zstd = matches!(
        mime,
        "application/zip" | "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "application/pdf"
    ) || raw_size < 256;

    let (compression, stored_bytes): (&str, std::borrow::Cow<'_, [u8]>) = if skip_zstd {
        ("none", std::borrow::Cow::Borrowed(raw_bytes))
    } else {
        match zstd::bulk::compress(raw_bytes, 3) {
            Ok(compressed) if compressed.len() < raw_size => {
                ("zstd", std::borrow::Cow::Owned(compressed))
            }
            _ => ("none", std::borrow::Cow::Borrowed(raw_bytes)),
        }
    };

    tx.execute(
        "INSERT INTO blobs(sha256, compression, raw_size, stored_size, data) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![sha256, compression, raw_size as i64, stored_bytes.len() as i64, stored_bytes.as_ref()],
    )
    .map_err(|e| format!("Insert blob failed: {e}"))?;
    Ok(())
}

fn upsert_item_row(
    tx: &Transaction<'_>,
    sha256: &str,
    raw_size: usize,
    now: i64,
    input: &NewItemInput,
) -> Result<(String, bool), String> {
    // If the most recent item has identical kind + blob_sha256 + title, bump updated_at instead of cluttering duplicates
    let existing_id: Option<String> = tx
        .query_row(
            "SELECT id FROM items WHERE blob_sha256 = ?1 AND kind = ?2 AND title = ?3 ORDER BY updated_at DESC LIMIT 1",
            params![sha256, input.kind.as_str(), &input.title],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("Check existing item failed: {e}"))?;

    if let Some(eid) = existing_id {
        tx.execute(
            "UPDATE items
             SET updated_at = ?1,
                 estimated_tokens = CASE WHEN estimated_tokens = 0 THEN ?2 ELSE estimated_tokens END
             WHERE id = ?3",
            params![now, input.estimated_tokens as i64, &eid],
        )
        .map_err(|e| format!("Bump existing item failed: {e}"))?;
        Ok((eid, true))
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
                blob_sha256, manifest_json, unchecked_json, estimated_tokens
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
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
                sha256,
                &manifest_json,
                &unchecked_json,
                input.estimated_tokens as i64,
            ],
        )
        .map_err(|e| format!("Insert item failed: {e}"))?;
        Ok((id, false))
    }
}

fn fts_row_exists(tx: &Transaction<'_>, sql: &str, item_id: &str, err_prefix: &str) -> Result<bool, String> {
    tx.query_row(sql, params![item_id], |_| Ok(true))
        .optional()
        .map_err(|e| format!("{err_prefix}: {e}"))
        .map(|opt| opt.unwrap_or(false))
}

fn index_item_fts(
    tx: &Transaction<'_>,
    item_id: &str,
    input: &NewItemInput,
    check_existing: bool,
) -> Result<(), String> {
    if input.kind == ItemKind::Text {
        let fts_exists = check_existing
            && fts_row_exists(
                tx,
                "SELECT 1 FROM item_text_fts WHERE item_id = ?1 LIMIT 1",
                item_id,
                "Check existing FTS row failed",
            )?;
        if !fts_exists {
            if let Ok(text) = std::str::from_utf8(&input.raw_bytes) {
                let indexed = truncate_utf8_bytes(text, MAX_FTS_INDEX_BYTES);
                tx.execute(
                    "INSERT INTO item_text_fts(item_id, body) VALUES (?1, ?2)",
                    params![item_id, indexed],
                )
                .map_err(|e| format!("Insert FTS text failed: {e}"))?;
            }
        }
    }
    if !input.manifest.is_empty() {
        let manifest_fts_exists = check_existing
            && fts_row_exists(
                tx,
                "SELECT 1 FROM item_manifest_fts WHERE item_id = ?1 LIMIT 1",
                item_id,
                "Check existing manifest FTS row failed",
            )?;
        if !manifest_fts_exists {
            let paths = extract_manifest_paths_from_entries(&input.manifest);
            if !paths.is_empty() {
                tx.execute(
                    "INSERT INTO item_manifest_fts(item_id, paths) VALUES (?1, ?2)",
                    params![item_id, paths],
                )
                .map_err(|e| format!("Insert manifest FTS failed: {e}"))?;
            }
        }
    }
    Ok(())
}

impl RelayDb {
    pub fn insert_item(&mut self, input: NewItemInput) -> Result<RelayItemMeta, String> {
        let sha256 = sha256_hex(&input.raw_bytes);
        let raw_size = input.raw_bytes.len();
        let now = Utc::now().timestamp_millis();

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin transaction failed: {e}"))?;

        insert_blob_if_missing(&tx, &sha256, &input.mime, raw_size, &input.raw_bytes)?;
        let (item_id, is_existing) = upsert_item_row(&tx, &sha256, raw_size, now, &input)?;
        index_item_fts(&tx, &item_id, &input, is_existing)?;

        tx.commit().map_err(|e| format!("Commit insert failed: {e}"))?;

        self.get_item_meta(&item_id)?
            .ok_or_else(|| "Inserted item disappeared".to_string())
    }

    fn meta_select_columns(&self) -> &'static str {
        match (self.has_estimated_tokens_col, self.has_unchecked_json_col) {
            (true, true) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, thumb_png,
                 blob_sha256, manifest_json, COALESCE(unchecked_json, '[]'), estimated_tokens",
            (true, false) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, thumb_png,
                 blob_sha256, manifest_json, '[]' AS unchecked_json, estimated_tokens",
            (false, true) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, thumb_png,
                 blob_sha256, manifest_json, COALESCE(unchecked_json, '[]'), 0 AS estimated_tokens",
            (false, false) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, thumb_png,
                 blob_sha256, manifest_json, '[]' AS unchecked_json, 0 AS estimated_tokens",
        }
    }

    pub fn get_item_meta(&self, id: &str) -> Result<Option<RelayItemMeta>, String> {
        let cols = self.meta_select_columns();
        let sql = format!("SELECT {cols} FROM items WHERE id = ?1");
        self.conn
            .query_row(&sql, params![id], Self::map_meta_row)
            .optional()
            .map_err(|e| format!("Query item meta failed: {e}"))
    }

    /// Lightweight metadata lookup fetching only `kind` and `blob_sha256` without
    /// reading `thumb_png` or deserializing `manifest_json` / `unchecked_json`.
    pub fn get_item_blob_ref(&self, id: &str) -> Result<Option<ItemBlobRef>, String> {
        self.conn
            .query_row("SELECT kind, blob_sha256 FROM items WHERE id = ?1", params![id], |row| {
                let kind_str: String = row.get(0)?;
                Ok(ItemBlobRef {
                    kind: ItemKind::from_str(&kind_str),
                    blob_sha256: row.get(1)?,
                })
            })
            .optional()
            .map_err(|e| format!("Query item blob ref failed: {e}"))
    }

    pub(super) fn summary_select_columns(&self) -> &'static str {
        match (self.has_estimated_tokens_col, self.has_unchecked_json_col) {
            (true, true) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, blob_sha256,
                 estimated_tokens,
                 CASE WHEN kind = 'text' THEN COALESCE(unchecked_json, '') ELSE '' END AS plain_text_unchecked_json",
            (true, false) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, blob_sha256,
                 estimated_tokens,
                 '' AS plain_text_unchecked_json",
            (false, true) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, blob_sha256,
                 0 AS estimated_tokens,
                 CASE WHEN kind = 'text' THEN COALESCE(unchecked_json, '') ELSE '' END AS plain_text_unchecked_json",
            (false, false) => "id, kind, title, mime, raw_size, file_count, media_count,
                 pinned, created_at, updated_at, preview_text, blob_sha256,
                 0 AS estimated_tokens,
                 '' AS plain_text_unchecked_json",
        }
    }

    pub fn list_item_summaries(&self) -> Result<Vec<RelayItemSummary>, String> {
        self.search_item_summaries("", None)
    }

    pub(super) fn map_summary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RelayItemSummary> {
        let kind_str: String = row.get(1)?;
        let kind = ItemKind::from_str(&kind_str);
        let plain_text_secret_excluded = if kind == ItemKind::Text {
            let raw_unchecked: String = row.get(13)?;
            let trimmed = raw_unchecked.trim();
            if trimmed.is_empty() || trimmed == "[]" {
                false
            } else {
                serde_json::from_str::<Vec<String>>(trimmed)
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
            }
        } else {
            false
        };
        Ok(RelayItemSummary {
            id: row.get(0)?,
            kind,
            title: row.get(2)?,
            mime: row.get(3)?,
            raw_size: row.get::<_, i64>(4)?.max(0) as usize,
            file_count: row.get::<_, i64>(5)?.max(0) as usize,
            media_count: row.get::<_, i64>(6)?.max(0) as usize,
            estimated_tokens: row.get::<_, i64>(12)?.max(0) as usize,
            plain_text_secret_excluded,
            pinned: row.get::<_, i64>(7)? != 0,
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
            preview_text: row.get(10)?,
            blob_sha256: row.get(11)?,
        })
    }

    pub fn list_items(&self) -> Result<Vec<RelayItemMeta>, String> {
        let cols = self.meta_select_columns();
        let sql = format!("SELECT {cols} FROM items ORDER BY pinned DESC, updated_at DESC");
        let mut stmt = self.conn.prepare(&sql).map_err(|e| format!("Prepare list_items failed: {e}"))?;
        let rows = stmt
            .query_map([], Self::map_meta_row)
            .map_err(|e| format!("Query list_items failed: {e}"))?;
        rows.map(|r| r.map_err(|e| format!("Read item row failed: {e}"))).collect()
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
            estimated_tokens: row.get::<_, i64>(15)?.max(0) as usize,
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
        decompress_blob(&compression, raw_size, data)
    }

    pub fn get_item_bytes(&self, item_id: &str) -> Result<Vec<u8>, String> {
        let sha: String = self
            .conn
            .query_row("SELECT blob_sha256 FROM items WHERE id = ?1", params![item_id], |row| {
                row.get(0)
            })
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

    pub fn delete_item(&mut self, item_id: &str) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| format!("Begin delete tx failed: {e}"))?;
        let pinned_opt: Option<i64> = tx
            .query_row("SELECT pinned FROM items WHERE id = ?1", params![item_id], |row| row.get(0))
            .optional()
            .map_err(|e| format!("Query item pinned status failed: {e}"))?;
        match pinned_opt {
            None => return Ok(()),
            Some(pinned) if pinned != 0 => {
                return Err("已置顶条目受保护，请先取消置顶后再删除".to_string());
            }
            Some(_) => {}
        }
        tx.execute("DELETE FROM items WHERE id = ?1 AND pinned = 0", params![item_id])
            .map_err(|e| format!("Delete item failed: {e}"))?;
        tx.execute("DELETE FROM item_text_fts WHERE item_id = ?1", params![item_id])
            .map_err(|e| format!("Delete FTS item failed: {e}"))?;
        tx.execute("DELETE FROM item_manifest_fts WHERE item_id = ?1", params![item_id])
            .map_err(|e| format!("Delete manifest FTS item failed: {e}"))?;
        Self::gc_orphan_blobs(&tx)?;
        tx.commit().map_err(|e| format!("Commit delete failed: {e}"))?;
        self.reclaim_space();
        Ok(())
    }

    pub fn clear_unpinned(&mut self) -> Result<usize, String> {
        let tx = self.conn.transaction().map_err(|e| format!("Begin clear tx failed: {e}"))?;
        let deleted = tx
            .execute("DELETE FROM items WHERE pinned = 0", [])
            .map_err(|e| format!("Clear unpinned failed: {e}"))?;
        tx.execute("DELETE FROM item_text_fts WHERE item_id NOT IN (SELECT id FROM items)", [])
            .map_err(|e| format!("Clear FTS unpinned failed: {e}"))?;
        tx.execute("DELETE FROM item_manifest_fts WHERE item_id NOT IN (SELECT id FROM items)", [])
            .map_err(|e| format!("Clear manifest FTS unpinned failed: {e}"))?;
        Self::gc_orphan_blobs(&tx)?;
        tx.commit().map_err(|e| format!("Commit clear failed: {e}"))?;
        self.reclaim_space();
        Ok(deleted)
    }
}
