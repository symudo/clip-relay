use crate::clipboard::{
    clipboard_sequence_number, read_system_clipboard, write_clipboard_png_as_image,
    write_clipboard_text, ClipboardPayload,
};
use crate::ingest::{
    build_outbound_payload, ingest_clipboard_image, ingest_paths, ingest_text, load_entry_preview,
    save_item_to_disk, TextIngestOutcome,
};
use crate::protocol::{format_bytes, is_image_path, ArchiveReassembler};
use crate::storage::{ItemKind, RelayDb, RelayItemMeta, RelaySettings, StorageStats};
use chrono::{Local, TimeZone};
use egui::{
    Color32, ColorImage, Context, FontData, FontDefinitions, FontFamily, RichText, Stroke,
    TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

enum WorkerJob {
    IngestClipboard,
    IngestPaths(Vec<PathBuf>),
    ExportAi {
        items: Vec<RelayItemMeta>,
        chunk_size_bytes: usize,
    },
    CopyNative(RelayItemMeta),
    CopyPart {
        idx: usize,
        total: usize,
        text: String,
    },
    PreviewEntry {
        item: RelayItemMeta,
        entry_path: String,
    },
    SaveItem {
        item: RelayItemMeta,
        target: PathBuf,
    },
    SetPinned {
        item_id: String,
        pinned: bool,
    },
    SetUnchecked {
        item_id: String,
        unchecked: Vec<String>,
    },
    DeleteItem(String),
    ClearUnpinned,
    SaveSettings {
        settings: RelaySettings,
        enforce_retention: bool,
    },
}

enum DecodedPreview {
    Image {
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    Text(String),
}

enum WorkerEvent {
    Snapshot {
        items: Vec<RelayItemMeta>,
        stats: StorageStats,
        select_id: Option<String>,
        status: Option<String>,
        finish_busy: bool,
    },
    ExportReady {
        archive_name: String,
        parts: Vec<String>,
        self_seq: u32,
        status: String,
    },
    NativeCopied {
        self_seq: u32,
        status: String,
    },
    PartCopied {
        idx: usize,
        self_seq: u32,
        status: String,
    },
    PreviewLoaded {
        item_id: String,
        entry_path: String,
        content: DecodedPreview,
    },
    Status {
        text: String,
        is_error: bool,
        finish_busy: bool,
    },
}

struct MultiPartSession {
    archive_name: String,
    parts: Vec<String>,
    copied_parts: HashSet<usize>,
    last_copied_idx: usize,
}

struct ActivePreview {
    entry_path: String,
    text: Option<String>,
    texture: Option<TextureHandle>,
    image_dims: Option<(usize, usize)>,
}

pub struct RelayApp {
    tx: Sender<WorkerJob>,
    rx: Receiver<WorkerEvent>,
    items: Vec<RelayItemMeta>,
    stats: StorageStats,
    settings: RelaySettings,
    db_path: PathBuf,
    db_path_display: String,

    search_query: String,
    tree_filter: String,
    selected_id: Option<String>,
    checked_ids: HashSet<String>,

    thumb_textures: HashMap<String, TextureHandle>,
    active_preview: Option<ActivePreview>,
    multipart: Option<MultiPartSession>,

    show_settings: bool,
    status_text: String,
    status_is_error: bool,
    busy_count: usize,

    last_clip_seq: u32,
    last_clip_poll: Instant,
    pending_window_save: Option<Instant>,
    theme_applied: Option<bool>,
}

pub fn install_system_cjk_fonts(ctx: &Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\msyhbd.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert("system_cjk".to_owned(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push("system_cjk".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("system_cjk".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}

fn spawn_worker(
    db_path: PathBuf,
    initial_settings: RelaySettings,
    ctx: Context,
) -> (Sender<WorkerJob>, Receiver<WorkerEvent>) {
    let (job_tx, job_rx) = mpsc::channel::<WorkerJob>();
    let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();

    std::thread::Builder::new()
        .name("clip-relay-worker".to_string())
        .spawn(move || {
            let emit = |ev: WorkerEvent| {
                if evt_tx.send(ev).is_ok() {
                    // Wake the reactive UI event loop immediately once background work completes.
                    ctx.request_repaint();
                }
            };

            let Ok(mut db) = RelayDb::open_path(&db_path) else {
                emit(WorkerEvent::Status {
                    text: format!("无法打开数据库: {}", db_path.display()),
                    is_error: true,
                    finish_busy: false,
                });
                return;
            };
            let mut settings = initial_settings;
            let mut reassembler = ArchiveReassembler::default();

            let send_snapshot = |db: &RelayDb,
                                 select_id: Option<String>,
                                 status: Option<String>,
                                 finish_busy: bool| {
                if let (Ok(items), Ok(stats)) = (db.list_items(), db.stats()) {
                    emit(WorkerEvent::Snapshot {
                        items,
                        stats,
                        select_id,
                        status,
                        finish_busy,
                    });
                } else if finish_busy {
                    emit(WorkerEvent::Status {
                        text: "读取本地数据库状态失败".to_string(),
                        is_error: true,
                        finish_busy: true,
                    });
                }
            };

            while let Ok(job) = job_rx.recv() {
                match job {
                    WorkerJob::SaveSettings {
                        settings: next,
                        enforce_retention,
                    } => {
                        settings = next;
                        let _ = db.save_settings(&settings);
                        if enforce_retention {
                            if let Ok(evicted) =
                                db.enforce_retention(settings.max_items, settings.max_total_mb)
                            {
                                if evicted > 0 {
                                    send_snapshot(&db, None, None, false);
                                }
                            }
                        }
                    }
                    WorkerJob::IngestClipboard => match read_system_clipboard() {
                        Ok(ClipboardPayload::Files(paths)) => {
                            match ingest_paths(&mut db, &paths, &settings) {
                                Ok((item, skipped)) => {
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
                                    send_snapshot(&db, Some(item.id), Some(msg), true);
                                }
                                Err(err) => {
                                    emit(WorkerEvent::Status {
                                        text: err,
                                        is_error: true,
                                        finish_busy: true,
                                    });
                                }
                            }
                        }
                        Ok(ClipboardPayload::Image {
                            width,
                            height,
                            rgba,
                        }) => match ingest_clipboard_image(&mut db, width, height, rgba, &settings) {
                            Ok(item) => {
                                let msg = format!(
                                    "已捕获截图 {} ({width}×{height} · {})",
                                    item.title,
                                    format_bytes(item.raw_size)
                                );
                                send_snapshot(&db, Some(item.id), Some(msg), true);
                            }
                            Err(err) => {
                                emit(WorkerEvent::Status {
                                    text: err,
                                    is_error: true,
                                    finish_busy: true,
                                });
                            }
                        },
                        Ok(ClipboardPayload::Text(text)) => {
                            match ingest_text(&mut db, &mut reassembler, text, &settings) {
                                Ok(TextIngestOutcome::Stored(item)) => {
                                    let msg = format!(
                                        "已入库 {} ({})",
                                        item.title,
                                        format_bytes(item.raw_size)
                                    );
                                    send_snapshot(&db, Some(item.id), Some(msg), true);
                                }
                                Ok(TextIngestOutcome::PartialPart {
                                    name,
                                    received,
                                    total,
                                }) => {
                                    emit(WorkerEvent::Status {
                                        text: format!(
                                            "已收到分片 {received}/{total} ({name})，请继续粘贴下一片"
                                        ),
                                        is_error: false,
                                        finish_busy: true,
                                    });
                                }
                                Err(err) => {
                                    emit(WorkerEvent::Status {
                                        text: err,
                                        is_error: true,
                                        finish_busy: true,
                                    });
                                }
                            }
                        }
                        Ok(ClipboardPayload::Empty) => {
                            emit(WorkerEvent::Status {
                                text: "剪贴板为空".to_string(),
                                is_error: false,
                                finish_busy: true,
                            });
                        }
                        Err(err) => {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: true,
                            });
                        }
                    },
                    WorkerJob::IngestPaths(paths) => match ingest_paths(&mut db, &paths, &settings) {
                        Ok((item, skipped)) => {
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
                            send_snapshot(&db, Some(item.id), Some(msg), true);
                        }
                        Err(err) => {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: true,
                            });
                        }
                    },
                    WorkerJob::ExportAi {
                        items,
                        chunk_size_bytes,
                    } => match build_outbound_payload(&db, &items, chunk_size_bytes) {
                        Ok(payload) => {
                            let first = payload.parts.first().cloned().unwrap_or_default();
                            match write_clipboard_text(&first) {
                                Ok(self_seq) => {
                                    let total = payload.parts.len();
                                    let status = if payload.is_plain_text {
                                        format!(
                                            "已复制纯文本到剪贴板 ({} 字符)，切回浏览器直接 Ctrl+V / 侧边栏一键直注",
                                            first.chars().count()
                                        )
                                    } else if total == 1 {
                                        format!(
                                            "已复制 {} ({} 文件 · 纯文本载荷 {})，切回浏览器直接 Ctrl+V 或一键直注",
                                            payload.archive_name,
                                            payload.file_count,
                                            format_bytes(first.len())
                                        )
                                    } else {
                                        format!(
                                            "归档较大，已自动分为 {total} 片并复制第 1/{total} 片；请在浏览器侧边栏依次接收"
                                        )
                                    };
                                    emit(WorkerEvent::ExportReady {
                                        archive_name: payload.archive_name,
                                        parts: payload.parts,
                                        self_seq,
                                        status,
                                    });
                                }
                                Err(err) => {
                                    emit(WorkerEvent::Status {
                                        text: err,
                                        is_error: true,
                                        finish_busy: true,
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: true,
                            });
                        }
                    },
                    WorkerJob::CopyNative(item) => {
                        let res = match item.kind {
                            ItemKind::Image => db
                                .get_item_bytes(&item.id)
                                .and_then(|b| write_clipboard_png_as_image(&b))
                                .map(|seq| (seq, format!("已按原生位图复制 {}", item.title))),
                            ItemKind::Text => db
                                .get_item_bytes(&item.id)
                                .and_then(|b| {
                                    let s = String::from_utf8_lossy(&b).into_owned();
                                    write_clipboard_text(&s)
                                })
                                .map(|seq| (seq, format!("已按纯文本复制 {}", item.title))),
                            _ => {
                                let chunk = settings.chunk_size_mb.max(1) * 1024 * 1024;
                                build_outbound_payload(&db, &[item.clone()], chunk).and_then(|p| {
                                    let first = p.parts.first().cloned().unwrap_or_default();
                                    write_clipboard_text(&first).map(|seq| {
                                        (seq, format!("已复制 {} 的传输信封到剪贴板", item.title))
                                    })
                                })
                            }
                        };
                        match res {
                            Ok((self_seq, status)) => {
                                emit(WorkerEvent::NativeCopied { self_seq, status });
                            }
                            Err(err) => {
                                emit(WorkerEvent::Status {
                                    text: err,
                                    is_error: true,
                                    finish_busy: true,
                                });
                            }
                        }
                    }
                    WorkerJob::CopyPart { idx, total, text } => match write_clipboard_text(&text) {
                        Ok(self_seq) => {
                            emit(WorkerEvent::PartCopied {
                                idx,
                                self_seq,
                                status: format!(
                                    "已复制第 {}/{} 片 ({})，请到浏览器侧边栏粘贴接收",
                                    idx + 1,
                                    total,
                                    format_bytes(text.len())
                                ),
                            });
                        }
                        Err(err) => {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: true,
                            });
                        }
                    },
                    WorkerJob::PreviewEntry { item, entry_path } => {
                        match load_entry_preview(&db, &item, &entry_path) {
                            Ok((bytes, is_image, _lang)) => {
                                let content = if is_image {
                                    match image::load_from_memory(&bytes) {
                                        Ok(dyn_img) => {
                                            let rgba = dyn_img.to_rgba8();
                                            let (w, h) = rgba.dimensions();
                                            DecodedPreview::Image {
                                                width: w as usize,
                                                height: h as usize,
                                                rgba: rgba.into_raw(),
                                            }
                                        }
                                        Err(_) => decode_text_preview(&bytes),
                                    }
                                } else {
                                    decode_text_preview(&bytes)
                                };
                                emit(WorkerEvent::PreviewLoaded {
                                    item_id: item.id,
                                    entry_path,
                                    content,
                                });
                            }
                            Err(err) => {
                                emit(WorkerEvent::Status {
                                    text: err,
                                    is_error: true,
                                    finish_busy: false,
                                });
                            }
                        }
                    }
                    WorkerJob::SaveItem { item, target } => match save_item_to_disk(&db, &item, &target) {
                        Ok(len) => {
                            emit(WorkerEvent::Status {
                                text: format!("已保存到 {} ({})", target.display(), format_bytes(len)),
                                is_error: false,
                                finish_busy: true,
                            });
                        }
                        Err(err) => {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: true,
                            });
                        }
                    },
                    WorkerJob::SetPinned { item_id, pinned } => {
                        if let Err(err) = db.set_pinned(&item_id, pinned) {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: false,
                            });
                        }
                    }
                    WorkerJob::SetUnchecked { item_id, unchecked } => {
                        if let Err(err) = db.set_unchecked_paths(&item_id, &unchecked) {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: false,
                            });
                        }
                    }
                    WorkerJob::DeleteItem(id) => {
                        let _ = db.delete_item(&id);
                        send_snapshot(&db, None, Some("已删除条目".to_string()), true);
                    }
                    WorkerJob::ClearUnpinned => match db.clear_unpinned() {
                        Ok(n) => {
                            send_snapshot(
                                &db,
                                None,
                                Some(format!("已清空 {n} 条未置顶记录（已保留所有置顶项）")),
                                true,
                            );
                        }
                        Err(err) => {
                            emit(WorkerEvent::Status {
                                text: err,
                                is_error: true,
                                finish_busy: true,
                            });
                        }
                    },
                }
            }
        })
        .expect("spawn clip-relay worker thread");

    (job_tx, evt_rx)
}

fn decode_text_preview(bytes: &[u8]) -> DecodedPreview {
    let slice = if bytes.len() > 40_000 {
        &bytes[..40_000]
    } else {
        bytes
    };
    let mut txt = String::from_utf8_lossy(slice).into_owned();
    if bytes.len() > 40_000 {
        txt.push_str("\n\n…（预览已截断前 40 KB，完整内容保留在归档中）");
    }
    DecodedPreview::Text(txt)
}

fn ensure_thumb_texture(
    cache: &mut HashMap<String, TextureHandle>,
    ctx: &Context,
    blob_sha256: &str,
    thumb_png: Option<&[u8]>,
) -> Option<egui::TextureId> {
    if let Some(handle) = cache.get(blob_sha256) {
        return Some(handle.id());
    }
    let png = thumb_png?;
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let color = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
    if cache.len() > 120 {
        cache.clear();
    }
    let handle = ctx.load_texture(format!("thumb_{blob_sha256}"), color, TextureOptions::LINEAR);
    let id = handle.id();
    cache.insert(blob_sha256.to_string(), handle);
    Some(id)
}

impl RelayApp {
    pub fn new(cc: &eframe::CreationContext<'_>, db_path: PathBuf) -> Self {
        install_system_cjk_fonts(&cc.egui_ctx);

        let (items, stats, settings) = match RelayDb::open_path(&db_path) {
            Ok(db) => {
                let s = db.load_settings();
                let list = db.list_items().unwrap_or_default();
                let st = db.stats().unwrap_or_default();
                (list, st, s)
            }
            Err(_) => (Vec::new(), StorageStats::default(), RelaySettings::default()),
        };

        let selected_id = settings
            .selected_item_id
            .clone()
            .filter(|id| items.iter().any(|it| &it.id == id))
            .or_else(|| items.first().map(|it| it.id.clone()));

        let (tx, rx) = spawn_worker(db_path.clone(), settings.clone(), cc.egui_ctx.clone());
        let db_path_display = db_path.display().to_string();

        let mut app = Self {
            tx,
            rx,
            items,
            stats,
            settings,
            db_path,
            db_path_display,
            search_query: String::new(),
            tree_filter: String::new(),
            selected_id,
            checked_ids: HashSet::new(),
            thumb_textures: HashMap::new(),
            active_preview: None,
            multipart: None,
            show_settings: false,
            status_text: "就绪 · 按 Ctrl+V 粘贴或直接拖入项目文件夹 / 图片 / 文件".to_string(),
            status_is_error: false,
            busy_count: 0,
            last_clip_seq: clipboard_sequence_number(),
            last_clip_poll: Instant::now(),
            pending_window_save: None,
            theme_applied: None,
        };

        // Preload preview for initially selected item
        app.request_default_preview_for_selected();
        app
    }

    fn save_settings_async(&self, enforce_retention: bool) {
        let _ = self.tx.send(WorkerJob::SaveSettings {
            settings: self.settings.clone(),
            enforce_retention,
        });
    }

    fn dispatch_job(&mut self, job: WorkerJob, track_busy: bool) {
        if track_busy {
            self.busy_count += 1;
        }
        let _ = self.tx.send(job);
    }

    fn selected_item_index(&self) -> Option<usize> {
        let id = self.selected_id.as_deref()?;
        self.items.iter().position(|it| it.id == id)
    }

    fn request_default_preview_for_selected(&mut self) {
        let Some(idx) = self.selected_item_index() else {
            self.active_preview = None;
            return;
        };
        let item = self.items[idx].clone();
        match item.kind {
            ItemKind::Image => {
                self.dispatch_job(
                    WorkerJob::PreviewEntry {
                        entry_path: item.title.clone(),
                        item,
                    },
                    false,
                );
            }
            ItemKind::Text => {
                self.dispatch_job(
                    WorkerJob::PreviewEntry {
                        entry_path: "text".to_string(),
                        item,
                    },
                    false,
                );
            }
            ItemKind::Archive | ItemKind::Code => {
                if let Some(first) = item.manifest.first() {
                    self.dispatch_job(
                        WorkerJob::PreviewEntry {
                            entry_path: first.path.clone(),
                            item,
                        },
                        false,
                    );
                } else {
                    self.active_preview = None;
                }
            }
            ItemKind::File => {
                self.active_preview = None;
            }
        }
    }

    fn poll_worker_events(&mut self, ctx: &Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::Snapshot {
                    items,
                    stats,
                    select_id,
                    status,
                    finish_busy,
                } => {
                    if finish_busy {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    self.items = items;
                    self.stats = stats;
                    let valid_ids: HashSet<&str> = self.items.iter().map(|i| i.id.as_str()).collect();
                    self.checked_ids.retain(|id| valid_ids.contains(id.as_str()));

                    if let Some(new_sel) = select_id {
                        self.selected_id = Some(new_sel.clone());
                        self.settings.selected_item_id = Some(new_sel);
                        self.save_settings_async(false);
                        self.request_default_preview_for_selected();
                    } else if self
                        .selected_id
                        .as_deref()
                        .map(|id| !valid_ids.contains(id))
                        .unwrap_or(true)
                    {
                        self.selected_id = self.items.first().map(|i| i.id.clone());
                        self.request_default_preview_for_selected();
                    }

                    if let Some(msg) = status {
                        self.status_text = msg;
                        self.status_is_error = false;
                    }
                }
                WorkerEvent::ExportReady {
                    archive_name,
                    parts,
                    self_seq,
                    status,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.last_clip_seq = self_seq;
                    self.status_text = status;
                    self.status_is_error = false;
                    if parts.len() > 1 {
                        let mut copied = HashSet::new();
                        copied.insert(0);
                        self.multipart = Some(MultiPartSession {
                            archive_name,
                            parts,
                            copied_parts: copied,
                            last_copied_idx: 0,
                        });
                    } else {
                        self.multipart = None;
                    }
                }
                WorkerEvent::NativeCopied { self_seq, status } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.last_clip_seq = self_seq;
                    self.status_text = status;
                    self.status_is_error = false;
                }
                WorkerEvent::PartCopied {
                    idx,
                    self_seq,
                    status,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.last_clip_seq = self_seq;
                    if let Some(mp) = &mut self.multipart {
                        mp.copied_parts.insert(idx);
                        mp.last_copied_idx = idx;
                    }
                    self.status_text = status;
                    self.status_is_error = false;
                }
                WorkerEvent::PreviewLoaded {
                    item_id,
                    entry_path,
                    content,
                } => {
                    if self.selected_id.as_deref() != Some(item_id.as_str()) {
                        continue;
                    }
                    match content {
                        DecodedPreview::Image {
                            width,
                            height,
                            rgba,
                        } => {
                            let color = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                            let tex = ctx.load_texture(
                                format!("preview_{item_id}_{entry_path}"),
                                color,
                                TextureOptions::LINEAR,
                            );
                            self.active_preview = Some(ActivePreview {
                                entry_path,
                                text: None,
                                texture: Some(tex),
                                image_dims: Some((width, height)),
                            });
                        }
                        DecodedPreview::Text(txt) => {
                            self.active_preview = Some(ActivePreview {
                                entry_path,
                                text: Some(txt),
                                texture: None,
                                image_dims: None,
                            });
                        }
                    }
                }
                WorkerEvent::Status {
                    text,
                    is_error,
                    finish_busy,
                } => {
                    if finish_busy {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    self.status_text = text;
                    self.status_is_error = is_error;
                }
            }
        }
    }

    fn apply_theme_if_needed(&mut self, ctx: &Context) {
        if self.theme_applied == Some(self.settings.dark_mode) {
            return;
        }
        self.theme_applied = Some(self.settings.dark_mode);
        if self.settings.dark_mode {
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = Color32::from_rgb(17, 20, 27);
            visuals.window_fill = Color32::from_rgb(24, 29, 39);
            visuals.faint_bg_color = Color32::from_rgb(27, 33, 45);
            visuals.selection.bg_fill = Color32::from_rgb(47, 108, 224);
            ctx.set_visuals(visuals);
        } else {
            ctx.set_visuals(egui::Visuals::light());
        }
    }

    fn trigger_export(&mut self, targets: Vec<RelayItemMeta>) {
        let chunk_bytes = self.settings.chunk_size_mb.max(1) * 1024 * 1024;
        self.dispatch_job(
            WorkerJob::ExportAi {
                items: targets,
                chunk_size_bytes: chunk_bytes,
            },
            true,
        );
    }

    fn handle_global_shortcuts_and_drops(&mut self, ctx: &Context) {
        // Dropped files/folders from OS Explorer
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.status_text = format!("正在扫描并打包 {} 个拖入路径…", dropped.len());
            self.status_is_error = false;
            self.dispatch_job(WorkerJob::IngestPaths(dropped), true);
        }

        // Ctrl+V anywhere outside focused text input -> ingest full system clipboard (files/folders/image/text)
        let wants_kb = ctx.egui_wants_keyboard_input();
        if !wants_kb {
            let paste_pressed = ctx.input(|i| {
                i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)))
                    || (i.modifiers.command && i.key_pressed(egui::Key::V))
            });
            if paste_pressed {
                self.status_text = "正在读取剪贴板…".to_string();
                self.status_is_error = false;
                self.dispatch_job(WorkerJob::IngestClipboard, true);
            }

            // Enter -> 1-click export selected / checked items to AI clipboard
            if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                let targets = self.active_export_targets();
                if !targets.is_empty() {
                    self.trigger_export(targets);
                }
            }
        }

        // Optional clipboard auto-capture (OFF by default; uses zero-hook sequence counter on Windows)
        if self.settings.auto_capture {
            let elapsed = self.last_clip_poll.elapsed();
            if elapsed >= Duration::from_millis(350) {
                self.last_clip_poll = Instant::now();
                let seq = clipboard_sequence_number();
                if seq != 0 && seq != self.last_clip_seq {
                    self.last_clip_seq = seq;
                    self.dispatch_job(WorkerJob::IngestClipboard, true);
                }
                ctx.request_repaint_after(Duration::from_millis(350));
            } else {
                ctx.request_repaint_after(Duration::from_millis(350) - elapsed);
            }
        }
    }

    fn export_target_count(&self) -> usize {
        if !self.checked_ids.is_empty() {
            self.items
                .iter()
                .filter(|it| self.checked_ids.contains(&it.id))
                .count()
        } else if self.selected_item_index().is_some() {
            1
        } else {
            0
        }
    }

    fn active_export_targets(&self) -> Vec<RelayItemMeta> {
        if !self.checked_ids.is_empty() {
            self.items
                .iter()
                .filter(|it| self.checked_ids.contains(&it.id))
                .cloned()
                .collect()
        } else if let Some(idx) = self.selected_item_index() {
            vec![self.items[idx].clone()]
        } else {
            Vec::new()
        }
    }

    fn filtered_item_indices(&self) -> Vec<usize> {
        let q = self.search_query.trim().to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, it)| {
                let kind_ok = match self.settings.filter_kind.as_str() {
                    "archive" => matches!(it.kind, ItemKind::Archive | ItemKind::Code),
                    "image" => it.kind == ItemKind::Image,
                    "file" => it.kind == ItemKind::File,
                    "text" => it.kind == ItemKind::Text,
                    "pinned" => it.pinned,
                    _ => true,
                };
                if !kind_ok {
                    return None;
                }
                if q.is_empty()
                    || it.title.to_lowercase().contains(&q)
                    || it.preview_text.to_lowercase().contains(&q)
                    || it.manifest.iter().any(|m| m.path.to_lowercase().contains(&q))
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }
}

fn kind_badge(kind: ItemKind) -> (&'static str, Color32) {
    match kind {
        ItemKind::Archive => ("归档", Color32::from_rgb(59, 130, 246)),
        ItemKind::Code => ("代码", Color32::from_rgb(16, 185, 129)),
        ItemKind::Image => ("图片", Color32::from_rgb(245, 158, 11)),
        ItemKind::File => ("文件", Color32::from_rgb(168, 85, 247)),
        ItemKind::Text => ("文本", Color32::from_rgb(100, 116, 139)),
    }
}

fn format_timestamp(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

impl eframe::App for RelayApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_theme_if_needed(&ctx);
        self.poll_worker_events(&ctx);
        self.handle_global_shortcuts_and_drops(&ctx);

        // Debounce window resize persistence so dragging borders never floods SQLite.
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            let (w, h) = (rect.width(), rect.height());
            if (w - self.settings.window_width).abs() > 8.0
                || (h - self.settings.window_height).abs() > 8.0
            {
                self.settings.window_width = w;
                self.settings.window_height = h;
                self.pending_window_save = Some(Instant::now());
                ctx.request_repaint_after(Duration::from_millis(450));
            }
        }
        if let Some(since) = self.pending_window_save {
            if since.elapsed() >= Duration::from_millis(400) {
                self.pending_window_save = None;
                self.save_settings_async(false);
            }
        }

        // Top toolbar
        egui::Panel::top("top_bar")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(12, 8)))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("CR")
                            .strong()
                            .color(Color32::WHITE)
                            .background_color(Color32::from_rgb(59, 130, 246)),
                    );
                    ui.label(RichText::new("ClipRelay").strong().size(16.0));
                    ui.separator();

                    if ui
                        .button("⚡ 粘贴入站 (Ctrl+V)")
                        .on_hover_text("从剪贴板读取文件夹/文件/图片/代码/文本并实时入库")
                        .clicked()
                    {
                        self.dispatch_job(WorkerJob::IngestClipboard, true);
                    }

                    if ui
                        .button("📁 选文件夹")
                        .on_hover_text("选择项目文件夹并按 .gitignore 打包保留完整层级")
                        .clicked()
                    {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.dispatch_job(WorkerJob::IngestPaths(vec![folder]), true);
                        }
                    }

                    if ui
                        .button("📄 选文件")
                        .on_hover_text("选择一个或多个任意类型文件入库")
                        .clicked()
                    {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.dispatch_job(WorkerJob::IngestPaths(files), true);
                        }
                    }

                    ui.separator();

                    let auto_label = if self.settings.auto_capture {
                        "● 自动捕获: 开"
                    } else {
                        "○ 自动捕获: 关"
                    };
                    if ui
                        .selectable_label(self.settings.auto_capture, auto_label)
                        .on_hover_text("开启后自动捕获系统剪贴板的新复制内容与截图（默认关闭，免污染队列）")
                        .clicked()
                    {
                        self.settings.auto_capture = !self.settings.auto_capture;
                        self.last_clip_seq = clipboard_sequence_number();
                        self.last_clip_poll = Instant::now();
                        self.save_settings_async(false);
                    }

                    let pin_label = if self.settings.always_on_top {
                        "📌 已置顶"
                    } else {
                        "📌 置顶"
                    };
                    if ui
                        .selectable_label(self.settings.always_on_top, pin_label)
                        .clicked()
                    {
                        self.settings.always_on_top = !self.settings.always_on_top;
                        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.settings.always_on_top {
                            egui::WindowLevel::AlwaysOnTop
                        } else {
                            egui::WindowLevel::Normal
                        }));
                        self.save_settings_async(false);
                    }

                    if ui.button("🗑 清未置顶").clicked() {
                        self.dispatch_job(WorkerJob::ClearUnpinned, true);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .selectable_label(self.show_settings, "⚙ 设置")
                            .clicked()
                        {
                            self.show_settings = !self.show_settings;
                        }
                        if ui
                            .button(if self.settings.dark_mode { "☀ 浅色" } else { "🌙 深色" })
                            .clicked()
                        {
                            self.settings.dark_mode = !self.settings.dark_mode;
                            self.save_settings_async(false);
                        }
                    });
                });
            });

        // Bottom status bar
        egui::Panel::bottom("status_bar")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(12, 6)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if self.busy_count > 0 {
                        ui.spinner();
                    }
                    let color = if self.status_is_error {
                        Color32::from_rgb(248, 113, 113)
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.label(RichText::new(&self.status_text).color(color).size(12.0));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} 条 (置顶 {}) · 占用 {} · SQLite WAL",
                                self.stats.total_items,
                                self.stats.pinned_items,
                                format_bytes(self.stats.total_stored_bytes)
                            ))
                            .weak()
                            .size(11.5),
                        );
                    });
                });
            });

        // Settings panel (modal window when toggled)
        if self.show_settings {
            let mut open = self.show_settings;
            egui::Window::new("ClipRelay 设置")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(420.0)
                .show(&ctx, |ui| {
                    let mut changed = false;
                    let mut retention_changed = false;
                    ui.label(RichText::new(format!("数据库路径: {}", self.db_path_display)).weak().size(11.5));
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        ui.label("单归档体积上限 (MB):");
                        changed |= ui
                            .add(egui::DragValue::new(&mut self.settings.max_archive_mb).range(5..=200))
                            .changed();
                    });
                    ui.horizontal(|ui| {
                        ui.label("自动分片阈值 (MB):");
                        changed |= ui
                            .add(egui::DragValue::new(&mut self.settings.chunk_size_mb).range(1..=32))
                            .changed();
                    });
                    ui.horizontal(|ui| {
                        ui.label("历史最多保留条数:");
                        let c = ui
                            .add(egui::DragValue::new(&mut self.settings.max_items).range(20..=2000))
                            .changed();
                        changed |= c;
                        retention_changed |= c;
                    });
                    ui.horizontal(|ui| {
                        ui.label("单库最大总容量 (MB):");
                        let c = ui
                            .add(egui::DragValue::new(&mut self.settings.max_total_mb).range(50..=5000))
                            .changed();
                        changed |= c;
                        retention_changed |= c;
                    });
                    changed |= ui
                        .checkbox(
                            &mut self.settings.exclude_sensitive_by_default,
                            "入库归档时默认取消勾选敏感文件 (.env / 私钥)",
                        )
                        .changed();

                    if changed {
                        self.save_settings_async(retention_changed);
                    }
                });
            self.show_settings = open;
        }

        // Left pane: Search, Filter Pills, Virtualized Queue
        let visible_indices = self.filtered_item_indices();
        egui::Panel::left("queue_pane")
            .resizable(true)
            .default_size(330.0)
            .min_size(250.0)
            .max_size(480.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width(ui.available_width() - 30.0)
                            .hint_text("搜索文件名 / 目录 / 内容…"),
                    );
                    if !self.search_query.is_empty() && ui.button("✕").clicked() {
                        self.search_query.clear();
                    }
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (key, label) in [
                        ("all", "全部"),
                        ("archive", "归档/代码"),
                        ("image", "图片"),
                        ("file", "文件"),
                        ("text", "文本"),
                        ("pinned", "置顶"),
                    ] {
                        if ui
                            .selectable_label(self.settings.filter_kind == key, label)
                            .clicked()
                        {
                            self.settings.filter_kind = key.to_string();
                            self.save_settings_async(false);
                        }
                    }
                });

                if !self.checked_ids.is_empty() {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("已勾选 {} 项组合打包", self.checked_ids.len()))
                                .strong()
                                .color(Color32::from_rgb(96, 165, 250)),
                        );
                        if ui.small_button("取消多选").clicked() {
                            self.checked_ids.clear();
                        }
                    });
                }

                ui.separator();

                if visible_indices.is_empty() {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("中转队列为空").weak().size(14.0));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("直接把项目文件夹/图片拖进来，\n或按 Ctrl+V 粘贴即可瞬时入库")
                                .weak()
                                .size(12.0),
                        );
                    });
                } else {
                    let row_height = 66.0;
                    let total_rows = visible_indices.len();
                    let mut action_select: Option<String> = None;
                    let mut action_export: Option<usize> = None;
                    let mut action_pin: Option<(String, bool)> = None;
                    let mut action_delete: Option<String> = None;

                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show_rows(ui, row_height, total_rows, |ui, range| {
                            for row_idx in range {
                                let item_idx = visible_indices[row_idx];
                                let item = &self.items[item_idx];
                                let is_selected = self.selected_id.as_deref() == Some(item.id.as_str());
                                let thumb_id = ensure_thumb_texture(
                                    &mut self.thumb_textures,
                                    &ctx,
                                    &item.blob_sha256,
                                    item.thumb_png.as_deref(),
                                );

                                let fill = if is_selected {
                                    ui.visuals().selection.bg_fill.linear_multiply(0.28)
                                } else {
                                    ui.visuals().faint_bg_color
                                };
                                let stroke = if is_selected {
                                    Stroke::new(1.2_f32, Color32::from_rgb(59, 130, 246))
                                } else {
                                    Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color)
                                };

                                egui::Frame::NONE
                                    .fill(fill)
                                    .stroke(stroke)
                                    .corner_radius(6.0)
                                    .inner_margin(egui::Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.set_min_height(row_height - 14.0);
                                        ui.horizontal(|ui| {
                                            let mut checked = self.checked_ids.contains(&item.id);
                                            if ui.checkbox(&mut checked, "").changed() {
                                                if checked {
                                                    self.checked_ids.insert(item.id.clone());
                                                } else {
                                                    self.checked_ids.remove(&item.id);
                                                }
                                            }

                                            if let Some(tid) = thumb_id {
                                                ui.image((tid, Vec2::new(36.0, 36.0)));
                                            }

                                            let resp = ui
                                                .vertical(|ui| {
                                                    ui.horizontal(|ui| {
                                                        let (badge_txt, badge_col) = kind_badge(item.kind);
                                                        ui.label(
                                                            RichText::new(badge_txt)
                                                                .size(10.5)
                                                                .color(Color32::WHITE)
                                                                .background_color(badge_col),
                                                        );
                                                        let short_title: String =
                                                            item.title.chars().take(24).collect();
                                                        ui.label(RichText::new(short_title).strong().size(13.0));
                                                    });
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{} · {} · {}",
                                                            if item.file_count > 1 {
                                                                format!("{} 文件", item.file_count)
                                                            } else {
                                                                item.mime.clone()
                                                            },
                                                            format_bytes(item.raw_size),
                                                            format_timestamp(item.updated_at)
                                                        ))
                                                        .weak()
                                                        .size(11.0),
                                                    );
                                                })
                                                .response
                                                .interact(egui::Sense::click());

                                            if resp.clicked() {
                                                action_select = Some(item.id.clone());
                                            }
                                            if resp.double_clicked() {
                                                action_export = Some(item_idx);
                                            }

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .small_button("✕")
                                                        .on_hover_text("删除")
                                                        .clicked()
                                                    {
                                                        action_delete = Some(item.id.clone());
                                                    }
                                                    if ui
                                                        .small_button(if item.pinned { "★" } else { "☆" })
                                                        .on_hover_text("置顶（永不自动淘汰）")
                                                        .clicked()
                                                    {
                                                        action_pin = Some((item.id.clone(), !item.pinned));
                                                    }
                                                    if ui
                                                        .small_button("⚡")
                                                        .on_hover_text("一键复制送入 AI")
                                                        .clicked()
                                                    {
                                                        action_export = Some(item_idx);
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });

                    if let Some(id) = action_select {
                        self.selected_id = Some(id.clone());
                        self.settings.selected_item_id = Some(id);
                        self.save_settings_async(false);
                        self.request_default_preview_for_selected();
                    }
                    if let Some(idx) = action_export {
                        let item = self.items[idx].clone();
                        self.trigger_export(vec![item]);
                    }
                    if let Some((id, pinned)) = action_pin {
                        // Optimistic local update so pin toggle & ordering reflect immediately.
                        if let Some(it) = self.items.iter_mut().find(|it| it.id == id) {
                            if it.pinned != pinned {
                                it.pinned = pinned;
                                if pinned {
                                    self.stats.pinned_items += 1;
                                } else {
                                    self.stats.pinned_items = self.stats.pinned_items.saturating_sub(1);
                                }
                                self.items.sort_by(|a, b| {
                                    b.pinned
                                        .cmp(&a.pinned)
                                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                                });
                            }
                        }
                        self.dispatch_job(WorkerJob::SetPinned { item_id: id, pinned }, false);
                    }
                    if let Some(id) = action_delete {
                        self.checked_ids.remove(&id);
                        self.dispatch_job(WorkerJob::DeleteItem(id), true);
                    }
                }
            });

        // Right pane: Inspector, Directory Tree, Image/Code Preview, Multi-Part Stepper, Outbound Bar
        egui::CentralPanel::default().show(ui, |ui| {
            // Outbound action bar pinned at bottom of right pane
            let export_count = self.export_target_count();
            let is_combo = self.checked_ids.len() > 1;
            let selected_idx = self.selected_item_index();

            egui::Panel::bottom("outbound_bar")
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 8)))
                .show(ui, |ui| {
                    // Multi-part stepper if last export had > 1 part
                    let mut copy_part_job: Option<(usize, usize, String)> = None;
                    if let Some(mp) = &self.multipart {
                        let total = mp.parts.len();
                        let mut copy_idx: Option<usize> = None;
                        egui::Frame::NONE
                            .fill(ui.visuals().faint_bg_color)
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(59, 130, 246)))
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "分片传输 ({} · {}/{} 已复制):",
                                            mp.archive_name,
                                            mp.copied_parts.len(),
                                            total
                                        ))
                                        .strong(),
                                    );
                                    for idx in 0..total {
                                        let done = mp.copied_parts.contains(&idx);
                                        let label = if done {
                                            format!("✓ 片 {}", idx + 1)
                                        } else {
                                            format!("片 {}", idx + 1)
                                        };
                                        if ui.selectable_label(mp.last_copied_idx == idx, label).clicked() {
                                            copy_idx = Some(idx);
                                        }
                                    }
                                    let next_idx = (mp.last_copied_idx + 1) % total;
                                    if ui.button(format!("⚡ 复制下一片 ({}/{total})", next_idx + 1)).clicked() {
                                        copy_idx = Some(next_idx);
                                    }
                                });
                            });
                        if let Some(idx) = copy_idx {
                            if let Some(part_txt) = mp.parts.get(idx) {
                                copy_part_job = Some((idx, total, part_txt.clone()));
                            }
                        }
                        ui.add_space(6.0);
                    }
                    if let Some((idx, total, text)) = copy_part_job {
                        self.dispatch_job(WorkerJob::CopyPart { idx, total, text }, true);
                    }

                    ui.horizontal(|ui| {
                        let cta_label = if is_combo {
                            format!("⚡ 合并 {} 项并复制送入 AI (Enter)", export_count)
                        } else {
                            "⚡ 复制送入 AI（纯文本载荷 · Enter）".to_string()
                        };
                        let primary_btn = egui::Button::new(RichText::new(cta_label).strong().color(Color32::WHITE))
                            .fill(Color32::from_rgb(37, 99, 235))
                            .min_size(Vec2::new(240.0, 34.0));
                        if ui.add_enabled(export_count > 0, primary_btn).clicked() {
                            let targets = self.active_export_targets();
                            self.trigger_export(targets);
                        }

                        if let Some(idx) = selected_idx {
                            if ui
                                .add_sized(Vec2::new(110.0, 34.0), egui::Button::new("📋 原生复制"))
                                .on_hover_text("图片按原生位图、文本按纯文本复制给本地其他软件")
                                .clicked()
                            {
                                let sel = self.items[idx].clone();
                                self.dispatch_job(WorkerJob::CopyNative(sel), true);
                            }

                            if ui
                                .add_sized(Vec2::new(96.0, 34.0), egui::Button::new("💾 另存为"))
                                .clicked()
                            {
                                let title = self.items[idx].title.clone();
                                if let Some(path) = rfd::FileDialog::new()
                                    .set_file_name(&title)
                                    .save_file()
                                {
                                    let sel = self.items[idx].clone();
                                    self.dispatch_job(
                                        WorkerJob::SaveItem {
                                            item: sel,
                                            target: path,
                                        },
                                        true,
                                    );
                                }
                            }
                        }
                    });
                });

            // Main inspector body
            if is_combo {
                ui.heading(format!("多条组合打包模式（已选 {} 项）", export_count));
                ui.label(
                    RichText::new(
                        "勾选的项目目录归档会保持原相对路径，图片/单文件会自动归类至 attachments/，笔记归类至 notes/，一次性封装送入 AI。",
                    )
                    .weak(),
                );
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for it in self.items.iter().filter(|it| self.checked_ids.contains(&it.id)) {
                        ui.horizontal(|ui| {
                            let (b, c) = kind_badge(it.kind);
                            ui.label(RichText::new(b).size(11.0).color(Color32::WHITE).background_color(c));
                            ui.label(RichText::new(&it.title).strong());
                            ui.label(
                                RichText::new(format!(
                                    "{} 文件 · {}",
                                    it.file_count,
                                    format_bytes(it.raw_size)
                                ))
                                .weak(),
                            );
                        });
                        ui.add_space(4.0);
                    }
                });
            } else if let Some(idx) = selected_idx {
                let item_kind = self.items[idx].kind;
                {
                    let item = &self.items[idx];
                    ui.horizontal(|ui| {
                        let (b, c) = kind_badge(item.kind);
                        ui.label(RichText::new(b).size(11.0).color(Color32::WHITE).background_color(c));
                        ui.heading(&item.title);
                    });
                    ui.label(
                        RichText::new(format!(
                            "{} · {} 文件{} · 更新于 {}",
                            format_bytes(item.raw_size),
                            item.file_count,
                            if item.media_count > 0 {
                                format!("（含 {} 媒体/非文本）", item.media_count)
                            } else {
                                String::new()
                            },
                            format_timestamp(item.updated_at)
                        ))
                        .weak()
                        .size(12.0),
                    );
                }
                ui.separator();

                match item_kind {
                    ItemKind::Archive | ItemKind::Code => {
                        let mut unchecked_update: Option<Vec<String>> = None;
                        let mut preview_target: Option<String> = None;

                        {
                            let item = &self.items[idx];
                            let sensitive_total = item.manifest.iter().filter(|m| m.is_sensitive).count();
                            let mut unchecked_set: HashSet<String> =
                                item.unchecked_paths.iter().cloned().collect();
                            let mut unchecked_changed = false;

                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.tree_filter)
                                        .desired_width(200.0)
                                        .hint_text("筛选归档内路径…"),
                                );
                                if ui.small_button("全选").clicked() {
                                    unchecked_set.clear();
                                    unchecked_changed = true;
                                }
                                if ui.small_button("反选").clicked() {
                                    for m in &item.manifest {
                                        if unchecked_set.contains(&m.path) {
                                            unchecked_set.remove(&m.path);
                                        } else {
                                            unchecked_set.insert(m.path.clone());
                                        }
                                    }
                                    unchecked_changed = true;
                                }
                                if sensitive_total > 0
                                    && ui.small_button(format!("⚠ 排除敏感 ({sensitive_total})")).clicked()
                                {
                                    for m in &item.manifest {
                                        if m.is_sensitive {
                                            unchecked_set.insert(m.path.clone());
                                        }
                                    }
                                    unchecked_changed = true;
                                }
                            });
                            ui.add_space(4.0);

                            let tf = self.tree_filter.trim().to_lowercase();
                            let filtered_manifest_indices: Vec<usize> = item
                                .manifest
                                .iter()
                                .enumerate()
                                .filter_map(|(m_idx, m)| {
                                    if tf.is_empty() || m.path.to_lowercase().contains(&tf) {
                                        Some(m_idx)
                                    } else {
                                        None
                                    }
                                })
                                .collect();

                            let tree_height = (ui.available_height() * 0.48).clamp(130.0, 290.0);
                            egui::ScrollArea::vertical()
                                .id_salt("archive_tree_scroll")
                                .max_height(tree_height)
                                .auto_shrink([false, false])
                                .show_rows(ui, 24.0, filtered_manifest_indices.len(), |ui, range| {
                                    for row_idx in range {
                                        let entry = &item.manifest[filtered_manifest_indices[row_idx]];
                                        let mut is_checked = !unchecked_set.contains(&entry.path);
                                        ui.horizontal(|ui| {
                                            if ui.checkbox(&mut is_checked, "").changed() {
                                                if is_checked {
                                                    unchecked_set.remove(&entry.path);
                                                } else {
                                                    unchecked_set.insert(entry.path.clone());
                                                }
                                                unchecked_changed = true;
                                            }
                                            let icon = if is_image_path(&entry.path) {
                                                "🖼"
                                            } else if entry.path.to_lowercase().ends_with(".pdf") {
                                                "📕"
                                            } else if entry.is_binary {
                                                "📦"
                                            } else {
                                                "📄"
                                            };
                                            let is_active = self
                                                .active_preview
                                                .as_ref()
                                                .map(|p| p.entry_path == entry.path)
                                                .unwrap_or(false);
                                            if ui
                                                .selectable_label(is_active, format!("{icon} {}", entry.path))
                                                .clicked()
                                            {
                                                preview_target = Some(entry.path.clone());
                                            }
                                            if entry.is_sensitive {
                                                ui.label(
                                                    RichText::new("敏感")
                                                        .size(10.0)
                                                        .color(Color32::WHITE)
                                                        .background_color(Color32::from_rgb(220, 38, 38)),
                                                );
                                            }
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.label(RichText::new(format_bytes(entry.size)).weak().size(11.0));
                                            });
                                        });
                                    }
                                });

                            if unchecked_changed {
                                unchecked_update = Some(unchecked_set.into_iter().collect());
                            }
                        }

                        if let Some(next_vec) = unchecked_update {
                            // Optimistic local update so checkboxes never bounce back waiting for SQLite.
                            let item_id = self.items[idx].id.clone();
                            self.items[idx].unchecked_paths = next_vec.clone();
                            self.dispatch_job(
                                WorkerJob::SetUnchecked {
                                    item_id,
                                    unchecked: next_vec,
                                },
                                false,
                            );
                        }
                        if let Some(path) = preview_target {
                            let item = self.items[idx].clone();
                            self.dispatch_job(
                                WorkerJob::PreviewEntry {
                                    item,
                                    entry_path: path,
                                },
                                false,
                            );
                        }

                        ui.separator();
                        self.render_preview_area(ui);
                    }
                    ItemKind::Image | ItemKind::Text => {
                        self.render_preview_area(ui);
                    }
                    ItemKind::File => {
                        let item = &self.items[idx];
                        ui.add_space(12.0);
                        ui.label(format!("文件名: {}", item.title));
                        ui.label(format!("MIME 类型: {}", item.mime));
                        ui.label(format!("原始体积: {}", format_bytes(item.raw_size)));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("点击下方「⚡ 复制送入 AI」即可封装为无损纯文本载荷送入浏览器还原为原始文件附件。")
                                .weak(),
                        );
                    }
                }
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new(
                            "拖入项目文件夹 / 选定文件 / 图片，\n或按 Ctrl+V 粘贴剪贴板内容即可开始中转",
                        )
                        .weak()
                        .size(15.0),
                    );
                });
            }
        });
    }

    fn on_exit(&mut self) {
        if self.pending_window_save.take().is_some() {
            if let Ok(db) = RelayDb::open_path(&self.db_path) {
                let _ = db.save_settings(&self.settings);
            }
        }
    }
}

impl RelayApp {
    fn render_preview_area(&self, ui: &mut egui::Ui) {
        let Some(preview) = &self.active_preview else {
            ui.label(RichText::new("点击上方任意文件可实时预览内容或图片").weak().size(12.0));
            return;
        };

        if let Some(tex) = &preview.texture {
            if let Some((w, h)) = preview.image_dims {
                ui.label(
                    RichText::new(format!("🖼 {} ({w} × {h})", preview.entry_path))
                        .weak()
                        .size(11.5),
                );
                let avail = ui.available_size();
                let scale = (avail.x / w as f32).min((avail.y - 8.0) / h as f32).min(1.0).max(0.05);
                ui.image((tex.id(), Vec2::new(w as f32 * scale, h as f32 * scale)));
            }
        } else if let Some(text) = &preview.text {
            ui.label(RichText::new(format!("📄 {}", preview.entry_path)).weak().size(11.5));
            egui::ScrollArea::both()
                .id_salt("text_preview_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(text).monospace().size(12.0))
                            .selectable(true),
                    );
                });
        }
    }
}
