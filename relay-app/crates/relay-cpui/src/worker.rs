use cpui::{Bitmap, Waker};
use relay_core::ingest::{load_entry_preview, save_item_to_disk, MAX_TEXT_PREVIEW_BYTES};
use relay_core::protocol::{format_bytes, truncate_utf8_preview};
use relay_core::session::{CoreSnapshot, ExportResult, RelaySession};
use relay_core::storage::{RelayItemMeta, RelaySettings, StorageStats};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct SnapshotPayload {
    pub items: Vec<RelayItemMeta>,
    pub stats: StorageStats,
    pub select_id: Option<String>,
    pub status: Option<String>,
    pub is_error: bool,
    pub toast: bool,
}

impl SnapshotPayload {
    pub fn from_core(snap: CoreSnapshot, toast: bool) -> Self {
        Self {
            items: snap.items,
            stats: snap.stats,
            select_id: snap.select_id,
            status: snap.status,
            is_error: snap.is_error,
            toast,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub archive_name: String,
    pub parts: Vec<String>,
    pub status: String,
}

impl From<ExportResult> for ExportOutcome {
    fn from(res: ExportResult) -> Self {
        Self {
            archive_name: res.archive_name,
            parts: res.parts,
            status: res.status,
        }
    }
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
    ExportDone(ExportOutcome),
    Preview(PreviewLoaded),
    Message {
        text: String,
        is_error: bool,
        toast: bool,
        clears_busy: bool,
    },
}

pub fn decode_bitmap_from_bytes(bytes: &[u8]) -> Option<(Bitmap, (u32, u32))> {
    if let Ok(bmp) = Bitmap::from_png(bytes) {
        let sz = bmp.size();
        return Some((bmp, sz));
    }
    if let Ok(bmp) = Bitmap::from_jpeg(bytes) {
        let sz = bmp.size();
        return Some((bmp, sz));
    }
    if let Ok(bmp) = Bitmap::from_webp(bytes) {
        let sz = bmp.size();
        return Some((bmp, sz));
    }
    let decoded = image::load_from_memory(bytes).ok()?;
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    let bmp = Bitmap::from_rgba(w, h, rgba.into_raw())?;
    Some((bmp, (w, h)))
}

fn send_event(tx: &Sender<AppEvent>, waker: &Option<Waker>, ev: AppEvent) {
    let _ = tx.send(ev);
    if let Some(w) = waker {
        w.wake();
    }
}

fn send_snapshot_result(
    tx: &Sender<AppEvent>,
    waker: &Option<Waker>,
    res: Result<CoreSnapshot, String>,
    toast: bool,
    clears_busy: bool,
) {
    match res {
        Ok(snap) => send_event(
            tx,
            waker,
            AppEvent::Snapshot {
                payload: SnapshotPayload::from_core(snap, toast),
                clears_busy,
            },
        ),
        Err(err) => send_event(
            tx,
            waker,
            AppEvent::Message {
                text: err,
                is_error: true,
                toast: true,
                clears_busy,
            },
        ),
    }
}

fn send_message_result(
    tx: &Sender<AppEvent>,
    waker: &Option<Waker>,
    res: Result<String, String>,
    clears_busy: bool,
) {
    match res {
        Ok(msg) => send_event(
            tx,
            waker,
            AppEvent::Message {
                text: msg,
                is_error: false,
                toast: true,
                clears_busy,
            },
        ),
        Err(err) => send_event(
            tx,
            waker,
            AppEvent::Message {
                text: err,
                is_error: true,
                toast: true,
                clears_busy,
            },
        ),
    }
}

pub fn spawn_auto_capture_thread(
    session: Arc<RelaySession>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    let tx_err = tx.clone();
    let waker_err = waker.clone();
    let _ = session.spawn_auto_capture(
        move |snap| {
            send_event(
                &tx,
                &waker,
                AppEvent::Snapshot {
                    payload: SnapshotPayload::from_core(snap, false),
                    clears_busy: false,
                },
            );
        },
        move |err, is_ingest_error| {
            send_event(
                &tx_err,
                &waker_err,
                AppEvent::Message {
                    text: err,
                    is_error: true,
                    toast: is_ingest_error,
                    clears_busy: false,
                },
            );
        },
    );
}

pub fn spawn_ingest_clipboard(
    session: Arc<RelaySession>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        send_snapshot_result(&tx, &waker, session.ingest_clipboard_sync(), true, true);
    });
}

pub fn spawn_ingest_paths(
    session: Arc<RelaySession>,
    paths: Vec<PathBuf>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        send_snapshot_result(&tx, &waker, session.ingest_paths_sync(&paths), true, true);
    });
}

pub fn spawn_export_ai(
    session: Arc<RelaySession>,
    item_ids: Vec<String>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || match session.export_ai(&item_ids) {
        Ok(out) => send_event(&tx, &waker, AppEvent::ExportDone(ExportOutcome::from(out))),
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

pub fn spawn_copy_part(
    session: Arc<RelaySession>,
    idx: usize,
    total: usize,
    text: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        send_message_result(&tx, &waker, session.copy_part(idx, total, &text), true);
    });
}

pub fn spawn_copy_native(
    session: Arc<RelaySession>,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        send_message_result(&tx, &waker, session.copy_native(&item_id), true);
    });
}

pub fn spawn_save_item(
    session: Arc<RelaySession>,
    item_id: String,
    target: PathBuf,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = session.with_db(|db| {
            let item = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            let len = save_item_to_disk(db, &item, &target)?;
            Ok(format!("已保存到 {} ({})", target.display(), format_bytes(len)))
        });
        send_message_result(&tx, &waker, res, true);
    });
}

pub fn spawn_load_preview(
    session: Arc<RelaySession>,
    seq: u64,
    item_id: String,
    entry_path: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        let res = session.with_db(|db| {
            let item = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            let loaded = load_entry_preview(db, &item, &entry_path)?;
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
        });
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
    session: Arc<RelaySession>,
    item_id: String,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        send_snapshot_result(&tx, &waker, session.delete_item(&item_id), false, true);
    });
}

pub fn spawn_clear_unpinned(
    session: Arc<RelaySession>,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    std::thread::spawn(move || {
        send_snapshot_result(&tx, &waker, session.clear_unpinned(), true, true);
    });
}

pub fn spawn_save_settings(
    session: Arc<RelaySession>,
    settings: RelaySettings,
    enforce_retention: bool,
    tx: Sender<AppEvent>,
    waker: Option<Waker>,
) {
    if !settings.auto_capture {
        session.disable_auto_capture();
    }

    std::thread::spawn(move || match session.save_settings(&settings, enforce_retention) {
        Ok(Some(snap)) => send_event(
            &tx,
            &waker,
            AppEvent::Snapshot {
                payload: SnapshotPayload::from_core(snap, false),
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
    });
}

pub fn persist_pinned_async(session: Arc<RelaySession>, item_id: String, pinned: bool) {
    std::thread::spawn(move || {
        let _ = session.with_db(|db| db.set_pinned(&item_id, pinned));
    });
}

pub fn persist_unchecked_async(
    session: Arc<RelaySession>,
    item_id: String,
    unchecked: Vec<String>,
) {
    std::thread::spawn(move || {
        let _ = session.with_db(|db| db.set_unchecked_paths(&item_id, &unchecked));
    });
}

pub fn toggle_dir_unchecked(
    manifest: &[relay_core::protocol::ArchiveEntryMeta],
    current: &[String],
    dir_path: &str,
    check_all: bool,
    filter: &str,
) -> Vec<String> {
    let prefix = format!("{dir_path}/");
    let tf = filter.trim().to_lowercase();
    let mut set: HashSet<String> = current.iter().cloned().collect();
    for m in manifest {
        if m.path.starts_with(&prefix) && (tf.is_empty() || m.path.to_lowercase().contains(&tf)) {
            if check_all {
                set.remove(&m.path);
            } else {
                set.insert(m.path.clone());
            }
        }
    }
    set.into_iter().collect()
}
