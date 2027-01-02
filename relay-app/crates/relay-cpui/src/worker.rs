use cpui::{Bitmap, Waker};
use relay_core::clipboard::{
    clipboard_sequence_number, read_system_clipboard, should_skip_auto_capture,
    write_clipboard_png_as_image, write_clipboard_text, ClipboardPayload, ClipboardPrivacyFilter,
};
use relay_core::ingest::{
    apply_redacted_manifest_view, build_outbound_payload_from_loaded,
    collect_redaction_auto_recheck_paths, commit_prepared_item, is_plain_text_excluded,
    load_non_archive_preview_from_bytes, prepare_clipboard_image_ingest, prepare_entries_ingest,
    prepare_paths_ingest, prepare_paths_ingest_with_overrides, prepare_text_ingest,
    redact_loaded_item, save_item_bytes_to_disk, LoadedRelayItem, PreparedTextIngest,
    MAX_TEXT_PREVIEW_BYTES,
};
use relay_core::ingest_pipe::{
    decode_pipe_entries, IngestPipeRequest, IngestPipeResponse, IngestPipeServer, IngestPipeStatus,
};
use relay_core::protocol::{
    format_bytes, format_tokens, truncate_utf8_preview, ActiveArchiveCache, ArchiveEntryMeta,
    ArchiveReassembler, IndexedZipArchive,
};
use relay_core::secret_scanner::redact_secrets_in_text;
use relay_core::storage::{
    ItemKind, RelayDb, RelayItemMeta, RelayItemSummary, RelaySettings, StorageStats,
};
use relay_ui_common::decode_bitmap_from_bytes;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct RedactionAutoRecheckState {
    /// Content-secret paths that were excluded in `relay.db` when redaction was enabled.
    /// Never pruned until redaction is disabled or the item is removed, so toggling checkboxes
    /// in redacted mode can never weaken `relay.db`'s default secret exclusion.
    pub db_protected: Vec<String>,
    /// Subset of `db_protected` currently auto-rechecked in the active redacted UI session
    /// (`db_protected \ ui_unchecked`).
    pub active_rechecked: Vec<String>,
}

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
    /// Export-time opt-in redaction flags by item ID (zero blob memory overhead).
    pub redacted_items: Mutex<HashSet<String>>,
    /// Session-only plain-text false-positive override flags by item ID (NEVER persisted to relay.db).
    /// Mutually exclusive with `redacted_items`.
    pub plain_text_override_items: Mutex<HashSet<String>>,
    /// Per-item redaction auto-recheck tracking separating immutable `db_protected` paths
    /// from the current session's `active_rechecked` UI overlay.
    pub auto_rechecked_by_redaction: Mutex<HashMap<String, RedactionAutoRecheckState>>,
    /// Monotonic per-item write sequence for `persist_unchecked_async` so out-of-order
    /// worker threads cannot overwrite a newer checkbox edit with an older snapshot.
    pub unchecked_write_seq: Mutex<HashMap<String, u64>>,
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
            redacted_items: Mutex::new(HashSet::new()),
            plain_text_override_items: Mutex::new(HashSet::new()),
            auto_rechecked_by_redaction: Mutex::new(HashMap::new()),
            unchecked_write_seq: Mutex::new(HashMap::new()),
        })
    }

    pub fn is_item_redacted(&self, item_id: &str) -> bool {
        self.redacted_items
            .lock()
            .ok()
            .map(|set| set.contains(item_id))
            .unwrap_or(false)
    }

    pub fn set_item_redacted(&self, item_id: &str, enabled: bool) {
        if let Ok(mut set) = self.redacted_items.lock() {
            if enabled {
                set.insert(item_id.to_string());
            } else {
                set.remove(item_id);
            }
        }
        if enabled {
            if let Ok(mut overrides) = self.plain_text_override_items.lock() {
                overrides.remove(item_id);
            }
        }
    }

    pub fn is_plain_text_overridden(&self, item_id: &str) -> bool {
        self.plain_text_override_items
            .lock()
            .ok()
            .map(|set| set.contains(item_id))
            .unwrap_or(false)
    }

    pub fn set_plain_text_overridden(&self, item_id: &str, enabled: bool) {
        if let Ok(mut overrides) = self.plain_text_override_items.lock() {
            if enabled {
                overrides.insert(item_id.to_string());
            } else {
                overrides.remove(item_id);
            }
        }
        if enabled {
            if let Ok(mut redacted) = self.redacted_items.lock() {
                redacted.remove(item_id);
            }
            if let Ok(mut map) = self.auto_rechecked_by_redaction.lock() {
                map.remove(item_id);
            }
        }
    }

    pub fn remove_redacted_item(&self, item_id: &str) {
        if let Ok(mut set) = self.redacted_items.lock() {
            set.remove(item_id);
        }
        if let Ok(mut overrides) = self.plain_text_override_items.lock() {
            overrides.remove(item_id);
        }
        if let Ok(mut map) = self.auto_rechecked_by_redaction.lock() {
            map.remove(item_id);
        }
        if let Ok(mut map) = self.unchecked_write_seq.lock() {
            map.remove(item_id);
        }
    }

    pub fn retain_redacted_items(&self, valid_ids: &HashSet<String>) {
        if let Ok(mut set) = self.redacted_items.lock() {
            set.retain(|id| valid_ids.contains(id));
        }
        if let Ok(mut overrides) = self.plain_text_override_items.lock() {
            overrides.retain(|id| valid_ids.contains(id));
        }
        if let Ok(mut map) = self.auto_rechecked_by_redaction.lock() {
            map.retain(|id, _| valid_ids.contains(id));
        }
        if let Ok(mut map) = self.unchecked_write_seq.lock() {
            map.retain(|id, _| valid_ids.contains(id));
        }
    }

    pub fn record_auto_rechecked_paths(&self, item_id: &str, paths: Vec<String>) {
        if let Ok(mut map) = self.auto_rechecked_by_redaction.lock() {
            if paths.is_empty() {
                map.remove(item_id);
            } else {
                map.insert(
                    item_id.to_string(),
                    RedactionAutoRecheckState {
                        db_protected: paths.clone(),
                        active_rechecked: paths,
                    },
                );
            }
        }
    }

    pub fn take_auto_rechecked_paths(&self, item_id: &str) -> Vec<String> {
        self.auto_rechecked_by_redaction
            .lock()
            .ok()
            .and_then(|mut map| map.remove(item_id))
            .map(|state| state.db_protected)
            .unwrap_or_default()
    }

    /// Updates `active_rechecked = db_protected \ ui_unchecked` for the current redacted
    /// session while keeping `db_protected` intact until redaction is disabled or the item
    /// is removed.
    pub fn sync_active_rechecked_paths(&self, item_id: &str, ui_unchecked: &[String]) {
        if !self.is_item_redacted(item_id) {
            return;
        }
        let unchecked_set: HashSet<&str> = ui_unchecked.iter().map(String::as_str).collect();
        if let Ok(mut map) = self.auto_rechecked_by_redaction.lock() {
            if let Some(state) = map.get_mut(item_id) {
                state.active_rechecked = state
                    .db_protected
                    .iter()
                    .filter(|p| !unchecked_set.contains(p.as_str()))
                    .cloned()
                    .collect();
            }
        }
    }

    pub fn next_unchecked_write_seq(&self, item_id: &str) -> u64 {
        let mut map = self
            .unchecked_write_seq
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(item_id.to_string()).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }

    pub fn is_latest_unchecked_write_seq(&self, item_id: &str, seq: u64) -> bool {
        self.unchecked_write_seq
            .lock()
            .ok()
            .and_then(|map| map.get(item_id).copied())
            .map(|latest| latest == seq)
            .unwrap_or(true)
    }

    /// Computes the effective in-memory `unchecked_paths` view by applying
    /// session-only plain-text overrides or subtracting `active_rechecked` paths
    /// from the authoritative DB list. `relay.db` itself is never weakened.
    pub fn effective_unchecked_paths(&self, item_id: &str, db_unchecked: &[String]) -> Vec<String> {
        if self.is_plain_text_overridden(item_id) {
            return Vec::new();
        }
        if !self.is_item_redacted(item_id) {
            return db_unchecked.to_vec();
        }
        let active_rechecked = self
            .auto_rechecked_by_redaction
            .lock()
            .ok()
            .and_then(|map| map.get(item_id).map(|s| s.active_rechecked.clone()))
            .unwrap_or_default();
        if active_rechecked.is_empty() {
            return db_unchecked.to_vec();
        }
        let recheck_set: HashSet<&str> = active_rechecked.iter().map(String::as_str).collect();
        db_unchecked
            .iter()
            .filter(|p| !recheck_set.contains(p.as_str()))
            .cloned()
            .collect()
    }

    /// Merges immutable `db_protected` secret paths back into `ui_unchecked`
    /// before persisting a user's manual checkbox change to `relay.db`, ensuring
    /// default-excluded secret paths stay protected in SQLite even if the user
    /// unchecks and re-checks them while redaction is active.
    pub fn merge_auto_rechecked_for_db_persist(
        &self,
        item_id: &str,
        ui_unchecked: &[String],
    ) -> Vec<String> {
        let mut db_unchecked = ui_unchecked.to_vec();
        if !self.is_item_redacted(item_id) {
            return db_unchecked;
        }
        let db_protected = self
            .auto_rechecked_by_redaction
            .lock()
            .ok()
            .and_then(|map| map.get(item_id).map(|s| s.db_protected.clone()))
            .unwrap_or_default();
        if db_protected.is_empty() {
            return db_unchecked;
        }
        let mut existing: HashSet<String> = db_unchecked.iter().cloned().collect();
        for p in db_protected {
            if existing.insert(p.clone()) {
                db_unchecked.push(p);
            }
        }
        db_unchecked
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundIngestNotice {
    pub item_id: String,
    pub title: String,
    pub source: String,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotPayload {
    pub items: Vec<RelayItemSummary>,
    pub stats: StorageStats,
    pub select_id: Option<String>,
    pub background_ingest: Option<BackgroundIngestNotice>,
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
    pub direct_paste: bool,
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
    ItemDetailFailed {
        seq: u64,
        item_id: String,
        error: String,
    },
    ItemRedactionUpdated {
        item_id: String,
        detail: ItemDetail,
        enabled: bool,
        redacted_count: usize,
    },
    ItemPlainTextOverrideUpdated {
        item_id: String,
        detail: ItemDetail,
        enabled: bool,
    },
    BatchRedactionUpdated {
        updated: Vec<(String, ItemDetail)>,
        redacted_count: usize,
    },
    SearchResults(SearchResultsLoaded),
    ExportDone(ExportOutcome),
    NativeCopyDone {
        status: String,
        direct_paste: bool,
    },
    Preview(PreviewLoaded),
    FullTextForEditLoaded {
        seq: u64,
        item_id: String,
        text: String,
    },
    FullTextForEditUnavailable {
        seq: u64,
        item_id: String,
        reason: String,
    },
    FullTextForEditFailed {
        seq: u64,
        item_id: String,
        error: String,
    },
    ItemEdited {
        seq: u64,
        payload: SnapshotPayload,
        item_id: String,
        detail: ItemDetail,
        reload_preview: bool,
    },
    ItemEditFailed {
        seq: u64,
        item_id: String,
        error: String,
    },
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
    IngestPipeStatusChanged,
    IngestPipeRestarted {
        server: IngestPipeServer,
        status: IngestPipeStatus,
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
        background_ingest: None,
        status,
        is_error,
        toast,
    })
}

fn build_snapshot_and_sync_core(
    core: &SharedCore,
    db: &RelayDb,
    select_id: Option<String>,
    status: Option<String>,
    is_error: bool,
    toast: bool,
) -> Result<SnapshotPayload, String> {
    let snap = build_snapshot(db, select_id, status, is_error, toast)?;
    let remaining_ids: HashSet<String> = snap.items.iter().map(|it| it.id.clone()).collect();
    core.retain_redacted_items(&remaining_ids);
    Ok(snap)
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
                build_snapshot_and_sync_core(core, db, Some(item.id), Some(msg), false, toast)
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
                build_snapshot_and_sync_core(core, db, Some(item.id), Some(msg), false, toast)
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
                    build_snapshot_and_sync_core(core, db, Some(item.id), Some(msg), false, toast)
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

fn send_error(
    tx: &Sender<AppEvent>,
    waker: &Option<Waker>,
    text: String,
    toast: bool,
    clears_busy: bool,
) {
    send_event(
        tx,
        waker,
        AppEvent::Message {
            text,
            is_error: true,
            toast,
            clears_busy,
        },
    );
}

fn send_snapshot(
    tx: &Sender<AppEvent>,
    waker: &Option<Waker>,
    payload: SnapshotPayload,
    clears_busy: bool,
) {
    send_event(tx, waker, AppEvent::Snapshot { payload, clears_busy });
}

fn spawn_result_worker<W>(
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
    error_toast: bool,
    error_clears_busy: bool,
    work: W,
) where
    W: FnOnce() -> Result<AppEvent, String> + Send + 'static,
{
    std::thread::spawn(move || match work() {
        Ok(event) => send_event(&tx, &waker, event),
        Err(err) => send_error(&tx, &waker, err, error_toast, error_clears_busy),
    });
}

fn spawn_snapshot_worker<W>(tx: Sender<AppEvent>, waker: Option<Waker>, work: W)
where
    W: FnOnce() -> Result<SnapshotPayload, String> + Send + 'static,
{
    spawn_result_worker(tx, waker, true, true, move || {
        work().map(|payload| AppEvent::Snapshot {
            payload,
            clears_busy: true,
        })
    });
}

fn spawn_status_worker<W>(tx: Sender<AppEvent>, waker: Option<Waker>, work: W)
where
    W: FnOnce() -> Result<String, String> + Send + 'static,
{
    spawn_result_worker(tx, waker, true, true, move || {
        work().map(|text| AppEvent::Message {
            text,
            is_error: false,
            toast: true,
            clears_busy: true,
        })
    });
}

fn chunk_size_bytes(chunk_size_mb: usize) -> usize {
    chunk_size_mb.saturating_mul(1024 * 1024)
}

fn maybe_redact_loaded_item(
    core: &SharedCore,
    item: &mut LoadedRelayItem,
) -> Result<(), String> {
    item.meta.unchecked_paths =
        core.effective_unchecked_paths(&item.meta.id, &item.meta.unchecked_paths);
    if core.is_item_redacted(&item.meta.id) {
        let (redacted, _) = redact_loaded_item(item)?;
        *item = redacted;
    }
    Ok(())
}

fn write_clipboard_locked<F>(core: &SharedCore, write_fn: F) -> Result<(), String>
where
    F: FnOnce() -> Result<u32, String>,
{
    let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
    let seq = write_fn()?;
    core.last_clip_seq.store(seq, Ordering::SeqCst);
    Ok(())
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
                            Ok(snap) => send_snapshot(&tx, &waker, snap, false),
                            Err(err) => send_error(&tx, &waker, err, true, false),
                        }
                    }
                }
                Ok(None) => {}
                Err(err) => send_error(&tx, &waker, err, false, false),
            }
        });
}

pub fn spawn_ingest_clipboard(core: Arc<SharedCore>, tx: Sender<AppEvent>, waker: Option<Waker>) {
    spawn_snapshot_worker(tx, waker, move || ingest_clipboard_sync(&core, true));
}

pub fn spawn_ingest_paths(
    core: Arc<SharedCore>,
    paths: Vec<PathBuf>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_snapshot_worker(tx, waker, move || {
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
            build_snapshot_and_sync_core(&core, db, Some(item.id), Some(msg), false, true)
        })
    });
}

fn prepare_export_payload(
    core: &SharedCore,
    item_ids: &[String],
) -> Result<relay_core::ingest::OutboundRelayPayload, String> {
    let (mut loaded_items, chunk_bytes, max_archive_mb) = core.with_db(|db| {
        let settings = db.load_settings();
        let mut targets = Vec::with_capacity(item_ids.len());
        for id in item_ids {
            if let Some(meta) = db.get_item_meta(id)? {
                let raw_bytes = db.get_item_bytes(&meta.id)?;
                targets.push(LoadedRelayItem { meta, raw_bytes });
            }
        }
        if targets.is_empty() {
            return Err("未找到要导出的条目".to_string());
        }
        let chunk_bytes = chunk_size_bytes(settings.chunk_size_mb);
        Ok((targets, chunk_bytes, settings.max_archive_mb))
    })?;
    for item in &mut loaded_items {
        maybe_redact_loaded_item(core, item)?;
    }
    build_outbound_payload_from_loaded(loaded_items, chunk_bytes, max_archive_mb)
}

pub fn spawn_export_ai(
    core: Arc<SharedCore>,
    item_ids: Vec<String>,
    direct_paste: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_result_worker(tx, waker, true, true, move || {
        let payload = prepare_export_payload(&core, &item_ids)?;
        let total = payload.parts.len();
        let (first_len, first_chars, parts_for_ui) = if total <= 1 {
            let first = payload.parts.into_iter().next().unwrap_or_default();
            write_clipboard_locked(&core, || write_clipboard_text(&first))?;
            let len = first.len();
            let chars = if payload.is_plain_text {
                first.chars().count()
            } else {
                0
            };
            (len, chars, Vec::new())
        } else {
            let first = &payload.parts[0];
            write_clipboard_locked(&core, || write_clipboard_text(first))?;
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
        Ok(AppEvent::ExportDone(ExportOutcome {
            archive_name: payload.archive_name,
            parts: parts_for_ui,
            status,
            direct_paste,
        }))
    });
}

pub fn spawn_copy_text(
    core: Arc<SharedCore>,
    text: String,
    success_msg: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = {
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            write_clipboard_text(&text).map(|seq| {
                core.last_clip_seq.store(seq, Ordering::SeqCst);
                success_msg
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
    spawn_status_worker(tx, waker, move || {
        write_clipboard_locked(&core, || write_clipboard_text(&text))?;
        Ok(format!(
            "已复制第 {}/{} 片 ({})，请到浏览器侧边栏粘贴接收",
            idx + 1,
            total,
            format_bytes(text.len())
        ))
    });
}

enum NativeCopyData {
    Image(Vec<u8>, String),
    Text(String, String),
}

fn prepare_native_copy_data(core: &SharedCore, item_id: &str) -> Result<NativeCopyData, String> {
    let (mut loaded, settings) = core.with_db(|db| {
        let meta = db
            .get_item_meta(item_id)?
            .ok_or_else(|| "条目不存在".to_string())?;
        let raw_bytes = db.get_item_bytes(&meta.id)?;
        let settings = if matches!(meta.kind, ItemKind::Image | ItemKind::Text) {
            None
        } else {
            Some(db.load_settings())
        };
        Ok((LoadedRelayItem { meta, raw_bytes }, settings))
    })?;
    maybe_redact_loaded_item(core, &mut loaded)?;
    match loaded.meta.kind {
        ItemKind::Image => Ok(NativeCopyData::Image(
            loaded.raw_bytes,
            format!("已按原生位图复制 {}", loaded.meta.title),
        )),
        ItemKind::Text => {
            if is_plain_text_excluded(&loaded.meta) {
                return Err(
                    "当前纯文本包含敏感密钥且已被默认排除，请先点击「一键脱敏」或「允许原样导出」后再复制"
                        .to_string(),
                );
            }
            let s = String::from_utf8_lossy(&loaded.raw_bytes).into_owned();
            Ok(NativeCopyData::Text(
                s,
                format!("已按纯文本复制 {}", loaded.meta.title),
            ))
        }
        _ => {
            let settings = settings.unwrap_or_default();
            let chunk = chunk_size_bytes(settings.chunk_size_mb);
            let title = loaded.meta.title.clone();
            let payload =
                build_outbound_payload_from_loaded(vec![loaded], chunk, settings.max_archive_mb)?;
            if payload.parts.len() > 1 {
                return Err(format!(
                    "{} 需拆分为 {} 片传输，请点击「复制送入 AI」进入分片接力模式",
                    title,
                    payload.parts.len()
                ));
            }
            let first = payload.parts.first().cloned().unwrap_or_default();
            Ok(NativeCopyData::Text(
                first,
                format!("已复制 {} 的传输信封到剪贴板", title),
            ))
        }
    }
}

pub fn spawn_copy_native(
    core: Arc<SharedCore>,
    item_id: String,
    direct_paste: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_result_worker(tx, waker, true, true, move || {
        let status = match prepare_native_copy_data(&core, &item_id)? {
            NativeCopyData::Image(bytes, status) => {
                write_clipboard_locked(&core, || write_clipboard_png_as_image(&bytes))?;
                status
            }
            NativeCopyData::Text(text, status) => {
                write_clipboard_locked(&core, || write_clipboard_text(&text))?;
                status
            }
        };
        Ok(AppEvent::NativeCopyDone {
            status,
            direct_paste,
        })
    });
}

pub fn spawn_save_item(
    core: Arc<SharedCore>,
    item_id: String,
    target: PathBuf,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_status_worker(tx, waker, move || {
        let mut loaded = core.with_db(|db| {
            let meta = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            let raw_bytes = db.get_item_bytes(&meta.id)?;
            Ok(LoadedRelayItem { meta, raw_bytes })
        })?;
        maybe_redact_loaded_item(&core, &mut loaded)?;
        let len = save_item_bytes_to_disk(&loaded.meta, loaded.raw_bytes, &target)?;
        Ok(format!("已保存到 {} ({})", target.display(), format_bytes(len)))
    });
}

pub fn spawn_load_item_detail(
    core: Arc<SharedCore>,
    seq: u64,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    let err_item_id = item_id.clone();
    std::thread::spawn(move || {
        let res = core.with_db(|db| {
            let mut meta = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            meta.unchecked_paths =
                core.effective_unchecked_paths(&item_id, &meta.unchecked_paths);
            if core.is_item_redacted(&item_id) {
                apply_redacted_manifest_view(meta.kind, &mut meta.manifest);
            }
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
            Err(error) => send_event(
                &tx,
                &waker,
                AppEvent::ItemDetailFailed {
                    seq,
                    item_id: err_item_id,
                    error,
                },
            ),
        }
    });
}

fn apply_set_item_redacted_with_meta(
    core: &SharedCore,
    mut meta: RelayItemMeta,
    enabled: bool,
) -> (ItemDetail, usize) {
    let secret_count: usize = meta.manifest.iter().map(|m| m.secret_match_count).sum();
    core.set_item_redacted(&meta.id, enabled);
    if enabled {
        let recheck = collect_redaction_auto_recheck_paths(
            meta.kind,
            &meta.manifest,
            &meta.unchecked_paths,
        );
        core.record_auto_rechecked_paths(&meta.id, recheck);
        meta.unchecked_paths = core.effective_unchecked_paths(&meta.id, &meta.unchecked_paths);
        apply_redacted_manifest_view(meta.kind, &mut meta.manifest);
    } else {
        let _ = core.take_auto_rechecked_paths(&meta.id);
    }
    (
        ItemDetail {
            manifest: meta.manifest,
            unchecked_paths: meta.unchecked_paths,
        },
        secret_count,
    )
}

fn apply_set_item_redacted_in_db(
    core: &SharedCore,
    db: &mut RelayDb,
    item_id: &str,
    enabled: bool,
) -> Result<(ItemDetail, usize), String> {
    let meta = db
        .get_item_meta(item_id)?
        .ok_or_else(|| "条目不存在".to_string())?;
    Ok(apply_set_item_redacted_with_meta(core, meta, enabled))
}

pub fn spawn_set_item_redacted(
    core: Arc<SharedCore>,
    item_id: String,
    enabled: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_result_worker(tx, waker, true, true, move || {
        let (detail, redacted_count) =
            core.with_db(|db| apply_set_item_redacted_in_db(&core, db, &item_id, enabled))?;
        Ok(AppEvent::ItemRedactionUpdated {
            item_id,
            detail,
            enabled,
            redacted_count,
        })
    });
}

fn apply_set_plain_text_override_in_db(
    core: &SharedCore,
    db: &mut RelayDb,
    item_id: &str,
    enabled: bool,
) -> Result<ItemDetail, String> {
    let mut meta = db
        .get_item_meta(item_id)?
        .ok_or_else(|| "条目不存在".to_string())?;
    if meta.kind != ItemKind::Text {
        return Err("仅纯文本条目支持临时放行原样导出".to_string());
    }
    core.set_plain_text_overridden(item_id, enabled);
    meta.unchecked_paths = core.effective_unchecked_paths(item_id, &meta.unchecked_paths);
    Ok(ItemDetail {
        manifest: meta.manifest,
        unchecked_paths: meta.unchecked_paths,
    })
}

pub fn spawn_set_plain_text_override(
    core: Arc<SharedCore>,
    item_id: String,
    enabled: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| apply_set_plain_text_override_in_db(&core, db, &item_id, enabled));
        match res {
            Ok(detail) => send_event(
                &tx,
                &waker,
                AppEvent::ItemPlainTextOverrideUpdated {
                    item_id,
                    detail,
                    enabled,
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

pub fn spawn_batch_set_items_redacted(
    core: Arc<SharedCore>,
    item_ids: Vec<String>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = core.with_db(|db| {
            let mut updated = Vec::with_capacity(item_ids.len());
            let mut seen = HashSet::with_capacity(item_ids.len());
            let mut total_redacted = 0usize;
            for id in &item_ids {
                if !seen.insert(id.as_str()) {
                    continue;
                }
                let Some(meta) = db.get_item_meta(id)? else {
                    continue;
                };
                if meta.kind != ItemKind::Text {
                    continue;
                }
                let (detail, count) = apply_set_item_redacted_with_meta(&core, meta, true);
                total_redacted = total_redacted.saturating_add(count);
                updated.push((id.clone(), detail));
            }
            if updated.is_empty() {
                return Err("所选条目不存在或不支持批量纯文本脱敏".to_string());
            }
            Ok((updated, total_redacted))
        });
        match res {
            Ok((updated, redacted_count)) => send_event(
                &tx,
                &waker,
                AppEvent::BatchRedactionUpdated {
                    updated,
                    redacted_count,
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

pub fn spawn_search_items(
    core: Arc<SharedCore>,
    seq: u64,
    query: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_result_worker(tx, waker, false, false, move || {
        let matched_ids = core.with_db(|db| db.search_item_ids(&query))?;
        Ok(AppEvent::SearchResults(SearchResultsLoaded {
            seq,
            query,
            matched_ids,
        }))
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
    spawn_result_worker(tx, waker, false, false, move || {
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
            let raw_bytes = core.with_db(|db| db.get_blob_by_sha256(&blob_ref.blob_sha256))?;
            load_non_archive_preview_from_bytes(blob_ref.kind, raw_bytes, &entry_path)
        };
        if loaded.is_image {
            let decoded = decode_bitmap_from_bytes(&loaded.bytes);
            let (bitmap, image_dims) = match decoded {
                Some((b, d)) => (Some(b), Some(d)),
                None => (None, None),
            };
            return Ok(AppEvent::Preview(PreviewLoaded {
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
            }));
        }
        if loaded.is_binary {
            let notice = format!(
                "二进制文件（{}），不支持文本预览。\n该文件原始字节已无损保存在归档中，发送给 AI 或「另存为」时将原样还原。",
                loaded.mime
            );
            return Ok(AppEvent::Preview(PreviewLoaded {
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
            }));
        }
        let (raw_text, cut) = truncate_utf8_preview(&loaded.bytes, MAX_TEXT_PREVIEW_BYTES);
        let truncated = loaded.truncated || cut;
        let normalized_text = raw_text.replace("\r\n", "\n").replace('\r', "\n");
        let text = if core.is_item_redacted(&item_id) {
            redact_secrets_in_text(&normalized_text).redacted_text
        } else {
            normalized_text
        };
        let line_count = if text.is_empty() {
            0
        } else {
            text.bytes().filter(|&b| b == b'\n').count() + 1
        };
        Ok(AppEvent::Preview(PreviewLoaded {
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
        }))
    });
}

pub fn spawn_set_item_tags(
    core: Arc<SharedCore>,
    item_id: String,
    tags: Vec<String>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_snapshot_worker(tx, waker, move || {
        core.with_db(|db| {
            db.set_item_tags(&item_id, &tags)?;
            build_snapshot(db, Some(item_id), Some("已更新标签".to_string()), false, false)
        })
    });
}

/// Maximum plain-text blob size allowed for in-memory F2 inline body editing (256 KiB).
/// Larger items remain title-editable without allocating multi-MB strings in the textarea.
pub const MAX_INLINE_TEXT_EDIT_BYTES: usize = 256 * 1024;

pub fn spawn_load_full_text_for_edit(
    core: Arc<SharedCore>,
    seq: u64,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    enum LoadOutcome {
        Loaded(String),
        Unavailable(String),
    }

    std::thread::spawn(move || {
        let res: Result<LoadOutcome, String> = core.with_db(|db| {
            let meta = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            if meta.kind != ItemKind::Text {
                return Ok(LoadOutcome::Unavailable(
                    "仅纯文本条目支持正文内联编辑（当前仅支持编辑标题）".to_string(),
                ));
            }
            if meta.raw_size > MAX_INLINE_TEXT_EDIT_BYTES {
                return Ok(LoadOutcome::Unavailable(format!(
                    "正文大小 {} 超过内联编辑上限 {}，为保障低内存与流畅度当前仅支持编辑标题",
                    format_bytes(meta.raw_size),
                    format_bytes(MAX_INLINE_TEXT_EDIT_BYTES)
                )));
            }
            let raw_bytes = db.get_blob_by_sha256(&meta.blob_sha256)?;
            if raw_bytes.len() > MAX_INLINE_TEXT_EDIT_BYTES {
                return Ok(LoadOutcome::Unavailable(format!(
                    "正文大小 {} 超过内联编辑上限 {}，为保障低内存与流畅度当前仅支持编辑标题",
                    format_bytes(raw_bytes.len()),
                    format_bytes(MAX_INLINE_TEXT_EDIT_BYTES)
                )));
            }
            match String::from_utf8(raw_bytes) {
                Ok(text) => Ok(LoadOutcome::Loaded(text)),
                Err(_) => Ok(LoadOutcome::Unavailable(
                    "正文包含非 UTF-8 字节，为防止数据损坏已禁止正文内联编辑（当前仅支持编辑标题）"
                        .to_string(),
                )),
            }
        });
        let ev = match res {
            Ok(LoadOutcome::Loaded(text)) => AppEvent::FullTextForEditLoaded { seq, item_id, text },
            Ok(LoadOutcome::Unavailable(reason)) => AppEvent::FullTextForEditUnavailable {
                seq,
                item_id,
                reason,
            },
            Err(error) => AppEvent::FullTextForEditFailed { seq, item_id, error },
        };
        send_event(&tx, &waker, ev);
    });
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_save_inline_edit(
    core: Arc<SharedCore>,
    seq: u64,
    item_id: String,
    new_title: String,
    new_text: Option<String>,
    exclude_sensitive_by_default: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let reload_preview = new_text.is_some();
        let res: Result<(SnapshotPayload, ItemDetail), String> = core.with_db(|db| {
            let meta = db.edit_item_inline(
                &item_id,
                &new_title,
                new_text.as_deref(),
                exclude_sensitive_by_default,
            )?;
            // Only clear session redaction/override flags AFTER the SQLite transaction commits
            // and ONLY when body content actually changed.
            if reload_preview {
                core.remove_redacted_item(&item_id);
            }
            let detail = ItemDetail {
                manifest: meta.manifest,
                unchecked_paths: core.effective_unchecked_paths(&item_id, &meta.unchecked_paths),
            };
            let status_msg = if reload_preview {
                "已保存标题与正文修改".to_string()
            } else {
                "已更新标题".to_string()
            };
            let payload =
                build_snapshot(db, Some(item_id.clone()), Some(status_msg), false, true)?;
            Ok((payload, detail))
        });
        let ev = match res {
            Ok((payload, detail)) => AppEvent::ItemEdited {
                seq,
                payload,
                item_id,
                detail,
                reload_preview,
            },
            Err(error) => AppEvent::ItemEditFailed {
                seq,
                item_id,
                error,
            },
        };
        send_event(&tx, &waker, ev);
    });
}

pub fn spawn_delete_item(
    core: Arc<SharedCore>,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    spawn_snapshot_worker(tx, waker, move || {
        core.remove_redacted_item(&item_id);
        core.with_db(|db| {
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
        })
    });
}

pub fn spawn_clear_unpinned(core: Arc<SharedCore>, tx: Sender<AppEvent>, waker: Option<Waker>) {
    spawn_snapshot_worker(tx, waker, move || {
        core.with_db(|db| {
            let n = db.clear_unpinned()?;
            core.archive_cache.clear();
            let snap = build_snapshot(
                db,
                None,
                Some(format!("已清空 {n} 条未置顶记录（已保留所有置顶项）")),
                false,
                true,
            )?;
            let remaining_ids: HashSet<String> =
                snap.items.iter().map(|it| it.id.clone()).collect();
            core.retain_redacted_items(&remaining_ids);
            Ok(snap)
        })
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
                    let snap = build_snapshot(db, None, None, false, false)?;
                    let remaining_ids: HashSet<String> =
                        snap.items.iter().map(|it| it.id.clone()).collect();
                    core.retain_redacted_items(&remaining_ids);
                    return Ok(Some(snap));
                }
            }
            Ok(None)
        });
        match res {
            Ok(Some(snap)) => send_snapshot(&tx, &waker, snap, false),
            Ok(None) => {}
            Err(err) => send_error(&tx, &waker, err, true, false),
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
    // Synchronously snapshot DB-protected secret paths, update the active in-memory
    // recheck view, and allocate a monotonic per-item write sequence BEFORE spawning
    // the worker thread. This closes the race where a subsequent `spawn_set_item_redacted(false)`
    // could clear redaction state before this thread computes `db_unchecked`, and prevents
    // out-of-order threads from clobbering newer checkbox edits.
    let db_unchecked = core.merge_auto_rechecked_for_db_persist(&item_id, &unchecked);
    core.sync_active_rechecked_paths(&item_id, &unchecked);
    let write_seq = core.next_unchecked_write_seq(&item_id);

    std::thread::spawn(move || {
        let res = core.with_db(|db| {
            if !core.is_latest_unchecked_write_seq(&item_id, write_seq) {
                return Ok(None);
            }
            match db.set_unchecked_paths(&item_id, &db_unchecked) {
                Ok(()) => Ok(None),
                Err(err) => {
                    let msg = format!("保存文件勾选状态失败: {err}");
                    let authoritative = db
                        .get_item_meta(&item_id)
                        .ok()
                        .flatten()
                        .map(|meta| core.effective_unchecked_paths(&item_id, &meta.unchecked_paths))
                        .unwrap_or_else(|| prev_unchecked.clone());
                    core.sync_active_rechecked_paths(&item_id, &authoritative);
                    Ok(Some((authoritative, msg)))
                }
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
        let mut snap =
            build_snapshot_and_sync_core(core, db, None, Some(msg.clone()), false, false)?;
        snap.background_ingest = Some(BackgroundIngestNotice {
            item_id: item.id.clone(),
            title: item.title.clone(),
            source: source_tag,
            summary: msg,
        });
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
            core.with_db(|db| db.set_pinned(&initial_id, concurrent_pins.is_multiple_of(2)))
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
    fn export_time_redaction_covers_save_as_preview_and_undo_without_retaining_blobs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("redact_test.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_text = format!("export AWS_ACCESS_KEY_ID={aws_key}\n");
        let snap = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(secret_text.clone()),
            false,
        )
        .expect("ingest secret text");
        let item_id = snap.select_id.expect("item id");

        // Before redaction, plain-text secret item is excluded by default and Save As refuses raw export
        let blocked_save = tmp.path().join("blocked.txt");
        spawn_save_item(
            Arc::clone(&core),
            item_id.clone(),
            blocked_save.clone(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("blocked save") {
            AppEvent::Message { is_error, .. } => assert!(is_error),
            _ => panic!("expected error Message when saving excluded secret text"),
        }
        assert!(!blocked_save.exists());

        // Enable export-time redaction (stores only item_id in memory, no blob copy)
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact on") {
            AppEvent::ItemRedactionUpdated {
                item_id: id,
                enabled,
                redacted_count,
                ..
            } => {
                assert_eq!(id, item_id);
                assert!(enabled);
                assert_eq!(redacted_count, 1);
            }
            _ => panic!("expected ItemRedactionUpdated(true)"),
        }
        assert!(core.is_item_redacted(&item_id));

        // Save As now succeeds and writes redacted content without leaking raw secret
        let redacted_save = tmp.path().join("redacted.txt");
        spawn_save_item(
            Arc::clone(&core),
            item_id.clone(),
            redacted_save.clone(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("redacted save") {
            AppEvent::Message { is_error, .. } => assert!(!is_error),
            _ => panic!("expected success Message for redacted save"),
        }
        let saved_body = std::fs::read_to_string(&redacted_save).expect("read saved");
        assert!(saved_body.contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(!saved_body.contains(&aws_key));

        // Preview also reflects on-demand redaction
        spawn_load_preview(
            Arc::clone(&core),
            10,
            item_id.clone(),
            "text.txt".to_string(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("redacted preview") {
            AppEvent::Preview(p) => {
                assert!(p.text.contains("[REDACTED:AWS_ACCESS_KEY]"));
                assert!(!p.text.contains(&aws_key));
            }
            _ => panic!("expected Preview for redacted item"),
        }

        // Undo redaction restores original preview while DB remained lossless throughout
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), false, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact off") {
            AppEvent::ItemRedactionUpdated {
                item_id: id,
                enabled,
                ..
            } => {
                assert_eq!(id, item_id);
                assert!(!enabled);
            }
            _ => panic!("expected ItemRedactionUpdated(false)"),
        }
        assert!(!core.is_item_redacted(&item_id));

        spawn_load_preview(
            Arc::clone(&core),
            11,
            item_id.clone(),
            "text.txt".to_string(),
            tx,
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("restored preview") {
            AppEvent::Preview(p) => {
                assert!(p.text.contains(&aws_key));
            }
            _ => panic!("expected restored Preview"),
        }

        // Verify SQLite still holds the original lossless bytes
        let db_raw = core
            .with_db(|db| db.get_item_bytes(&item_id))
            .expect("db bytes");
        assert_eq!(String::from_utf8(db_raw).unwrap(), secret_text);
    }

    #[test]
    fn clear_unpinned_retains_redacted_state_for_pinned_items() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_clear_unpinned_redact.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let pinned_snap = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(format!("PINNED_KEY={aws_key}\n")),
            false,
        )
        .expect("ingest pinned");
        let pinned_id = pinned_snap.select_id.expect("pinned id");
        core.with_db(|db| db.set_pinned(&pinned_id, true))
            .expect("pin item");

        let unpinned_snap = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(format!("UNPINNED_KEY={aws_key}\n")),
            false,
        )
        .expect("ingest unpinned");
        let unpinned_id = unpinned_snap.select_id.expect("unpinned id");

        let (tx, rx) = mpsc::channel();
        spawn_set_item_redacted(Arc::clone(&core), pinned_id.clone(), true, tx.clone(), None);
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("pinned redact");
        spawn_set_item_redacted(Arc::clone(&core), unpinned_id.clone(), true, tx.clone(), None);
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("unpinned redact");

        assert!(core.is_item_redacted(&pinned_id));
        assert!(core.is_item_redacted(&unpinned_id));

        spawn_clear_unpinned(Arc::clone(&core), tx, None);
        let mut saw_snap = false;
        for _ in 0..4 {
            if let Ok(AppEvent::Snapshot { payload, .. }) = rx.recv_timeout(Duration::from_secs(5)) {
                assert_eq!(payload.items.len(), 1);
                assert_eq!(payload.items[0].id, pinned_id);
                saw_snap = true;
                break;
            }
        }
        assert!(saw_snap, "expected Snapshot after clear_unpinned");
        assert!(
            core.is_item_redacted(&pinned_id),
            "pinned item must retain its redaction state after clear_unpinned"
        );
        assert!(
            !core.is_item_redacted(&unpinned_id),
            "cleared unpinned item must be dropped from redaction state"
        );
    }

    #[test]
    fn redaction_never_mutates_db_unchecked_paths_and_manual_edits_preserve_isolation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_redaction_db_isolation.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path.clone(), db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let src_dir = tmp.path().join("proj");
        std::fs::create_dir_all(src_dir.join("src")).expect("mkdir");
        std::fs::write(
            src_dir.join("src/config.ts"),
            format!("export const key = \"{aws_key}\";\n"),
        )
        .expect("write secret file");
        std::fs::write(src_dir.join("src/readme.md"), "# hello\n").expect("write clean file");

        let settings = RelaySettings::default();
        let (input, _) = prepare_paths_ingest(&[src_dir], &settings).expect("prepare archive");
        let item_id = core
            .with_db(|db| Ok(commit_prepared_item(db, input, &settings)?.id))
            .expect("commit archive");

        let initial_db_unchecked = core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
            .expect("initial db unchecked");
        assert!(
            initial_db_unchecked.iter().any(|p| p.ends_with("src/config.ts")),
            "secret file must be excluded in DB by default"
        );

        // Enable session-only redaction in relay-cpui
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact on") {
            AppEvent::ItemRedactionUpdated { detail, enabled, .. } => {
                assert!(enabled);
                assert!(
                    !detail.unchecked_paths.iter().any(|p| p.ends_with("src/config.ts")),
                    "in-memory UI view should auto-recheck the redacted secret file"
                );
            }
            _ => panic!("expected ItemRedactionUpdated(true)"),
        }

        // CRITICAL P0: relay.db must STILL keep src/config.ts in unchecked_paths so
        // cross-process readers (native host / extension) and restarted sessions stay fail-closed!
        let db_after_redact = core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
            .expect("db unchecked after redact");
        assert_eq!(
            db_after_redact, initial_db_unchecked,
            "enabling redaction must NEVER remove secret paths from relay.db"
        );

        // Simulate user manually unchecking a clean file while redaction is active:
        // DB must persist the manual uncheck AND still keep src/config.ts excluded.
        let readme_path = core
            .with_db(|db| {
                Ok(db
                    .get_item_meta(&item_id)?
                    .unwrap()
                    .manifest
                    .into_iter()
                    .find(|m| m.path.ends_with("src/readme.md"))
                    .unwrap()
                    .path)
            })
            .expect("readme path");
        persist_unchecked_async(
            Arc::clone(&core),
            item_id.clone(),
            vec![readme_path.clone()],
            Vec::new(),
            1,
            tx.clone(),
            None,
        );
        // Wait for persist_unchecked_async worker thread to commit the DB update
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let db_after_manual_edit = loop {
            let current = core
                .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
                .expect("db unchecked after manual edit");
            if current.iter().any(|p| p == &readme_path) {
                break current;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for persist_unchecked_async to write manual uncheck"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            db_after_manual_edit.iter().any(|p| p == &readme_path),
            "manual uncheck must be persisted to DB"
        );
        assert!(
            db_after_manual_edit.iter().any(|p| p.ends_with("src/config.ts")),
            "manual checkbox edit while redacted must preserve DB-level secret exclusion"
        );

        spawn_load_item_detail(Arc::clone(&core), 1, item_id.clone(), tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("detail after manual edit") {
            AppEvent::ItemDetail(loaded) => {
                assert_eq!(loaded.detail.unchecked_paths, vec![readme_path.clone()]);
            }
            _ => panic!("expected ItemDetail"),
        }

        // Simulate restart / separate process opening relay.db with fresh SharedCore:
        let reopened_db = RelayDb::open_path(&db_path).expect("reopen db");
        let fresh_core = SharedCore::new(db_path, reopened_db, false);
        assert!(!fresh_core.is_item_redacted(&item_id));
        let fresh_unchecked = fresh_core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
            .expect("fresh db unchecked");
        assert!(
            fresh_unchecked.iter().any(|p| p.ends_with("src/config.ts")),
            "restarted session must still have secret file excluded by default"
        );
    }

    #[test]
    fn archive_cache_hit_preview_applies_on_demand_redaction() {
        use relay_core::protocol::ActiveArchiveCacheStats;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_cache_hit_redact_preview.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let src_dir = tmp.path().join("cached_proj");
        std::fs::create_dir_all(src_dir.join("src")).expect("mkdir");
        std::fs::write(
            src_dir.join("src/secret.rs"),
            format!("pub const KEY: &str = \"{aws_key}\";\n"),
        )
        .expect("write secret");

        let settings = RelaySettings::default();
        let (input, _) =
            prepare_paths_ingest(&[src_dir], &settings).expect("prepare archive");
        let item_id = core
            .with_db(|db| Ok(commit_prepared_item(db, input, &settings)?.id))
            .expect("commit archive");
        let entry_path = core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().manifest[0].path.clone()))
            .expect("entry path");

        // 1. Cold preview warms ActiveArchiveCache (miss = 1, hit = 0) and shows raw secret
        spawn_load_preview(
            Arc::clone(&core),
            1,
            item_id.clone(),
            entry_path.clone(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("cold preview") {
            AppEvent::Preview(p) => {
                assert!(p.text.contains(&aws_key));
                assert!(!p.text.contains("[REDACTED:"));
            }
            _ => panic!("expected cold Preview"),
        }
        assert_eq!(
            core.archive_cache.stats(),
            ActiveArchiveCacheStats { hits: 0, misses: 1 }
        );

        // 2. Enable redaction, then reload preview -> MUST hit ActiveArchiveCache AND still redact!
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("redact on");

        spawn_load_preview(
            Arc::clone(&core),
            2,
            item_id.clone(),
            entry_path,
            tx,
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("warm redacted preview") {
            AppEvent::Preview(p) => {
                assert!(p.text.contains("[REDACTED:AWS_ACCESS_KEY]"));
                assert!(
                    !p.text.contains(&aws_key),
                    "cached archive preview must never leak raw secret when redacted"
                );
            }
            _ => panic!("expected warm redacted Preview"),
        }
        assert_eq!(
            core.archive_cache.stats(),
            ActiveArchiveCacheStats { hits: 1, misses: 1 }
        );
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
        let stale_settings = RelaySettings {
            excluded_apps: vec!["stale-vault.exe".to_string()],
            ..Default::default()
        };

        let final_settings = RelaySettings {
            respect_privacy_formats: false,
            excluded_apps: vec!["myvault.exe".to_string()],
            ..Default::default()
        };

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

    #[test]
    fn redaction_uncheck_then_recheck_secret_file_never_weakens_db_protection() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("redact_toggle_secret_cb.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path.clone(), db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key = ["AKIA", "7W6V5U4T3S2R1Q0P"].concat();
        let src_dir = tmp.path().join("toggle_repo");
        std::fs::create_dir_all(src_dir.join("src")).expect("mkdir");
        std::fs::write(
            src_dir.join("src/config.ts"),
            format!("export const key = \"{aws_key}\";\n"),
        )
        .expect("write secret file");
        std::fs::write(src_dir.join("src/readme.md"), "# docs\n").expect("write clean file");

        let settings = RelaySettings::default();
        let (input, _) = prepare_paths_ingest(&[src_dir], &settings).expect("prepare archive");
        let item_id = core
            .with_db(|db| Ok(commit_prepared_item(db, input, &settings)?.id))
            .expect("commit archive");

        let config_path = core
            .with_db(|db| {
                Ok(db
                    .get_item_meta(&item_id)?
                    .unwrap()
                    .manifest
                    .into_iter()
                    .find(|m| m.path.ends_with("src/config.ts"))
                    .unwrap()
                    .path)
            })
            .expect("config path");

        // 1. Enable redaction -> UI auto-rechecks src/config.ts, DB still excludes it.
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact on") {
            AppEvent::ItemRedactionUpdated { detail, enabled, .. } => {
                assert!(enabled);
                assert!(!detail.unchecked_paths.contains(&config_path));
            }
            _ => panic!("expected ItemRedactionUpdated(true)"),
        }

        // 2. While redacted, user manually UNCHECKS src/config.ts.
        persist_unchecked_async(
            Arc::clone(&core),
            item_id.clone(),
            vec![config_path.clone()],
            Vec::new(),
            1,
            tx.clone(),
            None,
        );
        // Active session view must reflect manual uncheck, while DB stays protected.
        spawn_load_item_detail(Arc::clone(&core), 1, item_id.clone(), tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("detail after uncheck") {
            AppEvent::ItemDetail(loaded) => {
                assert_eq!(loaded.detail.unchecked_paths, vec![config_path.clone()]);
            }
            _ => panic!("expected ItemDetail"),
        }

        // 3. Still redacted, user changes mind and RE-CHECKS src/config.ts (or clicks Select All).
        persist_unchecked_async(
            Arc::clone(&core),
            item_id.clone(),
            Vec::new(),
            vec![config_path.clone()],
            2,
            tx.clone(),
            None,
        );
        // Wait for async write thread to finish by acquiring DB lock after a brief poll.
        std::thread::sleep(Duration::from_millis(60));

        // Active redacted UI view has src/config.ts checked again...
        spawn_load_item_detail(Arc::clone(&core), 2, item_id.clone(), tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("detail after recheck") {
            AppEvent::ItemDetail(loaded) => {
                assert!(
                    loaded.detail.unchecked_paths.is_empty(),
                    "re-checking src/config.ts in redacted mode should restore it to active redacted view"
                );
            }
            _ => panic!("expected ItemDetail"),
        }

        // ...but relay.db MUST STILL exclude src/config.ts!
        let db_while_redacted = core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
            .expect("db unchecked after recheck");
        assert!(
            db_while_redacted.contains(&config_path),
            "re-checking secret file while redacted must NEVER erase it from relay.db unchecked_paths"
        );

        // 4. Undo redaction -> src/config.ts is excluded again in UI and DB.
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), false, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact off") {
            AppEvent::ItemRedactionUpdated { detail, enabled, .. } => {
                assert!(!enabled);
                assert!(
                    detail.unchecked_paths.contains(&config_path),
                    "undoing redaction must restore exclusion of src/config.ts"
                );
            }
            _ => panic!("expected ItemRedactionUpdated(false)"),
        }

        // 5. Simulate restart with fresh SharedCore -> relay.db still excludes src/config.ts.
        let reopened_db = RelayDb::open_path(&db_path).expect("reopen db");
        let fresh_core = SharedCore::new(db_path, reopened_db, false);
        let fresh_unchecked = fresh_core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
            .expect("fresh db unchecked");
        assert!(
            fresh_unchecked.contains(&config_path),
            "restarted session must still exclude src/config.ts in relay.db"
        );
    }

    #[test]
    fn persist_unchecked_async_preserves_db_secret_protection_when_undo_redaction_wins_db_lock() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("redact_race_persist.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key = ["AKIA", "8Z7Y6X5W4V3U2T1S"].concat();
        let src_dir = tmp.path().join("race_repo");
        std::fs::create_dir_all(src_dir.join("src")).expect("mkdir");
        std::fs::write(
            src_dir.join("src/config.ts"),
            format!("export const key = \"{aws_key}\";\n"),
        )
        .expect("write secret file");
        std::fs::write(src_dir.join("src/readme.md"), "# docs\n").expect("write clean file");

        let settings = RelaySettings::default();
        let (input, _) = prepare_paths_ingest(&[src_dir], &settings).expect("prepare archive");
        let item_id = core
            .with_db(|db| Ok(commit_prepared_item(db, input, &settings)?.id))
            .expect("commit archive");

        let (config_path, readme_path) = core
            .with_db(|db| {
                let manifest = db.get_item_meta(&item_id)?.unwrap().manifest;
                let cfg = manifest
                    .iter()
                    .find(|m| m.path.ends_with("src/config.ts"))
                    .unwrap()
                    .path
                    .clone();
                let rdm = manifest
                    .iter()
                    .find(|m| m.path.ends_with("src/readme.md"))
                    .unwrap()
                    .path
                    .clone();
                Ok((cfg, rdm))
            })
            .expect("paths");

        // 1. Enable redaction -> src/config.ts is auto-rechecked in UI, still protected in DB.
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact on") {
            AppEvent::ItemRedactionUpdated { enabled, .. } => assert!(enabled),
            _ => panic!("expected ItemRedactionUpdated(true)"),
        }
        assert!(core.is_item_redacted(&item_id));

        // 2. Deterministic race: hold the DB mutex so T1 (`persist_unchecked_async`) is spawned
        //    with UI list `["src/readme.md"]` and blocks waiting for the DB lock, then run
        //    T2 (`set_item_redacted(false)`) strictly BEFORE T1 acquires the DB lock.
        {
            let mut db_guard = core.db.lock().expect("lock db");
            persist_unchecked_async(
                Arc::clone(&core),
                item_id.clone(),
                vec![readme_path.clone()],
                Vec::new(),
                1,
                tx.clone(),
                None,
            );

            // Simulate T2 (`spawn_set_item_redacted(false)`) winning the DB lock before T1 runs.
            let db = db_guard.as_mut().expect("db open");
            let _ = apply_set_item_redacted_in_db(&core, db, &item_id, false)
                .expect("undo redaction");
            assert!(
                !core.is_item_redacted(&item_id),
                "redaction must already be disabled before T1 acquires DB lock"
            );
        }

        // 3. Wait for T1 to finish committing to relay.db.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let final_db_unchecked = loop {
            let current = core
                .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap().unchecked_paths))
                .expect("read final db unchecked");
            if current.contains(&readme_path) {
                break current;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for persist_unchecked_async T1 to commit"
            );
            std::thread::sleep(Duration::from_millis(10));
        };

        // 4. Both the manual uncheck of src/readme.md AND DB protection of src/config.ts MUST survive.
        assert!(final_db_unchecked.contains(&readme_path));
        assert!(
            final_db_unchecked.contains(&config_path),
            "T1 completing after spawn_set_item_redacted(false) must NEVER erase src/config.ts from relay.db"
        );
    }

    #[test]
    fn plain_text_override_unblocks_export_native_copy_save_and_is_mutually_exclusive_with_redaction() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_plain_text_override.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_text = format!("export AWS_ACCESS_KEY_ID={aws_key}\n");
        let snap = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(secret_text.clone()),
            false,
        )
        .expect("ingest secret text");
        let item_id = snap.select_id.expect("item id");

        // 1. Default blocked state: export, native copy, and save all fail with both recovery actions named
        let export_err = prepare_export_payload(&core, std::slice::from_ref(&item_id))
            .err()
            .expect("single export must be blocked by default");
        assert!(export_err.contains("一键脱敏") && export_err.contains("允许原样导出"));

        let copy_err = prepare_native_copy_data(&core, &item_id)
            .err()
            .expect("native copy must be blocked by default");
        assert!(copy_err.contains("一键脱敏") && copy_err.contains("允许原样导出"));

        let blocked_save = tmp.path().join("blocked.txt");
        spawn_save_item(
            Arc::clone(&core),
            item_id.clone(),
            blocked_save.clone(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("blocked save") {
            AppEvent::Message { text, is_error, .. } => {
                assert!(is_error);
                assert!(text.contains("一键脱敏") && text.contains("允许原样导出"));
            }
            _ => panic!("expected blocked save error Message"),
        }
        assert!(!blocked_save.exists());

        // 2. Enable session-only plain-text override -> export, native copy, and save succeed UNREDACTED
        spawn_set_plain_text_override(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("override on") {
            AppEvent::ItemPlainTextOverrideUpdated {
                item_id: id,
                detail,
                enabled,
            } => {
                assert_eq!(id, item_id);
                assert!(enabled);
                assert!(detail.unchecked_paths.is_empty());
            }
            _ => panic!("expected ItemPlainTextOverrideUpdated(true)"),
        }
        assert!(core.is_plain_text_overridden(&item_id));
        assert!(!core.is_item_redacted(&item_id));

        // relay.db MUST still report is_plain_text_excluded == true
        let db_meta = core
            .with_db(|db| Ok(db.get_item_meta(&item_id)?.unwrap()))
            .expect("db meta");
        assert!(is_plain_text_excluded(&db_meta));

        let exported = prepare_export_payload(&core, std::slice::from_ref(&item_id))
            .expect("overridden plain text export must succeed");
        assert!(exported.is_plain_text);
        assert_eq!(exported.parts, vec![secret_text.clone()]);

        match prepare_native_copy_data(&core, &item_id)
            .expect("overridden native copy must succeed")
        {
            NativeCopyData::Text(text, _) => assert_eq!(text, secret_text),
            _ => panic!("expected NativeCopyData::Text"),
        }

        let overridden_save = tmp.path().join("overridden.txt");
        spawn_save_item(
            Arc::clone(&core),
            item_id.clone(),
            overridden_save.clone(),
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("overridden save") {
            AppEvent::Message { is_error, .. } => assert!(!is_error),
            _ => panic!("expected success Message for overridden save"),
        }
        assert_eq!(
            std::fs::read_to_string(&overridden_save).expect("read overridden save"),
            secret_text
        );

        // 3. Mutual exclusion: enabling redaction clears override; enabling override clears redaction
        spawn_set_item_redacted(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("redact on") {
            AppEvent::ItemRedactionUpdated { enabled, .. } => assert!(enabled),
            _ => panic!("expected ItemRedactionUpdated(true)"),
        }
        assert!(core.is_item_redacted(&item_id));
        assert!(!core.is_plain_text_overridden(&item_id));

        let redacted_export = prepare_export_payload(&core, std::slice::from_ref(&item_id))
            .expect("redacted export must succeed");
        assert!(redacted_export.parts[0].contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(!redacted_export.parts[0].contains(&aws_key));

        spawn_set_plain_text_override(Arc::clone(&core), item_id.clone(), true, tx.clone(), None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("override back on") {
            AppEvent::ItemPlainTextOverrideUpdated { enabled, .. } => assert!(enabled),
            _ => panic!("expected ItemPlainTextOverrideUpdated(true)"),
        }
        assert!(core.is_plain_text_overridden(&item_id));
        assert!(!core.is_item_redacted(&item_id));

        // 4. Restore-block re-enables the plain-text secret block
        spawn_set_plain_text_override(Arc::clone(&core), item_id.clone(), false, tx, None);
        match rx.recv_timeout(Duration::from_secs(5)).expect("restore block") {
            AppEvent::ItemPlainTextOverrideUpdated {
                detail, enabled, ..
            } => {
                assert!(!enabled);
                assert!(!detail.unchecked_paths.is_empty());
            }
            _ => panic!("expected ItemPlainTextOverrideUpdated(false)"),
        }
        assert!(!core.is_plain_text_overridden(&item_id));
        assert!(prepare_export_payload(&core, std::slice::from_ref(&item_id)).is_err());
        assert!(prepare_native_copy_data(&core, &item_id).is_err());
    }

    #[test]
    fn batch_redaction_unblocks_combo_export_and_cleanup_drops_overrides_on_delete_and_clear() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_batch_redact_and_cleanup.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = mpsc::channel();

        let aws_key_1 = ["AKIA", "1111222233334444"].concat();
        let aws_key_2 = ["AKIA", "5555666677778888"].concat();
        let id1 = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(format!("FIRST_KEY={aws_key_1}\n")),
            false,
        )
        .expect("ingest 1")
        .select_id
        .expect("id1");
        let id2 = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(format!("SECOND_KEY={aws_key_2}\n")),
            false,
        )
        .expect("ingest 2")
        .select_id
        .expect("id2");
        let clean_id = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text("clean combo note\n".to_string()),
            false,
        )
        .expect("ingest clean")
        .select_id
        .expect("clean_id");

        let combo_ids = vec![id1.clone(), id2.clone(), clean_id.clone()];
        let combo_err = prepare_export_payload(&core, &combo_ids)
            .err()
            .expect("combo with blocked plain text must fail");
        assert!(combo_err.contains("批量脱敏") && combo_err.contains("允许原样导出"));

        // Batch redact both secret plain-text items
        spawn_batch_set_items_redacted(
            Arc::clone(&core),
            vec![id1.clone(), id2.clone()],
            tx.clone(),
            None,
        );
        match rx.recv_timeout(Duration::from_secs(5)).expect("batch redact") {
            AppEvent::BatchRedactionUpdated {
                updated,
                redacted_count,
            } => {
                assert_eq!(updated.len(), 2);
                assert_eq!(redacted_count, 2);
            }
            _ => panic!("expected BatchRedactionUpdated"),
        }
        assert!(core.is_item_redacted(&id1));
        assert!(core.is_item_redacted(&id2));
        assert!(!core.is_plain_text_overridden(&id1));
        assert!(!core.is_plain_text_overridden(&id2));

        // Combo export now succeeds and contains redacted output, while relay.db stays excluded
        let combo_payload =
            prepare_export_payload(&core, &combo_ids).expect("batch-redacted combo must succeed");
        assert!(!combo_payload.is_plain_text);
        assert_eq!(combo_payload.file_count, 3);
        let raw_zip = combo_payload.raw_zip_bytes.expect("combo zip");
        let entries = relay_core::protocol::extract_all_zip_entries(&raw_zip).expect("unzip");
        let all_text: String = entries
            .iter()
            .map(|e| String::from_utf8_lossy(&e.bytes).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(!all_text.contains(&aws_key_1));
        assert!(!all_text.contains(&aws_key_2));

        for id in [&id1, &id2] {
            let db_meta = core
                .with_db(|db| Ok(db.get_item_meta(id)?.unwrap()))
                .expect("db meta");
            assert!(is_plain_text_excluded(&db_meta));
        }

        // Cleanup: pin id1, override both id1 & id2, then clear_unpinned -> id1 kept, id2 dropped
        core.with_db(|db| db.set_pinned(&id1, true)).expect("pin id1");
        core.set_plain_text_overridden(&id1, true);
        core.set_plain_text_overridden(&id2, true);
        spawn_clear_unpinned(Arc::clone(&core), tx.clone(), None);
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("clear snap");
        assert!(core.is_plain_text_overridden(&id1));
        assert!(!core.is_plain_text_overridden(&id2));

        // Deleting id1 drops its override entry
        spawn_delete_item(Arc::clone(&core), id1.clone(), tx, None);
        let _ = rx.recv_timeout(Duration::from_secs(5)).expect("delete snap");
        assert!(!core.is_plain_text_overridden(&id1));
    }

    #[test]
    fn batch_redaction_skips_missing_and_non_text_items_without_state_tear() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("batch_missing.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = std::sync::mpsc::channel();

        let aws_key = ["AKIA", "7777888899990000"].concat();
        let text_id = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(format!("SECRET={aws_key}\n")),
            false,
        )
        .expect("ingest text")
        .select_id
        .expect("text_id");

        // Create a non-Text archive item (Directory)
        let dir = tmp.path().join("folder_item");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join(".env"), "TOKEN=abc\n").expect("write .env");
        let folder_id = ingest_clipboard_payload(&core, ClipboardPayload::Files(vec![dir]), false)
            .expect("ingest folder")
            .select_id
            .expect("folder_id");

        // Pre-set override on text_id so we verify it gets atomically cleared and UI event emitted
        core.set_plain_text_overridden(&text_id, true);

        spawn_batch_set_items_redacted(
            Arc::clone(&core),
            vec![
                text_id.clone(),
                "deleted-or-evicted-id".to_string(),
                folder_id.clone(),
                text_id.clone(),
            ],
            tx.clone(),
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("batch partial event")
        {
            AppEvent::BatchRedactionUpdated {
                updated,
                redacted_count,
            } => {
                assert_eq!(updated.len(), 1);
                assert_eq!(updated[0].0, text_id);
                assert_eq!(redacted_count, 1);
            }
            _ => panic!("expected BatchRedactionUpdated"),
        }
        assert!(core.is_item_redacted(&text_id));
        assert!(!core.is_plain_text_overridden(&text_id));
        assert!(!core.is_item_redacted(&folder_id));

        // If all targets are missing or non-Text, return an error message
        spawn_batch_set_items_redacted(
            Arc::clone(&core),
            vec!["missing-id".to_string(), folder_id],
            tx,
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("batch empty error")
        {
            AppEvent::Message { is_error, .. } => assert!(is_error),
            _ => panic!("expected error Message"),
        }
    }

    #[test]
    fn commit_prepared_item_retention_eviction_syncs_session_overrides_in_worker() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("retention_sync.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);

        core.with_db(|db| {
            let mut settings = db.load_settings();
            settings.max_items = 2;
            db.save_settings(&settings)
        })
        .expect("set max_items=2");

        let aws_key = ["AKIA", "1234567890ABCDEF"].concat();
        let id1 = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text(format!("OLD_KEY={aws_key}\n")),
            false,
        )
        .expect("ingest 1")
        .select_id
        .expect("id1");
        let id2 = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text("second item\n".to_string()),
            false,
        )
        .expect("ingest 2")
        .select_id
        .expect("id2");

        core.set_plain_text_overridden(&id1, true);
        core.set_item_redacted(&id2, true);
        assert!(core.is_plain_text_overridden(&id1));
        assert!(core.is_item_redacted(&id2));

        // Ingesting a 3rd item evicts id1 via retention; worker layer must drop id1 immediately
        let _id3 = ingest_clipboard_payload(
            &core,
            ClipboardPayload::Text("third item\n".to_string()),
            false,
        )
        .expect("ingest 3");

        assert!(
            !core.is_plain_text_overridden(&id1),
            "evicted id1 must be removed from plain_text_override_items in worker layer"
        );
        assert!(
            core.is_item_redacted(&id2),
            "retained id2 must remain in redacted_items"
        );
    }

    #[test]
    fn inline_edit_loads_untruncated_large_text_and_clears_stale_redaction_flags() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("inline_edit_worker.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);

        // > 96 KB text with a high-entropy secret token at the end (past the 80 KB preview cap)
        let prefix = "line of prompt context for inline editor test\n".repeat(2200);
        assert!(prefix.len() > 90 * 1024);
        let token = ["ghp_", "Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v"].concat();
        let full_text = format!("{prefix}SECRET={token}\nEND_MARKER_9999\n");

        let item_id = ingest_clipboard_payload(&core, ClipboardPayload::Text(full_text.clone()), false)
            .expect("ingest large text")
            .select_id
            .expect("item_id");

        // Mark session redaction active (mutually exclusive with plain-text override)
        core.set_item_redacted(&item_id, true);
        assert!(core.is_item_redacted(&item_id));

        let (tx, rx) = mpsc::channel();

        // 1. Load full text for edit: must NOT truncate at 80 KB
        spawn_load_full_text_for_edit(Arc::clone(&core), 1, item_id.clone(), tx.clone(), None);
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("full text loaded event")
        {
            AppEvent::FullTextForEditLoaded { seq, item_id: got_id, text } => {
                assert_eq!(seq, 1);
                assert_eq!(got_id, item_id);
                assert_eq!(text.len(), full_text.len());
                assert!(text.ends_with("END_MARKER_9999\n"));
            }
            other => panic!("expected FullTextForEditLoaded, got {:?}", std::mem::discriminant(&other)),
        }

        // 2. Save inline edit removing the secret and renaming the clip
        let cleaned_text = format!("{prefix}SECRET=removed\nEND_MARKER_EDITED\n");
        spawn_save_inline_edit(
            Arc::clone(&core),
            1,
            item_id.clone(),
            "Edited Large Prompt".to_string(),
            Some(cleaned_text.clone()),
            true,
            tx.clone(),
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("item edited event")
        {
            AppEvent::ItemEdited {
                seq,
                item_id: got_id,
                payload,
                ..
            } => {
                assert_eq!(seq, 1);
                assert_eq!(got_id, item_id);
                let updated = payload
                    .items
                    .iter()
                    .find(|it| it.id == item_id)
                    .expect("updated item");
                assert_eq!(updated.title, "Edited Large Prompt");
                assert_eq!(updated.raw_size, cleaned_text.len());
                assert!(
                    !updated.plain_text_secret_excluded,
                    "secret scan must re-run and clear secret flag after removing secret"
                );
            }
            other => panic!("expected ItemEdited, got {:?}", std::mem::discriminant(&other)),
        }

        // Stale session redaction flag must be cleared
        assert!(!core.is_item_redacted(&item_id));

        // 2b. Verify plain-text override flag is also cleared on text edit
        core.set_plain_text_overridden(&item_id, true);
        assert!(core.is_plain_text_overridden(&item_id));
        spawn_save_inline_edit(
            Arc::clone(&core),
            2,
            item_id.clone(),
            "Edited Large Prompt".to_string(),
            Some(format!("{cleaned_text}EXTRA_LINE\n")),
            true,
            tx.clone(),
            None,
        );
        let _ = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second item edited event");
        assert!(!core.is_plain_text_overridden(&item_id));

        // 2c. Title-only edit (new_text = None) must preserve session redaction flag
        core.set_item_redacted(&item_id, true);
        assert!(core.is_item_redacted(&item_id));
        spawn_save_inline_edit(
            Arc::clone(&core),
            3,
            item_id.clone(),
            "Renamed Only Prompt".to_string(),
            None,
            true,
            tx.clone(),
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("title-only edited event")
        {
            AppEvent::ItemEdited {
                seq,
                reload_preview,
                ..
            } => {
                assert_eq!(seq, 3);
                assert!(!reload_preview);
            }
            other => panic!("expected ItemEdited, got {:?}", std::mem::discriminant(&other)),
        }
        assert!(
            core.is_item_redacted(&item_id),
            "title-only edit must NOT clear session redaction flag"
        );

        // 2d. Failed save must emit ItemEditFailed and preserve session redaction flag
        spawn_save_inline_edit(
            Arc::clone(&core),
            4,
            item_id.clone(),
            "   ".to_string(),
            Some("should fail".to_string()),
            true,
            tx.clone(),
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("failed edit event")
        {
            AppEvent::ItemEditFailed { seq, item_id: got_id, .. } => {
                assert_eq!(seq, 4);
                assert_eq!(got_id, item_id);
            }
            other => panic!("expected ItemEditFailed, got {:?}", std::mem::discriminant(&other)),
        }
        assert!(
            core.is_item_redacted(&item_id),
            "failed inline edit must NOT clear session redaction flag"
        );

        // 3. Assign tags via worker and verify normalization
        spawn_set_item_tags(
            Arc::clone(&core),
            item_id.clone(),
            vec!["  Prompt ".to_string(), "RUST".to_string(), "prompt".to_string(), "".to_string()],
            tx,
            None,
        );
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("tags updated event")
        {
            AppEvent::Snapshot { payload, .. } => {
                let updated = payload
                    .items
                    .iter()
                    .find(|it| it.id == item_id)
                    .expect("tagged item");
                assert_eq!(updated.tags, vec!["prompt".to_string(), "rust".to_string()]);
            }
            other => panic!("expected Snapshot, got {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn inline_edit_rejects_oversized_and_non_utf8_text_blobs_without_corruption() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("inline_edit_limits.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let core = SharedCore::new(db_path, db, false);
        let (tx, rx) = mpsc::channel();

        // 1. Oversized text blob (> MAX_INLINE_TEXT_EDIT_BYTES) must return FullTextForEditUnavailable
        let oversized = "x".repeat(MAX_INLINE_TEXT_EDIT_BYTES + 1024);
        let big_id = ingest_clipboard_payload(&core, ClipboardPayload::Text(oversized), false)
            .expect("ingest oversized")
            .select_id
            .expect("big_id");

        spawn_load_full_text_for_edit(Arc::clone(&core), 10, big_id.clone(), tx.clone(), None);
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("oversized unavailable event")
        {
            AppEvent::FullTextForEditUnavailable { seq, item_id, reason } => {
                assert_eq!(seq, 10);
                assert_eq!(item_id, big_id);
                assert!(
                    reason.contains("上限"),
                    "reason should mention byte limit: {reason}"
                );
            }
            other => panic!(
                "expected FullTextForEditUnavailable for oversized text, got {:?}",
                std::mem::discriminant(&other)
            ),
        }

        // 2. Non-UTF-8 text blob must return FullTextForEditUnavailable (never lossy U+FFFD)
        let bad_utf8: Vec<u8> = vec![b'h', b'i', 0xFF, 0xFE, b'!'];
        let bad_id = core
            .with_db(|db| {
                let meta = db.insert_item(relay_core::storage::NewItemInput {
                    kind: ItemKind::Text,
                    title: "Legacy GBK Text".to_string(),
                    mime: "text/plain".to_string(),
                    raw_bytes: bad_utf8.clone(),
                    file_count: 1,
                    media_count: 0,
                    estimated_tokens: 1,
                    preview_text: "hi".to_string(),
                    thumb_png: None,
                    manifest: Vec::new(),
                    unchecked_paths: Vec::new(),
                })?;
                Ok(meta.id)
            })
            .expect("insert non-utf8 text");

        spawn_load_full_text_for_edit(Arc::clone(&core), 11, bad_id.clone(), tx, None);
        match rx
            .recv_timeout(Duration::from_secs(5))
            .expect("non-utf8 unavailable event")
        {
            AppEvent::FullTextForEditUnavailable { seq, item_id, reason } => {
                assert_eq!(seq, 11);
                assert_eq!(item_id, bad_id);
                assert!(
                    reason.contains("UTF-8"),
                    "reason should mention UTF-8: {reason}"
                );
            }
            other => panic!(
                "expected FullTextForEditUnavailable for non-UTF-8 text, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }
}
