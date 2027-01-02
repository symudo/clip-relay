use crate::pipe::{GuiToHostMessage, PipeServer, PipeServerEvent};
use crate::state::{
    ArchiveTreeStats, ClipRelayReaderApp, ItemDetail, NativeCopyPayload, NavSection, PreviewLoaded,
    ReaderEvent, ReaderPreviewError,
};
use crate::watcher::{read_db_snapshot, spawn_db_watcher};
use chrono::Local;
use cpui::Waker;
use relay_core::clipboard::{write_clipboard_png_as_image, write_clipboard_text};
use relay_core::ingest::{
    apply_redacted_manifest_view, build_outbound_payload_from_loaded, is_plain_text_excluded,
    load_non_archive_preview_from_bytes, redact_loaded_item, save_item_bytes_to_disk,
    EntryPreviewData, LoadedRelayItem,
};
use relay_core::protocol::{format_bytes, ActiveArchiveCache, IndexedZipArchive};
use relay_core::secret_scanner::redact_secrets_in_text;
use relay_core::storage::{default_excluded_apps, ItemKind, RelayDb};
use relay_ui_common::{
    decode_bitmap_from_bytes, MultipartState, PendingToast, SearchSyncOutcome,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::time::Instant;

pub(crate) fn wake_ui(waker: &Option<Waker>) {
    if let Some(w) = waker {
        w.wake();
    }
}

pub(crate) fn send_ev(tx: &Sender<ReaderEvent>, waker: &Option<Waker>, ev: ReaderEvent) {
    let _ = tx.send(ev);
    wake_ui(waker);
}

pub(crate) fn send_status(
    tx: &Sender<ReaderEvent>,
    waker: &Option<Waker>,
    text: impl Into<String>,
    is_error: bool,
    toast: bool,
    clears_busy: bool,
) {
    send_ev(
        tx,
        waker,
        ReaderEvent::Status {
            text: text.into(),
            is_error,
            toast,
            clears_busy,
        },
    );
}

pub(crate) fn redact_export_item(item: &LoadedRelayItem) -> Result<LoadedRelayItem, String> {
    redact_loaded_item(item)
        .map(|(redacted, _)| redacted)
        .map_err(|err| format!("脱敏处理失败: {err}"))
}


pub(crate) fn load_preview_with_cache(
    db_path: &Path,
    archive_cache: &ActiveArchiveCache,
    item_id: &str,
    item_hint: Option<(ItemKind, String)>,
    entry_path: &str,
) -> Result<EntryPreviewData, ReaderPreviewError> {
    const DB_ERR_PREFIX: &str = "\x00db:";

    let load_archive_via_cache =
        |kind: ItemKind, sha: &str| -> Result<EntryPreviewData, ReaderPreviewError> {
            let cached = archive_cache
                .get_or_load(sha, || {
                    let raw = RelayDb::with_read_only_retry(db_path, |db| {
                        db.get_blob_by_sha256(sha)
                    })
                    .map_err(|e| format!("{DB_ERR_PREFIX}{e}"))?;
                    IndexedZipArchive::new(raw)
                })
                .map_err(|e| {
                    if let Some(db_err) = e.strip_prefix(DB_ERR_PREFIX) {
                        ReaderPreviewError::Db(db_err.to_string())
                    } else {
                        ReaderPreviewError::Preview(e)
                    }
                })?;
            let mut archive = cached
                .lock()
                .map_err(|_| ReaderPreviewError::Preview("归档缓存锁异常".to_string()))?;
            archive
                .extract_preview(kind, entry_path)
                .map_err(ReaderPreviewError::Preview)
        };

    if let Some((kind, ref sha)) = item_hint {
        if matches!(kind, ItemKind::Archive | ItemKind::Code) {
            return load_archive_via_cache(kind, sha);
        }
    }

    enum NonHintOutcome {
        ArchiveRef(ItemKind, String),
        NonArchiveRaw(ItemKind, Vec<u8>),
    }

    let outcome = RelayDb::with_read_only_retry(db_path, |db| {
        let blob_ref = db
            .get_item_blob_ref(item_id)?
            .ok_or_else(|| "条目不存在".to_string())?;
        if matches!(blob_ref.kind, ItemKind::Archive | ItemKind::Code) {
            Ok(NonHintOutcome::ArchiveRef(
                blob_ref.kind,
                blob_ref.blob_sha256,
            ))
        } else {
            let raw = db.get_blob_by_sha256(&blob_ref.blob_sha256)?;
            Ok(NonHintOutcome::NonArchiveRaw(blob_ref.kind, raw))
        }
    })
    .map_err(ReaderPreviewError::Db)?;

    match outcome {
        NonHintOutcome::ArchiveRef(kind, sha) => load_archive_via_cache(kind, &sha),
        NonHintOutcome::NonArchiveRaw(kind, raw) => {
            Ok(load_non_archive_preview_from_bytes(kind, raw, entry_path))
        }
    }
}

pub(crate) fn format_reader_preview_text(data: &EntryPreviewData, is_redacted: bool) -> String {
    if data.is_image || data.is_binary {
        return String::new();
    }
    let raw_text = String::from_utf8_lossy(&data.bytes).into_owned();
    if is_redacted {
        redact_secrets_in_text(&raw_text).redacted_text
    } else {
        raw_text
    }
}

pub(crate) fn prepare_native_copy_payload(
    db_path: &Path,
    item_id: &str,
    override_unchecked: Option<&[String]>,
    is_redacted: bool,
) -> Result<NativeCopyPayload, String> {
    let (mut meta, mut bytes) = RelayDb::with_read_only_retry(db_path, |db| {
        let mut meta = db
            .get_item_meta(item_id)?
            .ok_or_else(|| "记录不存在".to_string())?;
        if let Some(ov) = override_unchecked {
            meta.unchecked_paths = ov.to_vec();
        }
        let bytes = db.get_item_bytes(item_id)?;
        Ok((meta, bytes))
    })
    .map_err(|err| format!("读取记录失败: {err}"))?;

    if is_redacted {
        let redacted = redact_export_item(&LoadedRelayItem {
            meta,
            raw_bytes: bytes,
        })?;
        meta = redacted.meta;
        bytes = redacted.raw_bytes;
    }

    if meta.kind == ItemKind::Image {
        Ok(NativeCopyPayload::Image {
            bytes,
            title: meta.title,
        })
    } else if meta.kind == ItemKind::Text {
        if is_plain_text_excluded(&meta) {
            Err("当前纯文本包含敏感密钥且已被默认排除，请先点击「一键脱敏」或「允许原样导出」后再复制".to_string())
        } else {
            Ok(NativeCopyPayload::Text {
                text: String::from_utf8_lossy(&bytes).into_owned(),
                title: meta.title,
            })
        }
    } else {
        Err("归档与二进制文件请使用「发送到浏览器」或「复制送入 AI」".to_string())
    }
}

#[cfg(test)]
pub(crate) fn write_clipboard_text_or_sink(
    text: &str,
    sink: Option<&Arc<Mutex<Vec<String>>>>,
) -> Result<u32, String> {
    if let Some(sink) = sink {
        sink.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(text.to_string());
        return Ok(0);
    }
    write_clipboard_text(text)
}

impl ClipRelayReaderApp {
    pub(crate) fn ensure_background_services(&mut self) {
        if self.bg_started {
            return;
        }
        self.bg_started = true;

        // 1. Start Named Pipe server for zero-port Native Messaging bridge
        let tx_pipe = self.tx.clone();
        let waker_pipe = Arc::clone(&self.shared_waker);
        let server = Arc::new(PipeServer::start(move |ev| {
            let w = waker_pipe.lock().ok().and_then(|g| g.clone());
            match ev {
                PipeServerEvent::ClientsChanged(cnt) => {
                    send_ev(&tx_pipe, &w, ReaderEvent::PipeClientsChanged(cnt));
                }
                PipeServerEvent::PushAck { ok, summary, .. } => {
                    send_ev(&tx_pipe, &w, ReaderEvent::PushAck { ok, summary });
                }
            }
        }));
        self.bridge_clients = server.connected_count();
        self.pipe_server = Some(server);

        // 2. Start directory watcher + 2s stat fallback
        let tx_watch = self.tx.clone();
        let waker_watch = Arc::clone(&self.shared_waker);
        let guard = spawn_db_watcher(
            Arc::clone(&self.shared_watch_path),
            Arc::clone(&self.auto_refresh_flag),
            Arc::clone(&self.archive_cache),
            move |path, _fp| {
                let w = waker_watch.lock().ok().and_then(|g| g.clone());
                match read_db_snapshot(&path) {
                    Ok(snap) => send_ev(
                        &tx_watch,
                        &w,
                        ReaderEvent::SnapshotLoaded {
                            db_path: path,
                            items: snap.items,
                            stats: snap.stats,
                            excluded_apps: snap.excluded_apps,
                            fingerprint: snap.fingerprint,
                            broadcast_to_browser: true,
                            silent: true,
                        },
                    ),
                    Err(error) => send_ev(
                        &tx_watch,
                        &w,
                        ReaderEvent::SnapshotFailed {
                            db_path: path,
                            error,
                        },
                    ),
                }
            },
        );
        self._watcher_guard = Some(guard);
    }

    pub(crate) fn spawn_worker<F>(&self, work: F)
    where
        F: FnOnce(Sender<ReaderEvent>, Option<Waker>) + Send + 'static,
    {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || work(tx, waker));
    }

    pub(crate) fn switch_db_path(&mut self, next_path: PathBuf, persist_custom: bool) {
        self.db_path = next_path.clone();
        if let Ok(mut g) = self.shared_watch_path.lock() {
            *g = next_path.clone();
        }
        self.config.db_path = if persist_custom {
            Some(next_path.to_string_lossy().into_owned())
        } else {
            None
        };
        self.save_config();
        self.detail_cache.clear();
        self.cached_tree_rows.clear();
        self.cached_tree_stats = ArchiveTreeStats::default();
        self.tree_cache_sig = (String::new(), String::new(), 0);
        self.archive_cache.clear();
        self.temp_unchecked_overrides.clear();
        self.redacted_items.clear();
        self.plain_text_override_items.clear();
        self.redaction_auto_rechecked.clear();
        self.checked_ids.clear();
        self.active_preview = None;
        self.selected_id = None;
        self.selected_tag = None;
        self.search_match_ids = None;
        self.search_debounce.reset();
        self.excluded_apps = default_excluded_apps();
        self.trigger_refresh(false);
    }

    pub(crate) fn trigger_refresh(&mut self, silent: bool) {
        let path = self.db_path.clone();
        if !silent {
            self.busy_count += 1;
        }
        self.spawn_worker(move |tx, waker| match read_db_snapshot(&path) {
            Ok(snap) => send_ev(
                &tx,
                &waker,
                ReaderEvent::SnapshotLoaded {
                    db_path: path,
                    items: snap.items,
                    stats: snap.stats,
                    excluded_apps: snap.excluded_apps,
                    fingerprint: snap.fingerprint,
                    broadcast_to_browser: !silent,
                    silent,
                },
            ),
            Err(error) => send_ev(
                &tx,
                &waker,
                ReaderEvent::SnapshotFailed {
                    db_path: path,
                    error,
                },
            ),
        });
    }

    pub(crate) fn load_item_detail_async(&mut self, item_id: String) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        let seq = self.detail_seq;
        self.detail_loading_id = Some(item_id.clone());
        let db_path = self.db_path.clone();
        let is_redacted = self.redacted_items.contains(&item_id);

        self.spawn_worker(move |tx, waker| {
            let res = RelayDb::with_read_only_retry(&db_path, |db| db.get_item_meta(&item_id));
            match res {
                Ok(Some(mut meta)) => {
                    if is_redacted {
                        apply_redacted_manifest_view(meta.kind, &mut meta.manifest);
                    }
                    let detail = ItemDetail {
                        manifest: meta.manifest,
                        default_unchecked: meta.unchecked_paths,
                    };
                    send_ev(
                        &tx,
                        &waker,
                        ReaderEvent::ItemDetailLoaded {
                            seq,
                            item_id,
                            detail,
                        },
                    );
                }
                Ok(None) => send_ev(
                    &tx,
                    &waker,
                    ReaderEvent::ItemDetailFailed {
                        seq,
                        item_id,
                        text: "该条目已不在当前数据库中，请刷新".to_string(),
                    },
                ),
                Err(err) => send_ev(
                    &tx,
                    &waker,
                    ReaderEvent::ItemDetailFailed {
                        seq,
                        item_id,
                        text: format!("读取详情失败: {err}"),
                    },
                ),
            }
        });
    }

    pub(crate) fn load_preview_async(&mut self, item_id: String, entry_path: String) {
        self.preview_seq = self.preview_seq.wrapping_add(1);
        let seq = self.preview_seq;
        let db_path = self.db_path.clone();
        let is_redacted = self.redacted_items.contains(&item_id);
        let archive_cache = Arc::clone(&self.archive_cache);
        let item_hint = self
            .items
            .iter()
            .find(|it| it.id == item_id)
            .map(|it| (it.kind, it.blob_sha256.clone()));

        self.spawn_worker(move |tx, waker| {
            match load_preview_with_cache(
                &db_path,
                &archive_cache,
                &item_id,
                item_hint,
                &entry_path,
            ) {
                Ok(data) => {
                    let byte_len = data.bytes.len();
                    let bitmap = if data.is_image {
                        decode_bitmap_from_bytes(&data.bytes).map(|(bmp, _)| bmp)
                    } else {
                        None
                    };
                    let text = format_reader_preview_text(&data, is_redacted);
                    send_ev(
                        &tx,
                        &waker,
                        ReaderEvent::PreviewLoaded(PreviewLoaded {
                            seq,
                            item_id,
                            entry_path,
                            is_image: data.is_image,
                            is_binary: data.is_binary,
                            truncated: data.truncated,
                            lang: data.lang,
                            mime: data.mime,
                            text,
                            bitmap,
                            byte_len,
                        }),
                    );
                }
                Err(ReaderPreviewError::Preview(err)) => {
                    send_status(&tx, &waker, format!("预览失败: {err}"), true, false, false);
                }
                Err(ReaderPreviewError::Db(err)) => {
                    send_status(
                        &tx,
                        &waker,
                        format!("读取预览数据失败: {err}"),
                        true,
                        false,
                        false,
                    );
                }
            }
        });
    }

    pub(crate) fn spawn_read_only_search(&self, seq: u64, q: String) {
        let db_path = self.db_path.clone();
        self.spawn_worker(move |tx, waker| {
            if let Ok(ids) = RelayDb::with_read_only_retry(&db_path, |db| db.search_item_ids(&q)) {
                send_ev(
                    &tx,
                    &waker,
                    ReaderEvent::SearchMatched {
                        seq,
                        query: q,
                        matched_ids: ids,
                    },
                );
            }
        });
    }

    pub(crate) fn apply_search_sync_outcome(&mut self, outcome: SearchSyncOutcome) -> bool {
        match outcome {
            SearchSyncOutcome::Idle => false,
            SearchSyncOutcome::Cleared | SearchSyncOutcome::Scheduled => {
                self.search_match_ids = None;
                false
            }
            SearchSyncOutcome::Dispatch { seq, query } => {
                self.search_match_ids = None;
                self.spawn_read_only_search(seq, query);
                true
            }
        }
    }

    pub(crate) fn dispatch_search_query(&mut self) {
        self.search_match_ids = None;
        if let Some((seq, q)) = self.search_debounce.dispatch(&self.search_query) {
            self.spawn_read_only_search(seq, q);
        }
    }

    pub(crate) fn sync_search_query(&mut self) {
        self.sync_search_query_at(Instant::now());
    }

    pub(crate) fn sync_search_query_at(&mut self, now: Instant) -> bool {
        let outcome = self.search_debounce.sync_at(
            &self.search_query,
            self.search_match_ids.is_some(),
            now,
            self.waker.clone(),
        );
        self.apply_search_sync_outcome(outcome)
    }

    pub(crate) fn flush_debounced_search_if_due(&mut self) {
        let outcome = self.search_debounce.flush_if_due(
            &self.search_query,
            self.search_match_ids.is_some(),
            Instant::now(),
            self.waker.clone(),
        );
        self.apply_search_sync_outcome(outcome);
    }
}

impl ClipRelayReaderApp {
    pub(crate) fn target_item_ids(&self) -> Vec<String> {
        if !self.checked_ids.is_empty() {
            return self
                .items
                .iter()
                .filter(|it| self.checked_ids.contains(&it.id))
                .map(|it| it.id.clone())
                .collect();
        }
        self.selected_id.iter().cloned().collect()
    }

    pub(crate) fn trigger_send_to_browser(&mut self) {
        let ids = self.target_item_ids();
        self.trigger_send_to_browser_ids(ids);
    }

    pub(crate) fn trigger_send_to_browser_ids(&mut self, ids: Vec<String>) {
        if ids.is_empty() {
            self.push_toast("请先选中或勾选至少 1 条记录", true);
            return;
        }
        let Some(server) = &self.pipe_server else {
            self.push_toast("本地桥接服务尚未就绪", true);
            return;
        };
        let mut overrides = HashMap::new();
        for id in &ids {
            if let Some(ov) = self.temp_unchecked_overrides.get(id) {
                overrides.insert(id.clone(), ov.clone());
            }
        }
        let redacted_item_ids: Vec<String> = ids
            .iter()
            .filter(|id| self.redacted_items.contains(*id))
            .cloned()
            .collect();
        let transfer_id = format!(
            "gui-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let delivered = server.broadcast(&GuiToHostMessage::PushToBrowser {
            transfer_id,
            db_path: self.db_path.to_string_lossy().into_owned(),
            item_ids: ids.clone(),
            unchecked_overrides: overrides,
            restore_mode: None,
            redacted_item_ids,
        });
        if delivered == 0 {
            self.push_toast(
                "尚未检测到浏览器扩展在线：请先在「浏览器连接」完成配对，并打开浏览器扩展侧边栏",
                true,
            );
            if !self.mini_mode {
                self.nav = NavSection::Bridge;
            }
        } else {
            self.status_text = format!(
                "已向浏览器扩展发送 {} 条记录，正在 512 KB 分片直注当前 AI 对话…",
                ids.len()
            );
            self.status_is_error = false;
            self.push_toast("已发送至浏览器扩展，正在注入当前 AI 页面…", false);
        }
    }

    pub(crate) fn trigger_copy_for_ai(&mut self) {
        self.trigger_copy_for_ai_with_paste(false);
    }

    pub(crate) fn trigger_copy_for_ai_with_paste(&mut self, direct_paste: bool) {
        let ids = self.target_item_ids();
        self.trigger_copy_for_ai_ids_with_paste(ids, direct_paste);
    }

    pub(crate) fn trigger_copy_for_ai_ids(&mut self, ids: Vec<String>) {
        self.trigger_copy_for_ai_ids_with_paste(ids, false);
    }

    pub(crate) fn trigger_copy_for_ai_ids_with_paste(&mut self, ids: Vec<String>, direct_paste: bool) {
        if ids.is_empty() {
            self.push_toast("请先选中或勾选至少 1 条记录", true);
            return;
        }
        self.busy_count += 1;
        let db_path = self.db_path.clone();
        let overrides = self.temp_unchecked_overrides.clone();
        let redacted_items = self.redacted_items.clone();
        let chunk_bytes = (self.chunk_size_mb_input as usize).saturating_mul(1024 * 1024);
        let max_archive_mb = self.config.max_archive_mb.max(500);
        #[cfg(test)]
        let test_clipboard_sink = self.test_clipboard_sink.clone();

        self.spawn_worker(move |tx, waker| {
            let loaded_res: Result<Vec<LoadedRelayItem>, String> =
                RelayDb::with_read_only_retry(&db_path, |db| {
                    let mut out = Vec::with_capacity(ids.len());
                    for id in &ids {
                        let mut meta = db
                            .get_item_meta(id)?
                            .ok_or_else(|| format!("记录已不存在: {id}"))?;
                        if let Some(ov) = overrides.get(id) {
                            meta.unchecked_paths = ov.clone();
                        }
                        let raw_bytes = db.get_item_bytes(id)?;
                        out.push(LoadedRelayItem { meta, raw_bytes });
                    }
                    Ok(out)
                });
            let mut loaded = match loaded_res {
                Ok(v) => v,
                Err(err) => {
                    send_status(
                        &tx,
                        &waker,
                        format!("读取数据库失败: {err}"),
                        true,
                        true,
                        true,
                    );
                    return;
                }
            };
            for item in &mut loaded {
                if redacted_items.contains(&item.meta.id) {
                    match redact_export_item(item) {
                        Ok(redacted) => *item = redacted,
                        Err(err) => {
                            send_status(&tx, &waker, err, true, true, true);
                            return;
                        }
                    }
                }
            }
            match build_outbound_payload_from_loaded(loaded, chunk_bytes, max_archive_mb) {
                Ok(payload) => {
                    if let Some(first) = payload.parts.first() {
                        #[cfg(test)]
                        let write_res = write_clipboard_text_or_sink(
                            first,
                            test_clipboard_sink.as_ref(),
                        );
                        #[cfg(not(test))]
                        let write_res = write_clipboard_text(first);
                        if let Err(err) = write_res {
                            send_status(
                                &tx,
                                &waker,
                                format!("写入剪贴板失败: {err}"),
                                true,
                                true,
                                true,
                            );
                            return;
                        }
                    }
                    send_ev(
                        &tx,
                        &waker,
                        ReaderEvent::ExportCopied {
                            archive_name: payload.archive_name,
                            parts: payload.parts,
                            is_plain_text: payload.is_plain_text,
                            file_count: payload.file_count,
                            media_count: payload.media_count,
                            direct_paste,
                        },
                    );
                }
                Err(err) => send_status(&tx, &waker, err, true, true, true),
            }
        });
    }

    pub(crate) fn trigger_copy_native(&mut self, item_id: String) {
        self.trigger_copy_native_with_paste(item_id, false);
    }

    pub(crate) fn trigger_copy_native_with_paste(&mut self, item_id: String, direct_paste: bool) {
        let db_path = self.db_path.clone();
        let override_unchecked = self.temp_unchecked_overrides.get(&item_id).cloned();
        let is_redacted = self.redacted_items.contains(&item_id);
        #[cfg(test)]
        let test_clipboard_sink = self.test_clipboard_sink.clone();
        self.busy_count += 1;

        self.spawn_worker(move |tx, waker| {
            let copy_res = match prepare_native_copy_payload(
                &db_path,
                &item_id,
                override_unchecked.as_deref(),
                is_redacted,
            ) {
                Ok(NativeCopyPayload::Image { bytes, title }) => {
                    write_clipboard_png_as_image(&bytes)
                        .map(|_| format!("已原生复制图片「{title}」到剪贴板"))
                }
                Ok(NativeCopyPayload::Text { text, title }) => {
                    #[cfg(test)]
                    let write_res =
                        write_clipboard_text_or_sink(&text, test_clipboard_sink.as_ref());
                    #[cfg(not(test))]
                    let write_res = write_clipboard_text(&text);
                    write_res.map(|_| format!("已原生复制文本「{title}」到剪贴板"))
                }
                Err(err) => Err(err),
            };
            match copy_res {
                Ok(status) => send_ev(
                    &tx,
                    &waker,
                    ReaderEvent::NativeCopyDone {
                        status,
                        direct_paste,
                    },
                ),
                Err(err) => send_status(&tx, &waker, err, true, true, true),
            }
        });
    }

    pub(crate) fn trigger_save_item(&mut self, item_id: String, target: PathBuf) {
        let db_path = self.db_path.clone();
        let override_unchecked = self.temp_unchecked_overrides.get(&item_id).cloned();
        let is_redacted = self.redacted_items.contains(&item_id);
        self.busy_count += 1;

        self.spawn_worker(move |tx, waker| {
            let res = RelayDb::with_read_only_retry(&db_path, |db| {
                let mut meta = db
                    .get_item_meta(&item_id)?
                    .ok_or_else(|| "记录不存在".to_string())?;
                if let Some(ov) = &override_unchecked {
                    meta.unchecked_paths = ov.clone();
                }
                let raw = db.get_item_bytes(&item_id)?;
                Ok((meta, raw))
            });
            match res {
                Ok((mut meta, mut raw)) => {
                    if is_redacted {
                        match redact_export_item(&LoadedRelayItem {
                            meta,
                            raw_bytes: raw,
                        }) {
                            Ok(redacted) => {
                                meta = redacted.meta;
                                raw = redacted.raw_bytes;
                            }
                            Err(err) => {
                                send_status(&tx, &waker, err, true, true, true);
                                return;
                            }
                        }
                    }
                    match save_item_bytes_to_disk(&meta, raw, &target) {
                        Ok(written) => send_status(
                            &tx,
                            &waker,
                            format!(
                                "已导出至 {} ({})",
                                target.display(),
                                format_bytes(written)
                            ),
                            false,
                            true,
                            true,
                        ),
                        Err(err) => send_status(&tx, &waker, err, true, true, true),
                    }
                }
                Err(err) => send_status(
                    &tx,
                    &waker,
                    format!("读取导出数据失败: {err}"),
                    true,
                    true,
                    true,
                ),
            }
        });
    }

    pub(crate) fn push_toast(&mut self, text: impl Into<String>, is_error: bool) {
        let s = text.into();
        self.status_text = s.clone();
        self.status_is_error = is_error;
        self.pending_toasts.push(PendingToast { text: s, is_error });
    }
}

struct SnapshotLoadedPayload {
    db_path: PathBuf,
    items: Vec<relay_core::storage::RelayItemSummary>,
    stats: relay_core::storage::StorageStats,
    excluded_apps: Vec<String>,
    fingerprint: crate::watcher::DbFingerprint,
    broadcast_to_browser: bool,
    silent: bool,
}

impl ClipRelayReaderApp {
    pub(crate) fn drain_events(&mut self) {
        self.flush_debounced_search_if_due();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                ReaderEvent::SnapshotLoaded {
                    db_path,
                    items,
                    stats,
                    excluded_apps,
                    fingerprint,
                    broadcast_to_browser,
                    silent,
                } => self.handle_snapshot_loaded(SnapshotLoadedPayload {
                    db_path,
                    items,
                    stats,
                    excluded_apps,
                    fingerprint,
                    broadcast_to_browser,
                    silent,
                }),
                ReaderEvent::SnapshotFailed { db_path, error } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if db_path != self.db_path {
                        continue;
                    }
                    self.db_error = Some(error.clone());
                    self.status_text = error;
                    self.status_is_error = true;
                }
                ReaderEvent::ItemDetailLoaded {
                    seq,
                    item_id,
                    detail,
                } => self.handle_item_detail_loaded(seq, item_id, detail),
                ReaderEvent::ItemDetailFailed { seq, item_id, text } => {
                    if seq == self.detail_seq
                        && self.detail_loading_id.as_deref() == Some(item_id.as_str())
                    {
                        self.detail_loading_id = None;
                    }
                    self.status_text = text;
                    self.status_is_error = true;
                }
                ReaderEvent::PreviewLoaded(p) => {
                    if p.seq == self.preview_seq {
                        self.active_preview = Some(p);
                    }
                }
                ReaderEvent::SearchMatched {
                    seq,
                    query,
                    matched_ids,
                } => {
                    if seq == self.search_debounce.seq() && query == self.search_query.trim() {
                        self.search_match_ids = Some(matched_ids.into_iter().collect());
                    }
                }
                ReaderEvent::ExportCopied {
                    archive_name,
                    parts,
                    is_plain_text,
                    file_count,
                    media_count,
                    direct_paste,
                } => self.handle_export_copied(
                    archive_name,
                    parts,
                    is_plain_text,
                    file_count,
                    media_count,
                    direct_paste,
                ),
                ReaderEvent::NativeCopyDone {
                    status,
                    direct_paste,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.push_toast(status, false);
                    if direct_paste {
                        self.schedule_direct_paste_after_copy();
                    }
                }
                ReaderEvent::Status {
                    text,
                    is_error,
                    toast,
                    clears_busy,
                } => self.handle_status_event(text, is_error, toast, clears_busy),
                ReaderEvent::PipeClientsChanged(cnt) => {
                    self.bridge_clients = cnt;
                }
                ReaderEvent::PushAck { ok, summary } => {
                    self.push_toast(summary, !ok);
                }
            }
        }
    }

    fn handle_snapshot_loaded(&mut self, payload: SnapshotLoadedPayload) {
        let SnapshotLoadedPayload {
            db_path,
            items,
            stats,
            excluded_apps,
            fingerprint,
            broadcast_to_browser,
            silent,
        } = payload;
        if !silent {
            self.busy_count = self.busy_count.saturating_sub(1);
        }
        if db_path != self.db_path {
            return;
        }
        self.items = items;
        self.stats = stats;
        self.excluded_apps = excluded_apps;
        self.last_fingerprint = fingerprint;
        self.db_error = None;
        self.db_revision = self.db_revision.wrapping_add(1);
        self.last_refresh_at = Some(Local::now().format("%H:%M:%S").to_string());

        let valid_ids: HashSet<&str> = self.items.iter().map(|i| i.id.as_str()).collect();
        self.checked_ids.retain(|id| valid_ids.contains(id.as_str()));
        self.detail_cache
            .retain(|id, _| valid_ids.contains(id.as_str()));
        self.temp_unchecked_overrides
            .retain(|id, _| valid_ids.contains(id.as_str()));
        self.redacted_items
            .retain(|id| valid_ids.contains(id.as_str()));
        self.plain_text_override_items
            .retain(|id| valid_ids.contains(id.as_str()));
        self.redaction_auto_rechecked
            .retain(|id, _| valid_ids.contains(id.as_str()));

        if let Some(ref active_tag) = self.selected_tag {
            if !self
                .items
                .iter()
                .any(|it| it.tags.iter().any(|t| t == active_tag))
            {
                self.selected_tag = None;
            }
        }

        if self
            .selected_id
            .as_deref()
            .map(|id| !valid_ids.contains(id))
            .unwrap_or(true)
        {
            self.selected_id = self.items.first().map(|i| i.id.clone());
            if let Some(sel) = self.selected_id.clone() {
                self.load_item_detail_async(sel);
            }
        }
        self.sync_archive_cache_for_selection();

        if !self.search_query.trim().is_empty() {
            self.dispatch_search_query();
        }

        if broadcast_to_browser {
            if let Some(server) = &self.pipe_server {
                server.broadcast(&GuiToHostMessage::DbChanged {
                    db_path: self.db_path.to_string_lossy().into_owned(),
                    revision: self.db_revision,
                });
            }
        }
        if !silent {
            self.status_text = format!(
                "已刷新只读数据库：{} 条记录，共 {}",
                self.stats.total_items,
                format_bytes(self.stats.total_raw_bytes)
            );
            self.status_is_error = false;
        }
    }

    fn handle_item_detail_loaded(&mut self, seq: u64, item_id: String, detail: ItemDetail) {
        if seq != self.detail_seq {
            return;
        }
        if self.detail_loading_id.as_deref() == Some(item_id.as_str()) {
            self.detail_loading_id = None;
        }
        let first_entry = detail
            .manifest
            .iter()
            .find(|m| !m.is_sensitive && !m.is_binary)
            .or_else(|| detail.manifest.first())
            .map(|m| m.path.clone());
        self.detail_cache.insert(item_id.clone(), Arc::new(detail));
        self.tree_version = self.tree_version.wrapping_add(1);

        if self.selected_id.as_deref() == Some(item_id.as_str()) {
            let preserved_entry = self
                .active_preview
                .as_ref()
                .filter(|p| p.item_id == item_id)
                .map(|p| p.entry_path.clone())
                .filter(|ep| {
                    self.detail_cache
                        .get(&item_id)
                        .map(|d| {
                            d.manifest.is_empty() || d.manifest.iter().any(|m| m.path == *ep)
                        })
                        .unwrap_or(false)
                });
            let entry = preserved_entry.or(first_entry).or_else(|| {
                self.items
                    .iter()
                    .find(|i| i.id == item_id)
                    .map(|i| i.title.clone())
            });
            if let Some(ep) = entry {
                self.load_preview_async(item_id, ep);
            }
        }
    }

    fn handle_export_copied(
        &mut self,
        archive_name: String,
        parts: Vec<String>,
        is_plain_text: bool,
        file_count: usize,
        media_count: usize,
        direct_paste: bool,
    ) {
        self.busy_count = self.busy_count.saturating_sub(1);
        if parts.len() <= 1 {
            self.multipart = None;
            let msg = if is_plain_text {
                format!("已复制纯文本「{archive_name}」到剪贴板")
            } else {
                format!(
                    "已复制「{archive_name}」({file_count} 文件 / {media_count} 媒体) 到剪贴板，去 AI 对话 Ctrl+V 即可"
                )
            };
            self.push_toast(msg, false);
            if direct_paste {
                self.schedule_direct_paste_after_copy();
            }
        } else {
            let total = parts.len();
            let mut copied = HashSet::new();
            copied.insert(0);
            self.multipart = Some(MultipartState {
                archive_name: archive_name.clone(),
                parts,
                copied_parts: copied,
                last_copied_idx: 0,
            });
            self.push_toast(
                format!("大归档「{archive_name}」已拆为 {total} 片，第 1 片已写入剪贴板"),
                false,
            );
        }
    }

    fn handle_status_event(&mut self, text: String, is_error: bool, toast: bool, clears_busy: bool) {
        if clears_busy {
            self.busy_count = self.busy_count.saturating_sub(1);
        }
        self.status_text = text.clone();
        self.status_is_error = is_error;
        if toast {
            self.pending_toasts.push(PendingToast { text, is_error });
        }
    }
}
