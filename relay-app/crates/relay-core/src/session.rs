use crate::clipboard::{
    clipboard_sequence_number, read_system_clipboard, write_clipboard_png_as_image,
    write_clipboard_text, ClipboardPayload,
};
use crate::ingest::{
    build_outbound_payload, ingest_clipboard_image, ingest_paths, ingest_text, TextIngestOutcome,
};
use crate::protocol::{format_bytes, ArchiveReassembler};
use crate::storage::{ItemKind, RelayDb, RelayItemMeta, RelaySettings, StorageStats};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct CoreSnapshot {
    pub items: Vec<RelayItemMeta>,
    pub stats: StorageStats,
    pub select_id: Option<String>,
    pub status: Option<String>,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub struct ExportResult {
    pub archive_name: String,
    pub parts: Vec<String>,
    pub is_plain_text: bool,
    pub file_count: usize,
    pub status: String,
}

fn build_snapshot(
    db: &RelayDb,
    select_id: Option<String>,
    status: Option<String>,
    is_error: bool,
) -> Result<CoreSnapshot, String> {
    Ok(CoreSnapshot {
        items: db.list_items()?,
        stats: db.stats()?,
        select_id,
        status,
        is_error,
    })
}

pub struct RelaySession {
    pub db_path: PathBuf,
    db: Mutex<Option<RelayDb>>,
    reassembler: Mutex<ArchiveReassembler>,
    clip_io_lock: Mutex<()>,
    last_clip_seq: AtomicU32,
    auto_capture: AtomicBool,
    shutting_down: AtomicBool,
}

impl RelaySession {
    pub fn new(db_path: PathBuf, db: RelayDb, initial_auto_capture: bool) -> Arc<Self> {
        Arc::new(Self {
            db_path,
            db: Mutex::new(Some(db)),
            reassembler: Mutex::new(ArchiveReassembler::default()),
            clip_io_lock: Mutex::new(()),
            last_clip_seq: AtomicU32::new(clipboard_sequence_number()),
            auto_capture: AtomicBool::new(initial_auto_capture),
            shutting_down: AtomicBool::new(false),
        })
    }

    pub fn with_db<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut RelayDb) -> Result<R, String>,
    {
        let mut guard = self.db.lock().map_err(|_| "数据库锁异常".to_string())?;
        let db = guard.as_mut().ok_or_else(|| "数据库已关闭".to_string())?;
        f(db)
    }

    pub fn disable_auto_capture(&self) {
        self.auto_capture.store(false, Ordering::SeqCst);
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.auto_capture.store(false, Ordering::SeqCst);
    }

    pub fn close_cleanly<F>(&self, before_close: F)
    where
        F: FnOnce(&mut RelayDb),
    {
        self.mark_shutting_down();
        if let Ok(mut guard) = self.db.lock() {
            if let Some(mut db) = guard.take() {
                before_close(&mut db);
                db.prepare_clean_close();
                drop(db);
            }
        }
    }

    /// Atomically read the system clipboard under `clip_io_lock` and update `last_clip_seq`.
    /// When `only_if_changed` is true (auto-capture thread), returns `Ok(None)` if sequence didn't advance.
    pub fn read_clipboard_locked(
        &self,
        only_if_changed: bool,
    ) -> Result<Option<ClipboardPayload>, String> {
        let _clip_guard = self.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let seq = clipboard_sequence_number();
        if only_if_changed {
            let prev = self.last_clip_seq.load(Ordering::SeqCst);
            if seq == 0 || seq == prev {
                return Ok(None);
            }
        }
        let payload = read_system_clipboard()?;
        if seq != 0 {
            self.last_clip_seq.store(seq, Ordering::SeqCst);
        }
        Ok(Some(payload))
    }

    pub fn ingest_clipboard_payload(
        &self,
        payload: ClipboardPayload,
    ) -> Result<CoreSnapshot, String> {
        self.with_db(|db| {
            let settings = db.load_settings();
            match payload {
                ClipboardPayload::Files(paths) => {
                    let (item, skipped) = ingest_paths(db, &paths, &settings)?;
                    let msg = format!(
                        "已入库 {} ({} 文件 · {}){}",
                        item.title,
                        item.file_count,
                        format_bytes(item.raw_size),
                        if skipped > 0 {
                            format!(" · 跳过 {skipped} 个不可读项")
                        } else {
                            String::new()
                        }
                    );
                    build_snapshot(db, Some(item.id), Some(msg), false)
                }
                ClipboardPayload::Image {
                    width,
                    height,
                    rgba,
                } => {
                    let item = ingest_clipboard_image(db, width, height, rgba, &settings)?;
                    let msg = format!(
                        "已捕获截图 {} ({width}×{height} · {})",
                        item.title,
                        format_bytes(item.raw_size)
                    );
                    build_snapshot(db, Some(item.id), Some(msg), false)
                }
                ClipboardPayload::Text(text) => {
                    let mut reassembler = self
                        .reassembler
                        .lock()
                        .map_err(|_| "分片拼装器锁异常".to_string())?;
                    match ingest_text(db, &mut reassembler, text, &settings)? {
                        TextIngestOutcome::Stored(item) => {
                            let msg = format!("已入库 {} ({})", item.title, format_bytes(item.raw_size));
                            build_snapshot(db, Some(item.id), Some(msg), false)
                        }
                        TextIngestOutcome::PartialPart {
                            name,
                            received,
                            total,
                        } => build_snapshot(
                            db,
                            None,
                            Some(format!(
                                "已收到分片 {received}/{total} ({name})，请继续粘贴下一片"
                            )),
                            false,
                        ),
                    }
                }
                ClipboardPayload::Empty => {
                    build_snapshot(db, None, Some("剪贴板为空".to_string()), false)
                }
            }
        })
    }

    pub fn ingest_clipboard_sync(&self) -> Result<CoreSnapshot, String> {
        let payload = self
            .read_clipboard_locked(false)?
            .unwrap_or(ClipboardPayload::Empty);
        self.ingest_clipboard_payload(payload)
    }

    pub fn ingest_paths_sync(&self, paths: &[PathBuf]) -> Result<CoreSnapshot, String> {
        self.with_db(|db| {
            let settings = db.load_settings();
            let (item, skipped) = ingest_paths(db, paths, &settings)?;
            let msg = format!(
                "已打包入库 {} ({} 文件 · {}){}",
                item.title,
                item.file_count,
                format_bytes(item.raw_size),
                if skipped > 0 {
                    format!(" · 跳过 {skipped} 个不可读项")
                } else {
                    String::new()
                }
            );
            build_snapshot(db, Some(item.id), Some(msg), false)
        })
    }

    pub fn export_ai(&self, item_ids: &[String]) -> Result<ExportResult, String> {
        let payload = self.with_db(|db| {
            let settings = db.load_settings();
            let mut targets = Vec::with_capacity(item_ids.len());
            for id in item_ids {
                if let Some(meta) = db.get_item_meta(id)? {
                    targets.push(meta);
                }
            }
            if targets.is_empty() {
                return Err("未找到要导出的条目".to_string());
            }
            let chunk_bytes = if settings.chunk_size_mb == 0 {
                0
            } else {
                settings.chunk_size_mb.saturating_mul(1024 * 1024)
            };
            build_outbound_payload(db, &targets, chunk_bytes)
        })?;

        let total = payload.parts.len();
        // When there is only 1 part (including large unchunked archives with chunk_size_mb == 0),
        // the frontend never needs `parts[0]` back; returning an empty Vec avoids serializing
        // hundreds of MB of Base64 over the WebView2 JSON IPC bridge.
        let (first_len, first_chars, parts_for_ui) = if total <= 1 {
            let first = payload.parts.into_iter().next().unwrap_or_default();
            {
                let _clip_guard = self.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
                let seq = write_clipboard_text(&first)?;
                self.last_clip_seq.store(seq, Ordering::SeqCst);
            }
            let len = first.len();
            let chars = if payload.is_plain_text {
                first.chars().count()
            } else {
                0
            };
            (len, chars, Vec::new())
        } else {
            let first = &payload.parts[0];
            {
                let _clip_guard = self.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
                let seq = write_clipboard_text(first)?;
                self.last_clip_seq.store(seq, Ordering::SeqCst);
            }
            (first.len(), 0, payload.parts)
        };

        let status = if payload.is_plain_text {
            format!(
                "已复制纯文本到剪贴板 ({first_chars} 字符)，切回浏览器直接 Ctrl+V / 侧边栏一键直注"
            )
        } else if total == 1 {
            format!(
                "已复制 {} ({} 文件 · 纯文本载荷 {})，切回浏览器直接 Ctrl+V 或一键直注",
                payload.archive_name,
                payload.file_count,
                format_bytes(first_len)
            )
        } else {
            format!("归档较大，已自动分为 {total} 片并复制第 1/{total} 片；请在浏览器侧边栏依次接收")
        };

        Ok(ExportResult {
            archive_name: payload.archive_name,
            parts: parts_for_ui,
            is_plain_text: payload.is_plain_text,
            file_count: payload.file_count,
            status,
        })
    }

    pub fn copy_part(&self, idx: usize, total: usize, text: &str) -> Result<String, String> {
        let _clip_guard = self.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let seq = write_clipboard_text(text)?;
        self.last_clip_seq.store(seq, Ordering::SeqCst);
        Ok(format!(
            "已复制第 {}/{} 片 ({})，请到浏览器侧边栏粘贴接收",
            idx + 1,
            total,
            format_bytes(text.len())
        ))
    }

    pub fn copy_native(&self, item_id: &str) -> Result<String, String> {
        enum NativeCopyData {
            Image(Vec<u8>, String),
            Text(String, String),
        }
        let data = self.with_db(|db| {
            let item = db
                .get_item_meta(item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            match item.kind {
                ItemKind::Image => {
                    let bytes = db.get_item_bytes(&item.id)?;
                    Ok(NativeCopyData::Image(
                        bytes,
                        format!("已按原生位图复制 {}", item.title),
                    ))
                }
                ItemKind::Text => {
                    let bytes = db.get_item_bytes(&item.id)?;
                    let s = String::from_utf8_lossy(&bytes).into_owned();
                    Ok(NativeCopyData::Text(
                        s,
                        format!("已按纯文本复制 {}", item.title),
                    ))
                }
                _ => {
                    let settings = db.load_settings();
                    let chunk = if settings.chunk_size_mb == 0 {
                        0
                    } else {
                        settings.chunk_size_mb.saturating_mul(1024 * 1024)
                    };
                    let payload = build_outbound_payload(db, &[item.clone()], chunk)?;
                    if payload.parts.len() > 1 {
                        return Err(format!(
                            "{} 需拆分为 {} 片传输，请点击「复制送入 AI」进入分片接力模式",
                            item.title,
                            payload.parts.len()
                        ));
                    }
                    let first = payload.parts.first().cloned().unwrap_or_default();
                    Ok(NativeCopyData::Text(
                        first,
                        format!("已复制 {} 的传输信封到剪贴板", item.title),
                    ))
                }
            }
        })?;
        let _clip_guard = self.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
        match data {
            NativeCopyData::Image(bytes, status) => {
                let seq = write_clipboard_png_as_image(&bytes)?;
                self.last_clip_seq.store(seq, Ordering::SeqCst);
                Ok(status)
            }
            NativeCopyData::Text(text, status) => {
                let seq = write_clipboard_text(&text)?;
                self.last_clip_seq.store(seq, Ordering::SeqCst);
                Ok(status)
            }
        }
    }

    pub fn delete_item(&self, item_id: &str) -> Result<CoreSnapshot, String> {
        self.with_db(|db| {
            db.delete_item(item_id)?;
            build_snapshot(db, None, Some("已删除条目".to_string()), false)
        })
    }

    pub fn clear_unpinned(&self) -> Result<CoreSnapshot, String> {
        self.with_db(|db| {
            let n = db.clear_unpinned()?;
            build_snapshot(
                db,
                None,
                Some(format!("已清空 {n} 条未置顶记录（已保留所有置顶项）")),
                false,
            )
        })
    }

    pub fn save_settings(
        &self,
        settings: &RelaySettings,
        enforce_retention: bool,
    ) -> Result<Option<CoreSnapshot>, String> {
        let want_auto = settings.auto_capture;
        if !want_auto {
            self.auto_capture.store(false, Ordering::SeqCst);
        } else if !self.auto_capture.load(Ordering::SeqCst) {
            let _clip_guard = self.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.last_clip_seq
                .store(clipboard_sequence_number(), Ordering::SeqCst);
            // Enable auto_capture ONLY after last_clip_seq is synchronized under clip_io_lock
            self.auto_capture.store(true, Ordering::SeqCst);
        }
        self.with_db(|db| {
            db.save_settings(settings)?;
            if enforce_retention {
                let evicted = db.enforce_retention(settings.max_items, settings.max_total_mb)?;
                if evicted > 0 {
                    return build_snapshot(db, None, None, false).map(Some);
                }
            }
            Ok(None)
        })
    }

    /// Spawn the 350ms `clip-relay-auto-capture` polling loop on `Arc<RelaySession>`.
    /// `on_error` receives `(error_message, is_ingest_error)` so shells can distinguish
    /// ingest errors from transient clipboard read errors if desired.
    pub fn spawn_auto_capture<FSnap, FErr>(
        self: &Arc<Self>,
        on_snapshot: FSnap,
        on_error: FErr,
    ) -> std::io::Result<std::thread::JoinHandle<()>>
    where
        FSnap: Fn(CoreSnapshot) + Send + 'static,
        FErr: Fn(String, bool) + Send + 'static,
    {
        let session = Arc::clone(self);
        std::thread::Builder::new()
            .name("clip-relay-auto-capture".to_string())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(350));
                if session.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
                if !session.auto_capture.load(Ordering::SeqCst) {
                    continue;
                }
                match session.read_clipboard_locked(true) {
                    Ok(Some(payload)) => {
                        if !session.shutting_down.load(Ordering::SeqCst) {
                            match session.ingest_clipboard_payload(payload) {
                                Ok(snap) => on_snapshot(snap),
                                Err(err) => on_error(err, true),
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(err) => on_error(err, false),
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::encode_archive_parts;
    use std::fs;
    use tempfile::TempDir;

    fn make_session() -> (TempDir, PathBuf, Arc<RelaySession>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("session_test.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let session = RelaySession::new(db_path.clone(), db, false);
        (dir, db_path, session)
    }

    #[test]
    fn with_db_locks_and_errors_after_close_cleanly() {
        let (_dir, db_path, session) = make_session();

        let count = session
            .with_db(|db| Ok(db.list_items()?.len()))
            .expect("with_db works while open");
        assert_eq!(count, 0);

        session.close_cleanly(|db| {
            let mut s = db.load_settings();
            s.max_items = 77;
            let _ = db.save_settings(&s);
        });

        // Second call is a safe no-op
        session.close_cleanly(|_| panic!("before_close must not run twice"));

        let err = session
            .with_db(|db| Ok(db.list_items()?.len()))
            .expect_err("with_db must fail after close");
        assert_eq!(err, "数据库已关闭");

        // WAL and SHM sidecars must be removed on clean close
        assert!(!db_path.with_file_name("session_test.db-wal").exists());
        assert!(!db_path.with_file_name("session_test.db-shm").exists());

        // Settings written by the hook must be persisted
        let reopened = RelayDb::open_path(&db_path).expect("reopen db");
        assert_eq!(reopened.load_settings().max_items, 77);
    }

    #[test]
    fn ingest_clipboard_payload_handles_text_image_files_partial_and_empty() {
        let (dir, _db_path, session) = make_session();

        // Empty
        let empty = session
            .ingest_clipboard_payload(ClipboardPayload::Empty)
            .expect("empty");
        assert_eq!(empty.select_id, None);
        assert_eq!(empty.status.as_deref(), Some("剪贴板为空"));
        assert!(empty.items.is_empty());

        // Plain text
        let text_snap = session
            .ingest_clipboard_payload(ClipboardPayload::Text("hello session".to_string()))
            .expect("text");
        assert!(text_snap.select_id.is_some());
        assert_eq!(text_snap.items.len(), 1);
        assert!(text_snap.status.as_deref().unwrap_or("").starts_with("已入库 "));

        // Image (2x2 RGBA)
        let img_snap = session
            .ingest_clipboard_payload(ClipboardPayload::Image {
                width: 2,
                height: 2,
                rgba: vec![255u8; 16],
            })
            .expect("image");
        assert!(img_snap.select_id.is_some());
        assert_eq!(img_snap.items.len(), 2);
        assert!(img_snap
            .status
            .as_deref()
            .unwrap_or("")
            .starts_with("已捕获截图 "));

        // Files
        let sample_file = dir.path().join("note.txt");
        fs::write(&sample_file, "file body").expect("write sample");
        let files_snap = session
            .ingest_clipboard_payload(ClipboardPayload::Files(vec![sample_file.clone()]))
            .expect("files");
        assert!(files_snap.select_id.is_some());
        assert_eq!(files_snap.items.len(), 3);
        assert!(files_snap
            .status
            .as_deref()
            .unwrap_or("")
            .starts_with("已入库 "));

        // ingest_paths_sync
        let paths_snap = session
            .ingest_paths_sync(&[sample_file])
            .expect("ingest_paths_sync");
        assert!(paths_snap.select_id.is_some());
        assert!(paths_snap
            .status
            .as_deref()
            .unwrap_or("")
            .starts_with("已打包入库 "));

        // Partial multi-part archive reassembly (encode_archive_parts has a 64 KiB min chunk floor)
        let big_payload = vec![b'A'; 80 * 1024];
        let parts = encode_archive_parts(&big_payload, "split.zip", Some(1), Some(0), 64 * 1024);
        assert_eq!(parts.len(), 2);
        let partial_snap = session
            .ingest_clipboard_payload(ClipboardPayload::Text(parts[0].clone()))
            .expect("partial part");
        assert_eq!(partial_snap.select_id, None);
        assert!(partial_snap
            .status
            .as_deref()
            .unwrap_or("")
            .contains("已收到分片 1/"));
    }

    #[test]
    fn delete_item_and_clear_unpinned_preserve_pinned() {
        let (_dir, _db_path, session) = make_session();

        let s1 = session
            .ingest_clipboard_payload(ClipboardPayload::Text("item one".to_string()))
            .expect("ingest 1");
        let id1 = s1.select_id.expect("id1");
        let s2 = session
            .ingest_clipboard_payload(ClipboardPayload::Text("item two".to_string()))
            .expect("ingest 2");
        let id2 = s2.select_id.expect("id2");
        let s3 = session
            .ingest_clipboard_payload(ClipboardPayload::Text("item three".to_string()))
            .expect("ingest 3");
        let id3 = s3.select_id.expect("id3");

        // Pin id1
        session
            .with_db(|db| db.set_pinned(&id1, true))
            .expect("pin id1");

        // Delete id2
        let after_del = session.delete_item(&id2).expect("delete id2");
        assert_eq!(after_del.status.as_deref(), Some("已删除条目"));
        assert_eq!(after_del.items.len(), 2);
        assert!(!after_del.items.iter().any(|i| i.id == id2));

        // Clear unpinned should remove id3 and keep id1
        let after_clear = session.clear_unpinned().expect("clear unpinned");
        assert_eq!(
            after_clear.status.as_deref(),
            Some("已清空 1 条未置顶记录（已保留所有置顶项）")
        );
        assert_eq!(after_clear.items.len(), 1);
        assert_eq!(after_clear.items[0].id, id1);
        assert!(!after_clear.items.iter().any(|i| i.id == id3));
    }

    #[test]
    fn save_settings_enforces_retention_and_toggles_auto_capture() {
        let (_dir, _db_path, session) = make_session();

        for i in 0..4 {
            session
                .ingest_clipboard_payload(ClipboardPayload::Text(format!("entry {i}")))
                .expect("ingest");
        }

        // Save without retention enforcement -> None
        let mut settings = RelaySettings::default();
        settings.max_items = 2;
        settings.auto_capture = true;
        let snap_no_enforce = session
            .save_settings(&settings, false)
            .expect("save without enforce");
        assert!(snap_no_enforce.is_none());
        assert!(session.auto_capture.load(Ordering::SeqCst));

        // Save with retention enforcement -> evicts 2 oldest items and returns Some(CoreSnapshot)
        settings.auto_capture = false;
        let snap_enforced = session
            .save_settings(&settings, true)
            .expect("save with enforce")
            .expect("expected snapshot after eviction");
        assert_eq!(snap_enforced.items.len(), 2);
        assert!(!session.auto_capture.load(Ordering::SeqCst));

        // Enforcing again when already within limit -> None
        let snap_again = session
            .save_settings(&settings, true)
            .expect("save again");
        assert!(snap_again.is_none());
    }
}
