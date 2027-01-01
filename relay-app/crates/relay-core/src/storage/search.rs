use super::items::decompress_blob;
use super::models::RelayItemSummary;
use super::RelayDb;
use crate::protocol::ArchiveEntryMeta;
use rusqlite::{params, OptionalExtension, Params, Statement};
use serde::Deserialize;
use std::collections::HashMap;

pub(super) const MAX_FTS_INDEX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct ManifestPathOnly {
    path: String,
}

fn manifest_paths_contain(manifest_json: &str, query_lower: &str) -> bool {
    serde_json::from_str::<Vec<ManifestPathOnly>>(manifest_json)
        .map(|entries| entries.iter().any(|e| e.path.to_lowercase().contains(query_lower)))
        .unwrap_or(false)
}

pub(super) fn extract_manifest_paths_from_entries(entries: &[ArchiveEntryMeta]) -> String {
    entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join("\n")
}

fn extract_manifest_paths_from_json(manifest_json: &str) -> String {
    serde_json::from_str::<Vec<ManifestPathOnly>>(manifest_json)
        .map(|entries| entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

fn kind_filter_sql(kind_filter: Option<&str>) -> Option<&'static str> {
    match kind_filter {
        Some("archive") => Some("kind IN ('archive', 'code')"),
        Some("image") => Some("kind = 'image'"),
        Some("file") => Some("kind = 'file'"),
        Some("text") => Some("kind = 'text'"),
        Some("pinned") => Some("pinned != 0"),
        _ => None,
    }
}

pub(super) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn fts5_quoted_literal(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 2);
    out.push('"');
    for ch in query.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn collect_manifest_filtered_ids<P: Params>(
    stmt: &mut Statement<'_>,
    query_params: P,
    q: &str,
) -> Result<Vec<String>, String> {
    let rows = stmt
        .query_map(query_params, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(|e| format!("Query search_item_ids failed: {e}"))?;

    let mut out = Vec::new();
    for r in rows {
        let (id, manifest_opt) = r.map_err(|e| format!("Read search row failed: {e}"))?;
        match manifest_opt {
            None => out.push(id),
            Some(manifest_json) if manifest_paths_contain(&manifest_json, q) => out.push(id),
            Some(_) => {}
        }
    }
    Ok(out)
}

fn build_sql_search_query(ctes: &str, manifest_cond: &str) -> String {
    format!(
        "WITH {ctes}
         SELECT i.id,
                CASE
                    WHEN INSTR(LOWER(i.title), ?1) > 0
                      OR INSTR(LOWER(i.preview_text), ?1) > 0
                      OR i.id IN (SELECT item_id FROM fts_hits)
                    THEN NULL
                    ELSE i.manifest_json
                END AS manifest_json
         FROM items i
         WHERE INSTR(LOWER(i.title), ?1) > 0
            OR INSTR(LOWER(i.preview_text), ?1) > 0
            OR i.id IN (SELECT item_id FROM fts_hits)
            OR {manifest_cond}
         ORDER BY i.pinned DESC, i.updated_at DESC"
    )
}

impl RelayDb {
    pub(super) fn backfill_fts_manifest_items(&mut self) -> Result<(), String> {
        const BATCH_SIZE: i64 = 64;
        let mut last_rowid: i64 = 0;

        loop {
            let batch: Vec<(i64, String, String)> = {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT i.rowid, i.id, i.manifest_json
                         FROM items i
                         WHERE i.rowid > ?1
                           AND i.manifest_json != '[]' AND i.manifest_json != ''
                           AND NOT EXISTS (
                               SELECT 1 FROM item_manifest_fts f WHERE f.item_id = i.id
                           )
                         ORDER BY i.rowid ASC
                         LIMIT ?2",
                    )
                    .map_err(|e| format!("Prepare manifest FTS backfill query failed: {e}"))?;
                let rows = stmt
                    .query_map(params![last_rowid, BATCH_SIZE], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                    })
                    .map_err(|e| format!("Query manifest FTS backfill rows failed: {e}"))?;
                rows.map(|r| r.map_err(|e| format!("Read manifest FTS backfill row failed: {e}")))
                    .collect::<Result<Vec<_>, _>>()?
            };

            if batch.is_empty() {
                break;
            }
            if let Some((rowid, _, _)) = batch.last() {
                last_rowid = *rowid;
            }

            let tx = self.conn.transaction()
                .map_err(|e| format!("Begin manifest FTS backfill transaction failed: {e}"))?;
            {
                let mut insert_stmt = tx
                    .prepare("INSERT INTO item_manifest_fts(item_id, paths) VALUES (?1, ?2)")
                    .map_err(|e| format!("Prepare manifest FTS backfill insert failed: {e}"))?;
                for (_, item_id, manifest_json) in &batch {
                    let paths = extract_manifest_paths_from_json(manifest_json);
                    if !paths.is_empty() {
                        insert_stmt.execute(params![item_id, paths])
                            .map_err(|e| format!("Insert manifest FTS backfill row failed: {e}"))?;
                    }
                }
            }
            tx.commit().map_err(|e| format!("Commit manifest FTS backfill failed: {e}"))?;

            if (batch.len() as i64) < BATCH_SIZE {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn backfill_fts_text_items(&mut self) -> Result<(), String> {
        let missing: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT i.id, i.blob_sha256
                     FROM items i
                     WHERE i.kind = 'text'
                       AND NOT EXISTS (
                           SELECT 1 FROM item_text_fts f WHERE f.item_id = i.id
                       )",
                )
                .map_err(|e| format!("Prepare FTS backfill query failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .map_err(|e| format!("Query FTS backfill rows failed: {e}"))?;
            rows.map(|r| r.map_err(|e| format!("Read FTS backfill row failed: {e}")))
                .collect::<Result<Vec<_>, _>>()?
        };

        if missing.is_empty() {
            return Ok(());
        }

        let tx = self.conn.transaction()
            .map_err(|e| format!("Begin FTS backfill transaction failed: {e}"))?;
        {
            let mut blob_stmt = tx
                .prepare("SELECT compression, raw_size, data FROM blobs WHERE sha256 = ?1")
                .map_err(|e| format!("Prepare FTS backfill blob query failed: {e}"))?;
            let mut insert_stmt = tx
                .prepare("INSERT INTO item_text_fts(item_id, body) VALUES (?1, ?2)")
                .map_err(|e| format!("Prepare FTS backfill insert failed: {e}"))?;

            for (item_id, sha256) in &missing {
                let blob_opt: Option<(String, i64, Vec<u8>)> = blob_stmt
                    .query_row(params![sha256], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .optional()
                    .map_err(|e| format!("Load blob {sha256} for FTS backfill failed: {e}"))?;
                let Some((compression, raw_size, data)) = blob_opt else { continue; };
                let Ok(bytes) = decompress_blob(&compression, raw_size, data) else { continue; };
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    let indexed = truncate_utf8_bytes(text, MAX_FTS_INDEX_BYTES);
                    insert_stmt.execute(params![item_id, indexed])
                        .map_err(|e| format!("Insert FTS backfill row failed: {e}"))?;
                }
            }
        }
        tx.commit().map_err(|e| format!("Commit FTS backfill failed: {e}"))
    }

    pub fn search_item_summaries(
        &self,
        query: &str,
        kind_filter: Option<&str>,
    ) -> Result<Vec<RelayItemSummary>, String> {
        let cols = self.summary_select_columns();
        let kind_clause = kind_filter_sql(kind_filter);

        if query.trim().is_empty() {
            let sql = match kind_clause {
                Some(cond) => format!(
                    "SELECT {cols} FROM items WHERE {cond} ORDER BY pinned DESC, updated_at DESC"
                ),
                None => format!("SELECT {cols} FROM items ORDER BY pinned DESC, updated_at DESC"),
            };
            let mut stmt = self
                .conn
                .prepare(&sql)
                .map_err(|e| format!("Prepare search_item_summaries failed: {e}"))?;
            let rows = stmt
                .query_map([], Self::map_summary_row)
                .map_err(|e| format!("Query search_item_summaries failed: {e}"))?;
            return rows
                .map(|r| r.map_err(|e| format!("Read item summary row failed: {e}")))
                .collect();
        }

        let matched_ids = self.search_item_ids(query)?;
        if matched_ids.is_empty() {
            return Ok(Vec::new());
        }

        const SQLITE_IN_CHUNK: usize = 500;
        let mut out = Vec::with_capacity(matched_ids.len());
        for chunk in matched_ids.chunks(SQLITE_IN_CHUNK) {
            let placeholders = (1..=chunk.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = match kind_clause {
                Some(cond) => format!(
                    "SELECT {cols} FROM items WHERE id IN ({placeholders}) AND {cond} ORDER BY pinned DESC, updated_at DESC"
                ),
                None => format!(
                    "SELECT {cols} FROM items WHERE id IN ({placeholders}) ORDER BY pinned DESC, updated_at DESC"
                ),
            };
            let mut stmt = self
                .conn
                .prepare(&sql)
                .map_err(|e| format!("Prepare search_item_summaries(IN) failed: {e}"))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), Self::map_summary_row)
                .map_err(|e| format!("Query search_item_summaries(IN) failed: {e}"))?;
            for r in rows {
                out.push(r.map_err(|e| format!("Read item summary row failed: {e}"))?);
            }
        }

        if matched_ids.len() > SQLITE_IN_CHUNK {
            out.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.updated_at.cmp(&a.updated_at)));
        }
        Ok(out)
    }

    pub fn search_item_ids(&self, query: &str) -> Result<Vec<String>, String> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            let mut stmt = self
                .conn
                .prepare("SELECT id FROM items ORDER BY pinned DESC, updated_at DESC")
                .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("Query search_item_ids failed: {e}"))?;
            return rows
                .map(|r| r.map_err(|e| format!("Read search id row failed: {e}")))
                .collect();
        }

        // SQLite's built-in LOWER() is ASCII-only; when the query has no non-ASCII cased
        // characters (true for ASCII and CJK), we can pre-filter in SQLite and skip
        // transferring manifest_json whenever title, preview_text, or FTS body already matches.
        let sql_lower_exact = q.chars().all(|c| {
            c.is_ascii()
                || !c.is_alphabetic()
                || c.to_lowercase().to_string() == c.to_uppercase().to_string()
        });
        let has_fts = self.has_fts_table()?;
        let has_manifest_fts = self.has_manifest_fts_table()?;
        let char_count = q.chars().count();

        if sql_lower_exact && has_fts && !q.contains('\0') {
            return if char_count >= 3 {
                self.search_item_ids_trigram(&q, has_manifest_fts)
            } else {
                self.search_item_ids_short(&q)
            };
        }

        self.search_item_ids_fallback(&q, has_fts)
    }

    fn search_item_ids_trigram(&self, q: &str, has_manifest_fts: bool) -> Result<Vec<String>, String> {
        let fts_query = fts5_quoted_literal(q);
        let (ctes, manifest_cond) = if has_manifest_fts {
            (
                "fts_hits(item_id) AS MATERIALIZED (
                     SELECT item_id FROM item_text_fts WHERE body MATCH ?2
                 ),
                 manifest_hits(item_id) AS MATERIALIZED (
                     SELECT item_id FROM item_manifest_fts WHERE paths MATCH ?2
                 )",
                "i.id IN (SELECT item_id FROM manifest_hits)",
            )
        } else {
            (
                "fts_hits(item_id) AS MATERIALIZED (
                     SELECT item_id FROM item_text_fts WHERE body MATCH ?2
                 )",
                "INSTR(LOWER(i.manifest_json), ?1) > 0",
            )
        };
        let sql = build_sql_search_query(ctes, manifest_cond);
        let mut stmt = self.conn.prepare(&sql)
            .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
        collect_manifest_filtered_ids(&mut stmt, params![q, &fts_query], q)
    }

    fn search_item_ids_short(&self, q: &str) -> Result<Vec<String>, String> {
        let sql = build_sql_search_query(
            "fts_hits(item_id) AS MATERIALIZED (
                 SELECT item_id FROM item_text_fts WHERE INSTR(LOWER(body), ?1) > 0
             )",
            "INSTR(LOWER(i.manifest_json), ?1) > 0",
        );
        let mut stmt = self.conn.prepare(&sql)
            .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
        collect_manifest_filtered_ids(&mut stmt, params![q], q)
    }

    fn search_item_ids_fallback(&self, q: &str, has_fts: bool) -> Result<Vec<String>, String> {
        let mut stmt = self.conn
            .prepare(
                "SELECT id, kind, title, preview_text, blob_sha256, manifest_json
                 FROM items
                 ORDER BY pinned DESC, updated_at DESC",
            )
            .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?))
            })
            .map_err(|e| format!("Query search_item_ids failed: {e}"))?;

        let mut fts_body_stmt = if has_fts {
            Some(self.conn.prepare("SELECT body FROM item_text_fts WHERE item_id = ?1 LIMIT 1")
                .map_err(|e| format!("Prepare FTS body lookup failed: {e}"))?)
        } else {
            None
        };
        let mut blob_match_cache: HashMap<String, bool> = HashMap::new();
        let mut out = Vec::new();
        for r in rows {
            let (id, kind, title, preview_text, blob_sha256, manifest_json) =
                r.map_err(|e| format!("Read search row failed: {e}"))?;
            if title.to_lowercase().contains(q) || preview_text.to_lowercase().contains(q) {
                out.push(id);
                continue;
            }
            if kind == "text" {
                let fts_matched = match fts_body_stmt.as_mut() {
                    Some(fts_stmt) => fts_stmt
                        .query_row(params![&id], |row| row.get::<_, String>(0))
                        .optional()
                        .map_err(|e| format!("Query FTS body failed: {e}"))?
                        .map(|body| body.to_lowercase().contains(q)),
                    None => None,
                };
                let text_matched = match fts_matched {
                    Some(matched) => matched,
                    None => match blob_match_cache.get(&blob_sha256) {
                        Some(&cached) => cached,
                        None => {
                            let matched = self
                                .get_blob_by_sha256(&blob_sha256)
                                .ok()
                                .and_then(|bytes| {
                                    std::str::from_utf8(&bytes).ok().map(|s| {
                                        truncate_utf8_bytes(s, MAX_FTS_INDEX_BYTES)
                                            .to_lowercase()
                                            .contains(q)
                                    })
                                })
                                .unwrap_or(false);
                            blob_match_cache.insert(blob_sha256, matched);
                            matched
                        }
                    },
                };
                if text_matched {
                    out.push(id);
                    continue;
                }
            }
            if manifest_paths_contain(&manifest_json, q) {
                out.push(id);
            }
        }
        Ok(out)
    }
}
