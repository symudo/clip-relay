#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine;
use relay_core::clipboard::{
    clipboard_sequence_number, read_system_clipboard, write_clipboard_png_as_image,
    write_clipboard_text, ClipboardPayload,
};
use relay_core::desktop::{restore_and_paste, DesktopEvent, DesktopHost, PasteResult};
use relay_core::ingest::{
    build_outbound_payload, ingest_clipboard_image, ingest_paths, ingest_text, load_entry_preview,
    save_item_to_disk, TextIngestOutcome, MAX_TEXT_PREVIEW_BYTES,
};
use relay_core::ipc::{
    parse_cli_action, signal_graceful_quit_and_wait, spawn_quit_listener, CliAction,
    QuitSignalGuard,
};
use relay_core::protocol::{
    format_bytes, infer_mime, sanitize_suggested_filename, truncate_utf8_preview,
    ArchiveEntryMeta, ArchiveReassembler,
};
use relay_core::storage::{
    default_db_path, ItemKind, RelayDb, RelayItemMeta, RelaySettings, StorageStats,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, DragDropEvent, Emitter, LogicalSize, Manager, Size, State, WindowEvent};

struct SharedCore {
    db_path: PathBuf,
    db: Mutex<Option<RelayDb>>,
    reassembler: Mutex<ArchiveReassembler>,
    clip_io_lock: Mutex<()>,
    last_clip_seq: AtomicU32,
    auto_capture: AtomicBool,
    minimize_to_tray: AtomicBool,
    auto_paste_on_enter: AtomicBool,
    exiting: AtomicBool,
    shutting_down: AtomicBool,
    pending_window_size: Mutex<Option<(f32, f32)>>,
    hotkey_error: Mutex<Option<String>>,
    desktop: Mutex<Option<Arc<DesktopHost>>>,
    // Kept alive until process teardown releases the OS named event handle.
    _quit_guard: Mutex<Option<QuitSignalGuard>>,
}

impl SharedCore {
    fn desktop_host(&self) -> Option<Arc<DesktopHost>> {
        self.desktop.lock().ok().and_then(|g| g.clone())
    }

    fn take_previous_window(&self) -> Option<isize> {
        self.desktop_host().and_then(|h| h.take_previous_window())
    }

    fn with_db<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut RelayDb) -> Result<R, String>,
    {
        let mut guard = self.db.lock().map_err(|_| "数据库锁异常".to_string())?;
        let db = guard.as_mut().ok_or_else(|| "数据库已关闭".to_string())?;
        f(db)
    }

    fn clean_shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.exiting.store(true, Ordering::SeqCst);
        self.auto_capture.store(false, Ordering::SeqCst);
        if let Ok(mut host_slot) = self.desktop.lock() {
            if let Some(host) = host_slot.take() {
                host.shutdown();
            }
        }
        if let Ok(mut guard) = self.db.lock() {
            if let Some(db) = guard.take() {
                if let Ok(mut pending) = self.pending_window_size.lock() {
                    if let Some((w, h)) = pending.take() {
                        let mut s = db.load_settings();
                        s.window_width = w;
                        s.window_height = h;
                        let _ = db.save_settings(&s);
                    }
                }
                db.prepare_clean_close();
                drop(db);
            }
        }
    }
}

struct AppState {
    core: Arc<SharedCore>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemDto {
    id: String,
    kind: ItemKind,
    title: String,
    mime: String,
    raw_size: usize,
    file_count: usize,
    media_count: usize,
    pinned: bool,
    created_at: i64,
    updated_at: i64,
    preview_text: String,
    thumb_data_url: Option<String>,
    blob_sha256: String,
    manifest: Vec<ArchiveEntryMeta>,
    unchecked_paths: Vec<String>,
}

impl From<RelayItemMeta> for ItemDto {
    fn from(m: RelayItemMeta) -> Self {
        let thumb_data_url = m.thumb_png.as_ref().map(|png| {
            let b64 = base64::engine::general_purpose::STANDARD.encode(png);
            format!("data:image/png;base64,{b64}")
        });
        Self {
            id: m.id,
            kind: m.kind,
            title: m.title,
            mime: m.mime,
            raw_size: m.raw_size,
            file_count: m.file_count,
            media_count: m.media_count,
            pinned: m.pinned,
            created_at: m.created_at,
            updated_at: m.updated_at,
            preview_text: m.preview_text,
            thumb_data_url,
            blob_sha256: m.blob_sha256,
            manifest: m.manifest,
            unchecked_paths: m.unchecked_paths,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatsDto {
    total_items: usize,
    pinned_items: usize,
    total_raw_bytes: usize,
    total_stored_bytes: usize,
}

impl From<StorageStats> for StatsDto {
    fn from(s: StorageStats) -> Self {
        Self {
            total_items: s.total_items,
            pinned_items: s.pinned_items,
            total_raw_bytes: s.total_raw_bytes,
            total_stored_bytes: s.total_stored_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapDto {
    items: Vec<ItemDto>,
    stats: StatsDto,
    settings: RelaySettings,
    db_path: String,
    hotkey_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotDto {
    items: Vec<ItemDto>,
    stats: StatsDto,
    select_id: Option<String>,
    status: Option<String>,
    is_error: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportDto {
    archive_name: String,
    parts: Vec<String>,
    is_plain_text: bool,
    file_count: usize,
    status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewDto {
    item_id: String,
    entry_path: String,
    is_image: bool,
    text: Option<String>,
    image_data_url: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    lang: String,
    truncated: bool,
}

fn build_snapshot(
    db: &RelayDb,
    select_id: Option<String>,
    status: Option<String>,
    is_error: bool,
) -> Result<SnapshotDto, String> {
    let items: Vec<ItemDto> = db.list_items()?.into_iter().map(ItemDto::from).collect();
    let stats = StatsDto::from(db.stats()?);
    Ok(SnapshotDto {
        items,
        stats,
        select_id,
        status,
        is_error,
    })
}

fn read_clipboard_locked(
    core: &SharedCore,
    only_if_changed: bool,
) -> Result<Option<ClipboardPayload>, String> {
    let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
    let seq = clipboard_sequence_number();
    if only_if_changed {
        let prev = core.last_clip_seq.load(Ordering::SeqCst);
        if seq == 0 || seq == prev {
            return Ok(None);
        }
    }
    let payload = read_system_clipboard()?;
    if seq != 0 {
        core.last_clip_seq.store(seq, Ordering::SeqCst);
    }
    Ok(Some(payload))
}

fn ingest_clipboard_payload(
    core: &SharedCore,
    payload: ClipboardPayload,
) -> Result<SnapshotDto, String> {
    core.with_db(|db| {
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
                let mut reassembler = core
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
                        Some(format!("已收到分片 {received}/{total} ({name})，请继续粘贴下一片")),
                        false,
                    ),
                }
            }
            ClipboardPayload::Empty => build_snapshot(db, None, Some("剪贴板为空".to_string()), false),
        }
    })
}

fn ingest_clipboard_sync(core: &SharedCore) -> Result<SnapshotDto, String> {
    let payload = read_clipboard_locked(core, false)?.unwrap_or(ClipboardPayload::Empty);
    ingest_clipboard_payload(core, payload)
}

fn ingest_paths_sync(core: &SharedCore, paths: &[PathBuf]) -> Result<SnapshotDto, String> {
    core.with_db(|db| {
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

#[tauri::command]
async fn bootstrap(state: State<'_, AppState>) -> Result<BootstrapDto, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        core.with_db(|db| {
            let settings = db.load_settings();
            let items: Vec<ItemDto> = db.list_items()?.into_iter().map(ItemDto::from).collect();
            let stats = StatsDto::from(db.stats()?);
            let hotkey_error = core.hotkey_error.lock().ok().and_then(|g| g.clone());
            Ok(BootstrapDto {
                items,
                stats,
                settings,
                db_path: core.db_path.display().to_string(),
                hotkey_error,
            })
        })
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
fn show_main_window(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
    }
    Ok(())
}

#[tauri::command]
fn window_start_dragging(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.start_dragging()
            .map_err(|e| format!("窗口拖动失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn window_minimize(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.minimize().map_err(|e| format!("窗口最小化失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn window_toggle_maximize(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("main") {
        let is_max = win.is_maximized().unwrap_or(false);
        if is_max {
            win.unmaximize().map_err(|e| format!("还原窗口失败: {e}"))?;
            return Ok(false);
        }
        win.maximize().map_err(|e| format!("最大化窗口失败: {e}"))?;
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
fn window_is_maximized(app: AppHandle) -> bool {
    app.get_webview_window("main")
        .and_then(|win| win.is_maximized().ok())
        .unwrap_or(false)
}

#[tauri::command]
fn window_close(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.close().map_err(|e| format!("关闭窗口失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
async fn ingest_clipboard(state: State<'_, AppState>) -> Result<SnapshotDto, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || ingest_clipboard_sync(&core))
        .await
        .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn pick_folder_and_ingest(state: State<'_, AppState>) -> Result<Option<SnapshotDto>, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(folder) = rfd::FileDialog::new().pick_folder() else {
            return Ok(None);
        };
        ingest_paths_sync(&core, &[folder]).map(Some)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn pick_files_and_ingest(state: State<'_, AppState>) -> Result<Option<SnapshotDto>, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = rfd::FileDialog::new().pick_files() else {
            return Ok(None);
        };
        if files.is_empty() {
            return Ok(None);
        }
        ingest_paths_sync(&core, &files).map(Some)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn export_ai(
    app: AppHandle,
    state: State<'_, AppState>,
    item_ids: Vec<String>,
    auto_paste: Option<bool>,
) -> Result<ExportDto, String> {
    let core = Arc::clone(&state.core);
    let auto_paste_requested = auto_paste.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let (payload, auto_paste_enabled) = core.with_db(|db| {
            let settings = db.load_settings();
            let mut targets = Vec::with_capacity(item_ids.len());
            for id in &item_ids {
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
            Ok((
                build_outbound_payload(db, &targets, chunk_bytes)?,
                settings.auto_paste_on_enter,
            ))
        })?;

        let total = payload.parts.len();
        // When there is only 1 part (including large unchunked archives with chunk_size_mb == 0),
        // the frontend never needs `parts[0]` back; returning an empty Vec avoids serializing
        // hundreds of MB of Base64 over the WebView2 JSON IPC bridge.
        let (first_len, first_chars, parts_for_ipc) = if total <= 1 {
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

        let mut status = if payload.is_plain_text {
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

        if total == 1 && auto_paste_requested && auto_paste_enabled {
            if let Some(prev_hwnd) = core.take_previous_window() {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
                let paste_res = restore_and_paste(prev_hwnd);
                if let Some(hint) = paste_res.hint_message() {
                    status = hint.to_string();
                } else if paste_res == PasteResult::Pasted {
                    status = "已复制到剪贴板并自动粘贴到原窗口".to_string();
                }
            }
        }

        Ok(ExportDto {
            archive_name: payload.archive_name,
            parts: parts_for_ipc,
            is_plain_text: payload.is_plain_text,
            file_count: payload.file_count,
            status,
        })
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn copy_part(
    state: State<'_, AppState>,
    idx: usize,
    total: usize,
    text: String,
) -> Result<String, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        {
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            let seq = write_clipboard_text(&text)?;
            core.last_clip_seq.store(seq, Ordering::SeqCst);
        }
        Ok(format!(
            "已复制第 {}/{} 片 ({})，请到浏览器侧边栏粘贴接收",
            idx + 1,
            total,
            format_bytes(text.len())
        ))
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn copy_native(state: State<'_, AppState>, item_id: String) -> Result<String, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        enum NativeCopyData {
            Image(Vec<u8>, String),
            Text(String, String),
        }
        let data = core.with_db(|db| {
            let item = db
                .get_item_meta(&item_id)?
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
                        settings.chunk_size_mb * 1024 * 1024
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
        let status = {
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            match data {
                NativeCopyData::Image(bytes, status) => {
                    let seq = write_clipboard_png_as_image(&bytes)?;
                    core.last_clip_seq.store(seq, Ordering::SeqCst);
                    status
                }
                NativeCopyData::Text(text, status) => {
                    let seq = write_clipboard_text(&text)?;
                    core.last_clip_seq.store(seq, Ordering::SeqCst);
                    status
                }
            }
        };
        Ok(status)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn save_item_dialog(state: State<'_, AppState>, item_id: String) -> Result<Option<String>, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        let item = core.with_db(|db| {
            db.get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())
        })?;
        let suggested = sanitize_suggested_filename(&item.title, item.kind == ItemKind::Text);
        let Some(target) = rfd::FileDialog::new()
            .set_file_name(&suggested)
            .save_file()
        else {
            return Ok(None);
        };
        let len = core.with_db(|db| save_item_to_disk(db, &item, &target))?;
        Ok(Some(format!(
            "已保存到 {} ({})",
            target.display(),
            format_bytes(len)
        )))
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn load_preview(
    state: State<'_, AppState>,
    item_id: String,
    entry_path: String,
) -> Result<PreviewDto, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        let (item, loaded) = core.with_db(|db| {
            let item = db
                .get_item_meta(&item_id)?
                .ok_or_else(|| "条目不存在".to_string())?;
            let loaded = load_entry_preview(db, &item, &entry_path)?;
            Ok((item, loaded))
        })?;
        if loaded.is_image {
            let dims = image::ImageReader::new(std::io::Cursor::new(&loaded.bytes))
                .with_guessed_format()
                .ok()
                .and_then(|r| r.into_dimensions().ok());
            let mime = if item.kind == ItemKind::Image && !item.mime.is_empty() {
                item.mime.as_str()
            } else {
                infer_mime(&entry_path)
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(&loaded.bytes);
            return Ok(PreviewDto {
                item_id,
                entry_path,
                is_image: true,
                text: None,
                image_data_url: Some(format!("data:{mime};base64,{b64}")),
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
                lang: loaded.lang,
                truncated: false,
            });
        }
        if loaded.is_binary {
            return Ok(PreviewDto {
                item_id,
                entry_path,
                is_image: false,
                text: Some(format!(
                    "二进制文件（{}），不支持文本预览。\n该文件原始字节已无损保存在归档中，发送给 AI 或「另存为」时将原样还原。",
                    loaded.mime
                )),
                image_data_url: None,
                width: None,
                height: None,
                lang: "plaintext".to_string(),
                truncated: false,
            });
        }
        let (text, cut) = truncate_utf8_preview(&loaded.bytes, MAX_TEXT_PREVIEW_BYTES);
        Ok(PreviewDto {
            item_id,
            entry_path,
            is_image: false,
            text: Some(text),
            image_data_url: None,
            width: None,
            height: None,
            lang: loaded.lang,
            truncated: loaded.truncated || cut,
        })
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn set_pinned(state: State<'_, AppState>, item_id: String, pinned: bool) -> Result<(), String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || core.with_db(|db| db.set_pinned(&item_id, pinned)))
        .await
        .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn set_unchecked_paths(
    state: State<'_, AppState>,
    item_id: String,
    unchecked: Vec<String>,
) -> Result<(), String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        core.with_db(|db| db.set_unchecked_paths(&item_id, &unchecked))
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn delete_item(state: State<'_, AppState>, item_id: String) -> Result<SnapshotDto, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        core.with_db(|db| {
            db.delete_item(&item_id)?;
            build_snapshot(db, None, Some("已删除条目".to_string()), false)
        })
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn clear_unpinned(state: State<'_, AppState>) -> Result<SnapshotDto, String> {
    let core = Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        core.with_db(|db| {
            let n = db.clear_unpinned()?;
            build_snapshot(
                db,
                None,
                Some(format!("已清空 {n} 条未置顶记录（已保留所有置顶项）")),
                false,
            )
        })
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn update_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: RelaySettings,
    enforce_retention: bool,
) -> Result<Option<SnapshotDto>, String> {
    let always_on_top = settings.always_on_top;
    let auto_capture = settings.auto_capture;
    let minimize_to_tray = settings.minimize_to_tray;
    let auto_paste_on_enter = settings.auto_paste_on_enter;

    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(always_on_top);
    }

    let core = Arc::clone(&state.core);
    let turning_on_auto = auto_capture && !core.auto_capture.load(Ordering::SeqCst);
    if !auto_capture {
        core.auto_capture.store(false, Ordering::SeqCst);
    }
    core.minimize_to_tray.store(minimize_to_tray, Ordering::SeqCst);
    core.auto_paste_on_enter
        .store(auto_paste_on_enter, Ordering::SeqCst);
    if let Some(host) = core.desktop_host() {
        host.set_auto_capture_checked(auto_capture);
    }

    let app_for_emit = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut settings = settings;
        let prev_hotkey = core
            .with_db(|db| Ok(db.load_settings().global_hotkey))
            .unwrap_or_default();
        let mut hotkey_changed = false;
        if settings.global_hotkey.trim() != prev_hotkey.trim() {
            if let Some(host) = core.desktop_host() {
                match host.set_hotkey(&settings.global_hotkey) {
                    Ok(canonical) => {
                        settings.global_hotkey = canonical;
                        hotkey_changed = true;
                        if let Ok(mut err_slot) = core.hotkey_error.lock() {
                            *err_slot = None;
                        }
                    }
                    Err(err) => {
                        if let Ok(mut err_slot) = core.hotkey_error.lock() {
                            *err_slot = Some(err.clone());
                        }
                        return Err(err);
                    }
                }
            }
        }
        if turning_on_auto {
            let _clip_guard = core.clip_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            core.last_clip_seq
                .store(clipboard_sequence_number(), Ordering::SeqCst);
            core.auto_capture.store(true, Ordering::SeqCst);
        }
        if let Ok(pending) = core.pending_window_size.lock() {
            if let Some((w, h)) = *pending {
                settings.window_width = w;
                settings.window_height = h;
            }
        }
        let snap = core.with_db(|db| {
            db.save_settings(&settings)?;
            if enforce_retention {
                let evicted = db.enforce_retention(settings.max_items, settings.max_total_mb)?;
                if evicted > 0 {
                    return build_snapshot(db, None, None, false).map(Some);
                }
            }
            Ok(None)
        })?;
        if hotkey_changed {
            let _ = app_for_emit.emit("settings-updated", &settings);
        }
        Ok(snap)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

fn main() {
    if parse_cli_action() == CliAction::QuitRunning {
        match signal_graceful_quit_and_wait(Duration::from_secs(4)) {
            Ok(_) => std::process::exit(0),
            Err(_) => std::process::exit(1),
        }
    }

    let db_path = default_db_path();
    let db = RelayDb::open_path(&db_path).expect("failed to open ClipRelay SQLite database");
    let initial_settings = db.load_settings();

    let core = Arc::new(SharedCore {
        db_path,
        db: Mutex::new(Some(db)),
        reassembler: Mutex::new(ArchiveReassembler::default()),
        clip_io_lock: Mutex::new(()),
        last_clip_seq: AtomicU32::new(clipboard_sequence_number()),
        auto_capture: AtomicBool::new(initial_settings.auto_capture),
        minimize_to_tray: AtomicBool::new(initial_settings.minimize_to_tray),
        auto_paste_on_enter: AtomicBool::new(initial_settings.auto_paste_on_enter),
        exiting: AtomicBool::new(false),
        shutting_down: AtomicBool::new(false),
        pending_window_size: Mutex::new(None),
        hotkey_error: Mutex::new(None),
        desktop: Mutex::new(None),
        _quit_guard: Mutex::new(None),
    });

    let setup_core = Arc::clone(&core);
    let event_core = Arc::clone(&core);

    tauri::Builder::default()
        .manage(AppState { core })
        .setup(move |app| {
            // Listen for external CLI `--quit` / `--exit` / `--stop` graceful shutdown signals
            let quit_core = Arc::clone(&setup_core);
            let quit_app = app.handle().clone();
            if let Some(guard) = spawn_quit_listener(move || {
                quit_core.clean_shutdown();
                quit_app.exit(0);
            }) {
                if let Ok(mut slot) = setup_core._quit_guard.lock() {
                    *slot = Some(guard);
                }
            }

            // Initialize shared Windows system tray icon + global invoke hotkey host
            let tray_core = Arc::clone(&setup_core);
            let tray_app = app.handle().clone();
            let desktop_host = Arc::new(DesktopHost::start(
                initial_settings.auto_capture,
                move |ev| match ev {
                    DesktopEvent::HotkeyPressed { captured_other }
                    | DesktopEvent::TrayToggleShow { captured_other } => {
                        if let Some(win) = tray_app.get_webview_window("main") {
                            let visible = win.is_visible().unwrap_or(false);
                            let minimized = win.is_minimized().unwrap_or(false);
                            if !visible || minimized || captured_other {
                                let _ = win.unminimize();
                                let _ = win.show();
                                let _ = win.set_focus();
                            } else {
                                let _ = win.hide();
                            }
                        }
                    }
                    DesktopEvent::TrayShow => {
                        if let Some(win) = tray_app.get_webview_window("main") {
                            let _ = win.unminimize();
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                    DesktopEvent::TrayToggleAutoCapture => {
                        let next = !tray_core.auto_capture.load(Ordering::SeqCst);
                        if next {
                            let _clip_guard = tray_core
                                .clip_io_lock
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            tray_core
                                .last_clip_seq
                                .store(clipboard_sequence_number(), Ordering::SeqCst);
                        }
                        tray_core.auto_capture.store(next, Ordering::SeqCst);
                        if let Some(host) = tray_core.desktop_host() {
                            host.set_auto_capture_checked(next);
                        }
                        if let Ok(updated) = tray_core.with_db(|db| {
                            let mut s = db.load_settings();
                            s.auto_capture = next;
                            db.save_settings(&s)?;
                            Ok(s)
                        }) {
                            let _ = tray_app.emit("settings-updated", updated);
                        }
                    }
                    DesktopEvent::TrayExit => {
                        tray_core.clean_shutdown();
                        tray_app.exit(0);
                    }
                },
            ));
            if !initial_settings.global_hotkey.trim().is_empty() {
                if let Err(err) = desktop_host.set_hotkey(&initial_settings.global_hotkey) {
                    if let Ok(mut err_slot) = setup_core.hotkey_error.lock() {
                        *err_slot = Some(err);
                    }
                }
            }
            if let Ok(mut slot) = setup_core.desktop.lock() {
                *slot = Some(desktop_host);
            }

            if let Some(win) = app.get_webview_window("main") {
                let w = initial_settings.window_width.clamp(740.0, 2400.0) as f64;
                let h = initial_settings.window_height.clamp(460.0, 1600.0) as f64;
                let _ = win.set_size(Size::Logical(LogicalSize::new(w, h)));
                if initial_settings.always_on_top {
                    let _ = win.set_always_on_top(true);
                }

                // Fallback show in case frontend script takes longer than expected
                let win_fallback = win.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(650));
                    let _ = win_fallback.show();
                });
            }

            // Lightweight optional clipboard sequence watcher (idle when auto_capture is false)
            let app_handle = app.handle().clone();
            let poll_core = Arc::clone(&setup_core);
            std::thread::Builder::new()
                .name("clip-relay-auto-capture".to_string())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(350));
                    if poll_core.shutting_down.load(Ordering::SeqCst) {
                        break;
                    }
                    if !poll_core.auto_capture.load(Ordering::SeqCst) {
                        continue;
                    }
                    match read_clipboard_locked(&poll_core, true) {
                        Ok(Some(payload)) => {
                            if !poll_core.shutting_down.load(Ordering::SeqCst) {
                                match ingest_clipboard_payload(&poll_core, payload) {
                                    Ok(snapshot) => {
                                        let _ = app_handle.emit("state-updated", snapshot);
                                    }
                                    Err(err) => {
                                        let _ = app_handle.emit("status-error", err);
                                    }
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            let _ = app_handle.emit("status-error", err);
                        }
                    }
                })
                .expect("spawn clipboard poll thread");

            Ok(())
        })
        .on_window_event(move |window, event| match event {
            WindowEvent::Resized(size) => {
                let maximized = window.is_maximized().unwrap_or(false);
                let _ = window.app_handle().emit("window-maximized", maximized);
                if !maximized && size.width > 0 && size.height > 0 {
                    let scale = window.scale_factor().unwrap_or(1.0);
                    let w = (size.width as f64 / scale) as f32;
                    let h = (size.height as f64 / scale) as f32;
                    if let Ok(mut pending) = event_core.pending_window_size.lock() {
                        *pending = Some((w, h));
                    }
                }
            }
            WindowEvent::CloseRequested { api, .. } => {
                if !event_core.exiting.load(Ordering::SeqCst)
                    && event_core.minimize_to_tray.load(Ordering::SeqCst)
                {
                    api.prevent_close();
                    let _ = window.hide();
                    return;
                }
                // Stop polling, persist latest window geometry, compact/truncate WAL, and
                // explicitly drop the SQLite handle so `-wal`/`-shm` sidecars are removed on exit.
                event_core.clean_shutdown();
            }
            WindowEvent::DragDrop(drop_event) => {
                let app_handle = window.app_handle().clone();
                match drop_event {
                    DragDropEvent::Enter { .. } => {
                        let _ = app_handle.emit("drag-state", true);
                    }
                    DragDropEvent::Leave => {
                        let _ = app_handle.emit("drag-state", false);
                    }
                    DragDropEvent::Drop { paths, .. } => {
                        let _ = app_handle.emit("drag-state", false);
                        if !paths.is_empty() {
                            let paths_owned = paths.clone();
                            let drop_core = Arc::clone(&event_core);
                            tauri::async_runtime::spawn_blocking(move || {
                                match ingest_paths_sync(&drop_core, &paths_owned) {
                                    Ok(snapshot) => {
                                        let _ = app_handle.emit("state-updated", snapshot);
                                    }
                                    Err(err) => {
                                        let _ = app_handle.emit("status-error", err);
                                    }
                                }
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            show_main_window,
            window_start_dragging,
            window_minimize,
            window_toggle_maximize,
            window_is_maximized,
            window_close,
            ingest_clipboard,
            pick_folder_and_ingest,
            pick_files_and_ingest,
            export_ai,
            copy_part,
            copy_native,
            save_item_dialog,
            load_preview,
            set_pinned,
            set_unchecked_paths,
            delete_item,
            clear_unpinned,
            update_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running ClipRelay");
}
