use crate::protocol::{estimate_tokens, sha256_hex, ArchiveEntryMeta};
use crate::secret_scanner::{redact_secrets_in_text, scan_text_for_secrets};
use chrono::Utc;
use directories::BaseDirs;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_ITEMS: usize = 200;
pub const DEFAULT_MAX_TOTAL_MB: usize = 500;
pub const DEFAULT_MAX_ARCHIVE_MB: usize = 50;
pub const DEFAULT_CHUNK_SIZE_MB: usize = 6;
const MAX_FTS_INDEX_BYTES: usize = 1024 * 1024;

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

/// Normalize tags by trimming whitespace, lowercasing, deduplicating (preserving order),
/// and dropping empty values.
pub fn normalize_tags<I, S>(tags: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in tags {
        let norm = raw.as_ref().trim().to_lowercase();
        if norm.is_empty() {
            continue;
        }
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Split a search query into required `#tag` filter tokens (lowercased, without `#`)
/// and the remaining free-text query string (lowercased).
pub fn parse_search_query_tokens(query: &str) -> (Vec<String>, String) {
    let mut tag_filters = Vec::new();
    let mut seen_tags = HashSet::new();
    let mut text_parts = Vec::new();
    for token in query.split_whitespace() {
        if let Some(rest) = token.strip_prefix('#') {
            let tag = rest.trim().to_lowercase();
            if !tag.is_empty() {
                if seen_tags.insert(tag.clone()) {
                    tag_filters.push(tag);
                }
                continue;
            }
        }
        text_parts.push(token.to_lowercase());
    }
    (tag_filters, text_parts.join(" "))
}

/// Client-side fallback matcher used before debounced SQLite search results arrive.
pub fn item_matches_query_fallback(
    title: &str,
    preview_text: &str,
    tags: &[String],
    query: &str,
) -> bool {
    let (tag_filters, remaining) = parse_search_query_tokens(query);
    if !tag_filters.is_empty()
        && !tag_filters
            .iter()
            .all(|tf| tags.iter().any(|t| t == tf))
    {
        return false;
    }
    if remaining.is_empty() {
        return true;
    }
    title.to_lowercase().contains(&remaining)
        || preview_text.to_lowercase().contains(&remaining)
        || tags.iter().any(|t| t.contains(&remaining))
}

fn parse_tags_json(tags_json: &str) -> Vec<String> {
    let trimmed = tags_json.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    serde_json::from_str::<Vec<String>>(trimmed)
        .map(normalize_tags)
        .unwrap_or_default()
}

fn tags_json_contains_substr(tags_json: &str, query_lower: &str) -> bool {
    parse_tags_json(tags_json)
        .iter()
        .any(|t| t.contains(query_lower))
}

fn tags_json_matches_all_filters(tags_json: &str, tag_filters: &[String]) -> bool {
    if tag_filters.is_empty() {
        return true;
    }
    let tags = parse_tags_json(tags_json);
    tag_filters.iter().all(|tf| tags.iter().any(|t| t == tf))
}

#[derive(Deserialize)]
struct ManifestPathOnly {
    path: String,
}

fn manifest_paths_contain(manifest_json: &str, query_lower: &str) -> bool {
    serde_json::from_str::<Vec<ManifestPathOnly>>(manifest_json)
        .map(|entries| {
            entries
                .iter()
                .any(|e| e.path.to_lowercase().contains(query_lower))
        })
        .unwrap_or(false)
}

fn extract_manifest_paths_from_entries(entries: &[ArchiveEntryMeta]) -> String {
    entries
        .iter()
        .map(|e| e.path.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_manifest_paths_from_json(manifest_json: &str) -> String {
    serde_json::from_str::<Vec<ManifestPathOnly>>(manifest_json)
        .map(|entries| {
            entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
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

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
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

fn decompress_blob(compression: &str, raw_size: i64, data: Vec<u8>) -> Result<Vec<u8>, String> {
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

fn default_sidebar_width() -> f32 {
    318.0
}

fn default_tree_pane_height() -> f32 {
    248.0
}

fn default_font_scale_preset() -> String {
    "standard".to_string()
}

fn default_respect_privacy_formats() -> bool {
    true
}

pub fn default_excluded_apps() -> Vec<String> {
    vec![
        "1password.exe".to_string(),
        "bitwarden.exe".to_string(),
        "keepass.exe".to_string(),
        "keepassxc.exe".to_string(),
        "lastpass.exe".to_string(),
        "dashlane.exe".to_string(),
        "enpass.exe".to_string(),
    ]
}

fn default_minimize_to_tray() -> bool {
    true
}

fn default_global_hotkey() -> Option<String> {
    Some(crate::hotkey::DEFAULT_RELAY_HOTKEY.to_string())
}

fn default_direct_paste_on_enter() -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelaySettings {
    pub dark_mode: bool,
    #[serde(default)]
    pub theme_mode: Option<String>,
    pub auto_capture: bool,
    pub always_on_top: bool,
    #[serde(default = "default_minimize_to_tray")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_global_hotkey")]
    pub global_hotkey: Option<String>,
    #[serde(default = "default_direct_paste_on_enter")]
    pub direct_paste_on_enter: bool,
    pub max_items: usize,
    pub max_total_mb: usize,
    pub max_archive_mb: usize,
    pub chunk_size_mb: usize,
    pub exclude_sensitive_by_default: bool,
    #[serde(default = "default_respect_privacy_formats")]
    pub respect_privacy_formats: bool,
    #[serde(default = "default_excluded_apps")]
    pub excluded_apps: Vec<String>,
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
            minimize_to_tray: default_minimize_to_tray(),
            global_hotkey: default_global_hotkey(),
            direct_paste_on_enter: default_direct_paste_on_enter(),
            max_items: DEFAULT_MAX_ITEMS,
            max_total_mb: DEFAULT_MAX_TOTAL_MB,
            max_archive_mb: DEFAULT_MAX_ARCHIVE_MB,
            chunk_size_mb: DEFAULT_CHUNK_SIZE_MB,
            exclude_sensitive_by_default: true,
            respect_privacy_formats: default_respect_privacy_formats(),
            excluded_apps: default_excluded_apps(),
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
    has_estimated_tokens_col: bool,
    has_unchecked_json_col: bool,
    has_tags_json_col: bool,
    has_blob_stored_size_col: bool,
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Inspect table_info({table}) failed: {e}"))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| format!("Query table_info({table}) failed: {e}"))?;
    for r in rows {
        if r.map_err(|e| format!("Read table_info({table}) row failed: {e}"))? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

impl RelayDb {
    pub fn open_path(path: impl AsRef<Path>) -> Result<Self, String> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating DB directory {}: {e}", parent.display()))?;
        }
        let mut conn = Connection::open(&path_buf)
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
                stored_size INTEGER NOT NULL DEFAULT 0,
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
                estimated_tokens INTEGER NOT NULL DEFAULT 0,
                tags_json TEXT NOT NULL DEFAULT '[]'
            );

            CREATE INDEX IF NOT EXISTS idx_items_order ON items(pinned DESC, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_items_blob ON items(blob_sha256);

            CREATE TABLE IF NOT EXISTS app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS item_text_fts USING fts5(
                item_id UNINDEXED,
                body,
                tokenize='trigram'
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS item_manifest_fts USING fts5(
                item_id UNINDEXED,
                paths,
                tokenize='trigram'
            );
            ",
        )
        .map_err(|e| format!("Failed initializing SQLite schema: {e}"))?;

        if !table_has_column(&conn, "items", "estimated_tokens")? {
            conn.execute(
                "ALTER TABLE items ADD COLUMN estimated_tokens INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|e| format!("Failed migrating items.estimated_tokens column: {e}"))?;
        }

        if !table_has_column(&conn, "items", "unchecked_json")? {
            conn.execute(
                "ALTER TABLE items ADD COLUMN unchecked_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .map_err(|e| format!("Failed migrating items.unchecked_json column: {e}"))?;
        }

        if !table_has_column(&conn, "items", "tags_json")? {
            conn.execute(
                "ALTER TABLE items ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .map_err(|e| format!("Failed migrating items.tags_json column: {e}"))?;
        }

        if !table_has_column(&conn, "blobs", "stored_size")? {
            let tx = conn.transaction().map_err(|e| {
                format!("Failed starting blobs.stored_size migration transaction: {e}")
            })?;
            tx.execute(
                "ALTER TABLE blobs ADD COLUMN stored_size INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|e| format!("Failed migrating blobs.stored_size column: {e}"))?;
            tx.execute("UPDATE blobs SET stored_size = LENGTH(data)", [])
                .map_err(|e| format!("Failed backfilling blobs.stored_size: {e}"))?;
            tx.commit().map_err(|e| {
                format!("Failed committing blobs.stored_size migration transaction: {e}")
            })?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_blobs_stored_size ON blobs(stored_size)",
            [],
        )
        .map_err(|e| format!("Failed creating idx_blobs_stored_size index: {e}"))?;
        // Idempotent fallback repair in case an interrupted migration left stored_size = 0
        // for non-empty blobs. Uses idx_blobs_stored_size so healthy DBs inspect zero rows.
        conn.execute(
            "UPDATE blobs SET stored_size = LENGTH(data) WHERE stored_size = 0 AND LENGTH(data) > 0",
            [],
        )
        .map_err(|e| format!("Failed repairing blobs.stored_size: {e}"))?;

        let mut db = Self {
            conn,
            path: path_buf,
            has_estimated_tokens_col: true,
            has_unchecked_json_col: true,
            has_tags_json_col: true,
            has_blob_stored_size_col: true,
        };
        db.backfill_fts_text_items()?;
        db.backfill_fts_manifest_items()?;
        Ok(db)
    }

    fn has_fts_table(&self) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'item_text_fts'",
                [],
                |_| Ok(true),
            )
            .optional()
            .map_err(|e| format!("Check FTS table failed: {e}"))
            .map(|opt| opt.unwrap_or(false))
    }

    fn has_manifest_fts_table(&self) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'item_manifest_fts'",
                [],
                |_| Ok(true),
            )
            .optional()
            .map_err(|e| format!("Check manifest FTS table failed: {e}"))
            .map(|opt| opt.unwrap_or(false))
    }

    fn backfill_fts_manifest_items(&mut self) -> Result<(), String> {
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
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(|e| format!("Query manifest FTS backfill rows failed: {e}"))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(
                        r.map_err(|e| format!("Read manifest FTS backfill row failed: {e}"))?,
                    );
                }
                out
            };

            if batch.is_empty() {
                break;
            }

            if let Some((rowid, _, _)) = batch.last() {
                last_rowid = *rowid;
            }

            let tx = self
                .conn
                .transaction()
                .map_err(|e| format!("Begin manifest FTS backfill transaction failed: {e}"))?;

            {
                let mut insert_stmt = tx
                    .prepare("INSERT INTO item_manifest_fts(item_id, paths) VALUES (?1, ?2)")
                    .map_err(|e| format!("Prepare manifest FTS backfill insert failed: {e}"))?;

                for (_, item_id, manifest_json) in &batch {
                    let paths = extract_manifest_paths_from_json(manifest_json);
                    if !paths.is_empty() {
                        insert_stmt
                            .execute(params![item_id, paths])
                            .map_err(|e| format!("Insert manifest FTS backfill row failed: {e}"))?;
                    }
                }
            }

            tx.commit()
                .map_err(|e| format!("Commit manifest FTS backfill failed: {e}"))?;

            if (batch.len() as i64) < BATCH_SIZE {
                break;
            }
        }

        Ok(())
    }

    fn backfill_fts_text_items(&mut self) -> Result<(), String> {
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
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| format!("Read FTS backfill row failed: {e}"))?);
            }
            out
        };

        if missing.is_empty() {
            return Ok(());
        }

        let tx = self
            .conn
            .transaction()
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
                    .query_row(params![sha256], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .optional()
                    .map_err(|e| format!("Load blob {sha256} for FTS backfill failed: {e}"))?;

                let Some((compression, raw_size, data)) = blob_opt else {
                    continue;
                };
                let Ok(bytes) = decompress_blob(&compression, raw_size, data) else {
                    continue;
                };
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    let indexed = truncate_utf8_bytes(text, MAX_FTS_INDEX_BYTES);
                    insert_stmt
                        .execute(params![item_id, indexed])
                        .map_err(|e| format!("Insert FTS backfill row failed: {e}"))?;
                }
            }
        }

        tx.commit()
            .map_err(|e| format!("Commit FTS backfill failed: {e}"))?;
        Ok(())
    }

    /// Open an existing ClipRelay SQLite database strictly read-only without creating files,
    /// modifying pragmas/WAL state, or holding any write locks.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, String> {
        let path_buf = path.as_ref().to_path_buf();
        if !path_buf.exists() {
            return Err(format!("数据库文件不存在: {}", path_buf.display()));
        }
        let conn = Connection::open_with_flags(
            &path_buf,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("只读打开 SQLite 失败 {}: {e}", path_buf.display()))?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(1500));
        conn.execute_batch(
            "
            PRAGMA query_only = ON;
            PRAGMA busy_timeout = 1500;
            ",
        )
        .map_err(|e| format!("设置只读模式失败: {e}"))?;

        let table_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('items', 'blobs')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("校验数据库结构失败: {e}"))?;
        if table_count < 2 {
            return Err(format!(
                "该文件不是有效的 ClipRelay 数据库（缺少 items/blobs 表）: {}",
                path_buf.display()
            ));
        }

        let has_estimated_tokens_col = table_has_column(&conn, "items", "estimated_tokens")?;
        let has_unchecked_json_col = table_has_column(&conn, "items", "unchecked_json")?;
        let has_tags_json_col = table_has_column(&conn, "items", "tags_json")?;
        let has_blob_stored_size_col = table_has_column(&conn, "blobs", "stored_size")?;

        Ok(Self {
            conn,
            path: path_buf,
            has_estimated_tokens_col,
            has_unchecked_json_col,
            has_tags_json_col,
            has_blob_stored_size_col,
        })
    }

    /// Short-lived read-only accessor with bounded exponential backoff retries on SQLITE_BUSY/LOCKED.
    /// The SQLite connection is dropped immediately upon returning so the primary app can checkpoint
    /// and remove WAL/SHM sidecar files cleanly on exit.
    pub fn with_read_only_retry<T, F>(path: impl AsRef<Path>, mut f: F) -> Result<T, String>
    where
        F: FnMut(&RelayDb) -> Result<T, String>,
    {
        const BACKOFF_MS: [u64; 3] = [50, 150, 400];
        let path_ref = path.as_ref();
        let mut last_err = String::new();
        for delay_ms in BACKOFF_MS.into_iter().map(Some).chain([None]) {
            let res = Self::open_read_only(path_ref).and_then(|db| f(&db));
            match res {
                Ok(val) => return Ok(val),
                Err(err) => {
                    let lower = err.to_ascii_lowercase();
                    let retryable = lower.contains("locked")
                        || lower.contains("busy")
                        || lower.contains("database is locked")
                        || lower.contains("database table is locked");
                    if let Some(ms) = delay_ms.filter(|_| retryable) {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                        last_err = err;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(last_err)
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
                "INSERT INTO blobs(sha256, compression, raw_size, stored_size, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    &sha256,
                    compression,
                    raw_size as i64,
                    stored_bytes.len() as i64,
                    stored_bytes.as_ref()
                ],
            )
            .map_err(|e| format!("Insert blob failed: {e}"))?;
        }

        // If the most recent item has identical kind + blob_sha256 + title, bump updated_at instead of cluttering duplicates
        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM items WHERE blob_sha256 = ?1 AND kind = ?2 AND title = ?3 ORDER BY updated_at DESC LIMIT 1",
                params![&sha256, input.kind.as_str(), &input.title],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("Check existing item failed: {e}"))?;

        let item_id = if let Some(eid) = existing_id {
            tx.execute(
                "UPDATE items
                 SET updated_at = ?1,
                     estimated_tokens = CASE WHEN estimated_tokens = 0 THEN ?2 ELSE estimated_tokens END
                 WHERE id = ?3",
                params![now, input.estimated_tokens as i64, &eid],
            )
            .map_err(|e| format!("Bump existing item failed: {e}"))?;
            if input.kind == ItemKind::Text {
                let fts_exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM item_text_fts WHERE item_id = ?1 LIMIT 1",
                        params![&eid],
                        |_| Ok(true),
                    )
                    .optional()
                    .map_err(|e| format!("Check existing FTS row failed: {e}"))?
                    .unwrap_or(false);
                if !fts_exists {
                    if let Ok(text) = std::str::from_utf8(&input.raw_bytes) {
                        let indexed = truncate_utf8_bytes(text, MAX_FTS_INDEX_BYTES);
                        tx.execute(
                            "INSERT INTO item_text_fts(item_id, body) VALUES (?1, ?2)",
                            params![&eid, indexed],
                        )
                        .map_err(|e| format!("Insert FTS text failed: {e}"))?;
                    }
                }
            }
            if !input.manifest.is_empty() {
                let manifest_fts_exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM item_manifest_fts WHERE item_id = ?1 LIMIT 1",
                        params![&eid],
                        |_| Ok(true),
                    )
                    .optional()
                    .map_err(|e| format!("Check existing manifest FTS row failed: {e}"))?
                    .unwrap_or(false);
                if !manifest_fts_exists {
                    let paths = extract_manifest_paths_from_entries(&input.manifest);
                    if !paths.is_empty() {
                        tx.execute(
                            "INSERT INTO item_manifest_fts(item_id, paths) VALUES (?1, ?2)",
                            params![&eid, paths],
                        )
                        .map_err(|e| format!("Insert manifest FTS failed: {e}"))?;
                    }
                }
            }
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
                    &sha256,
                    &manifest_json,
                    &unchecked_json,
                    input.estimated_tokens as i64,
                ],
            )
            .map_err(|e| format!("Insert item failed: {e}"))?;
            if input.kind == ItemKind::Text {
                if let Ok(text) = std::str::from_utf8(&input.raw_bytes) {
                    let indexed = truncate_utf8_bytes(text, MAX_FTS_INDEX_BYTES);
                    tx.execute(
                        "INSERT INTO item_text_fts(item_id, body) VALUES (?1, ?2)",
                        params![&id, indexed],
                    )
                    .map_err(|e| format!("Insert FTS text failed: {e}"))?;
                }
            }
            if !input.manifest.is_empty() {
                let paths = extract_manifest_paths_from_entries(&input.manifest);
                if !paths.is_empty() {
                    tx.execute(
                        "INSERT INTO item_manifest_fts(item_id, paths) VALUES (?1, ?2)",
                        params![&id, paths],
                    )
                    .map_err(|e| format!("Insert manifest FTS failed: {e}"))?;
                }
            }
            id
        };

        tx.commit().map_err(|e| format!("Commit insert failed: {e}"))?;

        self.get_item_meta(&item_id)?
            .ok_or_else(|| "Inserted item disappeared".to_string())
    }

    fn meta_select_columns(&self) -> String {
        let unchecked_col = if self.has_unchecked_json_col {
            "COALESCE(unchecked_json, '[]')"
        } else {
            "'[]' AS unchecked_json"
        };
        let tokens_col = if self.has_estimated_tokens_col {
            "estimated_tokens"
        } else {
            "0 AS estimated_tokens"
        };
        let tags_col = if self.has_tags_json_col {
            "COALESCE(tags_json, '[]')"
        } else {
            "'[]' AS tags_json"
        };
        format!(
            "id, kind, title, mime, raw_size, file_count, media_count,
             pinned, created_at, updated_at, preview_text, thumb_png,
             blob_sha256, manifest_json, {unchecked_col}, {tokens_col}, {tags_col}"
        )
    }

    pub fn get_item_meta(&self, id: &str) -> Result<Option<RelayItemMeta>, String> {
        let cols = self.meta_select_columns();
        let sql = format!("SELECT {cols} FROM items WHERE id = ?1");
        let row = self
            .conn
            .query_row(&sql, params![id], Self::map_meta_row)
            .optional()
            .map_err(|e| format!("Query item meta failed: {e}"))?;
        Ok(row)
    }

    /// Lightweight metadata lookup fetching only `kind` and `blob_sha256` without
    /// reading `thumb_png` or deserializing `manifest_json` / `unchecked_json`.
    pub fn get_item_blob_ref(&self, id: &str) -> Result<Option<ItemBlobRef>, String> {
        self.conn
            .query_row(
                "SELECT kind, blob_sha256 FROM items WHERE id = ?1",
                params![id],
                |row| {
                    let kind_str: String = row.get(0)?;
                    let blob_sha256: String = row.get(1)?;
                    Ok(ItemBlobRef {
                        kind: ItemKind::from_db_str(&kind_str),
                        blob_sha256,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("Query item blob ref failed: {e}"))
    }

    fn summary_select_columns(&self) -> String {
        let tokens_col = if self.has_estimated_tokens_col {
            "estimated_tokens"
        } else {
            "0 AS estimated_tokens"
        };
        let unchecked_col = if self.has_unchecked_json_col {
            "CASE WHEN kind = 'text' THEN COALESCE(unchecked_json, '') ELSE '' END AS plain_text_unchecked_json"
        } else {
            "'' AS plain_text_unchecked_json"
        };
        let tags_col = if self.has_tags_json_col {
            "COALESCE(tags_json, '[]')"
        } else {
            "'[]' AS tags_json"
        };
        format!(
            "id, kind, title, mime, raw_size, file_count, media_count,
             pinned, created_at, updated_at, preview_text, blob_sha256,
             {tokens_col}, {unchecked_col}, {tags_col}"
        )
    }

    pub fn list_item_summaries(&self) -> Result<Vec<RelayItemSummary>, String> {
        self.search_item_summaries("", None)
    }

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
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| format!("Read item summary row failed: {e}"))?);
            }
            return Ok(out);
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
            let mut out = match limit {
                Some(lim) => Vec::with_capacity(lim.min(total_matched.saturating_sub(offset))),
                None => Vec::with_capacity(total_matched.saturating_sub(offset)),
            };

            if let Some(lim) = limit {
                let limit_sql = i64::try_from(lim).unwrap_or(i64::MAX);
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
                for r in rows {
                    out.push(r.map_err(|e| format!("Read item summary row failed: {e}"))?);
                }
            } else {
                let sql = match kind_clause {
                    Some(cond) => format!(
                        "SELECT {cols} FROM items WHERE {cond} ORDER BY pinned DESC, updated_at DESC, rowid DESC LIMIT -1 OFFSET ?1"
                    ),
                    None => format!(
                        "SELECT {cols} FROM items ORDER BY pinned DESC, updated_at DESC, rowid DESC LIMIT -1 OFFSET ?1"
                    ),
                };
                let mut stmt = self
                    .conn
                    .prepare(&sql)
                    .map_err(|e| format!("Prepare search_item_summaries_paginated failed: {e}"))?;
                let rows = stmt
                    .query_map(params![offset_sql], Self::map_summary_row)
                    .map_err(|e| format!("Query search_item_summaries_paginated failed: {e}"))?;
                for r in rows {
                    out.push(r.map_err(|e| format!("Read item summary row failed: {e}"))?);
                }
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
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| format!("Read search id row failed: {e}"))?);
            }
            return Ok(out);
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

        let q = remaining_text;
        let mut matched = self.search_item_ids_free_text(&q, kind_clause)?;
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
        let kind_prefix = kind_clause
            .map(|cond| format!("({cond}) AND "))
            .unwrap_or_default();

        if sql_lower_exact && has_fts && !q.contains('\0') {
            let mut out = Vec::new();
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
            if char_count >= 3 {
                let fts_query = fts5_quoted_literal(q);
                let sql = if has_manifest_fts {
                    format!(
                        "WITH fts_hits(item_id) AS MATERIALIZED (
                             SELECT item_id FROM item_text_fts WHERE body MATCH ?2
                         ),
                         manifest_hits(item_id) AS MATERIALIZED (
                             SELECT item_id FROM item_manifest_fts WHERE paths MATCH ?2
                         )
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
                            OR i.id IN (SELECT item_id FROM manifest_hits)
                            {tags_where_clause})
                         ORDER BY i.pinned DESC, i.updated_at DESC, i.rowid DESC"
                    )
                } else {
                    format!(
                        "WITH fts_hits(item_id) AS MATERIALIZED (
                             SELECT item_id FROM item_text_fts WHERE body MATCH ?2
                         )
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
                            OR INSTR(LOWER(i.manifest_json), ?1) > 0
                            {tags_where_clause})
                         ORDER BY i.pinned DESC, i.updated_at DESC, i.rowid DESC"
                    )
                };
                let mut stmt = self
                    .conn
                    .prepare(&sql)
                    .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;

                let rows = stmt
                    .query_map(params![q, &fts_query], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    })
                    .map_err(|e| format!("Query search_item_ids failed: {e}"))?;

                for r in rows {
                    let (id, manifest_opt, tags_opt) =
                        r.map_err(|e| format!("Read search row failed: {e}"))?;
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
            } else {
                let sql = format!(
                    "WITH fts_hits(item_id) AS MATERIALIZED (
                         SELECT item_id FROM item_text_fts WHERE INSTR(LOWER(body), ?1) > 0
                     )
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
                        OR INSTR(LOWER(i.manifest_json), ?1) > 0
                        {tags_where_clause})
                     ORDER BY i.pinned DESC, i.updated_at DESC, i.rowid DESC"
                );
                let mut stmt = self
                    .conn
                    .prepare(&sql)
                    .map_err(|e| format!("Prepare search_item_ids failed: {e}"))?;

                let rows = stmt
                    .query_map(params![q], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    })
                    .map_err(|e| format!("Query search_item_ids failed: {e}"))?;

                for r in rows {
                    let (id, manifest_opt, tags_opt) =
                        r.map_err(|e| format!("Read search row failed: {e}"))?;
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
            }
            return Ok(out);
        }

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
                let fts_matched = if let Some(ref mut fts_stmt) = fts_body_stmt {
                    fts_stmt
                        .query_row(params![&id], |row| row.get::<_, String>(0))
                        .optional()
                        .map_err(|e| format!("Query FTS body failed: {e}"))?
                        .map(|body| body.to_lowercase().contains(q))
                } else {
                    None
                };

                let text_matched = match fts_matched {
                    Some(matched) => matched,
                    None => {
                        if let Some(&cached) = blob_match_cache.get(&blob_sha256) {
                            cached
                        } else {
                            let matched = match self.get_blob_by_sha256(&blob_sha256) {
                                Ok(bytes) => std::str::from_utf8(&bytes)
                                    .map(|s| {
                                        truncate_utf8_bytes(s, MAX_FTS_INDEX_BYTES)
                                            .to_lowercase()
                                            .contains(q)
                                    })
                                    .unwrap_or(false),
                                Err(_) => false,
                            };
                            blob_match_cache.insert(blob_sha256, matched);
                            matched
                        }
                    }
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

    fn map_summary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RelayItemSummary> {
        let kind_str: String = row.get(1)?;
        let kind = ItemKind::from_db_str(&kind_str);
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
            tags: parse_tags_json(&row.get::<_, String>(14)?),
        })
    }

    pub fn list_items(&self) -> Result<Vec<RelayItemMeta>, String> {
        let cols = self.meta_select_columns();
        let sql = format!(
            "SELECT {cols} FROM items ORDER BY pinned DESC, updated_at DESC, rowid DESC"
        );
        let mut stmt = self
            .conn
            .prepare(&sql)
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
        let tags_json: String = row.get(16)?;
        Ok(RelayItemMeta {
            id: row.get(0)?,
            kind: ItemKind::from_db_str(&kind_str),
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
            tags: parse_tags_json(&tags_json),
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
            .query_row(
                "SELECT blob_sha256 FROM items WHERE id = ?1",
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
                    path: trimmed.to_string(),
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
                    vec![trimmed.to_string()]
                } else {
                    Vec::new()
                };
                (vec![entry], unchecked)
            } else {
                (Vec::new(), Vec::new())
            };

            let manifest_json =
                serde_json::to_string(&manifest).unwrap_or_else(|_| "[]".to_string());
            let unchecked_json =
                serde_json::to_string(&unchecked_paths).unwrap_or_else(|_| "[]".to_string());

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
                    trimmed,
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

            Self::gc_orphan_blobs(&tx)?;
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

    pub fn set_item_tags(
        &mut self,
        item_id: &str,
        tags: &[String],
    ) -> Result<RelayItemMeta, String> {
        let normalized = normalize_tags(tags);
        let tags_json = serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string());
        let now = Utc::now().timestamp_millis();
        let updated = self
            .conn
            .execute(
                "UPDATE items SET tags_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![tags_json, now, item_id],
            )
            .map_err(|e| format!("Update item tags failed: {e}"))?;
        if updated == 0 {
            return Err(format!("Item not found: {item_id}"));
        }
        self.get_item_meta(item_id)?
            .ok_or_else(|| format!("Tagged item disappeared: {item_id}"))
    }

    pub fn update_text_item_content(
        &mut self,
        item_id: &str,
        new_text: &str,
        exclude_sensitive_by_default: bool,
    ) -> Result<RelayItemMeta, String> {
        let raw_bytes = new_text.as_bytes();
        let sha256 = sha256_hex(raw_bytes);
        let raw_size = raw_bytes.len();
        let now = Utc::now().timestamp_millis();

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
                path: current_title.clone(),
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
                vec![current_title]
            } else {
                Vec::new()
            };
            (vec![entry], unchecked)
        } else {
            (Vec::new(), Vec::new())
        };

        let manifest_json =
            serde_json::to_string(&manifest).unwrap_or_else(|_| "[]".to_string());
        let unchecked_json =
            serde_json::to_string(&unchecked_paths).unwrap_or_else(|_| "[]".to_string());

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

        Self::gc_orphan_blobs(&tx)?;
        tx.commit()
            .map_err(|e| format!("Commit update_text_item_content failed: {e}"))?;

        self.get_item_meta(item_id)?
            .ok_or_else(|| format!("Updated text item disappeared: {item_id}"))
    }

    pub fn delete_item(&mut self, item_id: &str) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("Begin delete tx failed: {e}"))?;
        let pinned_opt: Option<i64> = tx
            .query_row(
                "SELECT pinned FROM items WHERE id = ?1",
                params![item_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("Query item pinned status failed: {e}"))?;
        match pinned_opt {
            None => return Ok(()),
            Some(pinned) if pinned != 0 => {
                return Err("已置顶条目受保护，请先取消置顶后再删除".to_string());
            }
            Some(_) => {}
        }
        tx.execute(
            "DELETE FROM items WHERE id = ?1 AND pinned = 0",
            params![item_id],
        )
        .map_err(|e| format!("Delete item failed: {e}"))?;
        tx.execute(
            "DELETE FROM item_text_fts WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(|e| format!("Delete FTS item failed: {e}"))?;
        tx.execute(
            "DELETE FROM item_manifest_fts WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(|e| format!("Delete manifest FTS item failed: {e}"))?;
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
        tx.execute(
            "DELETE FROM item_text_fts WHERE item_id NOT IN (SELECT id FROM items)",
            [],
        )
        .map_err(|e| format!("Clear FTS unpinned failed: {e}"))?;
        tx.execute(
            "DELETE FROM item_manifest_fts WHERE item_id NOT IN (SELECT id FROM items)",
            [],
        )
        .map_err(|e| format!("Clear manifest FTS unpinned failed: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_v1_json_upgrades_with_privacy_defaults() {
        let legacy_json = r#"{
            "dark_mode": false,
            "auto_capture": true,
            "always_on_top": false,
            "max_items": 150,
            "max_total_mb": 500,
            "max_archive_mb": 80,
            "chunk_size_mb": 6,
            "exclude_sensitive_by_default": true,
            "window_width": 1000.0,
            "window_height": 700.0,
            "filter_kind": "all",
            "selected_item_id": null
        }"#;

        let loaded: RelaySettings =
            serde_json::from_str(legacy_json).expect("legacy settings_v1 must deserialize");
        assert!(!loaded.dark_mode);
        assert!(loaded.auto_capture);
        assert_eq!(loaded.max_items, 150);
        assert!(loaded.respect_privacy_formats);
        assert_eq!(loaded.excluded_apps, default_excluded_apps());
        assert_eq!(
            loaded.global_hotkey.as_deref(),
            Some(crate::hotkey::DEFAULT_RELAY_HOTKEY)
        );

        // Verify loading from SQLite app_state with legacy settings_v1 row
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = RelayDb::open_path(tmp.path().join("legacy_settings.db")).expect("open db");
        db.conn
            .execute(
                "INSERT INTO app_state(key, value) VALUES ('settings_v1', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![legacy_json],
            )
            .expect("seed legacy settings_v1");
        let from_db = db.load_settings();
        assert!(from_db.auto_capture);
        assert!(from_db.respect_privacy_formats);
        assert_eq!(from_db.excluded_apps, default_excluded_apps());
        assert_eq!(
            from_db.global_hotkey.as_deref(),
            Some(crate::hotkey::DEFAULT_RELAY_HOTKEY)
        );

        // Verify explicit overrides (false + custom/empty list + disabled/custom global_hotkey) persist cleanly
        let mut updated = from_db;
        updated.respect_privacy_formats = false;
        updated.excluded_apps = vec!["custom-vault.exe".to_string()];
        updated.global_hotkey = None;
        db.save_settings(&updated).expect("save updated settings");
        let reloaded = db.load_settings();
        assert!(!reloaded.respect_privacy_formats);
        assert_eq!(reloaded.excluded_apps, vec!["custom-vault.exe".to_string()]);
        assert_eq!(reloaded.global_hotkey, None);

        assert!(!reloaded.direct_paste_on_enter);

        updated.global_hotkey = Some("Ctrl+Shift+K".to_string());
        updated.direct_paste_on_enter = true;
        updated.excluded_apps.clear();
        db.save_settings(&updated).expect("save empty excluded_apps");
        let reloaded_empty = db.load_settings();
        assert!(reloaded_empty.excluded_apps.is_empty());
        assert_eq!(
            reloaded_empty.global_hotkey.as_deref(),
            Some("Ctrl+Shift+K")
        );
        assert!(reloaded_empty.direct_paste_on_enter);
    }

    #[test]
    fn enforce_retention_evicts_oldest_rowid_when_timestamps_tie() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut db = RelayDb::open_path(tmp.path().join("retention_tie.db")).expect("open db");

        let mut ids = Vec::new();
        for idx in 1..=3 {
            let raw = format!("payload-{idx}\n").into_bytes();
            let item = db
                .insert_item(NewItemInput {
                    kind: ItemKind::Text,
                    title: format!("note-{idx}.txt"),
                    mime: "text/plain".to_string(),
                    raw_bytes: raw,
                    file_count: 1,
                    media_count: 0,
                    estimated_tokens: 4,
                    preview_text: format!("payload-{idx}"),
                    thumb_png: None,
                    manifest: Vec::new(),
                    unchecked_paths: Vec::new(),
                })
                .expect("insert item");
            ids.push(item.id);
        }

        // Force identical updated_at across all 3 rows to reproduce same-millisecond burst ingest
        db.conn
            .execute("UPDATE items SET updated_at = 1700000000000", [])
            .expect("tie updated_at");

        let evicted = db.enforce_retention(2, 500).expect("enforce retention");
        assert_eq!(evicted, 1);

        let remaining: HashSet<String> = db
            .list_item_summaries()
            .expect("list summaries")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert!(!remaining.contains(&ids[0]), "oldest row (id1) must be evicted on timestamp tie");
        assert!(remaining.contains(&ids[1]), "newer row (id2) must be retained");
        assert!(remaining.contains(&ids[2]), "newest row (id3) must be retained");
    }

    #[test]
    fn legacy_db_without_tags_json_works_in_read_only_and_migrates_cleanly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("legacy_no_tags.db");
        {
            let conn = Connection::open(&db_path).expect("open raw sqlite");
            conn.execute_batch(
                "
                CREATE TABLE blobs (
                    sha256 TEXT PRIMARY KEY,
                    compression TEXT NOT NULL,
                    raw_size INTEGER NOT NULL,
                    data BLOB NOT NULL
                );
                CREATE TABLE items (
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
                    manifest_json TEXT NOT NULL DEFAULT '[]'
                );
                INSERT INTO blobs(sha256, compression, raw_size, data)
                VALUES ('abc123', 'none', 11, X'68656C6C6F20776F726C64');
                INSERT INTO items(
                    id, kind, title, mime, raw_size, file_count, media_count,
                    pinned, created_at, updated_at, preview_text, thumb_png,
                    blob_sha256, manifest_json
                ) VALUES (
                    'legacy-1', 'text', 'Legacy Prompt', 'text/plain', 11, 1, 0,
                    0, 1000, 1000, 'hello world', NULL, 'abc123', '[]'
                );
                ",
            )
            .expect("seed legacy schema");
        }

        // Strictly read-only open before migration must succeed and return empty tags
        {
            let ro = RelayDb::open_read_only(&db_path).expect("open_read_only on legacy db");
            let summaries = ro.list_item_summaries().expect("list summaries");
            assert_eq!(summaries.len(), 1);
            assert_eq!(summaries[0].id, "legacy-1");
            assert!(summaries[0].tags.is_empty());
            let meta = ro.get_item_meta("legacy-1").expect("meta").expect("exists");
            assert!(meta.tags.is_empty());
            assert!(ro.search_item_ids("#work").expect("tag search").is_empty());
            assert_eq!(ro.search_item_ids("Legacy").expect("title search"), vec!["legacy-1"]);
        }

        // Normal open_path must auto-migrate tags_json without data loss
        {
            let mut rw = RelayDb::open_path(&db_path).expect("open_path migrates legacy db");
            let updated = rw
                .set_item_tags(
                    "legacy-1",
                    &[
                        "  Alpha  ".to_string(),
                        "".to_string(),
                        "alpha".to_string(),
                        "Project-X".to_string(),
                    ],
                )
                .expect("set tags");
            assert_eq!(updated.tags, vec!["alpha", "project-x"]);
        }

        // Read-only open after migration sees migrated tags and supports #tag search
        {
            let ro = RelayDb::open_read_only(&db_path).expect("open_read_only after migration");
            let summaries = ro.list_item_summaries().expect("list summaries");
            assert_eq!(summaries[0].tags, vec!["alpha", "project-x"]);
            assert_eq!(ro.search_item_ids("#project-x").expect("#tag search"), vec!["legacy-1"]);
            assert_eq!(ro.search_item_ids("project-x").expect("tag name search"), vec!["legacy-1"]);
        }
    }

    #[test]
    fn normalize_tags_and_rename_and_tag_search() {
        assert_eq!(
            normalize_tags(["  Work ", "WORK", "", "   ", "Rust-API", "work"]),
            vec!["work", "rust-api"]
        );

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut db = RelayDb::open_path(tmp.path().join("tags_search.db")).expect("open db");

        let item1 = db
            .insert_item(NewItemInput {
                kind: ItemKind::Text,
                title: "SQL Helper".to_string(),
                mime: "text/plain".to_string(),
                raw_bytes: b"SELECT * FROM users".to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 6,
                preview_text: "SELECT * FROM users".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert item1");

        let item2 = db
            .insert_item(NewItemInput {
                kind: ItemKind::Text,
                title: "Deploy Checklist".to_string(),
                mime: "text/plain".to_string(),
                raw_bytes: b"kubectl apply -f prod.yaml".to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 8,
                preview_text: "kubectl apply -f prod.yaml".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert item2");

        db.set_item_tags(&item1.id, &["Backend".to_string(), "sql".to_string()])
            .expect("tag item1");
        db.set_item_tags(&item2.id, &["backend".to_string(), "ops".to_string()])
            .expect("tag item2");

        let renamed = db.rename_item(&item1.id, "  Users Query  ").expect("rename");
        assert_eq!(renamed.title, "Users Query");
        assert!(db.rename_item(&item1.id, "   ").is_err());

        // Single #tag filter
        let backend_hits = db.search_item_ids("#backend").expect("#backend");
        assert_eq!(backend_hits.len(), 2);

        // Multi #tag filter
        let multi_hits = db.search_item_ids("#backend #ops").expect("#backend #ops");
        assert_eq!(multi_hits, vec![item2.id.clone()]);

        // Combined #tag + free-text filter
        let combo_hits = db.search_item_ids("#backend users").expect("#backend users");
        assert_eq!(combo_hits, vec![item1.id.clone()]);

        // Plain tag name search without '#'
        let plain_tag_hits = db.search_item_ids("ops").expect("plain tag search");
        assert_eq!(plain_tag_hits, vec![item2.id.clone()]);
    }

    #[test]
    fn update_text_item_content_updates_blob_fts_secrets_and_gcs_orphan_blobs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut db = RelayDb::open_path(tmp.path().join("edit_text.db")).expect("open db");

        let original_text = "Original prompt body with alpha_token_123";
        let item = db
            .insert_item(NewItemInput {
                kind: ItemKind::Text,
                title: "Prompt A".to_string(),
                mime: "text/plain".to_string(),
                raw_bytes: original_text.as_bytes().to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: estimate_tokens(original_text),
                preview_text: original_text.to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert text item");
        let old_sha = item.blob_sha256.clone();

        // 1. Edit text to introduce a secret and new FTS phrase
        let secret_text = "Updated prompt beta_unique_phrase with token ghp_Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v";
        let edited = db
            .update_text_item_content(&item.id, secret_text, true)
            .expect("update with secret");
        assert_ne!(edited.blob_sha256, old_sha);
        assert_eq!(edited.raw_size, secret_text.len());
        assert_eq!(edited.estimated_tokens, estimate_tokens(secret_text));
        assert!(edited.updated_at >= item.updated_at);
        assert!(
            !edited.manifest.is_empty() && edited.manifest[0].secret_match_count > 0,
            "secret scanner must detect newly added secret"
        );
        assert!(!edited.unchecked_paths.is_empty(), "secret text must be excluded by default");
        assert!(
            !edited.preview_text.contains("ghp_Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v"),
            "preview_text must redact detected secrets"
        );

        // Old blob must have been garbage-collected
        assert!(
            db.get_blob_by_sha256(&old_sha).is_err(),
            "old unreferenced blob must be deleted by GC"
        );
        let stored_bytes = db.get_item_bytes(&item.id).expect("load updated bytes");
        assert_eq!(String::from_utf8(stored_bytes).unwrap(), secret_text);

        // FTS must match new text and NOT old text
        assert_eq!(
            db.search_item_ids("beta_unique_phrase").expect("search new"),
            vec![item.id.clone()]
        );
        assert!(
            db.search_item_ids("alpha_token_123").expect("search old").is_empty(),
            "old FTS text must be removed"
        );

        // 2. Edit text again to remove the secret
        let clean_text = "Clean prompt gamma_clean_phrase without any credentials";
        let secret_sha = edited.blob_sha256.clone();
        let cleaned = db
            .update_text_item_content(&item.id, clean_text, true)
            .expect("update clean");
        assert!(cleaned.manifest.is_empty(), "manifest secret flags must clear");
        assert!(cleaned.unchecked_paths.is_empty(), "unchecked_paths must clear");
        assert_eq!(cleaned.preview_text, clean_text);
        assert!(db.get_blob_by_sha256(&secret_sha).is_err(), "previous secret blob must be GC'd");
        assert_eq!(
            db.search_item_ids("gamma_clean_phrase").expect("search clean"),
            vec![item.id.clone()]
        );

        // Non-text items must reject content update
        let img = db
            .insert_item(NewItemInput {
                kind: ItemKind::Image,
                title: "shot.png".to_string(),
                mime: "image/png".to_string(),
                raw_bytes: vec![0x89, 0x50, 0x4E, 0x47],
                file_count: 1,
                media_count: 1,
                estimated_tokens: 0,
                preview_text: String::new(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert image");
        assert!(db.update_text_item_content(&img.id, "nope", true).is_err());
    }

    #[test]
    fn edit_item_inline_is_atomic_and_syncs_sensitive_text_manifest_on_title_only_rename() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("inline_atomic.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");

        // 1. Non-text item with Some(new_text) must fail atomically without partially renaming title
        let img = db
            .insert_item(NewItemInput {
                kind: ItemKind::Image,
                title: "original.png".to_string(),
                mime: "image/png".to_string(),
                raw_bytes: vec![0x89, 0x50, 0x4E, 0x47],
                file_count: 1,
                media_count: 1,
                estimated_tokens: 0,
                preview_text: String::new(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert image");
        assert!(
            db.edit_item_inline(&img.id, "renamed.png", Some("invalid body"), true)
                .is_err(),
            "non-text item must reject body update"
        );
        let after_fail = db.get_item_meta(&img.id).expect("get").expect("exists");
        assert_eq!(
            after_fail.title, "original.png",
            "failed edit_item_inline must not partially commit title rename"
        );

        // 2. Sensitive plain-text item renamed without body change must keep blob and sync manifest/unchecked paths
        let token = ["ghp_", "Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v"].concat();
        let secret_body = format!("GITHUB_TOKEN={token}");
        let item = db
            .insert_item(NewItemInput {
                kind: ItemKind::Text,
                title: "Old Secret Title".to_string(),
                mime: "text/plain; charset=utf-8".to_string(),
                raw_bytes: secret_body.as_bytes().to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 10,
                preview_text: "old preview".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert text");
        let sensitive = db
            .edit_item_inline(&item.id, "Secret Note V1", Some(&secret_body), true)
            .expect("save sensitive text");
        assert_eq!(sensitive.manifest.len(), 1);
        assert_eq!(sensitive.manifest[0].path, "Secret Note V1");
        assert_eq!(sensitive.unchecked_paths, vec!["Secret Note V1".to_string()]);
        let original_sha = sensitive.blob_sha256.clone();

        let renamed_only = db
            .edit_item_inline(&item.id, "Secret Note V2", None, true)
            .expect("title-only rename");
        assert_eq!(renamed_only.title, "Secret Note V2");
        assert_eq!(
            renamed_only.blob_sha256, original_sha,
            "title-only rename must not rewrite blob"
        );
        assert_eq!(renamed_only.manifest.len(), 1);
        assert_eq!(
            renamed_only.manifest[0].path, "Secret Note V2",
            "manifest entry path must track renamed title"
        );
        assert_eq!(
            renamed_only.unchecked_paths,
            vec!["Secret Note V2".to_string()],
            "unchecked_paths must track renamed title"
        );
    }
}
