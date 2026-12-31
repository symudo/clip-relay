use cpui::{Bitmap, Waker};
use relay_core::clipboard::{
    clipboard_sequence_number, read_system_clipboard, should_skip_auto_capture,
    write_clipboard_png_as_image, write_clipboard_text, ClipboardPayload, ClipboardPrivacyFilter,
};
use relay_core::ingest::{
    build_outbound_payload_from_loaded, commit_prepared_item, load_non_archive_preview_from_bytes,
    prepare_clipboard_image_ingest, prepare_entries_ingest, prepare_paths_ingest,
    prepare_paths_ingest_with_overrides, prepare_text_ingest, save_item_bytes_to_disk,
    LoadedRelayItem, PreparedTextIngest, MAX_TEXT_PREVIEW_BYTES,
};
use relay_core::ingest_pipe::{decode_pipe_entries, IngestPipeRequest, IngestPipeResponse};
use relay_core::protocol::{
    format_bytes, format_tokens, truncate_utf8_preview, ActiveArchiveCache, ArchiveEntryMeta,
    ArchiveReassembler, IndexedZipArchive,
};
use relay_core::storage::{
    ItemKind, RelayDb, RelayItemSummary, RelaySettings, StorageStats,
};
use relay_ui_common::decode_bitmap_from_bytes;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct SharedCore {
    pub db_path: PathBuf,
    pub db: Mutex<Option<RelayDb>>,
    pub reassembler: Mutex<ArchiveReassembler>,
    pub archive_cache: ActiveArchiveCache,
    pub clip_io_lock: Mutex<()>,
    pub last_clip_seq: AtomicU32,
    pub auto_capture: AtomicBool,
    pub privacy_filter: Mutex<ClipboardPrivacyFilter>,
    pub settings_save_seq: AtomicU64,
    pub shutting_down: AtomicBool,
}

impl SharedCore {
    pub fn new(db_path: PathBuf, db: RelayDb, initial_auto_capture: bool) -> Arc<Self> {
        let initial_filter = ClipboardPrivacyFilter::from_settings(&db.load_settings());
        Arc::new(Self {
            db_path,
            db: Mutex::new(Some(db)),
            reassembler: Mutex::new(ArchiveReassembler::default()),
            archive_cache: ActiveArchiveCache::new(),
            clip_io_lock: Mutex::new(()),
            last_clip_seq: AtomicU32::new(clipboard_sequence_number()),
            auto_capture: AtomicBool::new(initial_auto_capture),
            privacy_filter: Mutex::new(initial_filter),
            settings_save_seq: AtomicU64::new(0),
            shutting_down: AtomicBool::new(false),
        })
    }

    pub fn privacy_filter(&self) -> ClipboardPrivacyFilter {
        self.privacy_filter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_privacy_filter(&self, filter: ClipboardPrivacyFilter) {
        let mut guard = self
            .privacy_filter
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = filter;
    }

    pub fn with_db<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut RelayDb) -> Result<R, String>,
    {
        let mut guard = self.db.lock().map_err(|_| "数据库锁异常".to_string())?;
        let db = guard.as_mut().ok_or_else(|| "数据库已关闭".to_string())?;
        f(db)
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.auto_capture.store(false, Ordering::SeqCst);
    }

    pub fn close_cleanly(&self, final_settings: RelaySettings) {
        self.mark_shutting_down();
        self.archive_cache.clear();
        if let Ok(mut guard) = self.db.lock() {
            if let Some(db) = guard.take() {
                let _ = db.save_settings(&final_settings);
                db.prepare_clean_close();
                drop(db);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SnapshotPayload {
    pub items: Vec<RelayItemSummary>,
    pub stats: StorageStats,
    pub select_id: Option<String>,
    pub status: Option<String>,
    pub is_error: bool,
    pub toast: bool,
}

#[derive(Debug, Clone)]
pub struct ItemDetail {
    pub manifest: Vec<ArchiveEntryMeta>,
    pub unchecked_paths: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ItemDetailLoaded {
    pub seq: u64,
    pub item_id: String,
    pub detail: ItemDetail,
}

#[derive(Debug, Clone)]
pub struct SearchResultsLoaded {
    pub seq: u64,
    pub query: String,
    pub matched_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub archive_name: String,
    pub parts: Vec<String>,
    pub status: String,
}

pub struct PreviewLoaded {
    pub seq: u64,
    pub item_id: String,
    pub entry_path: String,
    pub is_image: bool,
    pub text: String,
    pub line_count: usize,
    pub bitmap: Option<Bitmap>,
    pub image_dims: Option<(u32, u32)>,
    pub lang: String,
    pub truncated: bool,
}

pub enum AppEvent {
    Snapshot {
        payload: SnapshotPayload,
        clears_busy: bool,
    },
    ItemDetail(ItemDetailLoaded),
    SearchResults(SearchResultsLoaded),
    ExportDone(ExportOutcome),
    Preview(PreviewLoaded),
    Message {
        text: String,
        is_error: bool,
        toast: bool,
        clears_busy: bool,
    },
    RollbackPinned {
        item_id: String,
        pinned: bool,
        seq: u64,
        error: String,
    },
    RollbackUnchecked {
        item_id: String,
        unchecked: Vec<String>,
        seq: u64,
        error: String,
    },
}

fn build_snapshot(
    db: &RelayDb,
    select_id: Option<String>,
    status: Option<String>,
    is_error: bool,
    toast: bool,
) -> Result<SnapshotPayload, String> {
    Ok(SnapshotPayload {
        items: db.list_item_summaries()?,
        stats: db.stats()?,
        select_id,
        status,
        is_error,
        toast,
    })
}

fn read_clipboard_locked_with<FSeq, FSkip, FRead>(
    core: &SharedCore,
    only_if_changed: bool,
    seq_fn: FSeq,
    skip_fn: FSkip,
    read_fn: FRead,
) -> Result<Option<ClipboardPayload>, String>
where
    FSeq: FnOnce() -> u32,
    FSkip: FnOnce(&ClipboardPrivacyFilter) -> bool,
    FRead: FnOnce() -> Result<ClipboardPayload, String>,
{
    let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
    let seq = seq_fn();
    if only_if_changed {
        let prev = core.last_clip_seq.load(Ordering::SeqCst);
        if seq == 0 || seq == prev {
            return Ok(None);
        }
        let filter = core.privacy_filter();
        if skip_fn(&filter) {
            core.last_clip_seq.store(seq, Ordering::SeqCst);
            return Ok(None);
        }
    }
    let payload = read_fn()?;
    if seq != 0 {
        core.last_clip_seq.store(seq, Ordering::SeqCst);
    }
    Ok(Some(payload))
}

/// Atomically read the system clipboard under `clip_io_lock` and update `last_clip_seq`.
/// When `only_if_changed` is true (auto-capture thread), returns `Ok(None)` if sequence didn't advance
/// or if the clipboard matches the privacy filter (still advancing `last_clip_seq`).
fn read_clipboard_locked(
    core: &SharedCore,
    only_if_changed: bool,
) -> Result<Option<ClipboardPayload>, String> {
    read_clipboard_locked_with(
        core,
        only_if_changed,
        clipboard_sequence_number,
        should_skip_auto_capture,
        read_system_clipboard,
    )
}

pub fn ingest_clipboard_payload(
    core: &SharedCore,
    payload: ClipboardPayload,
    toast: bool,
) -> Result<SnapshotPayload, String> {
    if matches!(payload, ClipboardPayload::Empty) {
        return core.with_db(|db| {
            build_snapshot(db, None, Some("剪贴板为空".to_string()), false, toast)
        });
    }

    let settings = core.with_db(|db| Ok(db.load_settings()))?;

    match payload {
        ClipboardPayload::Files(paths) => {
            let (input, skipped) = prepare_paths_ingest(&paths, &settings)?;
            core.with_db(|db| {
                let latest = db.load_settings();
                let item = commit_prepared_item(db, input, &latest)?;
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
                build_snapshot(db, Some(item.id), Some(msg), false, toast)
            })
        }
        ClipboardPayload::Image {
            width,
            height,
            rgba,
        } => {
            let input = prepare_clipboard_image_ingest(width, height, rgba, &settings)?;
            core.with_db(|db| {
                let latest = db.load_settings();
                let item = commit_prepared_item(db, input, &latest)?;
                let msg = format!(
                    "已捕获截图 {} ({width}×{height} · {})",
                    item.title,
                    format_bytes(item.raw_size)
                );
                build_snapshot(db, Some(item.id), Some(msg), false, toast)
            })
        }
        ClipboardPayload::Text(text) => {
            let prepared = {
                let mut reassembler = core
                    .reassembler
                    .lock()
                    .map_err(|_| "分片拼装器锁异常".to_string())?;
                prepare_text_ingest(&mut reassembler, text, &settings)?
            };
            match prepared {
                PreparedTextIngest::Ready(input) => core.with_db(|db| {
                    let latest = db.load_settings();
                    let item = commit_prepared_item(db, input, &latest)?;
                    let msg = format!("已入库 {} ({})", item.title, format_bytes(item.raw_size));
                    build_snapshot(db, Some(item.id), Some(msg), false, toast)
                }),
                PreparedTextIngest::PartialPart {
                    name,
                    received,
                    total,
                } => core.with_db(|db| {
                    build_snapshot(
                        db,
                        None,
                        Some(format!(
                            "已收到分片 {received}/{total} ({name})，请继续粘贴下一片"
                        )),
                        false,
                        toast,
                    )
                }),
            }
        }
        ClipboardPayload::Empty => unreachable!(),
    }
}

pub fn ingest_clipboard_sync(core: &SharedCore, toast: bool) -> Result<SnapshotPayload, String> {
    let payload = read_clipboard_locked(core, false)?.unwrap_or(ClipboardPayload::Empty);
    ingest_clipboard_payload(core, payload, toast)
}

fn send_event(tx: &Sender<AppEvent>, waker: &Option<Waker>, ev: AppEvent) {
    let _ = tx.send(ev);
    if let Some(w) = waker {
        w.wake();
    }
}

pub fn spawn_auto_capture_thread(
    core: Arc<SharedCore>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    let _ = std::thread::Builder::new()
        .name("clip-relay-auto-capture".to_string())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(350));
            if core.shutting_down.load(Ordering::SeqCst) {
                break;
            }
            core.archive_cache.evict_if_idle();
            if !core.auto_capture.load(Ordering::SeqCst) {
                continue;
            }
            match read_clipboard_locked(&core, true) {
                Ok(Some(payload)) => {
                    if !core.shutting_down.load(Ordering::SeqCst) {
                        match ingest_clipboard_payload(&core, payload, false) {
                            Ok(snap) => send_event(
                                &tx,
                                &waker,
                                AppEvent::Snapshot {
                                    payload: snap,
                                    clears_busy: false,
                                },
                            ),
                            Err(err) => send_event(
                                &tx,
                                &waker,
                                AppEvent::Message {
                                    text: err,
                                    is_error: true,
                                    toast: true,
                                    clears_busy: false,
                                },
                            ),
                        }
                    }
                }
                Ok(None) => {}
                Err(err) => send_event(
                    &tx,
                    &waker,
                    AppEvent::Message {
                        text: err,
                        is_error: true,
                        toast: false,
                        clears_busy: false,
                    },
                ),
            }
        });
}

pub fn spawn_ingest_clipboard(core: Arc<SharedCore>, tx: Sender<AppEvent>, waker: Option<Waker>) {
    std::thread::spawn(move || match ingest_clipboard_sync(&core, true) {
        Ok(snap) => send_event(
            &tx,
            &waker,
            AppEvent::Snapshot {
                payload: snap,
                clears_busy: true,
            },
        ),
        Err(err) => send_event(
            &tx,
            &waker,
            AppEvent::Message {
                text: err,
                is_error: true,
                toast: true,
                clears_busy: true,
            },
        ),
    });
}

pub fn spawn_ingest_paths(
    core: Arc<SharedCore>,
    paths: Vec<PathBuf>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = (|| -> Result<SnapshotPayload, String> {
            let settings = core.with_db(|db| Ok(db.load_settings()))?;
            let (input, skipped) = prepare_paths_ingest(&paths, &settings)?;
            core.with_db(|db| {
                let latest = db.load_settings();
                let item = commit_prepared_item(db, input, &latest)?;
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
                build_snapshot(db, Some(item.id), Some(msg), false, true)
            })
        })();
        match res {
            Ok(snap) => send_event(
                &tx,
                &waker,
                AppEvent::Snapshot {
                    payload: snap,
                    clears_busy: true,
                },
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_export_ai(
    core: Arc<SharedCore>,
    item_ids: Vec<String>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = (|| -> Result<ExportOutcome, String> {
            let (loaded_items, chunk_bytes, max_archive_mb) = core.with_db(|db| {
                let settings = db.load_settings();
                let mut targets = Vec::with_capacity(item_ids.len());
                for id in &item_ids {
                    if let Some(meta) = db.get_item_meta(id)? {
                        let raw_bytes = db.get_item_bytes(&meta.id)?;
                        targets.push(LoadedRelayItem { meta, raw_bytes });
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
                Ok((targets, chunk_bytes, settings.max_archive_mb))
            })?;
            let payload =
                build_outbound_payload_from_loaded(loaded_items, chunk_bytes, max_archive_mb)?;
            let total = payload.parts.len();
            let (first_len, first_chars, parts_for_ui) = if total <= 1 {
                let first = payload.parts.into_iter().next().unwrap_or_default();
                {
                    let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let seq = write_clipboard_text(&first)?;
                    core.last_clip_seq.store(seq, Ordering::SeqCst);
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
                    let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let seq = write_clipboard_text(first)?;
                    core.last_clip_seq.store(seq, Ordering::SeqCst);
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
            Ok(ExportOutcome {
                archive_name: payload.archive_name,
                parts: parts_for_ui,
                status,
            })
        })();
        match res {
            Ok(out) => send_event(&tx, &waker, AppEvent::ExportDone(out)),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_copy_part(
    core: Arc<SharedCore>,
    idx: usize,
    total: usize,
    text: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = {
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            write_clipboard_text(&text).map(|seq| {
                core.last_clip_seq.store(seq, Ordering::SeqCst);
                format!(
                    "已复制第 {}/{} 片 ({})，请到浏览器侧边栏粘贴接收",
                    idx + 1,
                    total,
                    format_bytes(text.len())
                )
            })
        };
        match res {
            Ok(msg) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: msg,
                    is_error: false,
                    toast: true,
                    clears_busy: true,
                },
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_copy_native(
    core: Arc<SharedCore>,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        enum NativeData {
            Image(Vec<u8>, String),
            Text(String, String),
        }
        let res = (|| -> Result<String, String> {
            let (item, raw_bytes, settings) = core.with_db(|db| {
                let item = db
                    .get_item_meta(&item_id)?
                    .ok_or_else(|| "条目不存在".to_string())?;
                let raw_bytes = db.get_item_bytes(&item.id)?;
                let settings = if matches!(item.kind, ItemKind::Image | ItemKind::Text) {
                    None
                } else {
                    Some(db.load_settings())
                };
                Ok((item, raw_bytes, settings))
            })?;
            let data = match item.kind {
                ItemKind::Image => NativeData::Image(
                    raw_bytes,
                    format!("已按原生位图复制 {}", item.title),
                ),
                ItemKind::Text => {
                    let s = String::from_utf8_lossy(&raw_bytes).into_owned();
                    NativeData::Text(s, format!("已按纯文本复制 {}", item.title))
                }
                _ => {
                    let settings = settings.unwrap_or_default();
                    let chunk = if settings.chunk_size_mb == 0 {
                        0
                    } else {
                        settings.chunk_size_mb.saturating_mul(1024 * 1024)
                    };
                    let title = item.title.clone();
                    let payload = build_outbound_payload_from_loaded(
                        vec![LoadedRelayItem {
                            meta: item,
                            raw_bytes,
                        }],
                        chunk,
                        settings.max_archive_mb,
                    )?;
                    if payload.parts.len() > 1 {
                        return Err(format!(
                            "{} 需拆分为 {} 片传输，请点击「复制送入 AI」进入分片接力模式",
                            title,
                            payload.parts.len()
                        ));
                    }
                    let first = payload.parts.first().cloned().unwrap_or_default();
                    NativeData::Text(first, format!("已复制 {} 的传输信封到剪贴板", title))
                }
            };
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            match data {
                NativeData::Image(bytes, status) => {
                    let seq = write_clipboard_png_as_image(&bytes)?;
                    core.last_clip_seq.store(seq, Ordering::SeqCst);
                    Ok(status)
                }
                NativeData::Text(text, status) => {
                    let seq = write_clipboard_text(&text)?;
                    core.last_clip_seq.store(seq, Ordering::SeqCst);
                    Ok(status)
                }
            }
        })();
        match res {
            Ok(msg) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: msg,
                    is_error: false,
                    toast: true,
                    clears_busy: true,
                },
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_save_item(
    core: Arc<SharedCore>,
    item_id: String,
    target: PathBuf,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = (|| -> Result<String, String> {
            let (item, raw_bytes) = core.with_db(|db| {
                let item = db
                    .get_item_meta(&item_id)?
                    .ok_or_else(|| "条目不存在".to_string())?;
                let raw_bytes = db.get_item_bytes(&item.id)?;
                Ok((item, raw_bytes))
            })?;
            let len = save_item_bytes_to_disk(&item, raw_bytes, &target)?;
            Ok(format!("已保存到 {} ({})", target.display(), format_bytes(len)))
        })();
        match res {
            Ok(msg) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: msg,
                    is_error: false,
                    toast: true,
                    clears_busy: true,
                },
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_load_item_detail(
    core: Arc<SharedCore>,
    seq: u64,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| {
            let meta = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            Ok(ItemDetailLoaded {
                seq,
                item_id,
                detail: ItemDetail {
                    manifest: meta.manifest,
                    unchecked_paths: meta.unchecked_paths,
                },
            })
        });
        match res {
            Ok(loaded) => send_event(&tx, &waker, AppEvent::ItemDetail(loaded)),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: false,
                    clears_busy: false,
                },
            ),
        }
    });
}

pub fn spawn_search_items(
    core: Arc<SharedCore>,
    seq: u64,
    query: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| db.search_item_ids(&query));
        match res {
            Ok(matched_ids) => send_event(
                &tx,
                &waker,
                AppEvent::SearchResults(SearchResultsLoaded {
                    seq,
                    query,
                    matched_ids,
                }),
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: false,
                    clears_busy: false,
                },
            ),
        }
    });
}

pub fn spawn_load_preview(
    core: Arc<SharedCore>,
    seq: u64,
    item_id: String,
    entry_path: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = (|| -> Result<PreviewLoaded, String> {
            let blob_ref = core
                .with_db(|db| db.get_item_blob_ref(&item_id))?
                .ok_or_else(|| "条目不存在".to_string())?;
            let loaded = if matches!(blob_ref.kind, ItemKind::Archive | ItemKind::Code) {
                let sha = blob_ref.blob_sha256;
                let cached = core.archive_cache.get_or_load(&sha, || {
                    let raw_bytes = core.with_db(|db| db.get_blob_by_sha256(&sha))?;
                    IndexedZipArchive::new(raw_bytes)
                })?;
                let mut archive = cached.lock().map_err(|_| "归档缓存锁异常".to_string())?;
                archive.extract_preview(blob_ref.kind, &entry_path)?
            } else {
                let raw_bytes =
                    core.with_db(|db| db.get_blob_by_sha256(&blob_ref.blob_sha256))?;
                load_non_archive_preview_from_bytes(blob_ref.kind, raw_bytes, &entry_path)
            };
            if loaded.is_image {
                let decoded = decode_bitmap_from_bytes(&loaded.bytes);
                let (bitmap, image_dims) = match decoded {
                    Some((b, d)) => (Some(b), Some(d)),
                    None => (None, None),
                };
                return Ok(PreviewLoaded {
                    seq,
                    item_id,
                    entry_path,
                    is_image: true,
                    text: String::new(),
                    line_count: 0,
                    bitmap,
                    image_dims,
                    lang: loaded.lang,
                    truncated: false,
                });
            }
            if loaded.is_binary {
                let notice = format!(
                    "二进制文件（{}），不支持文本预览。\n该文件原始字节已无损保存在归档中，发送给 AI 或「另存为」时将原样还原。",
                    loaded.mime
                );
                return Ok(PreviewLoaded {
                    seq,
                    item_id,
                    entry_path: entry_path.clone(),
                    is_image: false,
                    text: notice,
                    line_count: 2,
                    bitmap: None,
                    image_dims: None,
                    lang: "plaintext".to_string(),
                    truncated: false,
                });
            }
            let (raw_text, cut) = truncate_utf8_preview(&loaded.bytes, MAX_TEXT_PREVIEW_BYTES);
            let truncated = loaded.truncated || cut;
            let text = raw_text.replace("\r\n", "\n").replace('\r', "\n");
            let line_count = if text.is_empty() {
                0
            } else {
                text.bytes().filter(|&b| b == b'\n').count() + 1
            };
            Ok(PreviewLoaded {
                seq,
                item_id,
                entry_path,
                is_image: false,
                text,
                line_count,
                bitmap: None,
                image_dims: None,
                lang: loaded.lang,
                truncated,
            })
        })();
        match res {
            Ok(preview) => send_event(&tx, &waker, AppEvent::Preview(preview)),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: false,
                    clears_busy: false,
                },
            ),
        }
    });
}

pub fn spawn_delete_item(
    core: Arc<SharedCore>,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| {
            let deleted_sha = db
                .get_item_blob_ref(&item_id)
                .ok()
                .flatten()
                .map(|r| r.blob_sha256);
            db.delete_item(&item_id)?;
            if let Some(sha) = deleted_sha {
                core.archive_cache.evict_sha256(&sha);
            }
            build_snapshot(db, None, Some("已删除条目".to_string()), false, false)
        });
        match res {
            Ok(snap) => send_event(
                &tx,
                &waker,
                AppEvent::Snapshot {
                    payload: snap,
                    clears_busy: true,
                },
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_clear_unpinned(core: Arc<SharedCore>, tx: Sender<AppEvent>, waker: Option<Waker>) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| {
            let n = db.clear_unpinned()?;
            core.archive_cache.clear();
            build_snapshot(
                db,
                None,
                Some(format!("已清空 {n} 条未置顶记录（已保留所有置顶项）")),
                false,
                true,
            )
        });
        match res {
            Ok(snap) => send_event(
                &tx,
                &waker,
                AppEvent::Snapshot {
                    payload: snap,
                    clears_busy: true,
                },
            ),
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: true,
                },
            ),
        }
    });
}

pub fn spawn_save_settings(
    core: Arc<SharedCore>,
    settings: RelaySettings,
    enforce_retention: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    let save_seq = core.settings_save_seq.fetch_add(1, Ordering::SeqCst) + 1;
    core.set_privacy_filter(ClipboardPrivacyFilter::from_settings(&settings));
    let want_auto = settings.auto_capture;
    let turning_on_auto = want_auto && !core.auto_capture.load(Ordering::SeqCst);
    if !want_auto {
        core.auto_capture.store(false, Ordering::SeqCst);
    }

    std::thread::spawn(move || {
        if turning_on_auto {
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            core.last_clip_seq
                .store(clipboard_sequence_number(), Ordering::SeqCst);
            // Enable auto_capture ONLY after last_clip_seq is synchronized under clip_io_lock
            core.auto_capture.store(true, Ordering::SeqCst);
        }
        let res = core.with_db(|db| {
            let is_latest = core.settings_save_seq.load(Ordering::SeqCst) == save_seq;
            if is_latest {
                db.save_settings(&settings)?;
            }
            if enforce_retention {
                let latest = if is_latest {
                    settings
                } else {
                    db.load_settings()
                };
                let evicted = db.enforce_retention(latest.max_items, latest.max_total_mb)?;
                if evicted > 0 {
                    core.archive_cache.clear();
                    return build_snapshot(db, None, None, false, false).map(Some);
                }
            }
            Ok(None)
        });
        match res {
            Ok(Some(snap)) => send_event(
                &tx,
                &waker,
                AppEvent::Snapshot {
                    payload: snap,
                    clears_busy: false,
                },
            ),
            Ok(None) => {}
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: true,
                    clears_busy: false,
                },
            ),
        }
    });
}

pub fn persist_pinned_async(
    core: Arc<SharedCore>,
    item_id: String,
    pinned: bool,
    prev_pinned: bool,
    seq: u64,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| match db.set_pinned(&item_id, pinned) {
            Ok(()) => Ok(None),
            Err(err) => {
                let msg = format!("更新置顶状态失败: {err}");
                match build_snapshot(db, None, Some(msg.clone()), true, true) {
                    Ok(snap) => Ok(Some(snap)),
                    Err(_) => Err(msg),
                }
            }
        });
        match res {
            Ok(Some(snap)) => send_event(
                &tx,
                &waker,
                AppEvent::Snapshot {
                    payload: snap,
                    clears_busy: false,
                },
            ),
            Ok(None) => {}
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::RollbackPinned {
                    item_id,
                    pinned: prev_pinned,
                    seq,
                    error: err,
                },
            ),
        }
    });
}

pub fn persist_unchecked_async(
    core: Arc<SharedCore>,
    item_id: String,
    unchecked: Vec<String>,
    prev_unchecked: Vec<String>,
    seq: u64,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| match db.set_unchecked_paths(&item_id, &unchecked) {
            Ok(()) => Ok(None),
            Err(err) => {
                let msg = format!("保存文件勾选状态失败: {err}");
                let authoritative = db
                    .get_item_meta(&item_id)
                    .ok()
                    .flatten()
                    .map(|meta| meta.unchecked_paths)
                    .unwrap_or_else(|| prev_unchecked.clone());
                Ok(Some((authoritative, msg)))
            }
        });
        match res {
            Ok(Some((authoritative, err))) => send_event(
                &tx,
                &waker,
                AppEvent::RollbackUnchecked {
                    item_id,
                    unchecked: authoritative,
                    seq,
                    error: err,
                },
            ),
            Ok(None) => {}
            Err(err) => send_event(
                &tx,
                &waker,
                AppEvent::RollbackUnchecked {
                    item_id,
                    unchecked: prev_unchecked,
                    seq,
                    error: err,
                },
            ),
        }
    });
}

/// Handle an IDE direct-push request over the per-user Windows Named Pipe without touching the clipboard.
pub fn handle_ingest_pipe_request(
    core: &Arc<SharedCore>,
    req: IngestPipeRequest,
    tx: &Sender<AppEvent>,
    shared_waker: &Arc<Mutex<Option<Waker>>>,
) -> IngestPipeResponse {
    if core.shutting_down.load(Ordering::SeqCst) {
        return IngestPipeResponse::err("ClipRelay 正在退出");
    }

    let settings = match core.with_db(|db| Ok(db.load_settings())) {
        Ok(s) => s,
        Err(e) => return IngestPipeResponse::err(e),
    };

    let (input, source_tag, skipped) = match req {
        IngestPipeRequest::Ping => return IngestPipeResponse::pong(),
        IngestPipeRequest::IngestPaths {
            paths,
            dirty_overrides,
            title,
            source,
        } => {
            let path_bufs: Vec<PathBuf> = paths
                .into_iter()
                .map(|p| PathBuf::from(p.trim()))
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            if path_bufs.is_empty() {
                return IngestPipeResponse::err("直推路径列表为空");
            }
            match prepare_paths_ingest_with_overrides(
                &path_bufs,
                &dirty_overrides,
                title.as_deref(),
                &settings,
            ) {
                Ok((inp, skip)) => (inp, source.unwrap_or_else(|| "IDE".to_string()), skip),
                Err(e) => return IngestPipeResponse::err(e),
            }
        }
        IngestPipeRequest::IngestText {
            text,
            title,
            source,
        } => {
            let mut local_ra = ArchiveReassembler::default();
            match prepare_text_ingest(&mut local_ra, text, &settings) {
                Ok(PreparedTextIngest::Ready(mut inp)) => {
                    if let Some(custom_title) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        inp.title = custom_title.to_string();
                    }
                    (inp, source.unwrap_or_else(|| "IDE".to_string()), 0)
                }
                Ok(PreparedTextIngest::PartialPart { .. }) => {
                    return IngestPipeResponse::err("直推文本不应为不完整分片")
                }
                Err(e) => return IngestPipeResponse::err(e),
            }
        }
        IngestPipeRequest::IngestEntries {
            title,
            entries,
            source,
        } => {
            let decoded = match decode_pipe_entries(entries) {
                Ok(v) => v,
                Err(e) => return IngestPipeResponse::err(e),
            };
            match prepare_entries_ingest(&title, decoded, &settings) {
                Ok(inp) => (inp, source.unwrap_or_else(|| "IDE".to_string()), 0),
                Err(e) => return IngestPipeResponse::err(e),
            }
        }
    };

    let commit_res = core.with_db(|db| {
        let latest = db.load_settings();
        let item = commit_prepared_item(db, input, &latest)?;
        let msg = format!(
            "已接收 {} 直推：{} ({} 文件 · {} · ~{} tokens){}",
            source_tag,
            item.title,
            item.file_count,
            format_bytes(item.raw_size),
            format_tokens(item.estimated_tokens),
            if skipped > 0 {
                format!(" · 跳过 {skipped} 个不可读项")
            } else {
                String::new()
            }
        );
        let snap = build_snapshot(db, Some(item.id.clone()), Some(msg), false, true)?;
        Ok((item, snap))
    });

    match commit_res {
        Ok((item, snap)) => {
            let _ = tx.send(AppEvent::Snapshot {
                payload: snap,
                clears_busy: false,
            });
            if let Ok(slot) = shared_waker.lock() {
                if let Some(w) = slot.as_ref() {
                    w.wake();
                }
            }
            IngestPipeResponse::stored(
                item.id,
                item.title,
                item.file_count,
                item.raw_size,
                item.estimated_tokens,
            )
        }
        Err(e) => IngestPipeResponse::err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_core::ingest::encode_rgba_to_png;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn worker_ingest_save_preview_run_off_lock_and_handle_stale_items() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("worker_test.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);

        // Seed an initial text item to pin concurrently
        let initial_snap = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text("initial note".to_string()),
            false,
        )
        .expect("seed text");
        let initial_id = initial_snap.select_id.expect("initial id");

        // Build a multi-file folder including a small PNG
        let folder = tmp.path().join("proj");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            rgba.extend_from_slice(&[10, 120, 220, 255]);
        }
        let png = encode_rgba_to_png(16, 16, rgba).expect("png");
        std::fs::write(folder.join("logo.png"), &png).unwrap();
        for i in 0..8 {
            let body = format!("// file {i}\n{}", "const x = 123456789;\n".repeat(4000));
            std::fs::write(folder.join(format!("src/f_{i}.ts")), body).unwrap();
        }

        // Spawn heavy folder ingest and run fast pin updates concurrently
        let (tx, rx) = mpsc::channel();
        spawn_ingest_paths(Arc::clone(&core), vec![folder], tx.clone(), None);

        let mut concurrent_pins = 0usize;
        let deadline = Instant::now() + Duration::from_secs(10);
        let ingested_id = loop {
            if let Ok(ev) = rx.try_recv() {
                match ev {
                    AppEvent::Snapshot { payload, .. } => {
                        break payload.select_id.expect("ingested item id");
                    }
                    AppEvent::Message { text, is_error, .. } if is_error => {
                        panic!("spawn_ingest_paths failed: {text}");
                    }
                    _ => {}
                }
            }
            core.with_db(|db| db.set_pinned(&initial_id, concurrent_pins % 2 == 0))
                .expect("concurrent pin");
            concurrent_pins += 1;
            assert!(Instant::now() < deadline, "timed out waiting for ingest");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(concurrent_pins > 0);

        // Save ingested archive to disk off-lock
        let save_target = tmp.path().join("saved.zip");
        spawn_save_item(
            Arc::clone(&core),
            ingested_id.clone(),
            save_target.clone(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("save event") {
            AppEvent::Message { is_error, .. } => assert!(!is_error),
            _ => panic!("expected Message event from spawn_save_item"),
        }
        assert!(save_target.exists());

        // Load image preview off-lock (including decode_bitmap_from_bytes)
        spawn_load_preview(
            Arc::clone(&core),
            1,
            ingested_id.clone(),
            "proj/logo.png".to_string(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("preview event") {
            AppEvent::Preview(p) => {
                assert!(p.is_image);
                assert_eq!(p.image_dims, Some((16, 16)));
                assert!(p.bitmap.is_some());
            }
            AppEvent::Message { text, .. } => panic!("preview failed: {text}"),
            _ => panic!("expected Preview event"),
        }

        // Delete item and verify stale-item race returns missing-item error cleanly
        core.with_db(|db| db.delete_item(&ingested_id))
            .expect("delete item");
        spawn_save_item(
            Arc::clone(&core),
            ingested_id.clone(),
            tmp.path().join("stale.zip"),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("stale save") {
            AppEvent::Message { text, is_error, .. } => {
                assert!(is_error);
                assert!(text.contains("条目不存在"), "unexpected error: {text}");
            }
            _ => panic!("expected error Message for stale save"),
        }

        spawn_load_preview(
            Arc::clone(&core),
            2,
            ingested_id,
            "proj/logo.png".to_string(),
            tx,
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stale preview")
        {
            AppEvent::Message { text, is_error, .. } => {
                assert!(is_error);
                assert!(text.contains("条目不存在"), "unexpected error: {text}");
            }
            _ => panic!("expected error Message for stale preview"),
        }
    }

    #[test]
    fn auto_capture_skips_sensitive_clips_advances_seq_and_preserves_manual_capture() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("privacy_worker_test.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, true);
        core.last_clip_seq.store(10, Ordering::SeqCst);

        // 1. Sensitive clip on auto-capture: must NOT read clipboard, MUST advance last_clip_seq
        let mut read_called = false;
        let skipped = read_clipboard_locked_with(
            &core,
            true,
            || 11,
            |filter| {
                assert!(filter.respect_privacy_formats);
                true
            },
            || {
                read_called = true;
                Ok(ClipboardPayload::Text("top-secret-password".to_string()))
            },
        )
        .expect("skip ok");
        assert!(skipped.is_none());
        assert!(!read_called, "sensitive clipboard payload must never be read");
        assert_eq!(core.last_clip_seq.load(Ordering::SeqCst), 11);

        // 2. Polling same sequence 11 again does not re-evaluate skip or read clipboard
        let mut skip_called = false;
        let repeated = read_clipboard_locked_with(
            &core,
            true,
            || 11,
            |_| {
                skip_called = true;
                true
            },
            || {
                read_called = true;
                Ok(ClipboardPayload::Text("should-not-read".to_string()))
            },
        )
        .expect("repeat ok");
        assert!(repeated.is_none());
        assert!(!skip_called);
        assert!(!read_called);

        // 3. Next non-sensitive clip (seq 12) resumes normal capture
        let captured = read_clipboard_locked_with(
            &core,
            true,
            || 12,
            |_| false,
            || Ok(ClipboardPayload::Text("normal note".to_string())),
        )
        .expect("capture ok");
        match captured {
            Some(ClipboardPayload::Text(t)) => assert_eq!(t, "normal note"),
            other => panic!("expected Text payload, got {other:?}"),
        }
        assert_eq!(core.last_clip_seq.load(Ordering::SeqCst), 12);

        // 4. Manual capture (only_if_changed = false) bypasses privacy filter
        let mut manual_skip_called = false;
        let manual = read_clipboard_locked_with(
            &core,
            false,
            || 12,
            |_| {
                manual_skip_called = true;
                true
            },
            || Ok(ClipboardPayload::Text("explicit manual copy".to_string())),
        )
        .expect("manual ok");
        assert!(!manual_skip_called);
        match manual {
            Some(ClipboardPayload::Text(t)) => assert_eq!(t, "explicit manual copy"),
            other => panic!("expected manual Text payload, got {other:?}"),
        }

        // 5. spawn_save_settings updates live privacy_filter immediately without restarting
        //    and monotonic settings_save_seq prevents older writes from clobbering newer ones.
        let (tx, _rx) = mpsc::channel();
        let mut stale_settings = RelaySettings::default();
        stale_settings.excluded_apps = vec!["stale-vault.exe".to_string()];

        let mut final_settings = RelaySettings::default();
        final_settings.respect_privacy_formats = false;
        final_settings.excluded_apps = vec!["myvault.exe".to_string()];

        // Hold DB lock while spawning both saves so both threads queue behind the mutex;
        // once released, the stale save must see a newer settings_save_seq and skip writing.
        {
            let _hold_db = core.db.lock().expect("lock db");
            spawn_save_settings(Arc::clone(&core), stale_settings, false, tx.clone(), None);
            spawn_save_settings(Arc::clone(&core), final_settings, false, tx, None);
        }

        let live = core.privacy_filter();
        assert!(!live.respect_privacy_formats);
        assert_eq!(live.excluded_apps, vec!["myvault.exe".to_string()]);

        // Wait briefly for spawned threads to complete and verify SQLite has the latest settings
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let persisted = core.with_db(|db| Ok(db.load_settings())).expect("load");
            if !persisted.respect_privacy_formats
                && persisted.excluded_apps == vec!["myvault.exe".to_string()]
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for latest settings to persist: {persisted:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // Give any straggling stale thread a moment and confirm it did not overwrite newer settings
        std::thread::sleep(Duration::from_millis(40));
        let persisted = core.with_db(|db| Ok(db.load_settings())).expect("load");
        assert!(!persisted.respect_privacy_formats);
        assert_eq!(persisted.excluded_apps, vec!["myvault.exe".to_string()]);
    }

    #[test]
    fn spawn_load_preview_caches_active_archive_and_evicts_on_delete_and_clear() {
        use relay_core::protocol::ActiveArchiveCacheStats;
        use std::sync::mpsc;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cache_worker.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);

        let folder = tmp.path().join("bundle");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        for i in 0..10 {
            std::fs::write(
                folder.join(format!("src/file_{i}.rs")),
                format!("pub fn f_{i}() -> usize {{ {i} }}\n"),
            )
            .unwrap();
        }

        let (tx, rx) = mpsc::channel();
        spawn_ingest_paths(Arc::clone(&core), vec![folder.clone()], tx.clone(), None);
        let item_id = match rx.recv_timeout(Duration::from_secs(5)).expect("ingest") {
            AppEvent::Snapshot { payload, .. } => payload.select_id.expect("item id"),
            _ => panic!("expected Snapshot event"),
        };

        // 10 different file previews in the same archive -> 1 miss + 9 cache hits
        for i in 0..10 {
            spawn_load_preview(
                Arc::clone(&core),
                (i + 1) as u64,
                item_id.clone(),
                format!("bundle/src/file_{i}.rs"),
                tx.clone(),
                None,
            );
            match rx.recv_timeout(Duration::from_secs(5)).expect("preview") {
                AppEvent::Preview(p) => {
                    assert!(p.text.contains(&format!("f_{i}()")));
                }
                AppEvent::Message { text, .. } => panic!("preview {i} failed: {text}"),
                _ => panic!("expected Preview"),
            }
        }
        assert_eq!(
            core.archive_cache.stats(),
            ActiveArchiveCacheStats { hits: 9, misses: 1 }
        );
        assert!(core.archive_cache.cached_bytes() > 0);

        // Deleting the item evicts its cached archive buffer
        spawn_delete_item(Arc::clone(&core), item_id, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("delete") {
            AppEvent::Snapshot { .. } => {}
            _ => panic!("expected Snapshot after delete"),
        }
        assert!(core.archive_cache.cached_sha256().is_none());
        assert_eq!(core.archive_cache.cached_bytes(), 0);

        // Re-ingest, warm cache, and verify spawn_clear_unpinned clears cache
        spawn_ingest_paths(Arc::clone(&core), vec![folder], tx.clone(), None);
        let item_id_2 = match rx.recv_timeout(Duration::from_secs(5)).expect("re-ingest") {
            AppEvent::Snapshot { payload, .. } => payload.select_id.expect("item id 2"),
            _ => panic!("expected Snapshot"),
        };
        spawn_load_preview(
            Arc::clone(&core),
            11,
            item_id_2,
            "bundle/src/file_0.rs".to_string(),
            tx.clone(),
            None,
        );
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("preview 2");
        assert!(core.archive_cache.cached_sha256().is_some());

        spawn_clear_unpinned(Arc::clone(&core), tx, None);
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("clear");
        assert!(core.archive_cache.cached_sha256().is_none());
        assert_eq!(core.archive_cache.cached_bytes(), 0);
    }

    #[test]
    fn spawn_load_preview_coalesces_concurrent_misses_for_same_archive() {
        use relay_core::protocol::ActiveArchiveCacheStats;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("concurrent_worker.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);

        let folder = tmp.path().join("burst");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        for i in 0..8 {
            std::fs::write(
                folder.join(format!("src/m_{i}.rs")),
                format!("pub const V_{i}: usize = {i};\n{}", "// pad\n".repeat(200)),
            )
            .unwrap();
        }

        let (tx, rx) = mpsc::channel();
        spawn_ingest_paths(Arc::clone(&core), vec![folder], tx.clone(), None);
        let item_id = match rx.recv_timeout(Duration::from_secs(5)).expect("ingest") {
            AppEvent::Snapshot { payload, .. } => payload.select_id.expect("item id"),
            _ => panic!("expected Snapshot"),
        };

        // Fire 8 concurrent preview requests against a cold cache for the same archive
        for i in 0..8 {
            spawn_load_preview(
                Arc::clone(&core),
                (i + 1) as u64,
                item_id.clone(),
                format!("burst/src/m_{i}.rs"),
                tx.clone(),
                None,
            );
        }
        let mut received = 0usize;
        for _ in 0..8 {
            match rx.recv_timeout(Duration::from_secs(5)).expect("preview") {
                AppEvent::Preview(p) => {
                    assert!(p.text.contains("pub const V_"));
                    received += 1;
                }
                AppEvent::Message { text, .. } => panic!("concurrent preview failed: {text}"),
                _ => panic!("expected Preview"),
            }
        }
        assert_eq!(received, 8);
        assert_eq!(
            core.archive_cache.stats(),
            ActiveArchiveCacheStats { hits: 7, misses: 1 }
        );
    }
}
