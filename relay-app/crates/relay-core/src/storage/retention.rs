use super::models::StorageStats;
use super::RelayDb;
use rusqlite::{params, Transaction};
use std::collections::HashSet;

impl RelayDb {
    pub fn enforce_retention(
        &mut self,
        max_items: usize,
        max_total_mb: usize,
    ) -> Result<usize, String> {
        self.enforce_retention_protecting(max_items, max_total_mb, None)
    }

    pub fn enforce_retention_protecting(
        &mut self,
        max_items: usize,
        max_total_mb: usize,
        protect_id: Option<&str>,
    ) -> Result<usize, String> {
        let to_delete = self.select_eviction_ids(max_items, max_total_mb, protect_id)?;
        if to_delete.is_empty() {
            return Ok(0);
        }

        self.delete_evicted_items(&to_delete)?;
        self.reclaim_space();
        Ok(to_delete.len())
    }

    fn select_eviction_ids(
        &self,
        max_items: usize,
        max_total_mb: usize,
        protect_id: Option<&str>,
    ) -> Result<HashSet<String>, String> {
        let max_bytes = max_total_mb.saturating_mul(1024 * 1024);

        // Lightweight scalar query: avoids deserializing manifest_json & thumb_png for every item.
        // Include `rowid DESC` tie-breaker so bursts inserted within the same millisecond always
        // retain newer rows and evict older rows deterministically.
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, pinned, updated_at, raw_size, rowid
                 FROM items
                 ORDER BY pinned DESC, updated_at DESC, rowid DESC",
            )
            .map_err(|e| format!("Prepare retention query failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?.max(0) as usize,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| format!("Query retention rows failed: {e}"))?;

        let mut pinned_count = 0usize;
        let mut pinned_bytes = 0usize;
        let mut unpinned: Vec<(String, i64, usize, i64)> = Vec::new();
        for r in rows {
            let (id, pinned, updated_at, raw_size, rowid) =
                r.map_err(|e| format!("Read retention row failed: {e}"))?;
            if pinned {
                pinned_count += 1;
                pinned_bytes = pinned_bytes.saturating_add(raw_size);
            } else {
                unpinned.push((id, updated_at, raw_size, rowid));
            }
        }
        drop(stmt);

        unpinned.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.3.cmp(&a.3)));

        let mut to_delete: HashSet<String> = HashSet::new();
        let mut kept_count = pinned_count;
        let mut kept_unpinned_count = 0usize;
        let mut kept_bytes = pinned_bytes;

        for (id, _, raw_size, _) in unpinned {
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

        Ok(to_delete)
    }

    fn delete_evicted_items(&mut self, to_delete: &HashSet<String>) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin retention tx failed: {e}"))?;
        for id in to_delete {
            tx.execute("DELETE FROM items WHERE id = ?1", params![id])
                .map_err(|e| format!("Retention delete failed: {e}"))?;
            tx.execute("DELETE FROM item_text_fts WHERE item_id = ?1", params![id])
                .map_err(|e| format!("Retention FTS delete failed: {e}"))?;
            tx.execute(
                "DELETE FROM item_manifest_fts WHERE item_id = ?1",
                params![id],
            )
            .map_err(|e| format!("Retention manifest FTS delete failed: {e}"))?;
        }
        Self::gc_orphan_blobs(&tx)?;
        tx.commit()
            .map_err(|e| format!("Commit retention failed: {e}"))?;
        Ok(())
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
        let freelist: i64 = self
            .conn
            .query_row("PRAGMA freelist_count;", [], |row| row.get(0))
            .unwrap_or(0);
        if freelist > 0 {
            self.reclaim_space();
        } else {
            let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    pub(super) fn gc_orphan_blobs(tx: &Transaction<'_>) -> Result<(), String> {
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
                "SELECT COUNT(*), COALESCE(SUM(pinned), 0), COALESCE(SUM(raw_size), 0) FROM items",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| format!("Query items stats failed: {e}"))?;

        let blobs_sum_sql = if self.has_blob_stored_size_col {
            "SELECT COALESCE(SUM(stored_size), 0) FROM blobs"
        } else {
            "SELECT COALESCE(SUM(LENGTH(data)), 0) FROM blobs"
        };
        let total_stored_bytes: i64 = self
            .conn
            .query_row(blobs_sum_sql, [], |row| row.get(0))
            .map_err(|e| format!("Query blobs stats failed: {e}"))?;

        Ok(StorageStats {
            total_items: total_items.max(0) as usize,
            pinned_items: pinned_items.max(0) as usize,
            total_raw_bytes: total_raw_bytes.max(0) as usize,
            total_stored_bytes: total_stored_bytes.max(0) as usize,
        })
    }
}
