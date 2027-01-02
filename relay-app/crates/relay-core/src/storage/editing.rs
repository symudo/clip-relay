use super::models::{ItemKind, RelayItemMeta};
use super::search::{truncate_utf8_bytes, MAX_FTS_INDEX_BYTES};
use super::RelayDb;
use crate::protocol::{estimate_tokens, sha256_hex, ArchiveEntryMeta};
use crate::secret_scanner::{redact_secrets_in_text, scan_text_for_secrets};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Transaction};

fn upsert_text_blob_and_fts(
    tx: &Transaction<'_>,
    item_id: &str,
    entry_title: &str,
    new_title_to_set: Option<&str>,
    new_text: &str,
    now: i64,
    exclude_sensitive_by_default: bool,
) -> Result<(), String> {
    let raw_bytes = new_text.as_bytes();
    let sha256 = sha256_hex(raw_bytes);
    let raw_size = raw_bytes.len();
    let estimated_tokens = estimate_tokens(new_text);
    let secret_scan = scan_text_for_secrets(new_text);
    let safe_meta_source = if secret_scan.match_count > 0 {
        redact_secrets_in_text(new_text).redacted_text
    } else {
        new_text.to_string()
    };
    let preview_text: String = safe_meta_source
        .lines()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(140)
        .collect();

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
        let (compression, stored_bytes): (&str, std::borrow::Cow<'_, [u8]>) =
            if raw_size < 256 {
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
            params![
                &sha256,
                compression,
                raw_size as i64,
                stored_bytes.len() as i64,
                stored_bytes.as_ref()
            ],
        )
        .map_err(|e| format!("Insert updated text blob failed: {e}"))?;
    }

    let (manifest, unchecked_paths) = if secret_scan.match_count > 0 {
        let entry = ArchiveEntryMeta {
            path: entry_title.to_string(),
            size: raw_size,
            is_binary: false,
            is_media: false,
            is_sensitive: true,
            mime: "text/plain".to_string(),
            language: "plaintext".to_string(),
            estimated_tokens,
            secret_match_count: secret_scan.match_count,
            secret_rules: secret_scan.rules,
        };
        let unchecked = if exclude_sensitive_by_default {
            vec![entry_title.to_string()]
        } else {
            Vec::new()
        };
        (vec![entry], unchecked)
    } else {
        (Vec::new(), Vec::new())
    };

    let manifest_json = serde_json::to_string(&manifest).unwrap_or_else(|_| "[]".to_string());
    let unchecked_json =
        serde_json::to_string(&unchecked_paths).unwrap_or_else(|_| "[]".to_string());

    if let Some(title) = new_title_to_set {
        tx.execute(
            "UPDATE items
             SET title = ?1,
                 blob_sha256 = ?2,
                 raw_size = ?3,
                 preview_text = ?4,
                 estimated_tokens = ?5,
                 updated_at = ?6,
                 manifest_json = ?7,
                 unchecked_json = ?8
             WHERE id = ?9",
            params![
                title,
                &sha256,
                raw_size as i64,
                &preview_text,
                estimated_tokens as i64,
                now,
                &manifest_json,
                &unchecked_json,
                item_id,
            ],
        )
        .map_err(|e| format!("Update text item row failed: {e}"))?;
    } else {
        tx.execute(
            "UPDATE items
             SET blob_sha256 = ?1,
                 raw_size = ?2,
                 preview_text = ?3,
                 estimated_tokens = ?4,
                 updated_at = ?5,
                 manifest_json = ?6,
                 unchecked_json = ?7
             WHERE id = ?8",
            params![
                &sha256,
                raw_size as i64,
                &preview_text,
                estimated_tokens as i64,
                now,
                &manifest_json,
                &unchecked_json,
                item_id,
            ],
        )
        .map_err(|e| format!("Update text item row failed: {e}"))?;
    }

    tx.execute(
        "DELETE FROM item_text_fts WHERE item_id = ?1",
        params![item_id],
    )
    .map_err(|e| format!("Delete old FTS text row failed: {e}"))?;
    let indexed = truncate_utf8_bytes(new_text, MAX_FTS_INDEX_BYTES);
    tx.execute(
        "INSERT INTO item_text_fts(item_id, body) VALUES (?1, ?2)",
        params![item_id, indexed],
    )
    .map_err(|e| format!("Insert updated FTS text row failed: {e}"))?;

    RelayDb::gc_orphan_blobs(tx)?;
    Ok(())
}

impl RelayDb {
    pub fn rename_item(&mut self, item_id: &str, new_title: &str) -> Result<RelayItemMeta, String> {
        self.edit_item_inline(item_id, new_title, None, false)
    }

    pub fn edit_item_inline(
        &mut self,
        item_id: &str,
        new_title: &str,
        new_text: Option<&str>,
        exclude_sensitive_by_default: bool,
    ) -> Result<RelayItemMeta, String> {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return Err("标题不能为空".to_string());
        }
        let now = Utc::now().timestamp_millis();

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin edit_item_inline tx failed: {e}"))?;

        let existing: Option<(String, String, String, String)> = tx
            .query_row(
                "SELECT kind, title, manifest_json, unchecked_json FROM items WHERE id = ?1",
                params![item_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|e| format!("Lookup item for inline edit failed: {e}"))?;

        let Some((kind_str, old_title, old_manifest_json, old_unchecked_json)) = existing else {
            return Err(format!("Item not found: {item_id}"));
        };
        let kind = ItemKind::from_db_str(&kind_str);

        if let Some(new_text) = new_text {
            if kind != ItemKind::Text {
                return Err("仅纯文本条目支持正文内联编辑".to_string());
            }
            upsert_text_blob_and_fts(
                &tx,
                item_id,
                trimmed,
                Some(trimmed),
                new_text,
                now,
                exclude_sensitive_by_default,
            )?;
        } else if kind == ItemKind::Text && old_title != trimmed {
            // Keep sensitive plain-text manifest/unchecked path synchronized with the renamed title
            // without rewriting the blob/FTS or clearing session redaction state.
            let mut manifest: Vec<ArchiveEntryMeta> =
                serde_json::from_str(&old_manifest_json).unwrap_or_default();
            let mut manifest_changed = false;
            for entry in &mut manifest {
                if entry.path == old_title {
                    entry.path = trimmed.to_string();
                    manifest_changed = true;
                }
            }
            let mut unchecked: Vec<String> =
                serde_json::from_str(&old_unchecked_json).unwrap_or_default();
            let mut unchecked_changed = false;
            for p in &mut unchecked {
                if p == &old_title {
                    *p = trimmed.to_string();
                    unchecked_changed = true;
                }
            }
            if manifest_changed || unchecked_changed {
                let next_manifest_json =
                    serde_json::to_string(&manifest).unwrap_or(old_manifest_json);
                let next_unchecked_json =
                    serde_json::to_string(&unchecked).unwrap_or(old_unchecked_json);
                tx.execute(
                    "UPDATE items SET title = ?1, updated_at = ?2, manifest_json = ?3, unchecked_json = ?4 WHERE id = ?5",
                    params![trimmed, now, &next_manifest_json, &next_unchecked_json, item_id],
                )
                .map_err(|e| format!("Rename sensitive text item failed: {e}"))?;
            } else {
                tx.execute(
                    "UPDATE items SET title = ?1, updated_at = ?2 WHERE id = ?3",
                    params![trimmed, now, item_id],
                )
                .map_err(|e| format!("Rename item failed: {e}"))?;
            }
        } else {
            tx.execute(
                "UPDATE items SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![trimmed, now, item_id],
            )
            .map_err(|e| format!("Rename item failed: {e}"))?;
        }

        tx.commit()
            .map_err(|e| format!("Commit edit_item_inline failed: {e}"))?;

        self.get_item_meta(item_id)?
            .ok_or_else(|| format!("Edited item disappeared: {item_id}"))
    }

    pub fn update_text_item_content(
        &mut self,
        item_id: &str,
        new_text: &str,
        exclude_sensitive_by_default: bool,
    ) -> Result<RelayItemMeta, String> {
        let now = Utc::now().timestamp_millis();

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin update_text_item_content tx failed: {e}"))?;

        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT kind, title FROM items WHERE id = ?1",
                params![item_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("Lookup item for text update failed: {e}"))?;

        let Some((kind_str, current_title)) = existing else {
            return Err(format!("Item not found: {item_id}"));
        };
        if ItemKind::from_db_str(&kind_str) != ItemKind::Text {
            return Err("仅纯文本条目支持正文内联编辑".to_string());
        }

        upsert_text_blob_and_fts(
            &tx,
            item_id,
            &current_title,
            None,
            new_text,
            now,
            exclude_sensitive_by_default,
        )?;

        tx.commit()
            .map_err(|e| format!("Commit update_text_item_content failed: {e}"))?;

        self.get_item_meta(item_id)?
            .ok_or_else(|| format!("Updated text item disappeared: {item_id}"))
    }
}
