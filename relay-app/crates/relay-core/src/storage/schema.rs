use super::RelayDb;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::Path;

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

fn init_schema(conn: &Connection) -> Result<(), String> {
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
            estimated_tokens INTEGER NOT NULL DEFAULT 0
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
    .map_err(|e| format!("Failed initializing SQLite schema: {e}"))
}

fn migrate_estimated_tokens(conn: &Connection) -> Result<(), String> {
    if !table_has_column(conn, "items", "estimated_tokens")? {
        conn.execute(
            "ALTER TABLE items ADD COLUMN estimated_tokens INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("Failed migrating items.estimated_tokens column: {e}"))?;
    }
    Ok(())
}

fn migrate_unchecked_json(conn: &Connection) -> Result<(), String> {
    if !table_has_column(conn, "items", "unchecked_json")? {
        conn.execute(
            "ALTER TABLE items ADD COLUMN unchecked_json TEXT NOT NULL DEFAULT '[]'",
            [],
        )
        .map_err(|e| format!("Failed migrating items.unchecked_json column: {e}"))?;
    }
    Ok(())
}

fn migrate_blobs_stored_size(conn: &mut Connection) -> Result<(), String> {
    if !table_has_column(conn, "blobs", "stored_size")? {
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
    Ok(())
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

        init_schema(&conn)?;
        migrate_estimated_tokens(&conn)?;
        migrate_unchecked_json(&conn)?;
        migrate_blobs_stored_size(&mut conn)?;

        let mut db = Self {
            conn,
            path: path_buf,
            has_estimated_tokens_col: true,
            has_unchecked_json_col: true,
            has_blob_stored_size_col: true,
        };
        db.backfill_fts_text_items()?;
        db.backfill_fts_manifest_items()?;
        Ok(db)
    }

    pub(super) fn has_fts_table(&self) -> Result<bool, String> {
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

    pub(super) fn has_manifest_fts_table(&self) -> Result<bool, String> {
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
        let has_blob_stored_size_col = table_has_column(&conn, "blobs", "stored_size")?;

        Ok(Self {
            conn,
            path: path_buf,
            has_estimated_tokens_col,
            has_unchecked_json_col,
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
        for attempt in 0..=BACKOFF_MS.len() {
            let res = Self::open_read_only(path_ref).and_then(|db| f(&db));
            match res {
                Ok(val) => return Ok(val),
                Err(err) => {
                    let lower = err.to_ascii_lowercase();
                    let retryable = lower.contains("locked")
                        || lower.contains("busy")
                        || lower.contains("database is locked")
                        || lower.contains("database table is locked");
                    if retryable && attempt < BACKOFF_MS.len() {
                        std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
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
}
