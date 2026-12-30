#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine;
use relay_core::ingest::{load_entry_preview, save_item_to_disk, MAX_TEXT_PREVIEW_BYTES};
use relay_core::ipc::{
    parse_cli_action, signal_graceful_quit_and_wait, spawn_quit_listener, CliAction,
    QuitSignalGuard,
};
use relay_core::protocol::{
    format_bytes, infer_mime, sanitize_suggested_filename, truncate_utf8_preview, ArchiveEntryMeta,
};
use relay_core::session::{CoreSnapshot, ExportResult, RelaySession};
use relay_core::storage::{
    default_db_path, ItemKind, RelayDb, RelayItemMeta, RelaySettings, StorageStats,
};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, DragDropEvent, Emitter, LogicalSize, Manager, Size, State, WindowEvent};

struct AppState {
    session: Arc<RelaySession>,
    pending_window_size: Arc<Mutex<Option<(f32, f32)>>>,
    // Kept alive until process teardown releases the OS named event handle.
    _quit_guard: Mutex<Option<QuitSignalGuard>>,
}

fn clean_shutdown(
    session: &RelaySession,
    pending_window_size: &Mutex<Option<(f32, f32)>>,
) {
    session.close_cleanly(|db| {
        if let Ok(mut pending) = pending_window_size.lock() {
            if let Some((w, h)) = pending.take() {
                let mut s = db.load_settings();
                s.window_width = w;
                s.window_height = h;
                let _ = db.save_settings(&s);
            }
        }
    });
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

impl From<CoreSnapshot> for SnapshotDto {
    fn from(s: CoreSnapshot) -> Self {
        Self {
            items: s.items.into_iter().map(ItemDto::from).collect(),
            stats: StatsDto::from(s.stats),
            select_id: s.select_id,
            status: s.status,
            is_error: s.is_error,
        }
    }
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

impl From<ExportResult> for ExportDto {
    fn from(r: ExportResult) -> Self {
        Self {
            archive_name: r.archive_name,
            parts: r.parts,
            is_plain_text: r.is_plain_text,
            file_count: r.file_count,
            status: r.status,
        }
    }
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

#[tauri::command]
async fn bootstrap(state: State<'_, AppState>) -> Result<BootstrapDto, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        session.with_db(|db| {
            let settings = db.load_settings();
            let items: Vec<ItemDto> = db.list_items()?.into_iter().map(ItemDto::from).collect();
            let stats = StatsDto::from(db.stats()?);
            Ok(BootstrapDto {
                items,
                stats,
                settings,
                db_path: session.db_path.display().to_string(),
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
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        session.ingest_clipboard_sync().map(SnapshotDto::from)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn pick_folder_and_ingest(state: State<'_, AppState>) -> Result<Option<SnapshotDto>, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(folder) = rfd::FileDialog::new().pick_folder() else {
            return Ok(None);
        };
        session
            .ingest_paths_sync(&[folder])
            .map(SnapshotDto::from)
            .map(Some)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn pick_files_and_ingest(state: State<'_, AppState>) -> Result<Option<SnapshotDto>, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = rfd::FileDialog::new().pick_files() else {
            return Ok(None);
        };
        if files.is_empty() {
            return Ok(None);
        }
        session
            .ingest_paths_sync(&files)
            .map(SnapshotDto::from)
            .map(Some)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn export_ai(state: State<'_, AppState>, item_ids: Vec<String>) -> Result<ExportDto, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        session.export_ai(&item_ids).map(ExportDto::from)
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
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || session.copy_part(idx, total, &text))
        .await
        .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn copy_native(state: State<'_, AppState>, item_id: String) -> Result<String, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || session.copy_native(&item_id))
        .await
        .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn save_item_dialog(state: State<'_, AppState>, item_id: String) -> Result<Option<String>, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        let item = session.with_db(|db| {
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
        let len = session.with_db(|db| save_item_to_disk(db, &item, &target))?;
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
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        let (item, loaded) = session.with_db(|db| {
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
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        session.with_db(|db| db.set_pinned(&item_id, pinned))
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn set_unchecked_paths(
    state: State<'_, AppState>,
    item_id: String,
    unchecked: Vec<String>,
) -> Result<(), String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        session.with_db(|db| db.set_unchecked_paths(&item_id, &unchecked))
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn delete_item(state: State<'_, AppState>, item_id: String) -> Result<SnapshotDto, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || {
        session.delete_item(&item_id).map(SnapshotDto::from)
    })
    .await
    .map_err(|e| format!("后台任务失败: {e}"))?
}

#[tauri::command]
async fn clear_unpinned(state: State<'_, AppState>) -> Result<SnapshotDto, String> {
    let session = Arc::clone(&state.session);
    tauri::async_runtime::spawn_blocking(move || session.clear_unpinned().map(SnapshotDto::from))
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

    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(always_on_top);
    }

    let session = Arc::clone(&state.session);
    let pending_window_size = Arc::clone(&state.pending_window_size);
    if !settings.auto_capture {
        session.disable_auto_capture();
    }

    tauri::async_runtime::spawn_blocking(move || {
        let mut settings = settings;
        if let Ok(pending) = pending_window_size.lock() {
            if let Some((w, h)) = *pending {
                settings.window_width = w;
                settings.window_height = h;
            }
        }
        session
            .save_settings(&settings, enforce_retention)
            .map(|opt| opt.map(SnapshotDto::from))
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

    let session = RelaySession::new(db_path, db, initial_settings.auto_capture);
    let pending_window_size = Arc::new(Mutex::new(None));

    let setup_session = Arc::clone(&session);
    let setup_pending = Arc::clone(&pending_window_size);
    let event_session = Arc::clone(&session);
    let event_pending = Arc::clone(&pending_window_size);

    tauri::Builder::default()
        .manage(AppState {
            session,
            pending_window_size,
            _quit_guard: Mutex::new(None),
        })
        .setup(move |app| {
            // Listen for external CLI `--quit` / `--exit` / `--stop` graceful shutdown signals
            let quit_session = Arc::clone(&setup_session);
            let quit_pending = Arc::clone(&setup_pending);
            let quit_app = app.handle().clone();
            if let Some(guard) = spawn_quit_listener(move || {
                clean_shutdown(&quit_session, &quit_pending);
                quit_app.exit(0);
            }) {
                let state = app.state::<AppState>();
                if let Ok(mut slot) = state._quit_guard.lock() {
                    *slot = Some(guard);
                };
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
            let snap_app = app.handle().clone();
            let err_app = app.handle().clone();
            setup_session
                .spawn_auto_capture(
                    move |snapshot| {
                        let _ = snap_app.emit("state-updated", SnapshotDto::from(snapshot));
                    },
                    move |err, _| {
                        let _ = err_app.emit("status-error", err);
                    },
                )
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
                    if let Ok(mut pending) = event_pending.lock() {
                        *pending = Some((w, h));
                    }
                }
            }
            WindowEvent::CloseRequested { .. } => {
                // Stop polling, persist latest window geometry, compact/truncate WAL, and
                // explicitly drop the SQLite handle so `-wal`/`-shm` sidecars are removed on exit.
                clean_shutdown(&event_session, &event_pending);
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
                            let drop_session = Arc::clone(&event_session);
                            tauri::async_runtime::spawn_blocking(move || {
                                match drop_session
                                    .ingest_paths_sync(&paths_owned)
                                    .map(SnapshotDto::from)
                                {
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
