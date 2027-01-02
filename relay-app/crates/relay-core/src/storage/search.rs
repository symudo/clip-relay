use super::models::{PaginatedItemSummaries, RelayItemSummary};
use super::tags::{
    parse_search_query_tokens, tags_json_contains_substr, tags_json_matches_all_filters,
};
use super::RelayDb;
use crate::protocol::ArchiveEntryMeta;
use rusqlite::{params, OptionalExtension, Params, Statement};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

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

pub(super) fn extract_manifest_paths_from_json(manifest_json: &str) -> String {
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
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|e| format!("Query search_item_ids failed: {e}"))?;

    let mut out = Vec::new();
    for r in rows {
        let (id, manifest_opt, tags_opt) = r.map_err(|e| format!("Read search row failed: {e}"))?;
        match (manifest_opt, tags_opt) {
            (None, _) => out.push(id),
            (Some(manifest_json), tags_json_opt) => {
                let tag_hit = tags_json_opt
                    .as_deref()
                    .map(|tj| tags_json_contains_substr(tj, q))
                    .unwrap_or(false);
                if tag_hit || manifest_paths_contain(&manifest_json, q) {
                    out.push(id);
                }
            }
        }
    }
    Ok(out)
}

fn build_sql_search_query(
    ctes: &str,
    manifest_cond: &str,
    has_tags: bool,
    kind_clause: Option<&str>,
) -> String {
    let tags_select_col = if has_tags {
        "COALESCE(i.tags_json, '[]')"
    } else {
        "'[]'"
    };
    let tags_where_clause = if has_tags {
        "OR INSTR(LOWER(COALESCE(i.tags_json, '[]')), ?1) > 0"
    } else {
        ""
    };
    let kind_prefix = kind_clause
        .map(|cond| format!("({cond}) AND "))
        .unwrap_or_default();
    format!(
        "WITH {ctes}
         SELECT i.id,
                CASE
                    WHEN INSTR(LOWER(i.title), ?1) > 0
                      OR INSTR(LOWER(i.preview_text), ?1) > 0
                      OR i.id IN (SELECT item_id FROM fts_hits)
                    THEN NULL
                    ELSE i.manifest_json
                END AS manifest_json,
                CASE
                    WHEN INSTR(LOWER(i.title), ?1) > 0
                      OR INSTR(LOWER(i.preview_text), ?1) > 0
                      OR i.id IN (SELECT item_id FROM fts_hits)
                    THEN NULL
                    ELSE {tags_select_col}
                END AS tags_json
         FROM items i
         WHERE {kind_prefix}(INSTR(LOWER(i.title), ?1) > 0
            OR INSTR(LOWER(i.preview_text), ?1) > 0
            OR i.id IN (SELECT item_id FROM fts_hits)
            OR {manifest_cond}
            {tags_where_clause})
         ORDER BY i.pinned DESC, i.updated_at DESC, i.rowid DESC"
    )
}

impl RelayDb {
    fn fetch_summaries_by_ordered_ids(
        &self,
        ordered_ids: &[String],
        kind_clause: Option<&str>,
    ) -> Result<Vec<RelayItemSummary>, String> {
        if ordered_ids.is_empty() {
            return Ok(Vec::new());
        }
        let cols = self.summary_select_columns();
        const SQLITE_IN_CHUNK: usize = 500;
        let mut by_id = HashMap::with_capacity(ordered_ids.len());
        for chunk in ordered_ids.chunks(SQLITE_IN_CHUNK) {
            let placeholders = (1..=chunk.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = match kind_clause {
                Some(cond) => format!(
                    "SELECT {cols} FROM items WHERE id IN ({placeholders}) AND {cond} ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                ),
                None => format!(
                    "SELECT {cols} FROM items WHERE id IN ({placeholders}) ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                ),
            };
            let mut stmt = self
                .conn
                .prepare(&sql)
                .map_err(|e| format!("Prepare fetch_summaries_by_ordered_ids(IN) failed: {e}"))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), Self::map_summary_row)
                .map_err(|e| format!("Query fetch_summaries_by_ordered_ids(IN) failed: {e}"))?;
            for r in rows {
                let summary = r.map_err(|e| format!("Read item summary row failed: {e}"))?;
                by_id.insert(summary.id.clone(), summary);
            }
        }
        let mut out = Vec::with_capacity(by_id.len());
        for id in ordered_ids {
            if let Some(summary) = by_id.remove(id) {
                out.push(summary);
            }
        }
        Ok(out)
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
                    "SELECT {cols} FROM items WHERE {cond} ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                ),
                None => format!(
                    "SELECT {cols} FROM items ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                ),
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

        let matched_ids = self.search_item_ids_with_kind(query, kind_filter)?;
        self.fetch_summaries_by_ordered_ids(&matched_ids, kind_clause)
    }

    pub fn search_item_summaries_paginated(
        &self,
        query: &str,
        kind_filter: Option<&str>,
        offset: usize,
        limit: Option<usize>,
    ) -> Result<PaginatedItemSummaries, String> {
        let cols = self.summary_select_columns();
        let kind_clause = kind_filter_sql(kind_filter);

        if query.trim().is_empty() {
            let count_sql = match kind_clause {
                Some(cond) => format!("SELECT COUNT(*) FROM items WHERE {cond}"),
                None => "SELECT COUNT(*) FROM items".to_string(),
            };
            let total_matched = self
                .conn
                .query_row(&count_sql, [], |row| row.get::<_, i64>(0))
                .map_err(|e| format!("Count search_item_summaries_paginated failed: {e}"))?
                .max(0) as usize;

            if total_matched == 0 || offset >= total_matched {
                return Ok(PaginatedItemSummaries {
                    items: Vec::new(),
                    total_matched,
                });
            }

            let offset_sql = i64::try_from(offset).unwrap_or(i64::MAX);
            let limit_sql = match limit {
                Some(lim) => i64::try_from(lim).unwrap_or(i64::MAX),
                None => -1,
            };
            let sql = match kind_clause {
                Some(cond) => format!(
                    "SELECT {cols} FROM items WHERE {cond} ORDER BY pinned DESC, updated_at DESC, rowid DESC LIMIT ?1 OFFSET ?2"
                ),
                None => format!(
                    "SELECT {cols} FROM items ORDER BY pinned DESC, updated_at DESC, rowid DESC LIMIT ?1 OFFSET ?2"
                ),
            };
            let mut stmt = self
                .conn
                .prepare(&sql)
                .map_err(|e| format!("Prepare search_item_summaries_paginated failed: {e}"))?;
            let rows = stmt
                .query_map(params![limit_sql, offset_sql], Self::map_summary_row)
                .map_err(|e| format!("Query search_item_summaries_paginated failed: {e}"))?;
            let mut out = match limit {
                Some(lim) => Vec::with_capacity(lim.min(total_matched.saturating_sub(offset))),
                None => Vec::with_capacity(total_matched.saturating_sub(offset)),
            };
            for r in rows {
                out.push(r.map_err(|e| format!("Read item summary row failed: {e}"))?);
            }
            return Ok(PaginatedItemSummaries {
                items: out,
                total_matched,
            });
        }

        let matched_ids = self.search_item_ids_with_kind(query, kind_filter)?;
        let total_matched = matched_ids.len();
        if total_matched == 0 || offset >= total_matched {
            return Ok(PaginatedItemSummaries {
                items: Vec::new(),
                total_matched,
            });
        }

        let end = match limit {
            Some(lim) => offset.saturating_add(lim).min(total_matched),
            None => total_matched,
        };
        let page_ids = &matched_ids[offset..end];
        let out = self.fetch_summaries_by_ordered_ids(page_ids, kind_clause)?;

        Ok(PaginatedItemSummaries {
            items: out,
            total_matched,
        })
    }

    pub fn search_item_ids(&self, query: &str) -> Result<Vec<String>, String> {
        self.search_item_ids_with_kind(query, None)
    }

    fn search_item_ids_with_kind(
        &self,
        query: &str,
        kind_filter: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let trimmed = query.trim();
        let kind_clause = kind_filter_sql(kind_filter);
        if trimmed.is_empty() {
            let sql = match kind_clause {
                Some(cond) => format!(
                    "SELECT id FROM items WHERE {cond} ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                ),
                None => {
                    "SELECT id FROM items ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                        .to_string()
                }
            };
            let mut stmt = self
                .conn
                .prepare(&sql)
                .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("Query search_item_ids failed: {e}"))?;
            return rows
                .map(|r| r.map_err(|e| format!("Read search id row failed: {e}")))
                .collect();
        }

        let (tag_filters, remaining_text) = parse_search_query_tokens(trimmed);
        if !tag_filters.is_empty() && !self.has_tags_json_col {
            return Ok(Vec::new());
        }

        let tag_matched_set: Option<HashSet<String>> = if !tag_filters.is_empty() {
            let tag_sql = match kind_clause {
                Some(cond) => format!(
                    "SELECT id, COALESCE(tags_json, '[]')
                     FROM items
                     WHERE {cond}
                     ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                ),
                None => "SELECT id, COALESCE(tags_json, '[]')
                     FROM items
                     ORDER BY pinned DESC, updated_at DESC, rowid DESC"
                    .to_string(),
            };
            let mut stmt = self
                .conn
                .prepare(&tag_sql)
                .map_err(|e| format!("Prepare tag filter query failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| format!("Query tag filter rows failed: {e}"))?;
            let mut ordered = Vec::new();
            let mut set = HashSet::new();
            for r in rows {
                let (id, tags_json) =
                    r.map_err(|e| format!("Read tag filter row failed: {e}"))?;
                if tags_json_matches_all_filters(&tags_json, &tag_filters) {
                    set.insert(id.clone());
                    ordered.push(id);
                }
            }
            if remaining_text.is_empty() {
                return Ok(ordered);
            }
            if set.is_empty() {
                return Ok(Vec::new());
            }
            Some(set)
        } else {
            None
        };

        let mut matched = self.search_item_ids_free_text(&remaining_text, kind_clause)?;
        if let Some(allowed) = tag_matched_set {
            matched.retain(|id| allowed.contains(id));
        }
        Ok(matched)
    }

    fn search_item_ids_free_text(
        &self,
        q: &str,
        kind_clause: Option<&str>,
    ) -> Result<Vec<String>, String> {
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
        let has_tags = self.has_tags_json_col;
        let char_count = q.chars().count();

        if sql_lower_exact && has_fts && !q.contains('\0') {
            return if char_count >= 3 {
                self.search_item_ids_trigram(q, has_manifest_fts, has_tags, kind_clause)
            } else {
                self.search_item_ids_short(q, has_tags, kind_clause)
            };
        }

        self.search_item_ids_fallback(q, has_fts, has_tags, kind_clause)
    }

    fn search_item_ids_trigram(
        &self,
        q: &str,
        has_manifest_fts: bool,
        has_tags: bool,
        kind_clause: Option<&str>,
    ) -> Result<Vec<String>, String> {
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
        let sql = build_sql_search_query(ctes, manifest_cond, has_tags, kind_clause);
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
        collect_manifest_filtered_ids(&mut stmt, params![q, &fts_query], q)
    }

    fn search_item_ids_short(
        &self,
        q: &str,
        has_tags: bool,
        kind_clause: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let sql = build_sql_search_query(
            "fts_hits(item_id) AS MATERIALIZED (
                 SELECT item_id FROM item_text_fts WHERE INSTR(LOWER(body), ?1) > 0
             )",
            "INSTR(LOWER(i.manifest_json), ?1) > 0",
            has_tags,
            kind_clause,
        );
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
        collect_manifest_filtered_ids(&mut stmt, params![q], q)
    }

    fn search_item_ids_fallback(
        &self,
        q: &str,
        has_fts: bool,
        has_tags: bool,
        kind_clause: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let tags_col = if has_tags {
            "COALESCE(tags_json, '[]')"
        } else {
            "'[]' AS tags_json"
        };
        let fallback_sql = match kind_clause {
            Some(cond) => format!(
                "SELECT id, kind, title, preview_text, blob_sha256, manifest_json, {tags_col}
                 FROM items
                 WHERE {cond}
                 ORDER BY pinned DESC, updated_at DESC, rowid DESC"
            ),
            None => format!(
                "SELECT id, kind, title, preview_text, blob_sha256, manifest_json, {tags_col}
                 FROM items
                 ORDER BY pinned DESC, updated_at DESC, rowid DESC"
            ),
        };
        let mut stmt = self
            .conn
            .prepare(&fallback_sql)
            .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(|e| format!("Query search_item_ids failed: {e}"))?;

        let mut fts_body_stmt = if has_fts {
            Some(
                self.conn
                    .prepare("SELECT body FROM item_text_fts WHERE item_id = ?1 LIMIT 1")
                    .map_err(|e| format!("Prepare FTS body lookup failed: {e}"))?,
            )
        } else {
            None
        };
        let mut blob_match_cache: HashMap<String, bool> = HashMap::new();
        let mut out = Vec::new();
        for r in rows {
            let (id, kind, title, preview_text, blob_sha256, manifest_json, tags_json) =
                r.map_err(|e| format!("Read search row failed: {e}"))?;
            if title.to_lowercase().contains(q)
                || preview_text.to_lowercase().contains(q)
                || tags_json_contains_substr(&tags_json, q)
            {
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
