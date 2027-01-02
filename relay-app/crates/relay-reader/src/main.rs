#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod native_host;
mod pipe;
mod register;
mod theme;
mod watcher;

use chrono::Local;
use config::{parse_chrome_extension_ids, validate_local_db_path, ReaderConfig};
use cpui::{
    Align, App, AppControl, Appearance, Bitmap, FileDialog, IconName, Key, Options, Shortcut,
    Style, Ui, Waker, Window,
};
use cpui_desktop::{Acquired, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu};
use pipe::{pipe_name, GuiToHostMessage, PipeServer, PipeServerEvent};
use register::{
    inspect_registration_status, register_native_host, unregister_native_host, RegistrationStatus,
    FIREFOX_EXTENSION_ID, NATIVE_HOST_NAME,
};
use relay_core::clipboard::{write_clipboard_png_as_image, write_clipboard_text};
use relay_core::direct_paste::{
    capture_external_foreground_window, prepare_foreground_handoff, restore_focus_and_paste,
    CapturedPasteTarget, TargetWindow, DEFAULT_PASTE_TARGET_TTL,
};
use relay_core::hotkey::{
    normalize_optional_hotkey, GlobalHotkeyManager, HotkeyParseError, HotkeySpec, HotkeyStatus,
    DEFAULT_READER_HOTKEY,
};
use relay_core::ingest::{
    apply_redacted_manifest_view, build_outbound_payload_from_loaded,
    collect_redaction_auto_recheck_paths, is_plain_text_excluded,
    load_non_archive_preview_from_bytes, redact_loaded_item, save_item_bytes_to_disk,
    EntryPreviewData, LoadedRelayItem,
};
use relay_core::secret_scanner::redact_secrets_in_text;
use relay_core::ipc::{
    parse_cli_action_from, signal_graceful_quit_named, spawn_quit_listener_named, CliAction,
    QuitSignalGuard,
};
use relay_core::protocol::{
    format_bytes, format_tokens, is_image_path, sanitize_suggested_filename, ActiveArchiveCache,
    ArchiveEntryMeta, IndexedZipArchive,
};
use relay_core::storage::{
    default_db_path, default_excluded_apps, item_matches_query_fallback, ItemKind, RelayDb,
    RelayItemSummary, StorageStats,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use theme::{appearance_from_mode, macos_dark_for, macos_light_for, FontScalePreset, MacPalette};
use relay_ui_common::tree::{
    build_flat_tree_rows, toggle_dir_unchecked, CheckState, FlatTreeRow, FlatTreeRowKind,
};
use relay_ui_common::{
    app_locale, cpui_shortcut_to_hotkey_result, decode_bitmap_from_bytes, format_short_time,
    format_tray_toggle_label, kind_icon, kind_label, render_window_controls, MultipartState,
    PendingToast, SearchDebounceController, SearchSyncOutcome, ThemeChoice, WindowControlAction,
};
use watcher::{fingerprint_db, read_db_snapshot, spawn_db_watcher, DbFingerprint, DbWatcherGuard};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/reader-icon-256.png");
pub(crate) const READER_QUIT_EVENT_NAME: &str = "Local\\ClipRelay_ReaderQuit_v1";
const READER_TRAY_APP_ID: &str = "io.cliprelay.reader";
const READER_SINGLE_INSTANCE_ID: &str = "io.cliprelay.reader.instance";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReaderLaunchMode {
    QuitRunning,
    NativeHost,
    Gui(Option<PathBuf>),
}

fn parse_launch_mode_from<I, S>(args: I) -> ReaderLaunchMode
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let collected: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    if parse_cli_action_from(&collected) == CliAction::QuitRunning {
        return ReaderLaunchMode::QuitRunning;
    }
    for arg in collected.iter().skip(1) {
        let lower = arg.trim().to_ascii_lowercase();
        if lower == "--native-host"
            || lower.starts_with("chrome-extension://")
            || lower.starts_with("moz-extension://")
            || lower.contains("io.cliprelay.reader")
            || lower == FIREFOX_EXTENSION_ID
        {
            return ReaderLaunchMode::NativeHost;
        }
    }
    for arg in collected.iter().skip(1) {
        let trimmed = arg.trim().trim_matches('"');
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        let p = PathBuf::from(trimmed);
        let ext_ok = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| matches!(e.to_ascii_lowercase().as_str(), "db" | "sqlite" | "sqlite3"))
            .unwrap_or(false);
        if ext_ok || p.exists() {
            return ReaderLaunchMode::Gui(Some(p));
        }
    }
    ReaderLaunchMode::Gui(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavSection {
    Overview,
    AllItems,
    Archives,
    MediaFiles,
    TextPinned,
    Bridge,
    Preferences,
}

impl NavSection {
    fn is_item_view(self) -> bool {
        matches!(
            self,
            Self::AllItems | Self::Archives | Self::MediaFiles | Self::TextPinned
        )
    }

    fn matches_item(self, item: &RelayItemSummary) -> bool {
        match self {
            Self::Archives => matches!(item.kind, ItemKind::Archive | ItemKind::Code),
            Self::MediaFiles => matches!(item.kind, ItemKind::Image | ItemKind::File),
            Self::TextPinned => item.kind == ItemKind::Text || item.pinned,
            _ => true,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Overview => "概览",
            Self::AllItems => "全部条目",
            Self::Archives => "归档与代码",
            Self::MediaFiles => "图片与文件",
            Self::TextPinned => "文本与置顶",
            Self::Bridge => "浏览器连接",
            Self::Preferences => "偏好设置",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MiniFilter {
    All,
    Pinned,
    Code,
    Media,
    Text,
}

impl MiniFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Pinned => "置顶",
            Self::Code => "归档",
            Self::Media => "图片",
            Self::Text => "文本",
        }
    }

    fn matches(self, item: &RelayItemSummary) -> bool {
        match self {
            Self::All => true,
            Self::Pinned => item.pinned,
            Self::Code => matches!(item.kind, ItemKind::Archive | ItemKind::Code),
            Self::Media => matches!(item.kind, ItemKind::Image | ItemKind::File),
            Self::Text => item.kind == ItemKind::Text,
        }
    }
}

#[derive(Debug, Clone)]
struct ItemDetail {
    manifest: Vec<ArchiveEntryMeta>,
    default_unchecked: Vec<String>,
}

struct PreviewLoaded {
    seq: u64,
    item_id: String,
    entry_path: String,
    is_image: bool,
    is_binary: bool,
    truncated: bool,
    lang: String,
    mime: String,
    text: String,
    bitmap: Option<Bitmap>,
    byte_len: usize,
}

enum ReaderEvent {
    SnapshotLoaded {
        db_path: PathBuf,
        items: Vec<RelayItemSummary>,
        stats: StorageStats,
        excluded_apps: Vec<String>,
        fingerprint: DbFingerprint,
        broadcast_to_browser: bool,
        silent: bool,
    },
    SnapshotFailed {
        db_path: PathBuf,
        error: String,
    },
    ItemDetailLoaded {
        seq: u64,
        item_id: String,
        detail: ItemDetail,
    },
    ItemDetailFailed {
        seq: u64,
        item_id: String,
        text: String,
    },
    PreviewLoaded(PreviewLoaded),
    SearchMatched {
        seq: u64,
        query: String,
        matched_ids: Vec<String>,
    },
    ExportCopied {
        archive_name: String,
        parts: Vec<String>,
        is_plain_text: bool,
        file_count: usize,
        media_count: usize,
        direct_paste: bool,
    },
    NativeCopyDone {
        status: String,
        direct_paste: bool,
    },
    Status {
        text: String,
        is_error: bool,
        toast: bool,
        clears_busy: bool,
    },
    PipeClientsChanged(usize),
    PushAck {
        ok: bool,
        summary: String,
    },
}

fn wake_ui(waker: &Option<Waker>) {
    if let Some(w) = waker {
        w.wake();
    }
}

fn send_ev(tx: &Sender<ReaderEvent>, waker: &Option<Waker>, ev: ReaderEvent) {
    let _ = tx.send(ev);
    wake_ui(waker);
}

fn send_status(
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

fn redact_export_item(item: &LoadedRelayItem) -> Result<LoadedRelayItem, String> {
    redact_loaded_item(item)
        .map(|(redacted, _)| redacted)
        .map_err(|err| format!("脱敏处理失败: {err}"))
}

#[derive(Debug)]
enum ReaderPreviewError {
    Db(String),
    Preview(String),
}

fn load_preview_with_cache(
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

fn format_reader_preview_text(data: &EntryPreviewData, is_redacted: bool) -> String {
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

enum NativeCopyPayload {
    Image { bytes: Vec<u8>, title: String },
    Text { text: String, title: String },
}

fn prepare_native_copy_payload(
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ArchiveTreeStats {
    total_files: usize,
    checked_total: usize,
    secret_match_total: usize,
}

fn compute_archive_tree_stats(
    manifest: &[ArchiveEntryMeta],
    unchecked_paths: &[String],
) -> ArchiveTreeStats {
    let total_files = manifest.len();
    let checked_total = total_files.saturating_sub(unchecked_paths.len());
    let secret_match_total = manifest
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(m.secret_match_count));
    ArchiveTreeStats {
        total_files,
        checked_total,
        secret_match_total,
    }
}

struct ClipRelayReaderApp {
    config: ReaderConfig,
    db_path: PathBuf,
    shared_watch_path: Arc<Mutex<PathBuf>>,
    auto_refresh_flag: Arc<AtomicBool>,
    archive_cache: Arc<ActiveArchiveCache>,
    tx: Sender<ReaderEvent>,
    rx: Receiver<ReaderEvent>,
    waker: Option<Waker>,
    shared_waker: Arc<Mutex<Option<Waker>>>,
    quit_requested: Arc<AtomicBool>,
    _watcher_guard: Option<DbWatcherGuard>,
    pipe_server: Option<Arc<PipeServer>>,
    bg_started: bool,

    // Read-only DB snapshot & state
    items: Vec<RelayItemSummary>,
    stats: StorageStats,
    last_fingerprint: DbFingerprint,
    db_revision: u64,
    db_error: Option<String>,
    last_refresh_at: Option<String>,
    last_focus_check: Instant,

    // Navigation & Theme
    nav: NavSection,
    mini_mode: bool,
    mini_filter: MiniFilter,
    selected_tag: Option<String>,
    cached_tag_counts: Vec<(String, usize)>,
    cached_tag_counts_rev: u64,
    theme_choice: ThemeChoice,
    font_scale: FontScalePreset,
    pending_appearance: Option<Appearance>,
    pending_font_scale: Option<FontScalePreset>,
    pending_always_on_top: Option<bool>,
    pending_window_size: Option<(f32, f32)>,
    pending_unmaximize_for_mini: bool,
    pending_hide_to_tray: bool,
    pending_direct_paste_dismiss: bool,
    paste_target_window: Option<CapturedPasteTarget>,
    paste_target_saw_focus: bool,
    pending_direct_paste_target: Option<TargetWindow>,
    excluded_apps: Vec<String>,
    single_instance: Option<SingleInstance>,
    tray: Option<Tray>,
    tray_init_attempted: bool,
    tray_menu_dirty: bool,
    hotkey_manager: Option<GlobalHotkeyManager>,
    hotkey_init_attempted: bool,
    hotkey_toggle_requested: Arc<AtomicBool>,
    hotkey_status: HotkeyStatus,
    hotkey_enabled: bool,
    hotkey_input: String,
    hotkey_error: Option<String>,
    hotkey_recording: bool,
    app_logo: Option<Bitmap>,
    latest_normal_size: Option<(f32, f32)>,
    latest_mini_size: Option<(f32, f32)>,

    // Item browsing, temporary filter & preview
    selected_id: Option<String>,
    scroll_to_selected: bool,
    checked_ids: HashSet<String>,
    search_query: String,
    search_debounce: SearchDebounceController,
    search_match_ids: Option<HashSet<String>>,
    detail_cache: HashMap<String, Arc<ItemDetail>>,
    detail_seq: u64,
    detail_loading_id: Option<String>,
    // Session-only temporary unchecked overrides, export-time redaction flags & plain-text false-positive overrides (NEVER persisted to relay.db)
    temp_unchecked_overrides: HashMap<String, Vec<String>>,
    redacted_items: HashSet<String>,
    plain_text_override_items: HashSet<String>,
    redaction_auto_rechecked: HashMap<String, Vec<String>>,
    tree_filter: String,
    collapsed_dirs: HashSet<String>,
    tree_cache_sig: (String, String, u64),
    tree_version: u64,
    cached_tree_rows: Vec<FlatTreeRow>,
    cached_tree_stats: ArchiveTreeStats,
    #[cfg(test)]
    tree_cache_rebuilds: usize,
    preview_seq: u64,
    active_preview: Option<PreviewLoaded>,
    image_actual_size: bool,
    preview_word_wrap: bool,

    // Bridge & Registration UI state
    bridge_clients: usize,
    reg_status: RegistrationStatus,
    chrome_ids_input: String,
    chunk_size_mb_input: u32,
    show_bridge_tech_details: bool,

    // Feedback & transfers
    multipart: Option<MultipartState>,
    status_text: String,
    status_is_error: bool,
    busy_count: usize,
    pending_toasts: Vec<PendingToast>,
    pending_save_item_id: Option<String>,
    focus_search_requested: bool,
    input_focused_last_frame: bool,
    #[cfg(test)]
    test_clipboard_sink: Option<Arc<Mutex<Vec<String>>>>,
    #[cfg(test)]
    test_direct_paste_log: Option<Vec<TargetWindow>>,
    #[cfg(test)]
    test_has_tray: Option<bool>,
    // Declared last so Drop releases runtime handles (pipe/tray/single_instance/hotkey/watcher)
    // before releasing the named quit event handle.
    _quit_guard: Option<QuitSignalGuard>,
}

impl ClipRelayReaderApp {
    fn new(config: ReaderConfig, override_db: Option<PathBuf>) -> Self {
        let db_path = override_db.unwrap_or_else(|| config.resolved_db_path());
        let shared_watch_path = Arc::new(Mutex::new(db_path.clone()));
        let auto_refresh_flag = Arc::new(AtomicBool::new(config.auto_refresh));
        let (tx, rx) = mpsc::channel();

        let (items, stats, excluded_apps, last_fingerprint, db_error, last_refresh_at) =
            match read_db_snapshot(&db_path) {
                Ok(snap) => (
                    snap.items,
                    snap.stats,
                    snap.excluded_apps,
                    snap.fingerprint,
                    None,
                    Some(Local::now().format("%H:%M:%S").to_string()),
                ),
                Err(err) => (
                    Vec::new(),
                    StorageStats::default(),
                    default_excluded_apps(),
                    fingerprint_db(&db_path),
                    Some(err),
                    None,
                ),
            };

        let selected_id = items.first().map(|it| it.id.clone());
        let mini_mode = config.mini_mode;
        let theme_choice = ThemeChoice::from_str(&config.theme_mode);
        let font_scale = FontScalePreset::from_str(&config.font_scale_preset);
        let chrome_ids_input = config.chrome_extension_ids.join("\n");
        let chunk_size_mb_input = config.chunk_size_mb.min(5000) as u32;
        let preview_word_wrap = config.preview_word_wrap;
        let current_exe = std::env::current_exe().unwrap_or_default();
        let reg_status = inspect_registration_status(&current_exe);

        let (hotkey_enabled, hotkey_input, hotkey_status, hotkey_error) =
            match normalize_optional_hotkey(config.global_hotkey.as_deref()) {
                Ok(Some(spec)) => {
                    let canonical = spec.canonical();
                    #[cfg(windows)]
                    let status = HotkeyStatus::Active(canonical.clone());
                    #[cfg(not(windows))]
                    let status = HotkeyStatus::UnsupportedPlatform {
                        configured: Some(canonical.clone()),
                    };
                    (true, canonical, status, None)
                }
                Ok(None) => (
                    false,
                    DEFAULT_READER_HOTKEY.to_string(),
                    HotkeyStatus::Disabled,
                    None,
                ),
                Err(err) => {
                    let raw = config
                        .global_hotkey
                        .clone()
                        .unwrap_or_else(|| DEFAULT_READER_HOTKEY.to_string());
                    let msg = err.to_string();
                    (
                        true,
                        raw.clone(),
                        HotkeyStatus::Conflict {
                            shortcut: raw,
                            reason: msg.clone(),
                        },
                        Some(msg),
                    )
                }
            };

        Self {
            config,
            db_path,
            shared_watch_path,
            auto_refresh_flag,
            archive_cache: Arc::new(ActiveArchiveCache::new()),
            tx,
            rx,
            waker: None,
            shared_waker: Arc::new(Mutex::new(None)),
            quit_requested: Arc::new(AtomicBool::new(false)),
            _quit_guard: None,
            _watcher_guard: None,
            pipe_server: None,
            bg_started: false,
            items,
            stats,
            last_fingerprint,
            db_revision: 1,
            db_error,
            last_refresh_at,
            last_focus_check: Instant::now(),
            nav: NavSection::Overview,
            mini_mode,
            mini_filter: MiniFilter::All,
            selected_tag: None,
            cached_tag_counts: Vec::new(),
            cached_tag_counts_rev: 0,
            theme_choice,
            font_scale,
            pending_appearance: None,
            pending_font_scale: None,
            pending_always_on_top: None,
            pending_window_size: None,
            pending_unmaximize_for_mini: false,
            pending_hide_to_tray: false,
            pending_direct_paste_dismiss: false,
            paste_target_window: None,
            paste_target_saw_focus: false,
            pending_direct_paste_target: None,
            excluded_apps,
            single_instance: None,
            tray: None,
            tray_init_attempted: false,
            tray_menu_dirty: false,
            hotkey_manager: None,
            hotkey_init_attempted: false,
            hotkey_toggle_requested: Arc::new(AtomicBool::new(false)),
            hotkey_status,
            hotkey_enabled,
            hotkey_input,
            hotkey_error,
            hotkey_recording: false,
            app_logo: Bitmap::from_png(APP_ICON_PNG).ok(),
            latest_normal_size: None,
            latest_mini_size: None,
            selected_id,
            scroll_to_selected: false,
            checked_ids: HashSet::new(),
            search_query: String::new(),
            search_debounce: SearchDebounceController::new(),
            search_match_ids: None,
            detail_cache: HashMap::new(),
            detail_seq: 0,
            detail_loading_id: None,
            temp_unchecked_overrides: HashMap::new(),
            redacted_items: HashSet::new(),
            plain_text_override_items: HashSet::new(),
            redaction_auto_rechecked: HashMap::new(),
            tree_filter: String::new(),
            collapsed_dirs: HashSet::new(),
            tree_cache_sig: (String::new(), String::new(), 0),
            tree_version: 1,
            cached_tree_rows: Vec::new(),
            cached_tree_stats: ArchiveTreeStats::default(),
            #[cfg(test)]
            tree_cache_rebuilds: 0,
            preview_seq: 0,
            active_preview: None,
            image_actual_size: false,
            preview_word_wrap,
            bridge_clients: 0,
            reg_status,
            chrome_ids_input,
            chunk_size_mb_input,
            show_bridge_tech_details: false,
            multipart: None,
            status_text: "只读浏览模式 · 不会修改或锁定本地资料库".to_string(),
            status_is_error: false,
            busy_count: 0,
            pending_toasts: Vec::new(),
            pending_save_item_id: None,
            focus_search_requested: false,
            input_focused_last_frame: false,
            #[cfg(test)]
            test_clipboard_sink: None,
            #[cfg(test)]
            test_direct_paste_log: None,
            #[cfg(test)]
            test_has_tray: None,
        }
    }

    fn register_waker(&mut self, waker: Waker) {
        if self.waker.is_none() {
            if let Ok(mut slot) = self.shared_waker.lock() {
                *slot = Some(waker.clone());
            }
            if self.quit_requested.load(Ordering::SeqCst) {
                waker.wake();
            }
            self.waker = Some(waker);
        }
    }

    fn ensure_background_services(&mut self) {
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

    fn sync_config_fields(&mut self) {
        self.config.theme_mode = self.theme_choice.as_str().to_string();
        self.config.font_scale_preset = self.font_scale.as_str().to_string();
        self.config.auto_refresh = self.auto_refresh_flag.load(Ordering::Relaxed);
        self.config.chunk_size_mb = self.chunk_size_mb_input.min(5000) as usize;
        self.config.preview_word_wrap = self.preview_word_wrap;
        self.config.mini_mode = self.mini_mode;
        if let Some((w, h)) = self.latest_normal_size {
            self.config.window_width = w;
            self.config.window_height = h;
        }
        if let Some((w, h)) = self.latest_mini_size {
            self.config.mini_window_width = w;
            self.config.mini_window_height = h;
        }
    }

    fn save_config(&mut self) {
        self.sync_config_fields();
        let _ = self.config.save_preserving_extension_ids();
    }

    fn save_config_with_extension_ids(&mut self) {
        self.sync_config_fields();
        let _ = self.config.save();
    }

    fn set_mini_mode(&mut self, enable: bool) {
        if self.mini_mode == enable {
            return;
        }
        self.mini_mode = enable;
        self.config.mini_mode = enable;
        if enable {
            self.archive_cache.clear();
            self.pending_unmaximize_for_mini = true;
            let mw = self.config.mini_window_width.clamp(320.0, 720.0);
            let mh = self.config.mini_window_height.clamp(420.0, 1200.0);
            self.pending_window_size = Some((mw, mh));
        } else {
            if self.multipart.is_some() && !self.nav.is_item_view() {
                self.nav = NavSection::AllItems;
            }
            let fw = self.config.window_width.clamp(780.0, 2400.0);
            let fh = self.config.window_height.clamp(500.0, 1600.0);
            self.pending_window_size = Some((fw, fh));
        }
        self.tray_menu_dirty = true;
        self.save_config();
    }

    fn expand_to_item_inspector(&mut self, item_id: String) {
        let matches_current_nav = self.nav.is_item_view()
            && self
                .items
                .iter()
                .find(|it| it.id == item_id)
                .is_none_or(|it| self.nav.matches_item(it));
        if !matches_current_nav {
            self.nav = NavSection::AllItems;
        }
        self.select_item(item_id);
        self.set_mini_mode(false);
    }

    fn toggle_always_on_top(&mut self) {
        self.config.always_on_top = !self.config.always_on_top;
        self.pending_always_on_top = Some(self.config.always_on_top);
        self.tray_menu_dirty = true;
        self.save_config();
    }

    fn toggle_theme_choice(&mut self, is_dark: bool) {
        self.theme_choice = if is_dark {
            ThemeChoice::Light
        } else {
            ThemeChoice::Dark
        };
        self.pending_appearance = Some(self.theme_choice.to_appearance());
        self.save_config();
    }

    fn should_hide_to_tray(&self) -> bool {
        Self::should_hide_to_tray_when(
            self.quit_requested.load(Ordering::SeqCst),
            self.config.minimize_to_tray,
            self.tray.is_some(),
        )
    }

    fn should_hide_to_tray_when(
        quit_requested: bool,
        minimize_to_tray: bool,
        has_tray: bool,
    ) -> bool {
        !quit_requested && minimize_to_tray && has_tray
    }

    fn has_tray_for_hide(&self) -> bool {
        #[cfg(test)]
        if let Some(has_tray) = self.test_has_tray {
            return has_tray;
        }
        self.tray.is_some()
    }

    fn clear_paste_target(&mut self) {
        self.paste_target_window = None;
        self.paste_target_saw_focus = false;
    }

    fn set_paste_target(&mut self, target: Option<TargetWindow>) {
        self.paste_target_window = target.map(CapturedPasteTarget::new);
        self.paste_target_saw_focus = false;
    }

    fn invalidate_paste_target_if_stale(&mut self, window_focused: bool) {
        if self
            .paste_target_window
            .as_ref()
            .is_some_and(|t| t.is_expired(Instant::now(), DEFAULT_PASTE_TARGET_TTL))
        {
            self.clear_paste_target();
        }
        if window_focused {
            if self.paste_target_window.is_some() {
                self.paste_target_saw_focus = true;
            }
        } else if self.paste_target_saw_focus {
            self.clear_paste_target();
        }
    }

    fn prepare_hide_main_window(&mut self) {
        self.set_hotkey_recording(false);
        self.archive_cache.clear();
        self.pending_direct_paste_dismiss = false;
        self.clear_paste_target();
    }

    fn dispatch_pending_direct_paste(&mut self) {
        let Some(target) = self.pending_direct_paste_target.take() else {
            return;
        };
        #[cfg(test)]
        if let Some(log) = &mut self.test_direct_paste_log {
            log.push(target);
            return;
        }
        let db_path = self.db_path.clone();
        let fallback_excluded = self.excluded_apps.clone();
        self.spawn_worker(move |tx, waker| {
            let excluded_apps =
                RelayDb::with_read_only_retry(&db_path, |db| Ok(db.load_settings().excluded_apps))
                    .unwrap_or(fallback_excluded);
            let outcome = restore_focus_and_paste(target, &excluded_apps);
            if let Some(msg) = outcome.failure_status_message() {
                send_status(&tx, &waker, msg, true, true, false);
            }
        });
    }

    fn hide_main_window_app(&mut self, app: &mut AppControl<'_>) {
        self.prepare_hide_main_window();
        app.hide_window(Window::MAIN);
    }

    fn hide_main_window_ui(&mut self, ui: &mut Ui<'_>) {
        self.prepare_hide_main_window();
        ui.hide_window();
    }

    fn dismiss_for_direct_paste_app(&mut self, app: &mut AppControl<'_>) {
        if let Some(target) = self.pending_direct_paste_target {
            // Hand off foreground activation privilege while ClipRelay Reader is still foreground.
            prepare_foreground_handoff(target, &self.excluded_apps);
        }
        self.prepare_hide_main_window();
        if self.has_tray_for_hide() {
            app.hide_window(Window::MAIN);
        } else {
            app.minimize_window(Window::MAIN);
        }
        self.dispatch_pending_direct_paste();
    }

    fn dismiss_for_direct_paste_ui(&mut self, ui: &mut Ui<'_>) {
        if let Some(target) = self.pending_direct_paste_target {
            // Hand off foreground activation privilege while ClipRelay Reader is still foreground.
            prepare_foreground_handoff(target, &self.excluded_apps);
        }
        self.prepare_hide_main_window();
        if self.has_tray_for_hide() {
            ui.hide_window();
        } else {
            ui.minimize_window();
        }
        self.dispatch_pending_direct_paste();
    }

    fn schedule_direct_paste_after_copy(&mut self) {
        if !self.config.direct_paste_on_enter {
            return;
        }
        let Some(captured) = self.paste_target_window.take() else {
            return;
        };
        self.paste_target_saw_focus = false;
        if captured.is_expired(Instant::now(), DEFAULT_PASTE_TARGET_TTL) {
            return;
        }
        self.pending_direct_paste_target = Some(captured.window);
        self.pending_direct_paste_dismiss = true;
        wake_ui(&self.waker);
    }

    fn minimize_main_window(&mut self, ui: &mut Ui<'_>) {
        self.prepare_hide_main_window();
        ui.minimize_window();
    }

    fn close_or_hide_main_window(&mut self, ui: &mut Ui<'_>) {
        self.close_or_hide_main_window_with(self.should_hide_to_tray(), ui);
    }

    fn close_or_hide_main_window_with(&mut self, hide_to_tray: bool, ui: &mut Ui<'_>) {
        if hide_to_tray {
            self.pending_direct_paste_target = None;
            self.pending_direct_paste_dismiss = false;
            self.hide_main_window_ui(ui);
        } else {
            ui.request_close();
        }
    }

    fn toggle_main_window_visibility(&mut self, app: &mut AppControl<'_>) {
        if app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN) {
            self.pending_direct_paste_target = None;
            self.pending_direct_paste_dismiss = false;
            self.hide_main_window_app(app);
        } else {
            self.clear_paste_target();
            app.focus_window(Window::MAIN);
        }
    }

    fn spawn_worker<F>(&self, work: F)
    where
        F: FnOnce(Sender<ReaderEvent>, Option<Waker>) + Send + 'static,
    {
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || work(tx, waker));
    }

    fn build_tray_menu(&self) -> TrayMenu {
        let toggle_label = format_tray_toggle_label(self.hotkey_status.active_shortcut());
        TrayMenu::new()
            .item(TrayItem::new("show", "显示只读伴侣"))
            .item(TrayItem::new("toggle", toggle_label))
            .separator()
            .item(TrayItem::new("mini", "简约小窗模式").checked(self.mini_mode))
            .item(TrayItem::new("pin", "窗口始终置顶").checked(self.config.always_on_top))
            .separator()
            .item(TrayItem::new("refresh", "立即刷新数据库"))
            .separator()
            .item(TrayItem::new("quit", "退出 ClipRelay Reader"))
    }

    fn sync_tray_menu(&mut self) {
        if let Some(tray) = &self.tray {
            tray.set_menu(&self.build_tray_menu());
            self.tray_menu_dirty = false;
        }
    }

    fn ensure_hotkey_manager(&mut self) {
        if self.hotkey_init_attempted {
            return;
        }
        self.hotkey_init_attempted = true;
        let initial_spec = match normalize_optional_hotkey(self.config.global_hotkey.as_deref()) {
            Ok(spec) => spec,
            Err(err) => {
                self.hotkey_error = Some(err.to_string());
                None
            }
        };
        let toggle_flag = Arc::clone(&self.hotkey_toggle_requested);
        let shared_waker = Arc::clone(&self.shared_waker);
        let (mgr, status) = GlobalHotkeyManager::start(initial_spec, move || {
            toggle_flag.store(true, Ordering::SeqCst);
            if let Ok(slot) = shared_waker.lock() {
                if let Some(w) = slot.as_ref() {
                    w.wake();
                }
            }
        });
        self.hotkey_manager = Some(mgr);
        if self.hotkey_error.is_none() {
            self.hotkey_status = status;
        }
        self.tray_menu_dirty = true;
    }

    fn set_hotkey_recording(&mut self, recording: bool) {
        if self.hotkey_recording == recording {
            return;
        }
        self.hotkey_recording = recording;
        if recording {
            self.hotkey_error = None;
            self.hotkey_toggle_requested.store(false, Ordering::SeqCst);
            if let Some(mgr) = self.hotkey_manager.as_mut() {
                let _ = mgr.set_suspended(true);
            }
        } else if let Some(mgr) = self.hotkey_manager.as_mut() {
            self.hotkey_status = mgr.set_suspended(false);
            self.tray_menu_dirty = true;
        }
    }

    fn apply_global_hotkey(&mut self, next: Option<HotkeySpec>) {
        self.hotkey_recording = false;
        self.hotkey_error = None;
        match next {
            Some(spec) => {
                let canonical = spec.canonical();
                self.hotkey_enabled = true;
                self.hotkey_input = canonical.clone();
                self.config.global_hotkey = Some(canonical.clone());
                self.hotkey_status = if let Some(mgr) = self.hotkey_manager.as_mut() {
                    mgr.update(Some(spec))
                } else {
                    #[cfg(windows)]
                    {
                        HotkeyStatus::Active(canonical)
                    }
                    #[cfg(not(windows))]
                    {
                        HotkeyStatus::UnsupportedPlatform {
                            configured: Some(canonical),
                        }
                    }
                };
            }
            None => {
                self.hotkey_enabled = false;
                self.config.global_hotkey = None;
                self.hotkey_status = if let Some(mgr) = self.hotkey_manager.as_mut() {
                    mgr.update(None)
                } else {
                    HotkeyStatus::Disabled
                };
            }
        }
        self.tray_menu_dirty = true;
        self.save_config();
    }

    fn apply_hotkey_input_text(&mut self) {
        match normalize_optional_hotkey(Some(&self.hotkey_input)) {
            Ok(Some(spec)) => self.apply_global_hotkey(Some(spec)),
            Ok(None) => self.apply_global_hotkey(None),
            Err(err) => {
                self.set_hotkey_recording(false);
                self.hotkey_error = Some(err.to_string());
            }
        }
    }

    fn toggle_hotkey_enabled(&mut self, enable: bool) {
        if enable {
            self.hotkey_enabled = true;
            let candidate = if self.hotkey_input.trim().is_empty() {
                DEFAULT_READER_HOTKEY.to_string()
            } else {
                self.hotkey_input.clone()
            };
            self.hotkey_input = candidate;
            self.apply_hotkey_input_text();
        } else {
            self.apply_global_hotkey(None);
        }
    }

    fn release_runtime_resources(&mut self) {
        self.hotkey_manager.take();
        self.archive_cache.clear();
        self.tray.take();
        self.single_instance.take();
        if let Some(ps) = self.pipe_server.take() {
            ps.notify_shutdown();
        }
        self._watcher_guard.take();
    }

    fn perform_clean_shutdown(&mut self, app: &mut AppControl<'_>) {
        self.release_runtime_resources();
        self.save_config();
        app.quit();
    }

    fn switch_db_path(&mut self, next_path: PathBuf, persist_custom: bool) {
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

    fn trigger_refresh(&mut self, silent: bool) {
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

    fn effective_unchecked_for(&self, item_id: &str) -> Vec<String> {
        if let Some(ov) = self.temp_unchecked_overrides.get(item_id) {
            return ov.clone();
        }
        self.detail_cache
            .get(item_id)
            .map(|d| d.default_unchecked.clone())
            .unwrap_or_default()
    }

    fn ensure_tree_cache_for(&mut self, item_id: &str, detail: &ItemDetail) {
        if self.tree_cache_sig.0 == item_id
            && self.tree_cache_sig.1 == self.tree_filter
            && self.tree_cache_sig.2 == self.tree_version
        {
            return;
        }
        let cur_unchecked = self.effective_unchecked_for(item_id);
        self.cached_tree_rows = build_flat_tree_rows(
            &detail.manifest,
            &cur_unchecked,
            &self.collapsed_dirs,
            &self.tree_filter,
        );
        self.cached_tree_stats = compute_archive_tree_stats(&detail.manifest, &cur_unchecked);
        self.tree_cache_sig = (item_id.to_string(), self.tree_filter.clone(), self.tree_version);
        #[cfg(test)]
        {
            self.tree_cache_rebuilds += 1;
        }
    }

    fn select_item(&mut self, item_id: String) {
        if self.selected_id.as_deref() == Some(item_id.as_str())
            && self.detail_cache.contains_key(&item_id)
        {
            return;
        }
        self.selected_id = Some(item_id.clone());
        self.tree_filter.clear();
        self.collapsed_dirs.clear();
        self.tree_version = self.tree_version.wrapping_add(1);
        self.active_preview = None;
        self.sync_archive_cache_for_selection();
        self.load_item_detail_async(item_id);
    }

    fn visible_filtered_item_ids(&self) -> Vec<String> {
        if self.mini_mode {
            self.filtered_mini_items()
                .into_iter()
                .map(|it| it.id)
                .collect()
        } else if self.nav.is_item_view() {
            self.filtered_items()
                .into_iter()
                .map(|idx| self.items[idx].id.clone())
                .collect()
        } else {
            Vec::new()
        }
    }

    fn step_selection(&mut self, step: ListNavStep) {
        let ids = self.visible_filtered_item_ids();
        let len = ids.len();
        if len == 0 {
            return;
        }
        let current_pos = self
            .selected_id
            .as_deref()
            .and_then(|sel| ids.iter().position(|id| id == sel));
        let next_pos = match step {
            ListNavStep::Down => current_pos.map_or(0, |pos| (pos + 1).min(len - 1)),
            ListNavStep::Up => current_pos.map_or(len - 1, |pos| pos.saturating_sub(1)),
            ListNavStep::Home => 0,
            ListNavStep::End => len - 1,
        };
        let next_id = ids[next_pos].clone();
        self.select_item(next_id);
        self.scroll_to_selected = true;
    }

    fn toggle_selected_checked(&mut self) {
        let ids = self.visible_filtered_item_ids();
        let Some(sel) = self.selected_id.as_deref() else {
            return;
        };
        if !ids.iter().any(|id| id == sel) {
            return;
        }
        let id = sel.to_string();
        if !self.checked_ids.remove(&id) {
            self.checked_ids.insert(id);
        }
    }

    fn ensure_visible_target_for_action(&mut self) -> bool {
        self.sync_search_query();
        let ids = self.visible_filtered_item_ids();
        if ids.is_empty() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return false;
        }
        if self.checked_ids.is_empty() {
            let selected_visible = self
                .selected_id
                .as_deref()
                .is_some_and(|sel| ids.iter().any(|id| id == sel));
            if !selected_visible {
                self.select_item(ids[0].clone());
                self.scroll_to_selected = true;
            }
        }
        true
    }

    fn is_search_settling(&self) -> bool {
        self.search_debounce.has_pending()
            || (!self.search_query.trim().is_empty() && self.search_match_ids.is_none())
    }

    fn trigger_keyboard_enter(&mut self, direct_paste: bool) {
        self.sync_search_query();
        if direct_paste && self.is_search_settling() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if !self.ensure_visible_target_for_action() {
            return;
        }
        if self.mini_mode {
            if !self.checked_ids.is_empty() {
                self.trigger_copy_for_ai_with_paste(direct_paste);
            } else if let Some(sel_id) = self.selected_id.clone() {
                let is_plain_native = self
                    .items
                    .iter()
                    .find(|it| it.id == sel_id)
                    .is_some_and(|it| matches!(it.kind, ItemKind::Text | ItemKind::Image));
                if is_plain_native {
                    self.trigger_copy_native_with_paste(sel_id, direct_paste);
                } else {
                    self.trigger_copy_for_ai_ids_with_paste(vec![sel_id], direct_paste);
                }
            }
        } else {
            self.trigger_copy_for_ai_with_paste(direct_paste);
        }
    }

    fn trigger_keyboard_shift_enter(&mut self, direct_paste: bool) {
        self.sync_search_query();
        if direct_paste && self.is_search_settling() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if !self.ensure_visible_target_for_action() {
            return;
        }
        if let Some(sel_id) = self.selected_id.clone() {
            self.trigger_copy_native_with_paste(sel_id, direct_paste);
        }
    }

    fn trigger_keyboard_send_to_browser(&mut self) {
        if !self.ensure_visible_target_for_action() {
            return;
        }
        self.trigger_send_to_browser();
    }

    fn sync_archive_cache_for_selection(&self) {
        let active_sha = self
            .selected_id
            .as_deref()
            .and_then(|id| self.items.iter().find(|it| it.id == id))
            .filter(|it| matches!(it.kind, ItemKind::Archive | ItemKind::Code))
            .map(|it| it.blob_sha256.as_str());
        self.archive_cache.retain_sha256(active_sha);
    }

    fn load_item_detail_async(&mut self, item_id: String) {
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

    fn load_preview_async(&mut self, item_id: String, entry_path: String) {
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

    fn spawn_read_only_search(&self, seq: u64, q: String) {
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

    fn apply_search_sync_outcome(&mut self, outcome: SearchSyncOutcome) -> bool {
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

    fn dispatch_search_query(&mut self) {
        self.search_match_ids = None;
        if let Some((seq, q)) = self.search_debounce.dispatch(&self.search_query) {
            self.spawn_read_only_search(seq, q);
        }
    }

    fn sync_search_query(&mut self) {
        self.sync_search_query_at(Instant::now());
    }

    fn sync_search_query_at(&mut self, now: Instant) -> bool {
        let outcome = self.search_debounce.sync_at(
            &self.search_query,
            self.search_match_ids.is_some(),
            now,
            self.waker.clone(),
        );
        self.apply_search_sync_outcome(outcome)
    }

    fn flush_debounced_search_if_due(&mut self) {
        let outcome = self.search_debounce.flush_if_due(
            &self.search_query,
            self.search_match_ids.is_some(),
            Instant::now(),
            self.waker.clone(),
        );
        self.apply_search_sync_outcome(outcome);
    }

    fn target_item_ids(&self) -> Vec<String> {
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

    fn trigger_send_to_browser(&mut self) {
        let ids = self.target_item_ids();
        self.trigger_send_to_browser_ids(ids);
    }

    fn trigger_send_to_browser_ids(&mut self, ids: Vec<String>) {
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

    fn trigger_copy_for_ai(&mut self) {
        self.trigger_copy_for_ai_with_paste(false);
    }

    fn trigger_copy_for_ai_with_paste(&mut self, direct_paste: bool) {
        let ids = self.target_item_ids();
        self.trigger_copy_for_ai_ids_with_paste(ids, direct_paste);
    }

    fn trigger_copy_for_ai_ids(&mut self, ids: Vec<String>) {
        self.trigger_copy_for_ai_ids_with_paste(ids, false);
    }

    fn trigger_copy_for_ai_ids_with_paste(&mut self, ids: Vec<String>, direct_paste: bool) {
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

    fn trigger_copy_native(&mut self, item_id: String) {
        self.trigger_copy_native_with_paste(item_id, false);
    }

    fn trigger_copy_native_with_paste(&mut self, item_id: String, direct_paste: bool) {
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

    fn trigger_save_item(&mut self, item_id: String, target: PathBuf) {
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

    fn push_toast(&mut self, text: impl Into<String>, is_error: bool) {
        let s = text.into();
        self.status_text = s.clone();
        self.status_is_error = is_error;
        self.pending_toasts.push(PendingToast { text: s, is_error });
    }

    fn drain_events(&mut self) {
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
                } => {
                    if !silent {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    if db_path != self.db_path {
                        continue;
                    }
                    self.items = items;
                    self.stats = stats;
                    self.excluded_apps = excluded_apps;
                    self.last_fingerprint = fingerprint;
                    self.db_error = None;
                    self.db_revision = self.db_revision.wrapping_add(1);
                    self.last_refresh_at = Some(Local::now().format("%H:%M:%S").to_string());

                    let valid_ids: HashSet<&str> =
                        self.items.iter().map(|i| i.id.as_str()).collect();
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
                } => {
                    if seq != self.detail_seq {
                        continue;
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
                                        d.manifest.is_empty()
                                            || d.manifest.iter().any(|m| m.path == *ep)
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
                } => {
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
                } => {
                    if clears_busy {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    self.status_text = text.clone();
                    self.status_is_error = is_error;
                    if toast {
                        self.pending_toasts.push(PendingToast { text, is_error });
                    }
                }
                ReaderEvent::PipeClientsChanged(cnt) => {
                    self.bridge_clients = cnt;
                }
                ReaderEvent::PushAck { ok, summary } => {
                    self.push_toast(summary, !ok);
                }
            }
        }
    }

    fn ensure_tag_counts_cache(&mut self) {
        if self.cached_tag_counts_rev == self.db_revision {
            return;
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for it in &self.items {
            for tag in &it.tags {
                *counts.entry(tag.clone()).or_insert(0) += 1;
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.cached_tag_counts = out;
        self.cached_tag_counts_rev = self.db_revision;
    }

    #[cfg(test)]
    fn tag_counts(&mut self) -> &[(String, usize)] {
        self.ensure_tag_counts_cache();
        &self.cached_tag_counts
    }

    fn filtered_items(&self) -> Vec<usize> {
        let q = self.search_query.trim();
        let active_tag = self.selected_tag.as_deref();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                if !self.nav.matches_item(it) {
                    return false;
                }
                if let Some(tag) = active_tag {
                    if !it.tags.iter().any(|t| t == tag) {
                        return false;
                    }
                }
                if q.is_empty() {
                    return true;
                }
                if let Some(ids) = &self.search_match_ids {
                    return ids.contains(&it.id);
                }
                item_matches_query_fallback(&it.title, &it.preview_text, &it.tags, q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn count_for_nav(&self, nav: NavSection) -> usize {
        self.items
            .iter()
            .filter(|it| nav.matches_item(it))
            .count()
    }

    fn render_title_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let is_dark = t.is_dark();
        let maximized = ui.window_maximized();
        let mut window_action = WindowControlAction::None;

        ui.row()
            .w_fill()
            .h(50)
            .pl(14)
            .pr(8)
            .gap(10)
            .items_center()
            .bg(pal.canvas_bg)
            .drag_window()
            .children(|ui| {
                // Brand
                ui.row().gap(8).items_center().children(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image(logo).size(22, 22);
                    }
                    ui.text("ClipRelay Reader")
                        .text_size(t.font_size_heading)
                        .font_semibold();
                    ui.row()
                        .px(7)
                        .py(2)
                        .rounded_sm()
                        .bg(pal.tile_gray_bg)
                        .children(|ui| {
                            ui.text("只读")
                                .text_sm()
                                .font_medium()
                                .text_color(pal.tile_gray_fg);
                        });
                });

                ui.spacer();

                // Browser bridge live status pill
                let connected = self.bridge_clients > 0;
                let pill_bg = if connected {
                    pal.pill_ok_bg
                } else {
                    pal.pill_idle_bg
                };
                let pill_border = if connected {
                    pal.pill_ok_border
                } else {
                    pal.pill_idle_border
                };
                let pill_fg = if connected {
                    pal.pill_ok_fg
                } else {
                    pal.pill_idle_fg
                };
                let dot_color = if connected {
                    pal.pill_ok_dot
                } else {
                    t.muted_foreground
                };
                let bridge_text = if connected {
                    format!("浏览器已桥接 ({})", self.bridge_clients)
                } else {
                    "浏览器未桥接".to_string()
                };
                let (_, pill_resp) = ui
                    .row()
                    .px(10)
                    .py(4)
                    .gap(6)
                    .items_center()
                    .rounded_lg()
                    .bg(pill_bg)
                    .border(1, pill_border)
                    .children_with_response(|ui| {
                        ui.row().size(7, 7).rounded_lg().bg(dot_color).children(|_| {});
                        ui.text(bridge_text)
                            .text_sm()
                            .font_medium()
                            .text_color(pill_fg);
                    });
                ui.tooltip_with(&pill_resp, "点击查看并管理浏览器连接设置")
                    .align(Align::Center);
                if pill_resp.clicked() {
                    self.nav = NavSection::Bridge;
                }

                let refresh_btn = ui
                    .button("刷新")
                    .icon(IconName::Zap)
                    .outline()
                    .small()
                    .response();
                ui.tooltip_with(&refresh_btn, "重新读取当前本地资料库 (F5 / Ctrl+R)")
                    .align(Align::Center);
                if refresh_btn.clicked() {
                    self.trigger_refresh(false);
                }

                let pin_on = self.config.always_on_top;
                let pin_btn = if pin_on {
                    ui.button("取消置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .primary()
                        .small()
                        .tooltip("已开启窗口始终置顶（点击取消）")
                } else {
                    ui.button("窗口始终置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .outline()
                        .small()
                        .tooltip("窗口始终置顶")
                };
                if pin_btn.clicked() {
                    self.toggle_always_on_top();
                }

                if ui
                    .button("小窗模式")
                    .icon(IconName::FloatingWindow)
                    .icon_only()
                    .outline()
                    .small()
                    .tooltip("切换为简约小窗模式，快速复制或直注对话 (Ctrl+Shift+M)")
                    .clicked()
                {
                    self.set_mini_mode(true);
                }

                let theme_icon = if is_dark {
                    IconName::Sun
                } else {
                    IconName::Moon
                };
                if ui
                    .button("切换主题")
                    .icon(theme_icon)
                    .icon_only()
                    .outline()
                    .small()
                    .tooltip("切换浅色 / 深色外观（偏好设置中可恢复跟随系统）")
                    .clicked()
                {
                    self.toggle_theme_choice(is_dark);
                }

                ui.vertical_separator();

                // Window controls
                let close_tooltip = if self.config.minimize_to_tray && self.tray.is_some() {
                    "最小化到系统托盘（托盘右键可退出）"
                } else {
                    "关闭（彻底退出）"
                };
                window_action = render_window_controls(
                    ui,
                    maximized,
                    pal.pill_danger_bg,
                    pal.pill_danger_fg,
                    close_tooltip,
                );
            });
        ui.separator();

        match window_action {
            WindowControlAction::Minimize => self.minimize_main_window(ui),
            WindowControlAction::ToggleMaximize => ui.set_window_maximized(!maximized),
            WindowControlAction::Close => self.close_or_hide_main_window(ui),
            WindowControlAction::None => {}
        }
    }

    fn filtered_mini_items(&self) -> Vec<RelayItemSummary> {
        let q = self.search_query.trim();
        let active_tag = self.selected_tag.as_deref();
        self.items
            .iter()
            .filter(|it| self.mini_filter.matches(it))
            .filter(|it| match active_tag {
                Some(tag) => it.tags.iter().any(|t| t == tag),
                None => true,
            })
            .filter(|it| {
                if q.is_empty() {
                    return true;
                }
                if let Some(ref ids) = self.search_match_ids {
                    return ids.contains(&it.id);
                }
                item_matches_query_fallback(&it.title, &it.preview_text, &it.tags, q)
            })
            .cloned()
            .collect()
    }

    /// 简约小窗模式：极简顶栏 + 搜索筛选 + 单栏高频列表（每行一键复制 / 注入对话）+ 底部状态条
    fn render_mini_view(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let is_dark = t.is_dark();
        let pin_on = self.config.always_on_top;
        let connected = self.bridge_clients > 0;

        let mut do_min = false;
        let mut do_close = false;
        let mut do_expand = false;
        let mut do_expand_bridge = false;
        let mut do_refresh = false;
        let mut do_toggle_pin = false;
        let mut do_toggle_theme = false;
        let mut copy_ai_ids: Option<Vec<String>> = None;
        let mut copy_native_id: Option<String> = None;
        let mut send_browser_ids: Option<Vec<String>> = None;
        let mut toggle_check_id: Option<String> = None;
        let mut toggle_redact_item: Option<(String, bool)> = None;
        let mut restore_block_item: Option<String> = None;
        let mut batch_redact_ids: Option<Vec<String>> = None;
        let mut select_and_expand_id: Option<String> = None;
        let mut clear_checked = false;

        // 1. Compact draggable titlebar (40px)
        ui.row()
            .w_fill()
            .h(40)
            .px(10)
            .gap(6)
            .items_center()
            .bg(pal.canvas_bg)
            .drag_window()
            .children(|ui| {
                ui.row().gap(6).items_center().children(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image(logo).size(18, 18);
                    }
                    ui.text("Reader").font_semibold();
                    let dot_color = if connected {
                        pal.pill_ok_dot
                    } else {
                        t.muted_foreground
                    };
                    let (_, dot_resp) = ui
                        .row()
                        .px(6)
                        .py(2)
                        .gap(4)
                        .items_center()
                        .rounded_lg()
                        .bg(if connected {
                            pal.pill_ok_bg
                        } else {
                            pal.pill_idle_bg
                        })
                        .border(
                            1,
                            if connected {
                                pal.pill_ok_border
                            } else {
                                pal.pill_idle_border
                            },
                        )
                        .children_with_response(|ui| {
                            ui.row().size(6, 6).rounded_lg().bg(dot_color).children(|_| {});
                            ui.text(if connected { "已连" } else { "未连" })
                                .text_sm()
                                .text_color(if connected {
                                    pal.pill_ok_fg
                                } else {
                                    pal.pill_idle_fg
                                });
                        });
                    ui.tooltip(
                        &dot_resp,
                        if connected {
                            "浏览器扩展已桥接（点击展开查看详情）"
                        } else {
                            "未检测到浏览器扩展（点击展开前往配对）"
                        },
                    );
                    if dot_resp.clicked() {
                        do_expand_bridge = true;
                    }
                });

                ui.spacer();

                let pin_btn = if pin_on {
                    ui.button("取消置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .primary()
                        .small()
                        .tooltip("已始终置顶（点击取消）")
                } else {
                    ui.button("始终置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .outline()
                        .small()
                        .tooltip("窗口始终置顶")
                };
                if pin_btn.clicked() {
                    do_toggle_pin = true;
                }

                if ui
                    .button("展开主窗")
                    .icon(IconName::Expand)
                    .icon_only()
                    .outline()
                    .small()
                    .tooltip("展开完整视图查看文件树与预览 (Ctrl+Shift+M)")
                    .clicked()
                {
                    do_expand = true;
                }

                let (_, min_resp) = ui
                    .row()
                    .size(28, 26)
                    .center()
                    .bg(t.muted.alpha(0.0))
                    .rounded_sm()
                    .hover(|s| s.bg(t.muted))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Minus)
                            .size(13)
                            .text_color(t.muted_foreground);
                    });
                ui.tooltip_with(&min_resp, "最小化").align(Align::Center);
                if min_resp.clicked() {
                    do_min = true;
                }

                let (_, close_resp) = ui
                    .row()
                    .size(28, 26)
                    .center()
                    .bg(pal.pill_danger_bg.alpha(0.0))
                    .rounded_sm()
                    .hover(|s| s.bg(pal.pill_danger_bg))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Close)
                            .size(13)
                            .text_color(pal.pill_danger_fg);
                    });
                ui.tooltip_with(
                    &close_resp,
                    if self.config.minimize_to_tray && self.tray.is_some() {
                        "最小化到托盘"
                    } else {
                        "关闭"
                    },
                )
                .align(Align::End);
                if close_resp.clicked() {
                    do_close = true;
                }
            });
        ui.separator();

        // 2. Compact search + refresh + category filter pills
        ui.column()
            .w_fill()
            .px(10)
            .py(8)
            .gap(6)
            .bg(pal.card_bg)
            .children(|ui| {
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    let search_resp = ui
                        .text_input(&mut self.search_query)
                        .placeholder("搜索标题、正文或路径… (Ctrl+F)")
                        .icon(IconName::Search)
                        .clearable()
                        .small()
                        .w_fill()
                        .response();
                    if search_resp.focused() {
                        *any_input_focused = true;
                        *search_input_focused = true;
                    }
                    if self.focus_search_requested {
                        self.focus_search_requested = false;
                        ui.focus(&search_resp);
                    }
                    self.sync_search_query();

                    if ui
                        .button("刷新")
                        .icon(IconName::Zap)
                        .icon_only()
                        .outline()
                        .small()
                        .tooltip("刷新本地资料库 (Ctrl+R)")
                        .clicked()
                    {
                        do_refresh = true;
                    }
                });

                ui.row().w_fill().gap(4).items_center().children(|ui| {
                    for f in [
                        MiniFilter::All,
                        MiniFilter::Pinned,
                        MiniFilter::Code,
                        MiniFilter::Media,
                        MiniFilter::Text,
                    ] {
                        let active = self.mini_filter == f;
                        let (_, pill_r) = ui
                            .row()
                            .px(8)
                            .py(3)
                            .rounded_sm()
                            .bg(if active { t.accent } else { pal.tile_gray_bg })
                            .children_with_response(|ui| {
                                ui.text(f.label()).text_sm().font_medium().text_color(
                                    if active {
                                        t.accent_foreground
                                    } else {
                                        pal.tile_gray_fg
                                    },
                                );
                            });
                        if pill_r.clicked() {
                            self.mini_filter = f;
                        }
                    }
                });

                self.ensure_tag_counts_cache();
                if !self.cached_tag_counts.is_empty() {
                    let mut next_tag_action: Option<Option<String>> = None;
                    ui.row()
                        .flex_wrap()
                        .w_fill()
                        .gap(4)
                        .items_center()
                        .children(|ui| {
                            for (tag, cnt) in &self.cached_tag_counts {
                                let active =
                                    self.selected_tag.as_deref() == Some(tag.as_str());
                                let (_, tag_r) = ui
                                    .row()
                                    .px(7)
                                    .py(2)
                                    .gap(3)
                                    .items_center()
                                    .rounded_sm()
                                    .bg(if active { t.accent } else { pal.tile_gray_bg })
                                    .border(1, if active { t.accent } else { pal.card_border })
                                    .hover(|s| {
                                        if active {
                                            s.bg(t.accent_hover).border(1, t.accent_hover)
                                        } else {
                                            s.bg(pal.btn_hover_bg)
                                                .border(1, pal.btn_hover_border)
                                        }
                                    })
                                    .children_with_response(|ui| {
                                        ui.text(format!("#{tag}"))
                                            .text_sm()
                                            .font_medium()
                                            .text_color(if active {
                                                t.accent_foreground
                                            } else {
                                                pal.tile_gray_fg
                                            });
                                        ui.text(format!("{cnt}"))
                                            .text_sm()
                                            .text_color(if active {
                                                t.accent_foreground
                                            } else {
                                                t.muted_foreground
                                            })
                                            .tabular_nums(true);
                                    });
                                if tag_r.clicked() {
                                    next_tag_action = if active {
                                        Some(None)
                                    } else {
                                        Some(Some(tag.clone()))
                                    };
                                }
                            }
                        });
                    if let Some(next_tag) = next_tag_action {
                        self.selected_tag = next_tag;
                    }
                }
            });
        ui.separator();

        // 3. Multi-select quick action bar (only shown when >= 1 checked)
        if !self.checked_ids.is_empty() {
            let cnt = self.checked_ids.len();
            let blocked_checked_ids = self.blocked_checked_plain_text_ids();
            ui.row()
                .w_fill()
                .px(10)
                .py(6)
                .gap(6)
                .items_center()
                .bg(pal.pill_ok_bg)
                .children(|ui| {
                    ui.text(format!("已勾选 {cnt} 项"))
                        .text_sm()
                        .font_semibold()
                        .text_color(pal.pill_ok_fg);
                    ui.spacer();
                    if ui
                        .button("合并复制")
                        .icon(IconName::Copy)
                        .outline()
                        .small()
                        .clicked()
                    {
                        copy_ai_ids = Some(self.target_item_ids());
                    }
                    if ui
                        .button("合并注入")
                        .icon(IconName::Send)
                        .primary()
                        .small()
                        .clicked()
                    {
                        send_browser_ids = Some(self.target_item_ids());
                    }
                    if ui.button("清除").ghost().small().clicked() {
                        clear_checked = true;
                    }
                });
            if !blocked_checked_ids.is_empty() {
                ui.row()
                    .w_fill()
                    .px(10)
                    .py(5)
                    .gap(6)
                    .items_center()
                    .bg(pal.pill_danger_bg)
                    .children(|ui| {
                        ui.icon(IconName::Shield)
                            .size(12)
                            .text_color(pal.pill_danger_fg);
                        ui.text(format!(
                            "{} 项纯文本含密钥已拦截",
                            blocked_checked_ids.len()
                        ))
                        .text_sm()
                        .font_medium()
                        .text_color(pal.pill_danger_fg)
                        .truncate()
                        .w_fill();
                        if ui
                            .button(format!("批量脱敏 ({})", blocked_checked_ids.len()))
                            .outline()
                            .small()
                            .clicked()
                        {
                            batch_redact_ids = Some(blocked_checked_ids.clone());
                        }
                    });
            }
            ui.separator();
        }

        // 3b. Compact multipart continuation bar (shown when multi-part archive copy is active)
        self.render_mini_multipart_bar(ui);

        // 4. Compact single-column high-frequency item list
        let filtered = self.filtered_mini_items();
        if let Some(err) = &self.db_error {
            ui.column().fill().center().p(16).gap(6).children(|ui| {
                ui.text("无法读取资料库").font_semibold();
                ui.text(err).text_sm().muted().w_fill();
            });
        } else if filtered.is_empty() {
            ui.column().fill().center().p(16).gap(4).children(|ui| {
                ui.text("暂无匹配条目").font_medium().muted();
                ui.text("在主软件复制或从 IDE 直推后会自动同步")
                    .text_sm()
                    .muted();
            });
        } else {
            let list_resp = ui
                .list(filtered.len())
                .row_height(60.0)
                .fill()
                .show(|ui, idx| {
                    let item = &filtered[idx];
                    let is_sel = self.selected_id.as_deref() == Some(item.id.as_str());
                    let is_chk = self.checked_ids.contains(&item.id);
                    let is_redacted = self.redacted_items.contains(&item.id);
                    let is_overridden = self.plain_text_override_items.contains(&item.id);
                    let show_secret_controls = item.kind == ItemKind::Text
                        && (item.plain_text_secret_excluded || is_redacted || is_overridden);
                    let (tbg, tfg) = kind_tile_colors(item.kind, &pal);
                    let base_meta_str = if item.estimated_tokens > 0 {
                        format!(
                            "{} · ~{} tok · {}",
                            format_bytes(item.raw_size),
                            format_tokens(item.estimated_tokens),
                            format_short_time(item.updated_at)
                        )
                    } else {
                        format!(
                            "{} · {} 文件 · {}",
                            format_bytes(item.raw_size),
                            item.file_count,
                            format_short_time(item.updated_at)
                        )
                    };
                    let meta_str = if show_secret_controls {
                        if is_redacted {
                            format!("已脱敏 · {base_meta_str}")
                        } else if is_overridden {
                            format!("已放行 · {base_meta_str}")
                        } else {
                            format!("含密钥 · {base_meta_str}")
                        }
                    } else {
                        base_meta_str
                    };

                    ui.key(&item.id, |ui| {
                        ui.column().w_fill().px(8).py(3).children(|ui| {
                            let (_, row_resp) = ui
                                .row()
                                .w_fill()
                                .h(54)
                                .px(8)
                                .gap(6)
                                .items_center()
                                .rounded_md()
                                .bg(if is_sel { pal.nav_active_bg } else { pal.card_bg })
                                .border(
                                    1,
                                    if is_sel {
                                        t.accent.alpha(0.45)
                                    } else {
                                        pal.card_border
                                    },
                                )
                                .hover(|s| s.bg(pal.row_hover_bg))
                                .children_with_response(|ui| {
                                    let mut chk = is_chk;
                                    if ui.checkbox(&mut chk, "").changed() {
                                        toggle_check_id = Some(item.id.clone());
                                    }

                                    tinted_tile(ui, kind_icon(item.kind), tbg, tfg);

                                    ui.column().w_fill().gap(2).children(|ui| {
                                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                                            if item.pinned {
                                                ui.icon(IconName::Star)
                                                    .size(11)
                                                    .text_color(pal.tile_amber_fg);
                                            }
                                            if show_secret_controls {
                                                let (badge_bg, badge_border, badge_fg, badge_icon, badge_tip) =
                                                    if is_redacted {
                                                        (
                                                            pal.pill_ok_bg,
                                                            pal.pill_ok_border,
                                                            pal.pill_ok_fg,
                                                            IconName::ShieldCheck,
                                                            "已开启出站脱敏，复制或发送时自动替换为 [REDACTED:RULE]",
                                                        )
                                                    } else if is_overridden {
                                                        (
                                                            pal.pill_warn_bg,
                                                            pal.pill_warn_border,
                                                            pal.pill_warn_fg,
                                                            IconName::Unlock,
                                                            "已临时放行原样导出（仅本次会话生效，重启后恢复默认拦截）",
                                                        )
                                                    } else {
                                                        (
                                                            pal.pill_danger_bg,
                                                            pal.pill_danger_border,
                                                            pal.pill_danger_fg,
                                                            IconName::Shield,
                                                            "检测到敏感密钥并已默认拦截，可点击右侧按钮一键脱敏，或点击条目在详情页确认允许原样导出",
                                                        )
                                                    };
                                                let (_, badge_resp) = ui
                                                    .row()
                                                    .size(16, 16)
                                                    .center()
                                                    .rounded_sm()
                                                    .bg(badge_bg)
                                                    .border(1, badge_border)
                                                    .children_with_response(|ui| {
                                                        ui.icon(badge_icon)
                                                            .size(10)
                                                            .text_color(badge_fg);
                                                    });
                                                ui.tooltip(&badge_resp, badge_tip);
                                            }
                                            ui.text(&item.title)
                                                .font_semibold()
                                                .truncate_middle()
                                                .w_fill();
                                        });
                                        ui.text(meta_str)
                                            .text_sm()
                                            .text_color(if show_secret_controls {
                                                if is_redacted {
                                                    pal.pill_ok_fg
                                                } else if is_overridden {
                                                    pal.pill_warn_fg
                                                } else {
                                                    pal.pill_danger_fg
                                                }
                                            } else {
                                                t.muted_foreground
                                            })
                                            .tabular_nums(true)
                                            .truncate()
                                            .w_fill();
                                    });

                                    // Fast Redact / Restore-Block (if secret plain text), Copy & Inject buttons (max 3 buttons)
                                    ui.row().gap(4).items_center().children(|ui| {
                                        if show_secret_controls {
                                            if is_overridden {
                                                let (_, ov_resp) = ui
                                                    .row()
                                                    .size(28, 28)
                                                    .center()
                                                    .rounded_sm()
                                                    .bg(pal.pill_warn_bg)
                                                    .border(1, pal.pill_warn_border)
                                                    .hover(|s| {
                                                        s.bg(pal.pill_warn_border)
                                                            .border(1, pal.pill_warn_fg)
                                                    })
                                                    .children_with_response(|ui| {
                                                        ui.icon(IconName::Lock)
                                                            .size(13)
                                                            .text_color(pal.pill_warn_fg);
                                                    });
                                                ui.tooltip_with(
                                                    &ov_resp,
                                                    "已临时放行原样（点击恢复默认拦截）",
                                                )
                                                .align(Align::End);
                                                if ov_resp.clicked() {
                                                    restore_block_item = Some(item.id.clone());
                                                }
                                            } else {
                                                let (_, redact_resp) = ui
                                                    .row()
                                                    .size(28, 28)
                                                    .center()
                                                    .rounded_sm()
                                                    .bg(if is_redacted {
                                                        pal.pill_ok_bg
                                                    } else {
                                                        pal.pill_danger_bg
                                                    })
                                                    .border(
                                                        1,
                                                        if is_redacted {
                                                            pal.pill_ok_border
                                                        } else {
                                                            pal.pill_danger_border
                                                        },
                                                    )
                                                    .hover(|s| {
                                                        if is_redacted {
                                                            s.bg(pal.pill_ok_border)
                                                                .border(1, pal.pill_ok_fg)
                                                        } else {
                                                            s.bg(pal.pill_danger_border)
                                                                .border(1, pal.pill_danger_fg)
                                                        }
                                                    })
                                                    .children_with_response(|ui| {
                                                        ui.icon(if is_redacted {
                                                            IconName::ShieldCheck
                                                        } else {
                                                            IconName::Shield
                                                        })
                                                        .size(13)
                                                        .text_color(if is_redacted {
                                                            pal.pill_ok_fg
                                                        } else {
                                                            pal.pill_danger_fg
                                                        });
                                                    });
                                                ui.tooltip_with(
                                                    &redact_resp,
                                                    if is_redacted {
                                                        "已开启出站脱敏（点击撤销，恢复默认拦截）"
                                                    } else {
                                                        "一键脱敏（替换为 [REDACTED:RULE]，不修改数据库）；如需原样放行请点击条目进入详情页确认"
                                                    },
                                                )
                                                .align(Align::End);
                                                if redact_resp.clicked() {
                                                    toggle_redact_item =
                                                        Some((item.id.clone(), !is_redacted));
                                                }
                                            }
                                        }

                                        let is_plain_native =
                                            matches!(item.kind, ItemKind::Text | ItemKind::Image);
                                        let (_, cp_resp) = ui
                                            .row()
                                            .size(28, 28)
                                            .center()
                                            .rounded_sm()
                                            .bg(pal.btn_bg)
                                            .border(1, pal.btn_border)
                                            .hover(|s| {
                                                s.bg(pal.btn_hover_bg)
                                                    .border(1, pal.btn_hover_border)
                                            })
                                            .children_with_response(|ui| {
                                                ui.icon(IconName::Copy)
                                                    .size(13)
                                                    .text_color(t.foreground);
                                            });
                                        ui.tooltip_with(
                                            &cp_resp,
                                            if is_plain_native {
                                                "一键原生复制"
                                            } else {
                                                "一键复制送入 AI (CR-ARCHIVE)"
                                            },
                                        )
                                        .align(Align::End);
                                        if cp_resp.clicked() {
                                            if is_plain_native {
                                                copy_native_id = Some(item.id.clone());
                                            } else {
                                                copy_ai_ids = Some(vec![item.id.clone()]);
                                            }
                                        }

                                        let (_, send_resp) = ui
                                            .row()
                                            .size(28, 28)
                                            .center()
                                            .rounded_sm()
                                            .bg(if connected { t.accent } else { pal.btn_bg })
                                            .border(
                                                1,
                                                if connected {
                                                    t.accent
                                                } else {
                                                    pal.btn_border
                                                },
                                            )
                                            .hover(|s| {
                                                if connected {
                                                    s.bg(t.accent_hover)
                                                        .border(1, t.accent_hover)
                                                } else {
                                                    s.bg(pal.btn_hover_bg)
                                                        .border(1, pal.btn_hover_border)
                                                }
                                            })
                                            .children_with_response(|ui| {
                                                ui.icon(IconName::Send).size(13).text_color(
                                                    if connected {
                                                        t.accent_foreground
                                                    } else {
                                                        pal.tile_gray_fg
                                                    },
                                                );
                                            });
                                        ui.tooltip_with(
                                            &send_resp,
                                            if connected {
                                                "一键注入当前浏览器 AI 对话"
                                            } else {
                                                "未检测到浏览器扩展（点击去配对）"
                                            },
                                        )
                                        .align(Align::End);
                                        if send_resp.clicked() {
                                            if connected {
                                                send_browser_ids = Some(vec![item.id.clone()]);
                                            } else {
                                                do_expand_bridge = true;
                                            }
                                        }
                                    });
                                });

                            if row_resp.clicked() {
                                select_and_expand_id = Some(item.id.clone());
                            }
                        });
                    });
                });

            if self.scroll_to_selected {
                self.scroll_to_selected = false;
                if let Some(sel) = self.selected_id.as_deref() {
                    if let Some(row_idx) = filtered.iter().position(|it| it.id == sel) {
                        ui.scroll_to_row(&list_resp, row_idx);
                    }
                }
            }
        }

        // 5. Minimal footer bar
        ui.separator();
        ui.row()
            .w_fill()
            .h(26)
            .px(10)
            .gap(6)
            .items_center()
            .bg(pal.canvas_bg)
            .children(|ui| {
                ui.text(&self.status_text)
                    .text_sm()
                    .truncate()
                    .w_fill()
                    .text_color(if self.status_is_error {
                        pal.pill_danger_fg
                    } else {
                        t.muted_foreground
                    });
                if self.busy_count > 0 {
                    ui.text("处理中…")
                        .text_sm()
                        .font_medium()
                        .text_color(pal.nav_active_fg);
                }
                ui.text(format!("{} 条", filtered.len()))
                    .text_sm()
                    .muted()
                    .tabular_nums(true);
                let (_, th_r) = ui
                    .row()
                    .size(22, 20)
                    .center()
                    .rounded_sm()
                    .hover(|s| s.bg(t.muted))
                    .children_with_response(|ui| {
                        ui.icon(if is_dark { IconName::Sun } else { IconName::Moon })
                            .size(12)
                            .text_color(t.muted_foreground);
                    });
                ui.tooltip_with(&th_r, "切换深色 / 浅色外观")
                    .align(Align::End);
                if th_r.clicked() {
                    do_toggle_theme = true;
                }
            });

        let row_action_clicked = toggle_check_id.is_some()
            || toggle_redact_item.is_some()
            || restore_block_item.is_some()
            || batch_redact_ids.is_some()
            || copy_native_id.is_some()
            || copy_ai_ids.is_some()
            || send_browser_ids.is_some()
            || do_expand_bridge;

        if let Some(id) = toggle_check_id {
            if !self.checked_ids.remove(&id) {
                self.checked_ids.insert(id);
            }
        }
        if let Some((id, enable_redact)) = toggle_redact_item {
            self.apply_redaction_toggle(&id, ItemKind::Text, enable_redact);
            self.detail_cache.remove(&id);
            if self.selected_id.as_deref() == Some(id.as_str()) {
                self.active_preview = None;
            }
            if enable_redact {
                self.push_toast(
                    "已开启出站脱敏（仅作用于预览与导出，不修改本地数据库）",
                    false,
                );
            } else {
                self.push_toast("已撤销脱敏，恢复原始内容", false);
            }
        }
        if let Some(id) = restore_block_item {
            self.apply_plain_text_override_toggle(&id, false);
            self.detail_cache.remove(&id);
            if self.selected_id.as_deref() == Some(id.as_str()) {
                self.active_preview = None;
            }
            self.push_toast("已恢复敏感密钥默认拦截", false);
        }
        if let Some(ids) = batch_redact_ids {
            let count = self.batch_redact_plain_text_items(&ids);
            if count > 0 {
                self.push_toast(
                    format!("已批量为 {count} 条含密钥纯文本开启出站脱敏（仅作用于预览与导出，不修改本地数据库）"),
                    false,
                );
            }
        }
        if !row_action_clicked {
            if let Some(id) = select_and_expand_id {
                self.expand_to_item_inspector(id);
            }
        }
        if clear_checked {
            self.checked_ids.clear();
        }
        if let Some(ids) = copy_ai_ids {
            self.trigger_copy_for_ai_ids(ids);
        }
        if let Some(id) = copy_native_id {
            self.trigger_copy_native(id);
        }
        if let Some(ids) = send_browser_ids {
            self.trigger_send_to_browser_ids(ids);
        }
        if do_toggle_pin {
            self.toggle_always_on_top();
        }
        if do_toggle_theme {
            self.toggle_theme_choice(is_dark);
        }
        if do_refresh {
            self.trigger_refresh(false);
        }
        if do_expand {
            self.set_mini_mode(false);
        } else if do_expand_bridge {
            self.set_mini_mode(false);
            self.nav = NavSection::Bridge;
        }
        if do_min {
            self.minimize_main_window(ui);
        } else if do_close {
            self.close_or_hide_main_window(ui);
        }
    }

    fn render_nav_sidebar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut next_nav: Option<NavSection> = None;
        let mut next_tag_toggle: Option<Option<String>> = None;

        ui.column()
            .w(212)
            .h_fill()
            .p(12)
            .gap(14)
            .bg(pal.sidebar_bg)
            .border(1, pal.divider)
            .children(|ui| {
                // Group 1: Library
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().px(8).pb(2).children(|ui| {
                        ui.text("资料库").text_sm().font_semibold().muted();
                    });
                    let lib_items = [
                        (NavSection::Overview, IconName::Layers, None),
                        (
                            NavSection::AllItems,
                            IconName::Archive,
                            Some(self.count_for_nav(NavSection::AllItems)),
                        ),
                        (
                            NavSection::Archives,
                            IconName::Code,
                            Some(self.count_for_nav(NavSection::Archives)),
                        ),
                        (
                            NavSection::MediaFiles,
                            IconName::Image,
                            Some(self.count_for_nav(NavSection::MediaFiles)),
                        ),
                        (
                            NavSection::TextPinned,
                            IconName::FileText,
                            Some(self.count_for_nav(NavSection::TextPinned)),
                        ),
                    ];
                    for (sec, icon, count_opt) in lib_items {
                        if nav_row(ui, sec.title(), icon, count_opt, self.nav == sec, &pal) {
                            next_nav = Some(sec);
                        }
                    }
                });

                // Group 1.5: Read-only Tag Filters
                self.ensure_tag_counts_cache();
                if !self.cached_tag_counts.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().px(8).pb(2).children(|ui| {
                            ui.text("标签筛选").text_sm().font_semibold().muted();
                        });
                        for (tag, cnt) in &self.cached_tag_counts {
                            let is_active =
                                self.selected_tag.as_deref() == Some(tag.as_str());
                            if nav_row(
                                ui,
                                &format!("#{tag}"),
                                IconName::Tag,
                                Some(*cnt),
                                is_active,
                                &pal,
                            ) {
                                next_tag_toggle = if is_active {
                                    Some(None)
                                } else {
                                    Some(Some(tag.clone()))
                                };
                            }
                        }
                    });
                }

                // Group 2: System & Bridge
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().px(8).pb(2).children(|ui| {
                        ui.text("连接与系统").text_sm().font_semibold().muted();
                    });
                    if nav_row(
                        ui,
                        NavSection::Bridge.title(),
                        IconName::Zap,
                        if self.bridge_clients > 0 {
                            Some(self.bridge_clients)
                        } else {
                            None
                        },
                        self.nav == NavSection::Bridge,
                        &pal,
                    ) {
                        next_nav = Some(NavSection::Bridge);
                    }
                    if nav_row(
                        ui,
                        NavSection::Preferences.title(),
                        IconName::Settings,
                        None,
                        self.nav == NavSection::Preferences,
                        &pal,
                    ) {
                        next_nav = Some(NavSection::Preferences);
                    }
                });

                ui.spacer();

                // Bottom database indicator pill
                let db_name = self
                    .db_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("relay.db");
                ui.column()
                    .w_fill()
                    .p(10)
                    .gap(4)
                    .rounded_lg()
                    .bg(pal.card_bg)
                    .border(1, pal.card_border)
                    .children(|ui| {
                        ui.row().w_fill().items_center().justify_between().children(|ui| {
                            ui.text(db_name).text_sm().font_semibold();
                            ui.text(format!("{} 条", self.stats.total_items))
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                        });
                        let refresh_txt = self
                            .last_refresh_at
                            .as_deref()
                            .map(|s| format!("最近同步 {s}"))
                            .unwrap_or_else(|| "等待读取数据库".to_string());
                        ui.text(refresh_txt).text_sm().muted();
                    });
            });

        if let Some(next_tag) = next_tag_toggle {
            self.selected_tag = next_tag;
            if self.selected_tag.is_some() && !self.nav.is_item_view() {
                self.nav = NavSection::AllItems;
            }
            if self.nav.is_item_view() {
                let filtered = self.filtered_items();
                if let Some(&first_idx) = filtered.first() {
                    let id = self.items[first_idx].id.clone();
                    if self.selected_id.as_deref() != Some(id.as_str()) {
                        self.select_item(id);
                    }
                }
            }
        }

        if let Some(sec) = next_nav {
            self.nav = sec;
            if sec.is_item_view() {
                let filtered = self.filtered_items();
                if let Some(&first_idx) = filtered.first() {
                    let id = self.items[first_idx].id.clone();
                    if self.selected_id.is_none()
                        || !filtered
                            .iter()
                            .any(|&idx| self.items[idx].id.as_str() == self.selected_id.as_deref().unwrap_or(""))
                    {
                        self.select_item(id);
                    }
                }
            }
        }
    }

    fn render_overview_view(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let db_str = self.db_path.to_string_lossy().into_owned();
        let default_path = default_db_path();
        let is_default = self.db_path == default_path;
        let archive_cnt = self.count_for_nav(NavSection::Archives);
        let media_cnt = self.count_for_nav(NavSection::MediaFiles);
        let recent_ids: Vec<(String, String, ItemKind, usize, i64)> = self
            .items
            .iter()
            .take(6)
            .map(|it| (it.id.clone(), it.title.clone(), it.kind, it.raw_size, it.updated_at))
            .collect();
        let mut jump_to_item: Option<String> = None;
        let mut open_picker = false;
        let mut reset_default = false;
        let mut do_refresh = false;
        let mut goto_bridge = false;
        let mut goto_all = false;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(22).gap(18).children(|ui| {
                // Header
                ui.row().w_fill().items_center().justify_between().children(|ui| {
                    ui.column().gap(2).children(|ui| {
                        ui.text("资料库概览")
                            .text_size(t.font_size_title)
                            .font_semibold();
                        ui.text("以只读方式浏览本地资料库，随时筛选并直接发送到浏览器 AI 对话")
                            .text_sm()
                            .muted();
                    });
                    ui.row().gap(8).children(|ui| {
                        if ui.button("打开外部 .db").icon(IconName::FolderOpen).outline().clicked() {
                            open_picker = true;
                        }
                        if ui.button("立即刷新").icon(IconName::Zap).primary().clicked() {
                            do_refresh = true;
                        }
                    });
                });

                // Card 1: Current Database source
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "本地资料库来源");
                    ui.column()
                        .w_fill()
                        .p(16)
                        .gap(10)
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.row().w_fill().items_center().justify_between().gap(12).children(|ui| {
                                ui.row().gap(10).items_center().children(|ui| {
                                    tinted_tile(ui, IconName::Archive, pal.tile_blue_bg, pal.tile_blue_fg);
                                    ui.column().gap(2).children(|ui| {
                                        ui.text(if is_default {
                                            "默认 ClipRelay 本地资料库"
                                        } else {
                                            "外部只读资料库文件"
                                        })
                                        .font_semibold();
                                        ui.text(&db_str).mono().text_sm().muted().selectable();
                                    });
                                });
                                if !is_default
                                    && ui.button("切回默认库").outline().small().clicked()
                                {
                                    reset_default = true;
                                }
                            });

                            if let Some(err) = &self.db_error {
                                ui.row()
                                    .w_fill()
                                    .p(10)
                                    .gap(8)
                                    .rounded_md()
                                    .bg(pal.pill_danger_bg)
                                    .border(1, pal.pill_danger_border)
                                    .children(|ui| {
                                        ui.text(err)
                                            .text_sm()
                                            .text_color(pal.pill_danger_fg);
                                    });
                            } else {
                                ui.text("支持直接将任意资料库备份文件拖入此窗口只读查看，不会影响主程序正常保存。")
                                    .text_sm()
                                    .muted();
                            }
                        });
                });

                // Card 2: 4-metric storage grid
                ui.grid_cols(4).w_fill().gap(12).children(|ui| {
                    metric_card(
                        ui,
                        "总条目",
                        &self.stats.total_items.to_string(),
                        &format!("置顶 {} 条", self.stats.pinned_items),
                        &pal,
                    );
                    metric_card(
                        ui,
                        "归档与代码",
                        &archive_cnt.to_string(),
                        "保留完整目录树",
                        &pal,
                    );
                    metric_card(
                        ui,
                        "图片与文件",
                        &media_cnt.to_string(),
                        "无损二进制存储",
                        &pal,
                    );
                    metric_card(
                        ui,
                        "存储占用",
                        &format_bytes(self.stats.total_stored_bytes),
                        &format!("原始 {}", format_bytes(self.stats.total_raw_bytes)),
                        &pal,
                    );
                });

                // Card 3: Browser Bridge Quick Status
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "浏览器连接");
                    ui.row()
                        .w_fill()
                        .p(16)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.row().gap(10).items_center().children(|ui| {
                                tinted_tile(ui, IconName::Zap, pal.tile_teal_bg, pal.tile_teal_fg);
                                ui.column().gap(2).children(|ui| {
                                    ui.text(if self.bridge_clients > 0 {
                                        format!("已连接 {} 个浏览器扩展通道", self.bridge_clients)
                                    } else {
                                        "桌面连接服务已就绪，等待浏览器扩展接入".to_string()
                                    })
                                    .font_semibold();
                                    ui.text(format!(
                                        "Chrome {} · Edge {} · Firefox {}",
                                        if self.reg_status.chrome_registered { "已连接" } else { "未连接" },
                                        if self.reg_status.edge_registered { "已连接" } else { "未连接" },
                                        if self.reg_status.firefox_registered { "已连接" } else { "未连接" },
                                    ))
                                    .text_sm()
                                    .muted();
                                });
                            });
                            if ui.button("管理连接").outline().small().clicked() {
                                goto_bridge = true;
                            }
                        });
                });

                // Card 4: Recent Items
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.row().w_fill().items_center().justify_between().px(4).children(|ui| {
                        ui.text("最近记录").text_sm().font_semibold().muted();
                        if !recent_ids.is_empty() && ui.button("查看全部").ghost().small().clicked() {
                            goto_all = true;
                        }
                    });
                    ui.column()
                        .w_fill()
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            if recent_ids.is_empty() {
                                ui.column().w_fill().p(24).center().gap(6).children(|ui| {
                                    ui.text("当前数据库中暂无条目").font_medium().muted();
                                    ui.text("使用主程序 clip-relay.exe 捕获或粘贴内容后，此处会自动无感刷新")
                                        .text_sm()
                                        .muted();
                                });
                            } else {
                                for (idx, (id, title, kind, size, updated)) in
                                    recent_ids.iter().enumerate()
                                {
                                    if idx > 0 {
                                        ui.separator();
                                    }
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .px(14)
                                        .py(10)
                                        .gap(10)
                                        .items_center()
                                        .bg(pal.card_bg)
                                        .hover(|s| s.bg(pal.row_hover_bg))
                                        .children_with_response(|ui| {
                                            let (tbg, tfg) = kind_tile_colors(*kind, &pal);
                                            tinted_tile(ui, kind_icon(*kind), tbg, tfg);
                                            ui.column().w_fill().gap(2).children(|ui| {
                                                ui.text(title).font_medium().truncate();
                                                ui.text(format!(
                                                    "{} · {} · {}",
                                                    kind_label(*kind),
                                                    format_bytes(*size),
                                                    format_short_time(*updated)
                                                ))
                                                .text_sm()
                                                .muted();
                                            });
                                            ui.icon(IconName::ChevronRight)
                                                .size(14)
                                                .text_color(t.muted_foreground);
                                        });
                                    if resp.clicked() {
                                        jump_to_item = Some(id.clone());
                                    }
                                }
                            }
                        });
                });
            });
        });

        if open_picker {
            ui.show_file_dialog(
                "open-db",
                FileDialog::open_files().title("选择要只读打开的 ClipRelay 数据库 (.db)"),
            );
        }
        if reset_default {
            self.switch_db_path(default_db_path(), false);
        }
        if do_refresh {
            self.trigger_refresh(false);
        }
        if goto_bridge {
            self.nav = NavSection::Bridge;
        }
        if goto_all {
            self.nav = NavSection::AllItems;
        }
        if let Some(id) = jump_to_item {
            self.nav = NavSection::AllItems;
            self.select_item(id);
        }
    }

    fn render_items_view(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let filtered = self.filtered_items();
        let selected_count = self.checked_ids.len();
        let blocked_checked_ids = self.blocked_checked_plain_text_ids();
        let can_send = !self.target_item_ids().is_empty();
        let send_label = if selected_count > 1 {
            format!("发送 {selected_count} 项到浏览器 AI")
        } else {
            "发送到浏览器 AI 对话".to_string()
        };
        let copy_label = if selected_count > 1 {
            format!("复制 {selected_count} 项送入 AI")
        } else {
            "复制送入 AI".to_string()
        };

        let mut trigger_send = false;
        let mut trigger_copy_ai = false;
        let mut clear_checked = false;
        let mut trigger_batch_redact = false;

        ui.column().fill().bg(pal.canvas_bg).children(|ui| {
            // Top action toolbar
            ui.row()
                .w_fill()
                .px(16)
                .py(10)
                .gap(8)
                .items_center()
                .bg(pal.card_bg)
                .border(1, pal.divider)
                .children(|ui| {
                    let search_resp = ui
                        .text_input(&mut self.search_query)
                        .placeholder("搜索标题、正文或归档内部文件路径… (Ctrl+F)")
                        .icon(IconName::Search)
                        .clearable()
                        .small()
                        .w(290)
                        .response();
                    if search_resp.focused() {
                        *any_input_focused = true;
                        *search_input_focused = true;
                    }
                    if self.focus_search_requested {
                        self.focus_search_requested = false;
                        ui.focus(&search_resp);
                    }
                    self.sync_search_query();

                    if selected_count > 0 {
                        ui.row()
                            .px(8)
                            .py(4)
                            .gap(6)
                            .items_center()
                            .rounded_md()
                            .bg(pal.nav_active_bg)
                            .children(|ui| {
                                ui.text(format!("已勾选 {selected_count} 项"))
                                    .text_sm()
                                    .font_medium()
                                    .text_color(pal.nav_active_fg);
                                if ui.button("清空").ghost().small().clicked() {
                                    clear_checked = true;
                                }
                            });
                    }

                    ui.spacer();

                    let copy_ai_btn = ui
                        .button(copy_label)
                        .icon(IconName::Copy)
                        .outline()
                        .small()
                        .disabled(!can_send)
                        .response();
                    ui.tooltip_with(&copy_ai_btn, "编码为 ClipRelay 归档并复制到系统剪贴板")
                        .align(Align::Center);
                    if copy_ai_btn.clicked() {
                        trigger_copy_ai = true;
                    }

                    let send_ai_btn = ui
                        .button(send_label)
                        .icon(IconName::Upload)
                        .primary()
                        .small()
                        .disabled(!can_send)
                        .response();
                    ui.tooltip_with(&send_ai_btn, "通过本地安全通道直接发送到当前 AI 对话")
                        .align(Align::End);
                    if send_ai_btn.clicked() {
                        trigger_send = true;
                    }
                });

            if selected_count > 0 && !blocked_checked_ids.is_empty() {
                ui.row()
                    .w_fill()
                    .px(16)
                    .py(6)
                    .gap(8)
                    .items_center()
                    .bg(pal.pill_danger_bg)
                    .border(1, pal.pill_danger_border)
                    .children(|ui| {
                        ui.icon(IconName::Shield)
                            .size(14)
                            .text_color(pal.pill_danger_fg);
                        ui.text(format!(
                            "已勾选 {} 项含敏感密钥的纯文本（已默认拦截），合并导出前请先一键批量脱敏；如需原样放行请在单条详情页确认",
                            blocked_checked_ids.len()
                        ))
                        .text_sm()
                        .font_medium()
                        .text_color(pal.pill_danger_fg)
                        .truncate()
                        .w_fill();
                        if ui
                            .button(format!("一键批量脱敏 ({})", blocked_checked_ids.len()))
                            .outline()
                            .small()
                            .clicked()
                        {
                            trigger_batch_redact = true;
                        }
                    });
            }

            // Optional multipart copy helper bar
            self.render_multipart_bar(ui);

            // Split pane: Item list + Inspector card
            ui.row().fill().p(12).gap(12).children(|ui| {
                // Left item list card
                let mut clicked_id: Option<String> = None;
                let mut toggled_check: Option<(String, bool)> = None;

                ui.column()
                    .w(300)
                    .h_fill()
                    .rounded_lg()
                    .bg(pal.card_bg)
                    .border(1, pal.card_border)
                    .children(|ui| {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(8)
                            .items_center()
                            .justify_between()
                            .children(|ui| {
                                ui.text(format!("{} ({})", self.nav.title(), filtered.len()))
                                    .text_sm()
                                    .font_semibold()
                                    .muted();
                                ui.text("可多选组合").text_sm().muted();
                            });
                        ui.separator();

                        if filtered.is_empty() {
                            ui.column().fill().center().p(16).gap(6).children(|ui| {
                                ui.text("没有匹配的记录").font_medium().muted();
                                ui.text("可切换分类、清空搜索词或点击顶部刷新")
                                    .text_sm()
                                    .muted();
                            });
                        } else {
                            let selected_cur = self.selected_id.clone();
                            let list_resp = ui
                                .list(filtered.len())
                                .row_height(64.0)
                                .fill()
                                .show(|ui, row_idx| {
                                    let item = &self.items[filtered[row_idx]];
                                    let is_selected =
                                        selected_cur.as_deref() == Some(item.id.as_str());
                                    let mut is_checked = self.checked_ids.contains(&item.id);
                                    let row_bg = if is_selected {
                                        pal.nav_active_bg
                                    } else {
                                        pal.card_bg
                                    };
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(64)
                                        .px(10)
                                        .gap(8)
                                        .items_center()
                                        .bg(row_bg)
                                        .hover(|s| {
                                            if is_selected {
                                                s.bg(pal.nav_active_bg)
                                            } else {
                                                s.bg(pal.row_hover_bg)
                                            }
                                        })
                                        .children_with_response(|ui| {
                                            if ui.checkbox(&mut is_checked, "").changed() {
                                                toggled_check = Some((item.id.clone(), is_checked));
                                            }
                                            let (tbg, tfg) = kind_tile_colors(item.kind, &pal);
                                            tinted_tile(ui, kind_icon(item.kind), tbg, tfg);
                                            ui.column().w_fill().gap(2).children(|ui| {
                                                let is_blocked = self.is_plain_text_blocked(item);
                                                let is_redacted = item.kind == ItemKind::Text
                                                    && self.redacted_items.contains(&item.id);
                                                let is_overridden = item.kind == ItemKind::Text
                                                    && self
                                                        .plain_text_override_items
                                                        .contains(&item.id);
                                                ui.row().w_fill().gap(4).items_center().children(|ui| {
                                                    if item.pinned {
                                                        ui.icon(IconName::Star)
                                                            .size(12)
                                                            .text_color(pal.pill_warn_fg);
                                                    }
                                                    if is_blocked {
                                                        let (_, b_resp) = ui
                                                            .row()
                                                            .px(4)
                                                            .py(1)
                                                            .gap(2)
                                                            .items_center()
                                                            .rounded_sm()
                                                            .bg(pal.pill_danger_bg)
                                                            .border(1, pal.pill_danger_border)
                                                            .children_with_response(|ui| {
                                                                ui.icon(IconName::Shield)
                                                                    .size(10)
                                                                    .text_color(pal.pill_danger_fg);
                                                                ui.text("已拦截")
                                                                    .text_sm()
                                                                    .font_medium()
                                                                    .text_color(pal.pill_danger_fg);
                                                            });
                                                        ui.tooltip(
                                                            &b_resp,
                                                            "检测到敏感密钥并已默认拦截，可一键脱敏或误报放行",
                                                        );
                                                    } else if is_redacted {
                                                        ui.row()
                                                            .px(4)
                                                            .py(1)
                                                            .gap(2)
                                                            .items_center()
                                                            .rounded_sm()
                                                            .bg(pal.pill_ok_bg)
                                                            .border(1, pal.pill_ok_border)
                                                            .children(|ui| {
                                                                ui.icon(IconName::ShieldCheck)
                                                                    .size(10)
                                                                    .text_color(pal.pill_ok_fg);
                                                                ui.text("已脱敏")
                                                                    .text_sm()
                                                                    .font_medium()
                                                                    .text_color(pal.pill_ok_fg);
                                                            });
                                                    } else if is_overridden {
                                                        ui.row()
                                                            .px(4)
                                                            .py(1)
                                                            .gap(2)
                                                            .items_center()
                                                            .rounded_sm()
                                                            .bg(pal.pill_warn_bg)
                                                            .border(1, pal.pill_warn_border)
                                                            .children(|ui| {
                                                                ui.icon(IconName::Unlock)
                                                                    .size(10)
                                                                    .text_color(pal.pill_warn_fg);
                                                                ui.text("已放行")
                                                                    .text_sm()
                                                                    .font_medium()
                                                                    .text_color(pal.pill_warn_fg);
                                                            });
                                                    }
                                                    ui.text(&item.title)
                                                        .font_medium()
                                                        .truncate()
                                                        .w_fill()
                                                        .text_color(if is_selected {
                                                            pal.nav_active_fg
                                                        } else {
                                                            t.foreground
                                                        });
                                                });
                                                ui.text(format!(
                                                    "{} · {} · {}",
                                                    kind_label(item.kind),
                                                    format_bytes(item.raw_size),
                                                    format_short_time(item.updated_at)
                                                ))
                                                .text_sm()
                                                .muted()
                                                .truncate();
                                            });
                                        });
                                    if resp.clicked() {
                                        clicked_id = Some(item.id.clone());
                                    }
                                });

                            if self.scroll_to_selected {
                                self.scroll_to_selected = false;
                                if let Some(sel) = self.selected_id.as_deref() {
                                    if let Some(row_idx) = filtered
                                        .iter()
                                        .position(|&item_idx| self.items[item_idx].id == sel)
                                    {
                                        ui.scroll_to_row(&list_resp, row_idx);
                                    }
                                }
                            }
                        }
                    });

                if let Some((id, chk)) = toggled_check {
                    if chk {
                        self.checked_ids.insert(id);
                    } else {
                        self.checked_ids.remove(&id);
                    }
                } else if let Some(id) = clicked_id {
                    self.select_item(id);
                }

                // Right inspector card
                self.render_inspector_card(ui, any_input_focused);
            });
        });

        if clear_checked {
            self.checked_ids.clear();
        }
        if trigger_batch_redact && !blocked_checked_ids.is_empty() {
            let count = self.batch_redact_plain_text_items(&blocked_checked_ids);
            if count > 0 {
                self.push_toast(
                    format!("已批量为 {count} 条含密钥纯文本开启出站脱敏（仅作用于预览与导出，不修改本地数据库）"),
                    false,
                );
            }
        }
        if trigger_copy_ai {
            self.trigger_copy_for_ai();
        }
        if trigger_send {
            self.trigger_send_to_browser();
        }
    }

    fn next_multipart_index(mp: &MultipartState) -> usize {
        let total = mp.parts.len();
        if total == 0 {
            return 0;
        }
        for offset in 1..=total {
            let idx = (mp.last_copied_idx + offset) % total;
            if !mp.copied_parts.contains(&idx) {
                return idx;
            }
        }
        (mp.last_copied_idx + 1) % total
    }

    fn copy_multipart_index(&mut self, idx: usize) {
        if let Some(mp) = &mut self.multipart {
            if let Some(part) = mp.parts.get(idx) {
                match write_clipboard_text(part) {
                    Ok(_) => {
                        mp.last_copied_idx = idx;
                        mp.copied_parts.insert(idx);
                        let total = mp.parts.len();
                        self.push_toast(
                            format!("已复制第 {}/{total} 片到剪贴板", idx + 1),
                            false,
                        );
                    }
                    Err(err) => self.push_toast(format!("复制分片失败: {err}"), true),
                }
            }
        }
    }

    fn mini_multipart_window(
        total: usize,
        focus_idx: usize,
        max_visible: usize,
    ) -> std::ops::Range<usize> {
        if total <= max_visible || max_visible == 0 {
            return 0..total;
        }
        let half = max_visible / 2;
        let start = focus_idx.saturating_sub(half).min(total - max_visible);
        start..(start + max_visible)
    }

    fn render_mini_multipart_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut copy_idx: Option<usize> = None;
        let mut close_bar = false;
        let mut expand_full = false;

        if let Some(mp) = &self.multipart {
            let total = mp.parts.len();
            let last = mp.last_copied_idx;
            let name = mp.archive_name.clone();
            let copied_cnt = mp.copied_parts.len();
            let next_idx = Self::next_multipart_index(mp);

            const PARTS_PER_ROW: usize = 5;
            const MAX_VISIBLE_PARTS: usize = 10;
            const PART_BTN_W: f32 = 56.0;
            const PART_BTN_H: f32 = 24.0;
            let win = Self::mini_multipart_window(total, next_idx, MAX_VISIBLE_PARTS);

            ui.column()
                .w_fill()
                .px(10)
                .py(6)
                .gap(5)
                .bg(pal.nav_active_bg)
                .children(|ui| {
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.text(format!("分片 {copied_cnt}/{total} · {name}"))
                            .text_sm()
                            .font_semibold()
                            .text_color(pal.nav_active_fg)
                            .truncate()
                            .w_fill();
                        let (_, next_btn) = ui
                            .row()
                            .h(24)
                            .px(8)
                            .center()
                            .rounded_sm()
                            .bg(t.accent)
                            .border(1, t.accent)
                            .hover(|s| s.bg(t.accent_hover).border(1, t.accent_hover))
                            .children_with_response(|ui| {
                                ui.text(format!("复制第 {} 片", next_idx + 1))
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.accent_foreground);
                            });
                        ui.tooltip_with(
                            &next_btn,
                            format!("复制第 {}/{total} 片到剪贴板", next_idx + 1),
                        )
                        .align(Align::End);
                        if next_btn.clicked() {
                            copy_idx = Some(next_idx);
                        }
                        let (_, close_btn) = ui
                            .row()
                            .size(24, 24)
                            .center()
                            .rounded_sm()
                            .bg(pal.card_bg)
                            .border(1, pal.btn_border)
                            .hover(|s| {
                                s.bg(pal.btn_hover_bg)
                                    .border(1, pal.btn_hover_border)
                            })
                            .children_with_response(|ui| {
                                ui.icon(IconName::Close)
                                    .size(12)
                                    .text_color(t.foreground);
                            });
                        ui.tooltip_with(&close_btn, "收起分片条").align(Align::End);
                        if close_btn.clicked() {
                            close_bar = true;
                        }
                    });

                    for row_start in (win.start..win.end).step_by(PARTS_PER_ROW) {
                        let row_end = (row_start + PARTS_PER_ROW).min(win.end);
                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                            for idx in row_start..row_end {
                                let is_cur = idx == last;
                                let is_copied = mp.copied_parts.contains(&idx);
                                let label = if is_copied && !is_cur {
                                    format!("✓{}", idx + 1)
                                } else {
                                    format!("{}", idx + 1)
                                };
                                let (bg, border, hover_bg, hover_border, fg) = if is_cur {
                                    (
                                        t.accent,
                                        t.accent,
                                        t.accent_hover,
                                        t.accent_hover,
                                        t.accent_foreground,
                                    )
                                } else if is_copied {
                                    (
                                        pal.pill_ok_bg,
                                        pal.pill_ok_border,
                                        pal.pill_ok_border,
                                        pal.pill_ok_fg,
                                        pal.pill_ok_fg,
                                    )
                                } else {
                                    (
                                        pal.card_bg,
                                        pal.btn_border,
                                        pal.btn_hover_bg,
                                        pal.btn_hover_border,
                                        t.foreground,
                                    )
                                };
                                let (_, btn) = ui
                                    .row()
                                    .size(PART_BTN_W, PART_BTN_H)
                                    .center()
                                    .rounded_sm()
                                    .bg(bg)
                                    .border(1, border)
                                    .hover(|s| s.bg(hover_bg).border(1, hover_border))
                                    .children_with_response(|ui| {
                                        ui.text(label)
                                            .text_sm()
                                            .font_medium()
                                            .tabular_nums(true)
                                            .text_color(fg);
                                    });
                                ui.tooltip(
                                    &btn,
                                    if is_cur {
                                        format!("当前已复制第 {}/{total} 片（点击重新复制）", idx + 1)
                                    } else if is_copied {
                                        format!("已复制第 {}/{total} 片（点击重新复制）", idx + 1)
                                    } else {
                                        format!("复制第 {}/{total} 片", idx + 1)
                                    },
                                );
                                if btn.clicked() {
                                    copy_idx = Some(idx);
                                }
                            }
                        });
                    }

                    if total > MAX_VISIBLE_PARTS {
                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                            ui.text(format!(
                                "显示第 {}–{} 片（共 {total} 片）",
                                win.start + 1,
                                win.end
                            ))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w_fill();
                            let (_, expand_btn) = ui
                                .row()
                                .h(22)
                                .px(7)
                                .center()
                                .rounded_sm()
                                .bg(pal.card_bg)
                                .border(1, pal.btn_border)
                                .hover(|s| {
                                    s.bg(pal.btn_hover_bg)
                                        .border(1, pal.btn_hover_border)
                                })
                                .children_with_response(|ui| {
                                    ui.text("展开大窗")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(pal.nav_active_fg);
                                });
                            ui.tooltip_with(&expand_btn, "切换为完整窗口查看全部分片进度")
                                .align(Align::End);
                            if expand_btn.clicked() {
                                expand_full = true;
                            }
                        });
                    }
                });
            ui.separator();
        }

        if let Some(idx) = copy_idx {
            self.copy_multipart_index(idx);
        }
        if close_bar {
            self.multipart = None;
        }
        if expand_full {
            self.set_mini_mode(false);
        }
    }

    fn render_multipart_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut copy_idx: Option<usize> = None;
        let mut close_bar = false;

        if let Some(mp) = &self.multipart {
            let total = mp.parts.len();
            let last = mp.last_copied_idx;
            let name = mp.archive_name.clone();
            let copied_cnt = mp.copied_parts.len();
            ui.row()
                .w_fill()
                .px(16)
                .py(8)
                .gap(8)
                .items_center()
                .bg(pal.nav_active_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.text(format!(
                        "多分片导出「{name}」：已复制 {copied_cnt}/{total} 片（当前第 {} 片）",
                        last + 1
                    ))
                    .text_sm()
                    .font_medium()
                    .text_color(pal.nav_active_fg);
                    ui.spacer();
                    for idx in 0..total.min(8) {
                        let is_cur = idx == last;
                        let btn = if is_cur {
                            ui.button(format!("片 {}", idx + 1)).primary().small()
                        } else {
                            ui.button(format!("片 {}", idx + 1)).outline().small()
                        };
                        if btn.clicked() {
                            copy_idx = Some(idx);
                        }
                    }
                    if ui.button("收起").ghost().small().clicked() {
                        close_bar = true;
                    }
                });
        }

        if let Some(idx) = copy_idx {
            self.copy_multipart_index(idx);
        }
        if close_bar {
            self.multipart = None;
        }
    }

    fn render_inspector_card(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);

        let selected_item = self
            .selected_id
            .as_deref()
            .and_then(|id| self.items.iter().find(|it| it.id == id))
            .cloned();

        let Some(item) = selected_item else {
            ui.column()
                .fill()
                .center()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .gap(6)
                .children(|ui| {
                    ui.text("选择左侧条目以只读预览详情").font_medium().muted();
                    ui.text("可查看目录树、预览代码与图片、临时勾滤后直发浏览器 AI 或复制")
                        .text_sm()
                        .muted();
                });
            return;
        };

        if !self.detail_cache.contains_key(&item.id)
            && self.detail_loading_id.as_deref() != Some(item.id.as_str())
        {
            self.load_item_detail_async(item.id.clone());
        }

        let mut do_copy_native = false;
        let mut do_save_dialog = false;
        let mut preview_entry_req: Option<String> = None;
        let mut next_unchecked: Option<Vec<String>> = None;
        let mut toggle_redact_to: Option<bool> = None;
        let mut toggle_override_to: Option<bool> = None;
        let mut toggle_collapse_dir: Option<String> = None;
        let mut toggle_wrap = false;
        let mut toggle_tag_filter: Option<String> = None;

        ui.column()
            .fill()
            .rounded_lg()
            .bg(pal.card_bg)
            .border(1, pal.card_border)
            .children(|ui| {
                // Header
                ui.column().w_fill().px(16).py(12).gap(8).children(|ui| {
                    ui.row()
                        .w_fill()
                        .gap(10)
                        .items_center()
                        .children(|ui| {
                            let (tbg, tfg) = kind_tile_colors(item.kind, &pal);
                            tinted_tile(ui, kind_icon(item.kind), tbg, tfg);
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text(&item.title)
                                    .text_size(t.font_size_heading)
                                    .font_semibold()
                                    .truncate();
                                ui.text(format!(
                                    "{} · {} · {} 文件 / {} 媒体 · 更新于 {}",
                                    kind_label(item.kind),
                                    format_bytes(item.raw_size),
                                    item.file_count,
                                    item.media_count,
                                    format_short_time(item.updated_at)
                                ))
                                .text_sm()
                                .muted();
                            });
                            if matches!(item.kind, ItemKind::Text | ItemKind::Image)
                                && ui.button("原生复制").icon(IconName::Copy).outline().small().clicked()
                            {
                                do_copy_native = true;
                            }
                            if ui.button("另存为").icon(IconName::Save).outline().small().clicked() {
                                do_save_dialog = true;
                            }
                        });

                    if !item.tags.is_empty() {
                        ui.row()
                            .flex_wrap()
                            .w_fill()
                            .gap(6)
                            .items_center()
                            .children(|ui| {
                                ui.icon(IconName::Tag)
                                    .size(12)
                                    .text_color(t.muted_foreground);
                                for tag in &item.tags {
                                    let is_active =
                                        self.selected_tag.as_deref() == Some(tag.as_str());
                                    let (_, badge_resp) = ui
                                        .row()
                                        .px(7)
                                        .py(2)
                                        .rounded_sm()
                                        .bg(if is_active { t.accent } else { pal.tile_gray_bg })
                                        .border(1, if is_active { t.accent } else { pal.card_border })
                                        .hover(|s| {
                                            if is_active {
                                                s.bg(t.accent_hover).border(1, t.accent_hover)
                                            } else {
                                                s.bg(pal.btn_hover_bg)
                                                    .border(1, pal.btn_hover_border)
                                            }
                                        })
                                        .children_with_response(|ui| {
                                            ui.text(format!("#{tag}"))
                                                .text_sm()
                                                .font_medium()
                                                .text_color(if is_active {
                                                    t.accent_foreground
                                                } else {
                                                    pal.tile_gray_fg
                                                });
                                        });
                                    ui.tooltip_with(&badge_resp, format!("点击按标签 #{tag} 筛选"))
                                        .align(Align::Start);
                                    if badge_resp.clicked() {
                                        toggle_tag_filter = Some(tag.clone());
                                    }
                                }
                            });
                    }
                });
                ui.separator();

                // Plain-text secret warning, one-click export-time redaction & session-only allow-original toggle
                if item.kind == ItemKind::Text {
                    let is_redacted = self.redacted_items.contains(&item.id);
                    let is_overridden = self.plain_text_override_items.contains(&item.id);
                    let text_secret_info = self.detail_cache.get(&item.id).and_then(|d| {
                        let count: usize = d.manifest.iter().map(|m| m.secret_match_count).sum();
                        if count > 0 {
                            let mut rules: Vec<String> = Vec::new();
                            for m in &d.manifest {
                                for r in &m.secret_rules {
                                    if !rules.contains(r) {
                                        rules.push(r.clone());
                                    }
                                }
                            }
                            Some((count, rules))
                        } else {
                            None
                        }
                    });
                    if is_redacted {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(7)
                            .gap(8)
                            .items_center()
                            .bg(pal.pill_ok_bg)
                            .children(|ui| {
                                ui.icon(IconName::ShieldCheck)
                                    .size(14)
                                    .text_color(pal.pill_ok_fg);
                                ui.text("已开启出站脱敏：预览、发送至浏览器、复制与另存为均自动替换为 [REDACTED:RULE]")
                                    .text_sm()
                                    .font_medium()
                                    .text_color(pal.pill_ok_fg)
                                    .truncate()
                                    .w_fill();
                                if ui.button("撤销脱敏").outline().small().clicked() {
                                    toggle_redact_to = Some(false);
                                }
                            });
                        ui.separator();
                    } else if is_overridden {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(7)
                            .gap(8)
                            .items_center()
                            .bg(pal.pill_warn_bg)
                            .children(|ui| {
                                ui.icon(IconName::Unlock)
                                    .size(14)
                                    .text_color(pal.pill_warn_fg);
                                ui.text("已临时放行原样导出（仅本次会话生效，重启后自动恢复默认拦截）")
                                    .text_sm()
                                    .font_medium()
                                    .text_color(pal.pill_warn_fg)
                                    .truncate()
                                    .w_fill();
                                if ui.button("一键脱敏").outline().small().clicked() {
                                    toggle_redact_to = Some(true);
                                }
                                if ui.button("恢复拦截").outline().small().clicked() {
                                    toggle_override_to = Some(false);
                                }
                            });
                        ui.separator();
                    } else if text_secret_info.is_some() || item.plain_text_secret_excluded {
                        let banner_text = if let Some((secret_count, rules)) = text_secret_info {
                            let rules_label =
                                rules.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                            format!(
                                "检测到 {secret_count} 处敏感密钥（{rules_label}），发送前建议一键脱敏；如为误报可临时放行"
                            )
                        } else {
                            "检测到敏感密钥并已默认拦截，发送前建议一键脱敏；如为误报可临时放行"
                                .to_string()
                        };
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(7)
                            .gap(8)
                            .items_center()
                            .bg(pal.pill_danger_bg)
                            .children(|ui| {
                                ui.icon(IconName::Shield)
                                    .size(14)
                                    .text_color(pal.pill_danger_fg);
                                ui.text(banner_text)
                                    .text_sm()
                                    .font_medium()
                                    .text_color(pal.pill_danger_fg)
                                    .truncate()
                                    .w_fill();
                                if ui.button("一键脱敏").outline().small().clicked() {
                                    toggle_redact_to = Some(true);
                                }
                                if item.plain_text_secret_excluded {
                                    let allow_btn = ui
                                        .button("允许原样导出")
                                        .ghost()
                                        .small()
                                        .response();
                                    ui.tooltip_with(
                                        &allow_btn,
                                        "误报放行：仅本次会话允许原样发送/复制/另存为，不修改本地数据库",
                                    )
                                    .align(Align::End);
                                    if allow_btn.clicked() {
                                        toggle_override_to = Some(true);
                                    }
                                }
                            });
                        ui.separator();
                    }
                }

                // Archive/Code temporary read-only tree filter
                if matches!(item.kind, ItemKind::Archive | ItemKind::Code) {
                    if let Some(detail) = self.detail_cache.get(&item.id).map(Arc::clone) {
                        let is_redacted = self.redacted_items.contains(&item.id);
                        self.ensure_tree_cache_for(&item.id, &detail);
                        let ArchiveTreeStats {
                            total_files,
                            checked_total,
                            secret_match_total,
                        } = self.cached_tree_stats;
                        ui.column().w_fill().h(200).children(|ui| {
                            ui.row()
                                .w_fill()
                                .px(12)
                                .py(6)
                                .gap(8)
                                .items_center()
                                .bg(pal.canvas_bg)
                                .children(|ui| {
                                    let tf_resp = ui
                                        .text_input(&mut self.tree_filter)
                                        .placeholder("筛选归档内路径…（仅临时过滤导出，不修改数据库）")
                                        .icon(IconName::Filter)
                                        .clearable()
                                        .small()
                                        .w_fill()
                                        .response();
                                    if tf_resp.focused() {
                                        *any_input_focused = true;
                                    }
                                    ui.text(format!("{checked_total}/{total_files}"))
                                        .text_sm()
                                        .muted()
                                        .tabular_nums(true);
                                    if ui.button("全选").ghost().small().clicked() {
                                        next_unchecked = Some(Vec::new());
                                    }
                                    if is_redacted {
                                        if ui.button("已脱敏 · 撤销").outline().small().clicked() {
                                            toggle_redact_to = Some(false);
                                        }
                                    } else if secret_match_total > 0
                                        && ui
                                            .button(format!("一键脱敏 ({secret_match_total})"))
                                            .outline()
                                            .small()
                                            .clicked()
                                    {
                                        toggle_redact_to = Some(true);
                                    }
                                    if ui.button("排除敏感").ghost().small().clicked() {
                                        let mut set: HashSet<String> = self
                                            .effective_unchecked_for(&item.id)
                                            .into_iter()
                                            .collect();
                                        for m in &detail.manifest {
                                            if m.is_sensitive {
                                                set.insert(m.path.clone());
                                            }
                                        }
                                        let mut v: Vec<String> = set.into_iter().collect();
                                        v.sort();
                                        next_unchecked = Some(v);
                                    }
                                });
                            ui.separator();

                            let rows = &self.cached_tree_rows;
                            if rows.is_empty() {
                                ui.column().fill().center().children(|ui| {
                                    ui.text("无匹配文件").text_sm().muted();
                                });
                            } else {
                                ui.list(rows.len())
                                    .row_height(26.0)
                                    .fill()
                                    .show(|ui, idx| {
                                        let row = &rows[idx];
                                        let indent = 10.0 + (row.depth as f32) * 14.0;
                                        match &row.kind {
                                            FlatTreeRowKind::Dir {
                                                full_path,
                                                collapsed,
                                                checked_count,
                                                total_count,
                                                check_state,
                                                ..
                                            } => {
                                                let mut chk = *check_state == CheckState::All;
                                                let (_, resp) = ui
                                                    .row()
                                                    .w_fill()
                                                    .h(26)
                                                    .pl(indent)
                                                    .pr(10)
                                                    .gap(6)
                                                    .items_center()
                                                    .bg(pal.card_bg)
                                                    .hover(|s| s.bg(pal.row_hover_bg))
                                                    .children_with_response(|ui| {
                                                        ui.icon(if *collapsed {
                                                            IconName::ChevronRight
                                                        } else {
                                                            IconName::ChevronDown
                                                        })
                                                        .size(12)
                                                        .text_color(t.muted_foreground);
                                                        if ui.checkbox(&mut chk, "").changed() {
                                                            let cur_unchecked = self
                                                                .effective_unchecked_for(&item.id);
                                                            next_unchecked =
                                                                Some(toggle_dir_unchecked(
                                                                    &detail.manifest,
                                                                    &cur_unchecked,
                                                                    full_path,
                                                                    chk,
                                                                    &self.tree_filter,
                                                                ));
                                                        }
                                                        ui.icon(if *collapsed {
                                                            IconName::Folder
                                                        } else {
                                                            IconName::FolderOpen
                                                        })
                                                        .size(13)
                                                        .text_color(pal.tile_blue_fg);
                                                        ui.text(&row.name).text_sm().font_medium();
                                                        ui.spacer();
                                                        ui.text(format!(
                                                            "{checked_count}/{total_count}"
                                                        ))
                                                        .text_sm()
                                                        .muted();
                                                    });
                                                if resp.clicked() {
                                                    toggle_collapse_dir = Some(full_path.clone());
                                                }
                                            }
                                            FlatTreeRowKind::File {
                                                full_path,
                                                size,
                                                checked,
                                                is_binary,
                                                is_media,
                                                is_sensitive,
                                                secret_match_count,
                                                secret_rules,
                                                ..
                                            } => {
                                                let mut chk = *checked;
                                                let active_file = self
                                                    .active_preview
                                                    .as_ref()
                                                    .map(|p| {
                                                        p.item_id == item.id
                                                            && p.entry_path == *full_path
                                                    })
                                                    .unwrap_or(false);
                                                let (_, resp) = ui
                                                    .row()
                                                    .w_fill()
                                                    .h(26)
                                                    .pl(indent + 16.0)
                                                    .pr(10)
                                                    .gap(6)
                                                    .items_center()
                                                    .bg(if active_file {
                                                        pal.nav_active_bg
                                                    } else {
                                                        pal.card_bg
                                                    })
                                                    .hover(|s| {
                                                        if active_file {
                                                            s.bg(pal.nav_active_bg)
                                                        } else {
                                                            s.bg(pal.row_hover_bg)
                                                        }
                                                    })
                                                    .children_with_response(|ui| {
                                                        if ui.checkbox(&mut chk, "").changed() {
                                                            let mut set: HashSet<String> = self
                                                                .effective_unchecked_for(&item.id)
                                                                .into_iter()
                                                                .collect();
                                                            if chk {
                                                                set.remove(full_path);
                                                            } else {
                                                                set.insert(full_path.clone());
                                                            }
                                                            let mut v: Vec<String> =
                                                                set.into_iter().collect();
                                                            v.sort();
                                                            next_unchecked = Some(v);
                                                        }
                                                        let fic = if *is_media
                                                            || is_image_path(full_path)
                                                        {
                                                            IconName::FileImage
                                                        } else if *is_binary {
                                                            IconName::FileBinary
                                                        } else {
                                                            IconName::FileCode
                                                        };
                                                        ui.icon(fic)
                                                            .size(13)
                                                            .text_color(t.muted_foreground);
                                                        ui.text(&row.name)
                                                            .text_sm()
                                                            .truncate()
                                                            .text_color(if *is_sensitive {
                                                                pal.pill_warn_fg
                                                            } else if active_file {
                                                                pal.nav_active_fg
                                                            } else {
                                                                t.foreground
                                                            });
                                                        ui.spacer();
                                                        if *is_sensitive {
                                                            let badge_label = if *secret_match_count > 0 {
                                                                let rule = secret_rules
                                                                    .first()
                                                                    .map(String::as_str)
                                                                    .unwrap_or("SECRET");
                                                                format!("密钥 {secret_match_count} · {rule}")
                                                            } else {
                                                                "敏感".to_string()
                                                            };
                                                            ui.row()
                                                                .px(5)
                                                                .py(1)
                                                                .bg(pal.pill_danger_bg)
                                                                .border(1, pal.pill_danger_border)
                                                                .rounded_sm()
                                                                .children(|ui| {
                                                                    ui.text(&badge_label)
                                                                        .text_sm()
                                                                        .text_color(pal.pill_danger_fg);
                                                                });
                                                        }
                                                        ui.text(format_bytes(*size))
                                                            .text_sm()
                                                            .muted();
                                                    });
                                                if resp.clicked() {
                                                    preview_entry_req = Some(full_path.clone());
                                                }
                                            }
                                        }
                                    });
                            }
                        });
                        ui.separator();
                    }
                }

                // Preview area
                if let Some(prev) = &self.active_preview {
                    if prev.item_id == item.id {
                        let is_img = prev.is_image;
                        let is_bin = prev.is_binary;
                        let truncated = prev.truncated;
                        let entry_path = prev.entry_path.clone();
                        let lang = prev.lang.clone();
                        let mime = prev.mime.clone();
                        let byte_len = prev.byte_len;
                        let text_owned = prev.text.clone();
                        let line_count = if text_owned.is_empty() {
                            0
                        } else {
                            text_owned.lines().count()
                        };

                        ui.row()
                            .w_fill()
                            .px(14)
                            .py(6)
                            .gap(8)
                            .items_center()
                            .bg(pal.canvas_bg)
                            .children(|ui| {
                                ui.text(&entry_path).text_sm().font_medium().truncate();
                                ui.spacer();
                                if is_img {
                                    if ui
                                        .button(if self.image_actual_size {
                                            "适应窗口"
                                        } else {
                                            "1:1 原尺寸"
                                        })
                                        .icon(if self.image_actual_size {
                                            IconName::ZoomOut
                                        } else {
                                            IconName::ZoomIn
                                        })
                                        .outline()
                                        .small()
                                        .clicked()
                                    {
                                        self.image_actual_size = !self.image_actual_size;
                                    }
                                } else if !is_bin {
                                    if !lang.is_empty() {
                                        ui.badge(&lang);
                                    }
                                    ui.text(format!("{line_count} 行")).text_sm().muted();
                                    let wb = if self.preview_word_wrap {
                                        ui.button("自动换行").primary().small()
                                    } else {
                                        ui.button("自动换行").outline().small()
                                    };
                                    if wb.clicked() {
                                        toggle_wrap = true;
                                    }
                                }
                            });
                        ui.separator();

                        if is_img {
                            if let Some(bmp) = &prev.bitmap {
                                let (bw, bh) = bmp.size();
                                let actual = self.image_actual_size;
                                ui.scroll().both_axes().fill().p(14).children(|ui| {
                                    if actual {
                                        ui.image(bmp).size(bw as f32, bh as f32);
                                    } else {
                                        let max_w =
                                            (ui.available_width() - 28.0).clamp(160.0, 860.0);
                                        let scale = (max_w / (bw.max(1) as f32)).min(1.0);
                                        ui.image(bmp)
                                            .size((bw as f32) * scale, (bh as f32) * scale);
                                    }
                                });
                            } else {
                                ui.column().fill().center().p(16).children(|ui| {
                                    ui.text("图片解码失败，原始字节仍完整保留").text_sm().muted();
                                });
                            }
                        } else if is_bin {
                            ui.column().fill().center().p(20).gap(6).children(|ui| {
                                ui.text("二进制文件（无损保留）").font_medium();
                                ui.text(format!("{mime} · {}", format_bytes(byte_len)))
                                    .text_sm()
                                    .muted();
                            });
                        } else {
                            if truncated {
                                ui.row()
                                    .w_fill()
                                    .px(14)
                                    .py(4)
                                    .bg(pal.pill_warn_bg)
                                    .border(1, pal.pill_warn_border)
                                    .children(|ui| {
                                        ui.text("预览已截断前 80 KB；发送或复制时始终导出完整无损内容")
                                            .text_sm()
                                            .text_color(pal.pill_warn_fg);
                                    });
                            }
                            if self.preview_word_wrap {
                                ui.scroll().fill().p(14).children(|ui| {
                                    ui.text(&text_owned)
                                        .mono()
                                        .text_sm()
                                        .selectable()
                                        .w_fill();
                                });
                            } else {
                                ui.scroll().both_axes().fill().p(14).children(|ui| {
                                    ui.text(&text_owned).mono().text_sm().selectable();
                                });
                            }
                        }
                    }
                } else {
                    ui.column().fill().center().p(20).children(|ui| {
                        ui.text("正在只读加载预览…").text_sm().muted();
                    });
                }
            });

        if toggle_wrap {
            self.preview_word_wrap = !self.preview_word_wrap;
            self.save_config();
        }
        if let Some(tag) = toggle_tag_filter {
            if self.selected_tag.as_deref() == Some(tag.as_str()) {
                self.selected_tag = None;
            } else {
                self.selected_tag = Some(tag);
            }
            if self.nav.is_item_view() {
                let filtered = self.filtered_items();
                if let Some(&first_idx) = filtered.first() {
                    let id = self.items[first_idx].id.clone();
                    if self.selected_id.as_deref() != Some(id.as_str()) {
                        self.select_item(id);
                    }
                }
            }
        }
        if let Some(dir) = toggle_collapse_dir {
            if !self.collapsed_dirs.remove(&dir) {
                self.collapsed_dirs.insert(dir);
            }
            self.tree_version = self.tree_version.wrapping_add(1);
        }
        if let Some(nu) = next_unchecked {
            self.apply_temp_unchecked_override(&item.id, nu);
        }
        if let Some(enable_redact) = toggle_redact_to {
            self.apply_redaction_toggle(&item.id, item.kind, enable_redact);
            if enable_redact {
                self.push_toast(
                    "已开启出站脱敏（仅作用于预览与导出，不修改本地数据库）",
                    false,
                );
            } else {
                self.push_toast("已撤销脱敏，恢复原始内容", false);
            }
            self.load_item_detail_async(item.id.clone());
        }
        if let Some(allow_original) = toggle_override_to {
            self.apply_plain_text_override_toggle(&item.id, allow_original);
            if allow_original {
                self.push_toast(
                    "已临时放行原样导出（仅本次会话生效，重启后恢复默认拦截，不修改数据库）",
                    false,
                );
            } else {
                self.push_toast("已恢复敏感密钥默认拦截", false);
            }
            self.load_item_detail_async(item.id.clone());
        }
        if let Some(ep) = preview_entry_req {
            self.load_preview_async(item.id.clone(), ep);
        }
        if do_copy_native {
            self.trigger_copy_native(item.id.clone());
        }
        if do_save_dialog {
            let suggested = sanitize_suggested_filename(&item.title, item.kind == ItemKind::Text);
            self.pending_save_item_id = Some(item.id.clone());
            ui.show_file_dialog(
                "save-item",
                FileDialog::save_file()
                    .title("另存为本地文件")
                    .file_name(&suggested),
            );
        }
    }

    fn apply_temp_unchecked_override(&mut self, item_id: &str, next_unchecked: Vec<String>) {
        // Do NOT prune `redaction_auto_rechecked` here: it tracks the original DB-protected
        // content-secret paths for this item so unchecking and then re-checking a secret file
        // while redaction is active still restores its exclusion when redaction is undone.
        self.temp_unchecked_overrides
            .insert(item_id.to_string(), next_unchecked);
        self.tree_version = self.tree_version.wrapping_add(1);
    }

    fn is_plain_text_blocked(&self, item: &RelayItemSummary) -> bool {
        item.kind == ItemKind::Text
            && item.plain_text_secret_excluded
            && !self.redacted_items.contains(&item.id)
            && !self.plain_text_override_items.contains(&item.id)
    }

    fn blocked_checked_plain_text_ids(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|it| self.checked_ids.contains(&it.id) && self.is_plain_text_blocked(it))
            .map(|it| it.id.clone())
            .collect()
    }

    fn apply_plain_text_override_toggle(&mut self, item_id: &str, allow_original: bool) {
        let is_text = self
            .items
            .iter()
            .any(|it| it.id == item_id && it.kind == ItemKind::Text);
        if !is_text {
            return;
        }
        if allow_original {
            self.redacted_items.remove(item_id);
            self.redaction_auto_rechecked.remove(item_id);
            self.plain_text_override_items.insert(item_id.to_string());
            self.temp_unchecked_overrides
                .insert(item_id.to_string(), Vec::new());
        } else {
            self.plain_text_override_items.remove(item_id);
            if !self.redacted_items.contains(item_id) {
                self.temp_unchecked_overrides.remove(item_id);
            }
        }
        self.tree_version = self.tree_version.wrapping_add(1);
    }

    fn batch_redact_plain_text_items(&mut self, ids: &[String]) -> usize {
        let mut count = 0usize;
        for id in ids {
            let is_text = self
                .items
                .iter()
                .any(|it| it.id == *id && it.kind == ItemKind::Text);
            if !is_text || self.redacted_items.contains(id) {
                continue;
            }
            self.apply_redaction_toggle(id, ItemKind::Text, true);
            self.detail_cache.remove(id);
            if self.selected_id.as_deref() == Some(id.as_str()) {
                self.active_preview = None;
                self.load_item_detail_async(id.clone());
            }
            count += 1;
        }
        count
    }

    fn apply_redaction_toggle(&mut self, item_id: &str, item_kind: ItemKind, enable_redact: bool) {
        let mut current_unchecked = self.effective_unchecked_for(item_id);
        if enable_redact {
            self.plain_text_override_items.remove(item_id);
            if let Some(detail) = self.detail_cache.get(item_id) {
                let to_recheck = collect_redaction_auto_recheck_paths(
                    item_kind,
                    &detail.manifest,
                    &current_unchecked,
                );
                if !to_recheck.is_empty() {
                    let recheck_set: HashSet<&str> =
                        to_recheck.iter().map(String::as_str).collect();
                    current_unchecked.retain(|p| !recheck_set.contains(p.as_str()));
                    self.temp_unchecked_overrides
                        .insert(item_id.to_string(), current_unchecked);
                    self.redaction_auto_rechecked
                        .insert(item_id.to_string(), to_recheck);
                } else if item_kind == ItemKind::Text {
                    self.temp_unchecked_overrides
                        .insert(item_id.to_string(), Vec::new());
                }
            } else if item_kind == ItemKind::Text {
                self.temp_unchecked_overrides
                    .insert(item_id.to_string(), Vec::new());
            }
            self.redacted_items.insert(item_id.to_string());
        } else {
            self.redacted_items.remove(item_id);
            if let Some(prev_protected) = self.redaction_auto_rechecked.remove(item_id) {
                if !prev_protected.is_empty() {
                    let mut existing: HashSet<String> = current_unchecked.iter().cloned().collect();
                    for p in prev_protected {
                        if existing.insert(p.clone()) {
                            current_unchecked.push(p);
                        }
                    }
                    self.temp_unchecked_overrides
                        .insert(item_id.to_string(), current_unchecked);
                } else if item_kind == ItemKind::Text {
                    self.temp_unchecked_overrides.remove(item_id);
                }
            } else if item_kind == ItemKind::Text {
                self.temp_unchecked_overrides.remove(item_id);
            }
        }
        self.tree_version = self.tree_version.wrapping_add(1);
    }

    fn render_bridge_view(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut do_register = false;
        let mut do_unregister = false;
        let mut do_recheck = false;
        let current_exe_display = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(22).gap(18).children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text("浏览器连接")
                        .text_size(t.font_size_title)
                        .font_semibold();
                    ui.text("无需开放网络端口，安全连接本地资料库与浏览器扩展")
                        .text_sm()
                        .muted();
                });

                // Status card
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "连接状态");
                    ui.column()
                        .w_fill()
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            status_kv_row(
                                ui,
                                "实时通道",
                                "用于从桌面直接发送到当前 AI 对话",
                                if self.bridge_clients > 0 {
                                    format!("已连接（{} 个浏览器）", self.bridge_clients)
                                } else {
                                    "等待浏览器扩展连接".to_string()
                                },
                                self.bridge_clients > 0,
                                &pal,
                            );
                            ui.separator();
                            status_kv_row(
                                ui,
                                "Google Chrome",
                                "粘贴浏览器 ID 后即可配对",
                                if self.reg_status.chrome_registered {
                                    format!("已连接（{} 个扩展）", self.reg_status.chrome_origins_count)
                                } else {
                                    "未连接".to_string()
                                },
                                self.reg_status.chrome_registered,
                                &pal,
                            );
                            ui.separator();
                            status_kv_row(
                                ui,
                                "Microsoft Edge",
                                "与 Chrome 共用扩展配对配置",
                                if self.reg_status.edge_registered {
                                    "已连接".to_string()
                                } else {
                                    "未连接".to_string()
                                },
                                self.reg_status.edge_registered,
                                &pal,
                            );
                            ui.separator();
                            status_kv_row(
                                ui,
                                "Mozilla Firefox",
                                "自动配对，无需手动填写浏览器 ID",
                                if self.reg_status.firefox_registered {
                                    "已连接".to_string()
                                } else {
                                    "未连接".to_string()
                                },
                                self.reg_status.firefox_registered,
                                &pal,
                            );
                            let any_reg = self.reg_status.any_registered();
                            if any_reg && !self.reg_status.exe_matches {
                                ui.separator();
                                ui.row()
                                    .w_fill()
                                    .px(16)
                                    .py(10)
                                    .bg(pal.pill_warn_bg)
                                    .children(|ui| {
                                        ui.text("提示：检测到应用所在文件夹已移动，请点击下方「重新连接」以自动更新浏览器连接。")
                                            .text_sm()
                                            .text_color(pal.pill_warn_fg);
                                    });
                            }
                        });
                });

                // Registration form card
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "连接浏览器扩展");
                    ui.column()
                        .w_fill()
                        .p(16)
                        .gap(12)
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.text("Chrome / Edge 扩展 ID（在浏览器扩展「本地库」页点击「复制浏览器 ID」后粘贴，支持逗号或空格填多个）")
                                    .text_sm()
                                    .font_medium();
                                let resp = ui
                                    .text_input(&mut self.chrome_ids_input)
                                    .placeholder("例如：abcdefghijklmnopabcdefghijklmnop（32 位小写字母）")
                                    .w_fill()
                                    .response();
                                if resp.focused() {
                                    *any_input_focused = true;
                                }
                                let parsed_cnt =
                                    parse_chrome_extension_ids(&self.chrome_ids_input).len();
                                ui.text(format!(
                                    "当前已识别有效 Chrome / Edge 扩展 ID：{parsed_cnt} 个（Firefox 会自动配对，无需手填）"
                                ))
                                .text_sm()
                                .muted();
                            });

                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                let any_reg = self.reg_status.any_registered();
                                let connect_btn_label = if any_reg && !self.reg_status.exe_matches {
                                    "重新连接"
                                } else {
                                    "连接浏览器"
                                };
                                if ui
                                    .button(connect_btn_label)
                                    .icon(IconName::Shield)
                                    .primary()
                                    .clicked()
                                {
                                    do_register = true;
                                }
                                if ui.button("检查状态").outline().clicked() {
                                    do_recheck = true;
                                }
                                ui.spacer();
                                if ui.button("断开连接").outline().clicked() {
                                    do_unregister = true;
                                }
                            });
                        });
                });

                // Collapsible Technical details disclosure (collapsed by default)
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.column()
                        .w_fill()
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            let (_, toggle_resp) = ui
                                .row()
                                .w_fill()
                                .px(16)
                                .py(11)
                                .gap(8)
                                .items_center()
                                .hover(|s| s.bg(t.muted))
                                .children_with_response(|ui| {
                                    ui.icon(if self.show_bridge_tech_details {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(13)
                                    .text_color(t.muted_foreground);
                                    ui.text("技术详情").text_sm().font_medium();
                                    ui.spacer();
                                    ui.text(if self.show_bridge_tech_details {
                                        "收起"
                                    } else {
                                        "展开查看通道、清单路径与隔离机制"
                                    })
                                    .text_sm()
                                    .muted();
                                });
                            if toggle_resp.clicked() {
                                self.show_bridge_tech_details = !self.show_bridge_tech_details;
                            }
                            if self.show_bridge_tech_details {
                                ui.separator();
                                ui.column().w_fill().p(16).gap(8).children(|ui| {
                                    ui.text(format!("宿主标识：{NATIVE_HOST_NAME}"))
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .selectable();
                                    ui.text(format!("本地通道：{}", pipe_name()))
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .selectable();
                                    ui.text(format!("当前可执行文件：{current_exe_display}"))
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .selectable();
                                    ui.text(format!(
                                        "Chrome / Edge 清单：{}",
                                        self.reg_status.chrome_manifest_path.display()
                                    ))
                                    .mono()
                                    .text_sm()
                                    .muted()
                                    .selectable();
                                    ui.text(format!(
                                        "Firefox 清单：{}",
                                        self.reg_status.firefox_manifest_path.display()
                                    ))
                                    .mono()
                                    .text_sm()
                                    .muted()
                                    .selectable();
                                    ui.text(format!("Firefox 扩展 ID：{FIREFOX_EXTENSION_ID}"))
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .selectable();
                                    ui.separator();
                                    ui.text("• 零本地监听端口：不启动 HTTP/WebSocket，规避防火墙拦截与跨站扫描风险。")
                                        .text_sm()
                                        .muted();
                                    ui.text("• 512 KB 分片校验：大文件按 512 KiB 原始字节分片传输并附 SHA-256 校验，满足浏览器单消息上限。")
                                        .text_sm()
                                        .muted();
                                    ui.text("• 仅当前用户生效（无需管理员权限）：即使未打开阅读器窗口，浏览器扩展也可直接以只读方式检索本地资料库。")
                                        .text_sm()
                                        .muted();
                                });
                            }
                        });
                });
            });
        });

        if do_register {
            let ids = parse_chrome_extension_ids(&self.chrome_ids_input);
            self.config.chrome_extension_ids = ids.clone();
            self.save_config_with_extension_ids();
            let exe = std::env::current_exe().unwrap_or_default();
            match register_native_host(&exe, &ids) {
                Ok(msg) => {
                    self.reg_status = inspect_registration_status(&exe);
                    self.push_toast(msg, false);
                }
                Err(err) => self.push_toast(err, true),
            }
        }
        if do_unregister {
            let exe = std::env::current_exe().unwrap_or_default();
            match unregister_native_host() {
                Ok(msg) => {
                    self.reg_status = inspect_registration_status(&exe);
                    self.push_toast(msg, false);
                }
                Err(err) => self.push_toast(err, true),
            }
        }
        if do_recheck {
            let latest_ids = ReaderConfig::load().chrome_extension_ids;
            self.config.chrome_extension_ids = latest_ids.clone();
            self.chrome_ids_input = latest_ids.join("\n");
            let exe = std::env::current_exe().unwrap_or_default();
            self.reg_status = inspect_registration_status(&exe);
            self.push_toast("已更新浏览器连接状态", false);
        }
    }

    fn render_preferences_view(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut save_needed = false;
        let mut do_hotkey_toggle: Option<bool> = None;
        let mut do_hotkey_apply = false;
        let mut do_hotkey_reset = false;
        let mut do_hotkey_captured: Option<HotkeySpec> = None;
        let cfg_path = ReaderConfig::config_path().to_string_lossy().into_owned();

        if self.hotkey_recording {
            *any_input_focused = true;
            if ui.take_key(Key::Escape) {
                self.hotkey_error = None;
                self.set_hotkey_recording(false);
            } else {
                let captured: Vec<Shortcut> = ui.input().shortcuts.clone();
                // Consume Space/Enter before rendering the focused "录制" button so pressing
                // bare Space/Enter does not accidentally activate the button and exit recording.
                let took_space = ui.take_key(Key::Space);
                let took_enter = ui.take_key(Key::Enter);
                let mut saw_shortcut_error = false;
                for sc in captured {
                    if sc.key == cpui::KeyCode::Named(Key::Escape)
                        && !sc.mods.ctrl
                        && !sc.mods.alt
                        && !sc.mods.shift
                        && !sc.mods.cmd
                    {
                        continue;
                    }
                    match cpui_shortcut_to_hotkey_result(sc) {
                        Ok(spec) => {
                            do_hotkey_captured = Some(spec);
                            break;
                        }
                        Err(err) => {
                            self.hotkey_error = Some(err.to_string());
                            saw_shortcut_error = true;
                        }
                    }
                }
                if do_hotkey_captured.is_none()
                    && (took_space || took_enter)
                    && !saw_shortcut_error
                {
                    self.hotkey_error = Some(HotkeyParseError::MissingModifier.to_string());
                }
            }
        }

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(22).gap(18).children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text("偏好设置")
                        .text_size(t.font_size_title)
                        .font_semibold();
                    ui.text("保存阅读器独立偏好设置，不会修改本地资料库内容")
                        .text_sm()
                        .muted();
                });

                // Group 1: Appearance
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "外观");
                    ui.column()
                        .w_fill()
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.row()
                                .w_fill()
                                .px(16)
                                .py(12)
                                .items_center()
                                .justify_between()
                                .gap(12)
                                .children(|ui| {
                                    ui.column().gap(2).children(|ui| {
                                        ui.text("主题外观").font_medium();
                                        ui.text("默认跟随系统浅/深色，可随时手动锁定")
                                            .text_sm()
                                            .muted();
                                    });
                                    let mut tc = self.theme_choice;
                                    ui.column().w(220).children(|ui| {
                                        if ui.segmented(&mut tc).small().w_fill().children(|g| {
                                            g.item(ThemeChoice::System, "自动");
                                            g.item(ThemeChoice::Light, "浅色");
                                            g.item(ThemeChoice::Dark, "深色");
                                        }) {
                                            self.theme_choice = tc;
                                            self.pending_appearance = Some(tc.to_appearance());
                                            save_needed = true;
                                        }
                                    });
                                });

                            ui.separator();

                            ui.row()
                                .w_fill()
                                .px(16)
                                .py(12)
                                .items_center()
                                .justify_between()
                                .gap(12)
                                .children(|ui| {
                                    ui.column().gap(2).children(|ui| {
                                        ui.text("界面字号").font_medium();
                                        ui.text("整像素对齐，125% 缩放屏幕推荐「清晰」")
                                            .text_sm()
                                            .muted();
                                    });
                                    let mut fs = self.font_scale;
                                    ui.column().w(220).children(|ui| {
                                        if ui.segmented(&mut fs).small().w_fill().children(|g| {
                                            g.item(FontScalePreset::Compact, "紧凑");
                                            g.item(FontScalePreset::Standard, "标准");
                                            g.item(FontScalePreset::Comfort, "清晰");
                                        }) {
                                            self.font_scale = fs;
                                            self.pending_font_scale = Some(fs);
                                            save_needed = true;
                                        }
                                    });
                                });
                        });
                });

                // Group 2: Global Hotkey
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "全局快捷键");
                    ui.column()
                        .w_fill()
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.row()
                                .w_fill()
                                .px(16)
                                .py(12)
                                .items_center()
                                .justify_between()
                                .gap(12)
                                .children(|ui| {
                                    let mut hk_on = self.hotkey_enabled;
                                    if ui
                                        .switch(
                                            &mut hk_on,
                                            "启用全局呼出快捷键（任意窗口显示 / 隐藏并聚焦搜索）",
                                        )
                                        .changed()
                                    {
                                        do_hotkey_toggle = Some(hk_on);
                                    }
                                    reader_hotkey_status_pill(ui, &self.hotkey_status, &pal);
                                });

                            if self.hotkey_enabled {
                                ui.separator();
                                ui.row()
                                    .w_fill()
                                    .px(16)
                                    .py(12)
                                    .items_center()
                                    .gap(8)
                                    .children(|ui| {
                                        let hk_resp = ui
                                            .text_input(&mut self.hotkey_input)
                                            .placeholder("例如：Ctrl+Alt+R")
                                            .w_fill()
                                            .response();
                                        if hk_resp.focused() {
                                            *any_input_focused = true;
                                        }
                                        if hk_resp.submitted() {
                                            do_hotkey_apply = true;
                                        }
                                        let rec_label = if self.hotkey_recording {
                                            "请按键… (Esc)"
                                        } else {
                                            "录制"
                                        };
                                        let rec_clicked = if self.hotkey_recording {
                                            ui.button(rec_label)
                                                .icon(IconName::Keyboard)
                                                .primary()
                                                .small()
                                                .clicked()
                                        } else {
                                            ui.button(rec_label)
                                                .icon(IconName::Keyboard)
                                                .outline()
                                                .small()
                                                .clicked()
                                        };
                                        if rec_clicked {
                                            let next = !self.hotkey_recording;
                                            self.set_hotkey_recording(next);
                                        }
                                        if ui.button("应用").outline().small().clicked() {
                                            do_hotkey_apply = true;
                                        }
                                        if ui
                                            .button("恢复默认")
                                            .icon(IconName::RotateCcw)
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            do_hotkey_reset = true;
                                        }
                                    });
                            }

                            let conflict_msg = self.hotkey_error.as_deref().or(
                                match &self.hotkey_status {
                                    HotkeyStatus::Conflict { reason, .. } => Some(reason.as_str()),
                                    _ => None,
                                },
                            );
                            if let Some(msg) = conflict_msg {
                                ui.separator();
                                ui.row()
                                    .w_fill()
                                    .px(16)
                                    .py(10)
                                    .gap(8)
                                    .items_center()
                                    .bg(pal.pill_danger_bg)
                                    .children(|ui| {
                                        ui.icon(IconName::Alert)
                                            .size(14)
                                            .text_color(pal.pill_danger_fg);
                                        ui.text(msg)
                                            .text_sm()
                                            .text_color(pal.pill_danger_fg)
                                            .w_fill();
                                    });
                            }
                        });
                });

                // Group 3: Refresh & Clipboard Export
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "读库刷新与复制导出");
                    ui.column()
                        .w_fill()
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.row().w_fill().px(16).py(12).children(|ui| {
                                let mut auto_ref = self.auto_refresh_flag.load(Ordering::Relaxed);
                                if ui
                                    .switch(
                                        &mut auto_ref,
                                        "自动监听数据库变更（目录事件 250ms 防抖 + 2s 文件元数据兜底）",
                                    )
                                    .changed()
                                {
                                    self.auto_refresh_flag.store(auto_ref, Ordering::Relaxed);
                                    save_needed = true;
                                }
                            });
                            ui.separator();
                            ui.row().w_fill().px(16).py(12).children(|ui| {
                                if ui
                                    .switch(
                                        &mut self.config.minimize_to_tray,
                                        "点击关闭按钮 (×) 时最小化到系统托盘常驻（托盘右键可退出）",
                                    )
                                    .changed()
                                {
                                    save_needed = true;
                                }
                            });
                            ui.separator();
                            ui.row().w_fill().px(16).py(12).children(|ui| {
                                if ui
                                    .switch(
                                        &mut self.config.direct_paste_on_enter,
                                        "按 Enter / Shift+Enter 后自动隐藏窗口并直接粘贴到上一个应用",
                                    )
                                    .changed()
                                {
                                    save_needed = true;
                                }
                            });
                            ui.separator();
                            ui.row().w_fill().px(16).py(12).children(|ui| {
                                if ui
                                    .switch(&mut self.preview_word_wrap, "代码与文本预览默认开启自动换行")
                                    .changed()
                                {
                                    save_needed = true;
                                }
                            });
                            ui.separator();
                            ui.row()
                                .w_fill()
                                .px(16)
                                .py(12)
                                .items_center()
                                .justify_between()
                                .gap(12)
                                .children(|ui| {
                                    ui.column().gap(2).children(|ui| {
                                        ui.text("剪贴板复制自动分片阈值 (MB)").font_medium();
                                        ui.text("仅影响「复制送入 AI」；设为 0 不分片直出")
                                            .text_sm()
                                            .muted();
                                    });
                                    let resp = ui
                                        .number_input(&mut self.chunk_size_mb_input, 0..=5000)
                                        .step(1)
                                        .small()
                                        .w(120)
                                        .response();
                                    if resp.focused() {
                                        *any_input_focused = true;
                                    }
                                    if resp.changed() {
                                        save_needed = true;
                                    }
                                });
                        });
                });

                // Group 3: Config file location
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "独立配置文件");
                    ui.column()
                        .w_fill()
                        .p(14)
                        .gap(4)
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.text(&cfg_path).mono().text_sm().selectable();
                            ui.text("命令行优雅退出参数：--quit")
                                .text_sm()
                                .muted();
                        });
                });
            });
        });

        if let Some(spec) = do_hotkey_captured {
            self.apply_global_hotkey(Some(spec));
        } else if let Some(enable) = do_hotkey_toggle {
            self.toggle_hotkey_enabled(enable);
        } else if do_hotkey_apply {
            self.apply_hotkey_input_text();
        } else if do_hotkey_reset {
            if let Ok(spec) = HotkeySpec::parse(DEFAULT_READER_HOTKEY) {
                self.apply_global_hotkey(Some(spec));
            }
        }

        if save_needed {
            self.save_config();
        }
    }

    fn render_status_bar(&self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        ui.separator();
        ui.row()
            .w_fill()
            .h(28)
            .px(14)
            .gap(10)
            .items_center()
            .bg(pal.canvas_bg)
            .children(|ui| {
                ui.text(&self.status_text)
                    .text_sm()
                    .truncate()
                    .text_color(if self.status_is_error {
                        pal.pill_danger_fg
                    } else {
                        t.muted_foreground
                    });
                ui.spacer();
                if self.busy_count > 0 {
                    ui.text("处理中…").text_sm().text_color(pal.nav_active_fg);
                }
                ui.text(format!(
                    "{} 条 · {} · 只读模式",
                    self.stats.total_items,
                    format_bytes(self.stats.total_stored_bytes)
                ))
                .text_sm()
                .muted()
                .tabular_nums(true);
            });
    }
}

impl App for ClipRelayReaderApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.quit_requested.load(Ordering::SeqCst) || app.windows().is_empty() {
            self.perform_clean_shutdown(app);
            return;
        }
        self.register_waker(app.waker());
        if !self.tray_init_attempted {
            self.tray_init_attempted = true;
            if let Ok(icon_bmp) = Bitmap::from_png(APP_ICON_PNG) {
                if let Ok(tray) = Tray::new(READER_TRAY_APP_ID, &icon_bmp) {
                    tray.wake_with(app.waker());
                    tray.set_tooltip("ClipRelay Reader — 只读数据库与浏览器伴侣");
                    tray.set_menu(&self.build_tray_menu());
                    self.tray = Some(tray);
                }
            }
        }
        if let Some(inst) = &self.single_instance {
            inst.wake_with(app.waker());
            let activations: Vec<_> = inst.activations().collect();
            for act in activations {
                let args: Vec<String> = std::iter::once("clip-relay-reader".to_string())
                    .chain(act.args().iter().map(|s| s.to_string_lossy().into_owned()))
                    .collect();
                if let ReaderLaunchMode::Gui(Some(next_db)) = parse_launch_mode_from(&args) {
                    self.switch_db_path(next_db, true);
                }
                self.clear_paste_target();
                app.focus_window_with_token(Window::MAIN, act.activation_token());
            }
        }
        self.ensure_background_services();
        self.ensure_hotkey_manager();

        if self.hotkey_toggle_requested.swap(false, Ordering::SeqCst) && !self.hotkey_recording {
            if app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN) {
                self.pending_direct_paste_target = None;
                self.pending_direct_paste_dismiss = false;
                if self.has_tray_for_hide() {
                    self.hide_main_window_app(app);
                } else {
                    self.prepare_hide_main_window();
                    app.minimize_window(Window::MAIN);
                }
            } else {
                let target = self
                    .hotkey_manager
                    .as_ref()
                    .and_then(|mgr| mgr.take_captured_foreground_window())
                    .or_else(capture_external_foreground_window);
                self.set_paste_target(target);
                if !self.mini_mode && !self.nav.is_item_view() {
                    self.nav = NavSection::AllItems;
                }
                self.focus_search_requested = true;
                app.focus_window(Window::MAIN);
            }
        }

        if self.pending_direct_paste_dismiss {
            self.pending_direct_paste_dismiss = false;
            self.dismiss_for_direct_paste_app(app);
        }

        if self.pending_hide_to_tray {
            self.pending_hide_to_tray = false;
            self.hide_main_window_app(app);
        }

        if let Some(tray) = &self.tray {
            let events: Vec<TrayEvent> = tray.events().collect();
            for event in events {
                match event {
                    TrayEvent::Clicked => {
                        self.toggle_main_window_visibility(app);
                    }
                    TrayEvent::Menu(id) => match id.as_str() {
                        "show" => {
                            self.clear_paste_target();
                            app.focus_window(Window::MAIN);
                        }
                        "toggle" => {
                            self.toggle_main_window_visibility(app);
                        }
                        "mini" => {
                            let next = !self.mini_mode;
                            self.set_mini_mode(next);
                            self.clear_paste_target();
                            app.focus_window(Window::MAIN);
                        }
                        "pin" => {
                            self.toggle_always_on_top();
                        }
                        "refresh" => {
                            self.trigger_refresh(false);
                        }
                        "quit" => {
                            self.quit_requested.store(true, Ordering::SeqCst);
                            self.perform_clean_shutdown(app);
                            return;
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        if self.tray_menu_dirty {
            self.sync_tray_menu();
        }

        self.drain_events();
        if self.pending_direct_paste_dismiss {
            self.pending_direct_paste_dismiss = false;
            self.dismiss_for_direct_paste_app(app);
        }
        if self.pending_hide_to_tray {
            self.pending_hide_to_tray = false;
            self.hide_main_window_app(app);
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        if self.should_hide_to_tray() {
            self.set_hotkey_recording(false);
            self.pending_hide_to_tray = true;
            wake_ui(&self.waker);
            return false;
        }
        self.quit_requested.store(true, Ordering::SeqCst);
        self.release_runtime_resources();
        self.save_config();
        true
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.quit_requested.load(Ordering::SeqCst) {
            return;
        }
        self.invalidate_paste_target_if_stale(ui.window_focused());
        if self.pending_direct_paste_dismiss {
            self.pending_direct_paste_dismiss = false;
            self.dismiss_for_direct_paste_ui(ui);
            return;
        }
        if self.pending_hide_to_tray {
            self.pending_hide_to_tray = false;
            self.hide_main_window_ui(ui);
            return;
        }
        self.register_waker(ui.waker());
        self.ensure_background_services();
        self.drain_events();
        if self.pending_direct_paste_dismiss {
            self.pending_direct_paste_dismiss = false;
            self.dismiss_for_direct_paste_ui(ui);
            return;
        }
        if self.pending_hide_to_tray {
            self.pending_hide_to_tray = false;
            self.hide_main_window_ui(ui);
            return;
        }

        // Lightweight stat fingerprint check on user interaction / focus regain (throttled every 2s)
        if self.auto_refresh_flag.load(Ordering::Relaxed)
            && self.last_focus_check.elapsed() >= Duration::from_secs(2)
        {
            self.last_focus_check = Instant::now();
            if fingerprint_db(&self.db_path) != self.last_fingerprint {
                self.trigger_refresh(true);
            }
        }

        if self.pending_unmaximize_for_mini {
            self.pending_unmaximize_for_mini = false;
            if ui.window_maximized() {
                ui.set_window_maximized(false);
            }
        }
        if let Some((tw, th)) = self.pending_window_size.take() {
            ui.set_window_size(tw, th);
        }
        if let Some(on_top) = self.pending_always_on_top.take() {
            ui.set_always_on_top(on_top);
        }

        if !ui.window_maximized() {
            let (w, h) = ui.window_size();
            if self.mini_mode {
                if w >= 300.0 && h >= 380.0 && w <= 760.0 {
                    self.latest_mini_size = Some((w, h));
                }
            } else if w >= 720.0 && h >= 460.0 {
                self.latest_normal_size = Some((w, h));
            }
        }

        if let Some(app_mode) = self.pending_appearance.take() {
            ui.set_appearance(app_mode);
        }
        if let Some(preset) = self.pending_font_scale.take() {
            ui.set_themes(macos_light_for(preset), macos_dark_for(preset));
        }

        for toast in self.pending_toasts.drain(..) {
            if toast.is_error {
                ui.toast(&toast.text).danger();
            } else {
                ui.toast(&toast.text).success();
            }
        }

        // Drag-and-drop external .db file onto window
        let dropped: Vec<PathBuf> = ui.dropped_files().to_vec();
        if let Some(first_db) = dropped.into_iter().find(|p| p.is_file()) {
            self.switch_db_path(first_db, true);
            self.push_toast("已切换为拖入的只读资料库", false);
        }

        if let Some(paths) = ui.file_dialog_result("open-db").map(|s| s.to_vec()) {
            if let Some(first) = paths.into_iter().next() {
                self.switch_db_path(first, true);
            }
        }

        if let Some([target]) = ui.file_dialog_result("save-item") {
            let target_path = target.clone();
            if let Some(item_id) = self.pending_save_item_id.take() {
                self.trigger_save_item(item_id, target_path);
            }
        }

        let mut any_input_focused = false;
        let mut search_input_focused = false;
        let mut hotkey_recording_this_frame = self.hotkey_recording;
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let outer_border = if ui.window_maximized() {
            pal.card_border.alpha(0.0)
        } else {
            pal.card_border
        };

        ui.column()
            .fill()
            .bg(pal.canvas_bg)
            .border(1, outer_border)
            .children(|ui| {
                if self.mini_mode {
                    self.render_mini_view(ui, &mut any_input_focused, &mut search_input_focused);
                } else {
                    self.render_title_bar(ui);

                    if ui.files_hovering() {
                        ui.row()
                            .w_fill()
                            .px(16)
                            .py(8)
                            .gap(8)
                            .items_center()
                            .bg(t.accent)
                            .children(|ui| {
                                ui.icon(IconName::FolderOpen)
                                    .size(16)
                                    .text_color(t.accent_foreground);
                                ui.text("松开鼠标，立即以只读模式打开此资料库文件")
                                    .font_medium()
                                    .text_color(t.accent_foreground);
                            });
                    }

                    ui.container(Style::row().fill()).children(|ui| {
                        self.render_nav_sidebar(ui);
                        ui.column().fill().bg(pal.canvas_bg).children(|ui| match self.nav {
                            NavSection::Overview => self.render_overview_view(ui),
                            NavSection::AllItems
                            | NavSection::Archives
                            | NavSection::MediaFiles
                            | NavSection::TextPinned => {
                                self.render_items_view(
                                    ui,
                                    &mut any_input_focused,
                                    &mut search_input_focused,
                                );
                            }
                            NavSection::Bridge => self.render_bridge_view(ui, &mut any_input_focused),
                            NavSection::Preferences => {
                                self.render_preferences_view(ui, &mut any_input_focused);
                            }
                        });
                    });

                    self.render_status_bar(ui);
                }
            });

        hotkey_recording_this_frame |= self.hotkey_recording;
        if self.nav != NavSection::Preferences || self.mini_mode {
            self.set_hotkey_recording(false);
        }

        if !self.hotkey_recording && !hotkey_recording_this_frame {
            let in_item_list = self.mini_mode || self.nav.is_item_view();
            // Prefer `ui.shortcut_pressed(...)` so claimed shortcuts (e.g. popups or future
            // `!hotkey_recording` guards) are respected; fall back to raw shortcut inspection only
            // when the search input itself is focused, because `cpui 0.5.0`'s `text_input` claims
            // `KeySet::EDITING`, which covers `KeyCode::Named(Key::Enter)` even with Ctrl/Cmd.
            let ctrl_enter_pressed = ui.shortcut_pressed(Shortcut::command(Key::Enter))
                || (search_input_focused
                    && ui
                        .input()
                        .shortcuts
                        .contains(&Shortcut::command(Key::Enter)));
            let shift_enter_pressed = ui.shortcut_pressed(Shortcut::new(Key::Enter).shift())
                || (search_input_focused
                    && ui
                        .input()
                        .shortcuts
                        .contains(&Shortcut::new(Key::Enter).shift()));
            if ui.shortcut_pressed(Shortcut::command('m').shift()) {
                self.set_mini_mode(!self.mini_mode);
            } else if ui.shortcut_pressed(Shortcut::command('f')) {
                if !self.mini_mode && !self.nav.is_item_view() {
                    self.nav = NavSection::AllItems;
                }
                self.focus_search_requested = true;
            } else if ui.shortcut_pressed(Shortcut::command('r'))
                || (!any_input_focused && ui.take_key(Key::F5))
            {
                self.trigger_refresh(false);
            } else if in_item_list && !any_input_focused && ui.shortcut_pressed(Shortcut::command('c'))
            {
                self.trigger_keyboard_enter(false);
            } else if in_item_list
                && (!any_input_focused || search_input_focused)
                && ctrl_enter_pressed
            {
                let _ = ui.take_key(Key::Enter);
                self.trigger_keyboard_send_to_browser();
            } else if in_item_list
                && (!any_input_focused || search_input_focused)
                && ui.take_key(Key::Up)
            {
                self.step_selection(ListNavStep::Up);
            } else if in_item_list
                && (!any_input_focused || search_input_focused)
                && ui.take_key(Key::Down)
            {
                self.step_selection(ListNavStep::Down);
            } else if in_item_list && !any_input_focused && ui.take_key(Key::Home) {
                self.step_selection(ListNavStep::Home);
            } else if in_item_list && !any_input_focused && ui.take_key(Key::End) {
                self.step_selection(ListNavStep::End);
            } else if in_item_list && !any_input_focused && ui.take_key(Key::Space) {
                self.toggle_selected_checked();
            } else if in_item_list
                && (!any_input_focused || search_input_focused)
                && shift_enter_pressed
            {
                let _ = ui.take_key(Key::Enter);
                self.trigger_keyboard_shift_enter(self.config.direct_paste_on_enter);
            } else if in_item_list
                && (!any_input_focused || search_input_focused)
                && ui.take_key(Key::Enter)
            {
                self.trigger_keyboard_enter(self.config.direct_paste_on_enter);
            } else if !any_input_focused
                && !self.input_focused_last_frame
                && ui.take_key(Key::Escape)
                && !self.checked_ids.is_empty()
            {
                self.checked_ids.clear();
            }
        }
        self.input_focused_last_frame = any_input_focused;
    }
}

impl Drop for ClipRelayReaderApp {
    fn drop(&mut self) {
        self.release_runtime_resources();
    }
}

fn reader_hotkey_status_pill(ui: &mut Ui<'_>, status: &HotkeyStatus, pal: &MacPalette) {
    let (bg, border, fg, label) = match status {
        HotkeyStatus::Active(sc) => (
            pal.pill_ok_bg,
            pal.pill_ok_border,
            pal.pill_ok_fg,
            format!("已生效 · {sc}"),
        ),
        HotkeyStatus::Conflict { .. } => (
            pal.pill_danger_bg,
            pal.pill_danger_border,
            pal.pill_danger_fg,
            "快捷键冲突".to_string(),
        ),
        HotkeyStatus::Disabled => (
            pal.pill_idle_bg,
            pal.pill_idle_border,
            pal.pill_idle_fg,
            "已关闭".to_string(),
        ),
        HotkeyStatus::UnsupportedPlatform { configured } => (
            pal.pill_idle_bg,
            pal.pill_idle_border,
            pal.pill_idle_fg,
            match configured {
                Some(sc) => format!("仅 Windows · {sc}"),
                None => "仅 Windows".to_string(),
            },
        ),
    };
    ui.row()
        .px(9)
        .py(3)
        .items_center()
        .rounded_sm()
        .bg(bg)
        .border(1, border)
        .children(|ui| {
            ui.text(label).text_sm().font_medium().text_color(fg);
        });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListNavStep {
    Up,
    Down,
    Home,
    End,
}

#[cfg(test)]
fn write_clipboard_text_or_sink(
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

fn section_label(ui: &mut Ui<'_>, title: &str) {
    ui.row().px(4).children(|ui| {
        ui.text(title).text_sm().font_semibold().muted();
    });
}

fn nav_row(
    ui: &mut Ui<'_>,
    label: &str,
    icon: IconName,
    count: Option<usize>,
    active: bool,
    pal: &MacPalette,
) -> bool {
    let t = ui.theme();
    let bg = if active {
        pal.nav_active_bg
    } else {
        pal.sidebar_bg
    };
    let fg = if active {
        pal.nav_active_fg
    } else {
        t.foreground
    };
    let (_, resp) = ui
        .row()
        .w_fill()
        .px(10)
        .py(7)
        .gap(8)
        .items_center()
        .rounded_md()
        .bg(bg)
        .hover(|s| {
            if active {
                s.bg(pal.nav_active_bg)
            } else {
                s.bg(pal.row_hover_bg)
            }
        })
        .children_with_response(|ui| {
            ui.icon(icon)
                .size(15)
                .text_color(if active { pal.nav_active_fg } else { t.muted_foreground });
            ui.text(label)
                .text_sm()
                .font_medium()
                .text_color(fg);
            ui.spacer();
            if let Some(cnt) = count {
                ui.text(cnt.to_string())
                    .text_sm()
                    .tabular_nums(true)
                    .text_color(if active { pal.nav_active_fg } else { t.muted_foreground });
            }
        });
    resp.clicked()
}

fn tinted_tile(ui: &mut Ui<'_>, icon: IconName, bg: cpui::Color, fg: cpui::Color) {
    ui.row()
        .size(30, 30)
        .center()
        .rounded_md()
        .bg(bg)
        .children(|ui| {
            ui.icon(icon).size(15).text_color(fg);
        });
}

fn metric_card(ui: &mut Ui<'_>, label: &str, value: &str, sub: &str, pal: &MacPalette) {
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(14)
        .gap(4)
        .rounded_lg()
        .bg(pal.card_bg)
        .border(1, pal.card_border)
        .children(|ui| {
            ui.text(label).text_sm().muted();
            ui.text(value)
                .text_size(t.font_size_title)
                .font_semibold()
                .tabular_nums(true);
            ui.text(sub).text_sm().muted();
        });
}

fn status_kv_row(
    ui: &mut Ui<'_>,
    title: &str,
    sub: &str,
    badge: String,
    ok: bool,
    pal: &MacPalette,
) {
    ui.row()
        .w_fill()
        .px(16)
        .py(12)
        .items_center()
        .justify_between()
        .gap(12)
        .children(|ui| {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(title).font_medium();
                ui.text(sub).mono().text_sm().muted().truncate();
            });
            ui.row()
                .px(10)
                .py(4)
                .rounded_lg()
                .bg(if ok { pal.pill_ok_bg } else { pal.pill_idle_bg })
                .border(1, if ok { pal.pill_ok_border } else { pal.pill_idle_border })
                .children(|ui| {
                    ui.text(badge)
                        .text_sm()
                        .font_medium()
                        .text_color(if ok { pal.pill_ok_fg } else { pal.pill_idle_fg });
                });
        });
}

fn kind_tile_colors(kind: ItemKind, pal: &MacPalette) -> (cpui::Color, cpui::Color) {
    match kind {
        ItemKind::Archive | ItemKind::Code => (pal.tile_blue_bg, pal.tile_blue_fg),
        ItemKind::Image => (pal.tile_teal_bg, pal.tile_teal_fg),
        ItemKind::File => (pal.tile_amber_bg, pal.tile_amber_fg),
        ItemKind::Text => (pal.tile_gray_bg, pal.tile_gray_fg),
    }
}

fn main() -> Result<(), cpui::Error> {
    match parse_launch_mode_from(std::env::args()) {
        ReaderLaunchMode::QuitRunning => {
            match signal_graceful_quit_named(READER_QUIT_EVENT_NAME, Duration::from_secs(4)) {
                Ok(_) => std::process::exit(0),
                Err(_) => std::process::exit(1),
            }
        }
        ReaderLaunchMode::NativeHost => {
            let code = native_host::run_native_host();
            std::process::exit(code);
        }
        ReaderLaunchMode::Gui(override_db) => {
            let single_instance = match SingleInstance::acquire(READER_SINGLE_INSTANCE_ID) {
                Ok(Acquired::Held(inst)) => Some(inst),
                Ok(Acquired::Forwarded) => return Ok(()),
                Err(_) => None,
            };

            let mut cfg = ReaderConfig::load();
            if let Some(ref db_override) = override_db {
                if let Ok(valid_path) = validate_local_db_path(db_override) {
                    cfg.db_path = Some(valid_path.to_string_lossy().into_owned());
                    let _ = cfg.save_preserving_extension_ids();
                }
            }
            let (w, h) = if cfg.mini_mode {
                (
                    cfg.mini_window_width.clamp(320.0, 720.0),
                    cfg.mini_window_height.clamp(420.0, 1200.0),
                )
            } else {
                (
                    cfg.window_width.clamp(780.0, 2400.0),
                    cfg.window_height.clamp(500.0, 1600.0),
                )
            };
            let appearance = appearance_from_mode(&cfg.theme_mode);
            let font_scale = FontScalePreset::from_str(&cfg.font_scale_preset);

            let mut opts = Options::new("ClipRelay Reader — 只读数据库与浏览器桥接助手")
                .size(w, h)
                .min_size(320.0, 420.0)
                .centered()
                .decorations(false)
                .always_on_top(cfg.always_on_top)
                .pause_loading_when_unfocused(true)
                .themes(macos_light_for(font_scale), macos_dark_for(font_scale))
                .appearance(appearance)
                .locale(app_locale());

            if let Ok(icon_bmp) = Bitmap::from_png(APP_ICON_PNG) {
                opts = opts.icon(icon_bmp);
            }

            let mut app = ClipRelayReaderApp::new(cfg, override_db);
            app.single_instance = single_instance;
            let quit_flag = Arc::clone(&app.quit_requested);
            let quit_waker = Arc::clone(&app.shared_waker);
            app._quit_guard = spawn_quit_listener_named(READER_QUIT_EVENT_NAME, move || {
                quit_flag.store(true, Ordering::SeqCst);
                if let Ok(slot) = quit_waker.lock() {
                    if let Some(w) = slot.as_ref() {
                        w.wake();
                    }
                }
            });
            cpui::run(opts, app)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{Context, Offscreen};
    use relay_core::ingest::ingest_text;
    use relay_core::protocol::ArchiveReassembler;
    use relay_core::storage::RelaySettings;

    #[test]
    fn parses_quit_native_host_and_external_db_cli_modes() {
        assert_eq!(
            parse_launch_mode_from(["clip-relay-reader.exe"]),
            ReaderLaunchMode::Gui(None)
        );
        assert_eq!(
            parse_launch_mode_from(["clip-relay-reader.exe", "--quit"]),
            ReaderLaunchMode::QuitRunning
        );
        assert_eq!(
            parse_launch_mode_from(["clip-relay-reader.exe", "--native-host"]),
            ReaderLaunchMode::NativeHost
        );
        assert_eq!(
            parse_launch_mode_from([
                "clip-relay-reader.exe",
                "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"
            ]),
            ReaderLaunchMode::NativeHost
        );
        assert_eq!(
            parse_launch_mode_from(["clip-relay-reader.exe", r"C:\data\backup.db"]),
            ReaderLaunchMode::Gui(Some(PathBuf::from(r"C:\data\backup.db")))
        );
    }

    #[test]
    fn renders_all_macos_reader_views_offscreen_in_light_and_dark_themes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_ui.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let bc = "File: src/app.rs\n```rust\npub fn demo() -> u32 { 7 }\n```\n\nFile: .env\n```dotenv\nTOKEN=secret\n```\n";
        let _ = ingest_text(&mut db, &mut ra, bc.to_string(), &settings).expect("ingest code");
        let _ = ingest_text(&mut db, &mut ra, "只读模式纯文本条目".to_string(), &settings)
            .expect("ingest text");
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true; // Avoid spawning PipeServer/watcher threads in pure offscreen test
        assert_eq!(app.items.len(), 2);

        let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
        let mut ctx_light = Context::new(macos_light_for(FontScalePreset::Standard));
        let mut ctx_dark = Context::new(macos_dark_for(FontScalePreset::Standard));

        for section in [
            NavSection::Overview,
            NavSection::AllItems,
            NavSection::Bridge,
            NavSection::Preferences,
        ] {
            app.nav = section;
            ctx_light.frame(&mut target, &mut app);
            ctx_dark.frame(&mut target, &mut app);
        }
    }

    #[test]
    fn reader_preview_cache_bypasses_sqlite_on_hits_and_evicts_on_switch() {
        use relay_core::ingest::ingest_paths;
        use relay_core::protocol::ActiveArchiveCacheStats;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_cache.db");
        let db_path_other = tmp.path().join("reader_other.db");
        let dir_a = tmp.path().join("repo_a");
        let dir_b = tmp.path().join("repo_b");
        std::fs::create_dir_all(dir_a.join("src")).unwrap();
        std::fs::create_dir_all(dir_b.join("src")).unwrap();
        for i in 0..10 {
            std::fs::write(
                dir_a.join(format!("src/a_{i}.ts")),
                format!("export const a = {i};\n"),
            )
            .unwrap();
        }
        std::fs::write(dir_b.join("src/b_0.ts"), "export const b = 99;\n").unwrap();

        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let settings = RelaySettings::default();
        let (item_a, _) = ingest_paths(&mut db, &[dir_a], &settings).expect("ingest a");
        let (item_b, _) = ingest_paths(&mut db, &[dir_b], &settings).expect("ingest b");
        db.prepare_clean_close();
        drop(db);

        let cache = ActiveArchiveCache::new();
        let hint_a = Some((item_a.kind, item_a.blob_sha256.clone()));

        // First preview opens SQLite read-only once and populates cache
        let first = load_preview_with_cache(
            &db_path,
            &cache,
            &item_a.id,
            hint_a.clone(),
            "repo_a/src/a_0.ts",
        )
        .expect("first preview");
        assert_eq!(String::from_utf8_lossy(&first.bytes), "export const a = 0;\n");
        assert_eq!(
            cache.stats(),
            ActiveArchiveCacheStats { hits: 0, misses: 1 }
        );

        // Temporarily move DB file away so any SQLite open_read_only call would fail!
        let moved_db = tmp.path().join("reader_cache_hidden.db");
        std::fs::rename(&db_path, &moved_db).expect("rename db away");

        // Next 9 previews on different files inside Archive A must succeed from cache alone
        for i in 1..10 {
            let data = load_preview_with_cache(
                &db_path,
                &cache,
                &item_a.id,
                hint_a.clone(),
                &format!("repo_a/src/a_{i}.ts"),
            )
            .expect("cached preview without sqlite");
            assert_eq!(
                String::from_utf8_lossy(&data.bytes),
                format!("export const a = {i};\n")
            );
        }
        assert_eq!(
            cache.stats(),
            ActiveArchiveCacheStats { hits: 9, misses: 1 }
        );

        // Restore DB file and verify app-level eviction on item switch and DB switch
        std::fs::rename(&moved_db, &db_path).expect("restore db");
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
        app.bg_started = true;
        let _ = load_preview_with_cache(
            &db_path,
            &app.archive_cache,
            &item_a.id,
            hint_a.clone(),
            "repo_a/src/a_0.ts",
        )
        .expect("warm app cache");
        assert_eq!(
            app.archive_cache.cached_sha256().as_deref(),
            Some(item_a.blob_sha256.as_str())
        );

        // Switching selected item to Archive B immediately evicts Archive A
        app.select_item(item_b.id.clone());
        assert!(app.archive_cache.cached_sha256().is_none());

        // Warm with Archive B, then switch DB path -> clears cache
        let _ = load_preview_with_cache(
            &db_path,
            &app.archive_cache,
            &item_b.id,
            Some((item_b.kind, item_b.blob_sha256.clone())),
            "repo_b/src/b_0.ts",
        )
        .expect("warm b");
        assert_eq!(
            app.archive_cache.cached_sha256().as_deref(),
            Some(item_b.blob_sha256.as_str())
        );
        app.switch_db_path(db_path_other, false);
        assert!(app.archive_cache.cached_sha256().is_none());
        assert_eq!(app.archive_cache.cached_bytes(), 0);

        // Concurrent cache misses on the same archive coalesce to a single load
        let sf_cache = Arc::new(ActiveArchiveCache::new());
        let barrier = Arc::new(std::sync::Barrier::new(6));
        let mut handles = Vec::new();
        for i in 0..6 {
            let db_p = db_path.clone();
            let cache_c = Arc::clone(&sf_cache);
            let barrier_c = Arc::clone(&barrier);
            let id_c = item_a.id.clone();
            let hint_c = Some((item_a.kind, item_a.blob_sha256.clone()));
            handles.push(std::thread::spawn(move || {
                barrier_c.wait();
                let data = load_preview_with_cache(
                    &db_p,
                    &cache_c,
                    &id_c,
                    hint_c,
                    &format!("repo_a/src/a_{i}.ts"),
                )
                .expect("concurrent reader preview");
                assert_eq!(
                    String::from_utf8_lossy(&data.bytes),
                    format!("export const a = {i};\n")
                );
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            sf_cache.stats(),
            ActiveArchiveCacheStats { hits: 5, misses: 1 }
        );

        // Entering mini mode has no preview pane and must release cached archive memory.
        let _ = load_preview_with_cache(
            &db_path,
            &app.archive_cache,
            &item_a.id,
            hint_a.clone(),
            "repo_a/src/a_0.ts",
        )
        .expect("repopulate cache before mini mode");
        assert_eq!(
            app.archive_cache.cached_sha256().as_deref(),
            Some(item_a.blob_sha256.as_str())
        );
        app.set_mini_mode(true);
        assert!(app.archive_cache.cached_sha256().is_none());
        assert_eq!(app.archive_cache.cached_bytes(), 0);

        // Content-addressed singleflight load by blob_sha256 must not fail with "条目不存在"
        // when the leader's item_id was deleted while the shared blob still exists.
        let shared_cache = ActiveArchiveCache::new();
        let loaded = load_preview_with_cache(
            &db_path,
            &shared_cache,
            "deleted-leader-item-id",
            hint_a,
            "repo_a/src/a_3.ts",
        )
        .expect("content-addressed blob load should succeed despite stale leader item_id");
        assert_eq!(String::from_utf8_lossy(&loaded.bytes), "export const a = 3;\n");
    }

    #[test]
    fn debounces_rapid_search_input_and_clears_immediately_on_empty_query() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_search_debounce.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let archive = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/reader_target_mod.rs\n```rust\npub fn ok() -> bool { true }\n```\n"
                .to_string(),
            &settings,
        )
        .unwrap()
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let _ = ingest_text(&mut db, &mut ra, "Unrelated note".to_string(), &settings).unwrap();
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        let t0 = Instant::now();

        for (idx, partial) in ["r", "re", "rea", "reader_target_mod.rs"]
            .into_iter()
            .enumerate()
        {
            app.search_query = partial.to_string();
            let dispatched = app.sync_search_query_at(t0 + Duration::from_millis((idx as u64) * 35));
            assert!(!dispatched, "should not dispatch during rapid typing at step {idx}");
            assert_eq!(app.search_debounce.seq(), 0);
        }

        // Before 175ms elapsed from last keystroke (t0 + 105ms + 175ms = t0 + 280ms)
        assert!(!app.sync_search_query_at(t0 + Duration::from_millis(240)));
        assert_eq!(app.search_debounce.seq(), 0);

        // After debounce window elapses, exactly one search is dispatched
        assert!(app.sync_search_query_at(t0 + Duration::from_millis(290)));
        assert_eq!(app.search_debounce.seq(), 1);
        assert_eq!(app.search_debounce.last_dispatched(), "reader_target_mod.rs");

        // Wait for async read-only search result
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.search_match_ids.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app
            .search_match_ids
            .as_ref()
            .map(|ids| ids.contains(&archive.id) && ids.len() == 1)
            .unwrap_or(false));

        // Edit and backspace back to the prior query within the debounce window:
        // Scheduled clears search_match_ids, so backspacing must re-schedule and re-dispatch.
        app.search_query = "reader_target_mod.rsx".to_string();
        assert!(!app.sync_search_query_at(t0 + Duration::from_millis(300)));
        assert!(app.search_match_ids.is_none());
        assert_eq!(
            app.search_debounce.pending_query(),
            Some("reader_target_mod.rsx")
        );

        app.search_query = "reader_target_mod.rs".to_string();
        let backspace_at = t0 + Duration::from_millis(350);
        assert!(!app.sync_search_query_at(backspace_at));
        assert!(app.search_match_ids.is_none());
        assert_eq!(
            app.search_debounce.pending_query(),
            Some("reader_target_mod.rs")
        );
        assert_eq!(
            app.search_debounce.pending_deadline(),
            Some(backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW)
        );
        assert_eq!(app.search_debounce.seq(), 1);

        // Before the re-scheduled deadline elapses, no dispatch occurs
        assert!(!app.sync_search_query_at(backspace_at + Duration::from_millis(100)));
        assert_eq!(app.search_debounce.seq(), 1);

        // Once the re-scheduled deadline elapses, search dispatches again and restores matches
        assert!(app.sync_search_query_at(backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW));
        assert_eq!(app.search_debounce.seq(), 2);
        assert_eq!(app.search_debounce.last_dispatched(), "reader_target_mod.rs");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.search_match_ids.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app
            .search_match_ids
            .as_ref()
            .map(|ids| ids.contains(&archive.id) && ids.len() == 1)
            .unwrap_or(false));

        // Clearing query immediately resets search results without debounce
        app.search_query.clear();
        assert!(!app.sync_search_query_at(
            backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW + Duration::from_millis(10)
        ));
        assert!(app.search_match_ids.is_none());
        assert!(app.search_debounce.last_dispatched().is_empty());
        assert!(app.search_debounce.pending_query().is_none());
        assert!(app.search_debounce.pending_deadline().is_none());
    }

    #[test]
    fn native_copy_applies_temp_unchecked_overrides_for_redacted_plain_text() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_native_copy_redact.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_text = format!("export AWS_ACCESS_KEY_ID={aws_key}\n");
        let item = match ingest_text(&mut db, &mut ra, secret_text, &settings).unwrap() {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored plain text"),
        };
        assert!(!item.unchecked_paths.is_empty());
        db.prepare_clean_close();
        drop(db);

        // Before redaction (no override): native copy must refuse excluded secret plain text
        let err = prepare_native_copy_payload(&db_path, &item.id, None, false)
            .err()
            .expect("excluded plain text must fail native copy before redaction");
        assert!(err.contains("一键脱敏"));

        // After one-click redaction in read-only reader: relay.db is untouched,
        // temp_unchecked_overrides clears the plain-text exclusion in memory, and native copy succeeds!
        let empty_override: Vec<String> = Vec::new();
        match prepare_native_copy_payload(&db_path, &item.id, Some(&empty_override), true)
            .expect("redacted plain text with temp_unchecked_overrides must succeed")
        {
            NativeCopyPayload::Text { text, .. } => {
                assert!(text.contains("[REDACTED:AWS_ACCESS_KEY]"));
                assert!(!text.contains(&aws_key));
            }
            _ => panic!("expected NativeCopyPayload::Text"),
        }

        // After undo (override restored to DB default): native copy is blocked again
        assert!(prepare_native_copy_payload(
            &db_path,
            &item.id,
            Some(&item.unchecked_paths),
            false
        )
        .is_err());
    }

    #[test]
    fn cached_archive_preview_still_applies_redaction_on_cache_hit() {
        use relay_core::protocol::ActiveArchiveCacheStats;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_cache_hit_redact_preview.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let blockclip = format!(
            "File: src/config.ts\n```ts\nexport const AWS_KEY = \"{aws_key}\";\n```\n"
        );
        let item = match ingest_text(&mut db, &mut ra, blockclip, &settings).unwrap() {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored archive"),
        };
        let entry_path = item.manifest[0].path.clone();
        let hint = Some((item.kind, item.blob_sha256.clone()));
        db.prepare_clean_close();
        drop(db);

        let cache = ActiveArchiveCache::new();

        // 1. Cold load warms cache (miss = 1, hit = 0), unredacted preview contains raw secret
        let cold = load_preview_with_cache(&db_path, &cache, &item.id, hint.clone(), &entry_path)
            .expect("cold load");
        let cold_text = format_reader_preview_text(&cold, false);
        assert!(cold_text.contains(&aws_key));
        assert_eq!(cache.stats(), ActiveArchiveCacheStats { hits: 0, misses: 1 });

        // 2. Warm load hits cache (miss = 1, hit = 1) and with is_redacted=true must redact!
        let warm = load_preview_with_cache(&db_path, &cache, &item.id, hint, &entry_path)
            .expect("warm load");
        let warm_text = format_reader_preview_text(&warm, true);
        assert!(warm_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(
            !warm_text.contains(&aws_key),
            "cache-hit reader preview must not leak raw secret when redacted"
        );
        assert_eq!(cache.stats(), ActiveArchiveCacheStats { hits: 1, misses: 1 });
    }

    #[test]
    fn reader_redaction_uncheck_then_recheck_secret_file_still_restores_exclusion_on_undo() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_toggle_secret_cb.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let aws_key = ["AKIA", "6M5N4P3Q2R1S0T9U"].concat();
        let blockclip = format!(
            "File: src/config.ts\n```ts\nexport const AWS_KEY = \"{aws_key}\";\n```\n\
             File: src/readme.md\n```md\n# hello\n```\n"
        );
        let item = match ingest_text(&mut db, &mut ra, blockclip, &settings).unwrap() {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored archive"),
        };
        let config_path = item
            .manifest
            .iter()
            .find(|m| m.path.ends_with("src/config.ts"))
            .unwrap()
            .path
            .clone();
        let readme_path = item
            .manifest
            .iter()
            .find(|m| m.path.ends_with("src/readme.md"))
            .unwrap()
            .path
            .clone();
        assert!(item.unchecked_paths.contains(&config_path));
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.detail_cache.insert(
            item.id.clone(),
            Arc::new(ItemDetail {
                manifest: item.manifest.clone(),
                default_unchecked: item.unchecked_paths.clone(),
            }),
        );

        // 1. Enable redaction -> src/config.ts is auto-rechecked in session view.
        app.apply_redaction_toggle(&item.id, item.kind, true);
        assert!(app.redacted_items.contains(&item.id));
        assert!(!app.effective_unchecked_for(&item.id).contains(&config_path));

        // 2. While redacted, user manually unchecks src/config.ts and also unchecks src/readme.md.
        app.apply_temp_unchecked_override(
            &item.id,
            vec![config_path.clone(), readme_path.clone()],
        );
        assert!(app.effective_unchecked_for(&item.id).contains(&config_path));
        assert!(app.effective_unchecked_for(&item.id).contains(&readme_path));

        // 3. Still redacted, user re-checks src/config.ts (leaving only src/readme.md unchecked).
        app.apply_temp_unchecked_override(&item.id, vec![readme_path.clone()]);
        assert!(!app.effective_unchecked_for(&item.id).contains(&config_path));

        // 4. Undo redaction -> src/config.ts MUST be excluded again while keeping src/readme.md unchecked.
        app.apply_redaction_toggle(&item.id, item.kind, false);
        assert!(!app.redacted_items.contains(&item.id));
        let restored = app.effective_unchecked_for(&item.id);
        assert!(
            restored.contains(&config_path),
            "undoing redaction in relay-reader must restore exclusion of src/config.ts"
        );
        assert!(
            restored.contains(&readme_path),
            "undoing redaction must preserve manual uncheck of normal file src/readme.md"
        );
    }

    fn color_dist(a: cpui::Color, b: cpui::Color) -> f32 {
        let dr = a.r - b.r;
        let dg = a.g - b.g;
        let db = a.b - b.b;
        (dr * dr + dg * dg + db * db).sqrt()
    }

    #[test]
    fn mini_mode_action_button_hover_colors_stay_distinct_from_row_hover_in_light_and_dark() {
        for (name, theme) in [
            ("light", theme::macos_light()),
            ("dark", theme::macos_dark()),
        ] {
            let pal = MacPalette::for_theme(&theme);
            for (label, c) in [
                ("row_hover_bg", pal.row_hover_bg),
                ("btn_bg", pal.btn_bg),
                ("btn_border", pal.btn_border),
                ("btn_hover_bg", pal.btn_hover_bg),
                ("btn_hover_border", pal.btn_hover_border),
                ("accent", theme.accent),
                ("accent_hover", theme.accent_hover),
            ] {
                assert!(
                    c.a >= 0.99,
                    "{name} {label} must be opaque to prevent hover alpha flash"
                );
            }
            assert!(
                color_dist(pal.btn_bg, pal.row_hover_bg) >= 0.04,
                "{name} mini button bg must stay distinct from hovered row"
            );
            assert!(
                color_dist(pal.btn_hover_bg, pal.row_hover_bg) >= 0.04,
                "{name} mini button hover bg must not blend into hovered row"
            );
            assert!(
                color_dist(pal.btn_hover_bg, theme.muted) >= 0.04,
                "{name} mini button hover bg must not blend into theme.muted"
            );
            assert!(
                color_dist(pal.btn_hover_border, pal.row_hover_bg) >= 0.12,
                "{name} mini button hover border must stay clearly visible on hovered row"
            );
            assert!(
                color_dist(theme.accent_hover, pal.row_hover_bg) >= 0.25,
                "{name} connected AI inject button hover bg must stand out on hovered row"
            );
        }
    }

    #[test]
    fn mini_mode_and_full_mode_render_cleanly_in_light_and_dark_themes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_render_regression.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let _ = ingest_text(
            &mut db,
            &mut ra,
            "File: src/app.rs\n```rust\nfn main() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest archive");
        let _ = ingest_text(&mut db, &mut ra, "plain text note".to_string(), &settings)
            .expect("ingest text");
        let items = db.list_item_summaries().expect("list");
        let stats = db.stats().expect("stats");
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.items = items;
        app.stats = stats;
        app.selected_id = app.items.first().map(|it| it.id.clone());

        // 1. Render mini mode (both disconnected and connected) in dark & light themes
        app.mini_mode = true;
        let mut mini_target = Offscreen::new(390.0, 580.0, 1.0).expect("mini offscreen");
        for connected in [false, true] {
            app.bridge_clients = if connected { 1 } else { 0 };
            let mut ctx_dark = Context::new(theme::macos_dark());
            ctx_dark.frame(&mut mini_target, &mut app);
            let mut ctx_light = Context::new(theme::macos_light());
            ctx_light.frame(&mut mini_target, &mut app);
        }

        // 2. Render full mode across Overview / AllItems / Bridge / Preferences nav tabs in dark & light themes
        app.mini_mode = false;
        let mut full_target = Offscreen::new(1020.0, 680.0, 1.0).expect("full offscreen");
        for nav in [
            NavSection::Overview,
            NavSection::AllItems,
            NavSection::Bridge,
            NavSection::Preferences,
        ] {
            app.nav = nav;
            let mut ctx_dark = Context::new(theme::macos_dark());
            ctx_dark.frame(&mut full_target, &mut app);
            let mut ctx_light = Context::new(theme::macos_light());
            ctx_light.frame(&mut full_target, &mut app);
        }
    }

    #[test]
    fn reader_close_to_tray_consumes_pending_hide_in_ui_and_disables_popups_outside() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_close_regression.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let item = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/lib.rs\n```rust\npub fn ok() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let blob_ref = db.get_item_blob_ref(&item.id).unwrap().unwrap();
        let raw_bytes = db.get_blob_by_sha256(&blob_ref.blob_sha256).unwrap();
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        let mut target = Offscreen::new(900.0, 620.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(theme::macos_dark());
        let open_out = ctx.frame(&mut target, &mut app);
        assert!(!open_out.hide_window);

        // Seed active archive cache to verify hiding to tray clears it immediately
        let _ = app
            .archive_cache
            .get_or_load(&blob_ref.blob_sha256, || {
                relay_core::protocol::IndexedZipArchive::new(raw_bytes.clone())
            })
            .expect("seed cache");
        assert_eq!(
            app.archive_cache.cached_sha256().as_deref(),
            Some(blob_ref.blob_sha256.as_str())
        );

        // When pending_hide_to_tray is flagged (e.g. close_requested -> false), next ui() frame
        // must emit hide_window=true immediately and clear archive_cache without waiting for App::update().
        app.pending_hide_to_tray = true;
        let hide_out = ctx.frame(&mut target, &mut app);
        assert!(
            hide_out.hide_window,
            "reader ui() must emit hide_window=true immediately on pending_hide_to_tray"
        );
        assert!(
            !app.pending_hide_to_tray,
            "ui() must consume pending_hide_to_tray immediately"
        );
        assert!(
            app.archive_cache.cached_sha256().is_none(),
            "hiding to tray must evict cached archive immediately"
        );

        // Without tray initialized, close_requested() must allow immediate window close
        assert!(app.close_requested(Window::MAIN));

        // Guard against re-enabling popups_outside(true) which pushed tooltips far to the right
        let src = include_str!("main.rs");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            !prod_src.contains(".popups_outside(true)"),
            "relay-reader must keep popups_outside disabled so tooltips stay anchored inside window"
        );
    }

    #[test]
    fn mini_mode_cold_cache_redaction_toggle_unblocks_and_reblocks_all_export_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("mini_redaction_cold.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_item = match ingest_text(
            &mut db,
            &mut ra,
            format!("AWS_ACCESS_KEY_ID={aws_key}\n"),
            &settings,
        )
        .expect("ingest secret")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored secret item"),
        };
        let clean_item = match ingest_text(
            &mut db,
            &mut ra,
            "clean companion note\n".to_string(),
            &settings,
        )
        .expect("ingest clean")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored clean item"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
        app.bg_started = true;
        app.mini_mode = true;
        assert!(
            app.detail_cache.is_empty(),
            "mini-mode must start with cold detail_cache"
        );
        let secret_summary = app
            .items
            .iter()
            .find(|it| it.id == secret_item.id)
            .expect("secret summary loaded");
        assert!(secret_summary.plain_text_secret_excluded);

        // 1. Before redaction: native copy, single AI export, merge export, and browser push all fail
        assert!(prepare_native_copy_payload(
            &db_path,
            &secret_item.id,
            app.temp_unchecked_overrides
                .get(&secret_item.id)
                .map(|v| v.as_slice()),
            app.redacted_items.contains(&secret_item.id),
        )
        .is_err());
        assert!(native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            std::slice::from_ref(&secret_item.id),
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .is_err());

        // 2. Enable redaction in mini-mode while detail_cache is cold
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
        assert!(app.redacted_items.contains(&secret_item.id));
        assert_eq!(
            app.temp_unchecked_overrides.get(&secret_item.id),
            Some(&Vec::<String>::new())
        );

        // 2a. Native copy succeeds with masked secret
        match prepare_native_copy_payload(
            &db_path,
            &secret_item.id,
            app.temp_unchecked_overrides
                .get(&secret_item.id)
                .map(|v| v.as_slice()),
            app.redacted_items.contains(&secret_item.id),
        )
        .expect("redacted native copy")
        {
            NativeCopyPayload::Text { text, .. } => {
                assert!(text.contains("[REDACTED:AWS_ACCESS_KEY]"));
                assert!(!text.contains(&aws_key));
            }
            _ => panic!("expected text payload"),
        }

        // 2b. Single-item AI export & browser push path succeeds with masked secret
        let single_push = native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            std::slice::from_ref(&secret_item.id),
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .expect("redacted single export/push");
        let single_text = String::from_utf8(single_push.raw_bytes).expect("utf8");
        assert!(single_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(!single_text.contains(&aws_key));

        // 2c. Multi-item merge copy / browser push succeeds with masked secret
        let merged = native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            &[secret_item.id.clone(), clean_item.id.clone()],
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .expect("redacted merge export");
        assert!(!merged.is_plain_text);
        assert_eq!(merged.file_count, 2);

        // 3. Undo redaction in mini-mode restores default exclusion so unredacted exports fail again
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, false);
        assert!(!app.redacted_items.contains(&secret_item.id));
        assert!(!app.temp_unchecked_overrides.contains_key(&secret_item.id));
        assert!(prepare_native_copy_payload(
            &db_path,
            &secret_item.id,
            app.temp_unchecked_overrides
                .get(&secret_item.id)
                .map(|v| v.as_slice()),
            app.redacted_items.contains(&secret_item.id),
        )
        .is_err());
        assert!(native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            std::slice::from_ref(&secret_item.id),
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .is_err());
        // Multi-item merge export [secret, clean] must also be blocked again after undoing redaction.
        let merge_err = native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            &[secret_item.id.clone(), clean_item.id.clone()],
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .expect_err("merge after undo must be blocked while secret item is excluded");
        assert!(
            merge_err.contains("默认排除") || merge_err.contains("一键脱敏"),
            "unexpected merge block error: {merge_err}"
        );

        // 4. Cold -> Warm roundtrip: enable redaction in mini-mode (cold detail_cache),
        // then warm-load detail_cache as when expanding into full-mode inspector, then undo
        // redaction in full-mode inspector -> default exclusion must be restored.
        assert!(app.detail_cache.is_empty());
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
        assert!(app.redacted_items.contains(&secret_item.id));
        assert_eq!(
            app.temp_unchecked_overrides.get(&secret_item.id),
            Some(&Vec::<String>::new())
        );

        let loaded_meta = RelayDb::with_read_only_retry(&db_path, |ro| {
            ro.get_item_meta(&secret_item.id)
        })
        .expect("read db meta")
        .expect("meta exists");
        app.detail_cache.insert(
            secret_item.id.clone(),
            Arc::new(ItemDetail {
                manifest: loaded_meta.manifest,
                default_unchecked: loaded_meta.unchecked_paths,
            }),
        );
        assert!(
            app.effective_unchecked_for(&secret_item.id).is_empty(),
            "while redacted, warm inspector must see empty effective unchecked list"
        );

        // Now undo redaction from warm inspector
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, false);
        assert!(!app.redacted_items.contains(&secret_item.id));
        assert!(!app.temp_unchecked_overrides.contains_key(&secret_item.id));
        assert!(
            !app.effective_unchecked_for(&secret_item.id).is_empty(),
            "undoing cold-enabled redaction after warm load must restore DB unchecked_paths"
        );
        assert!(prepare_native_copy_payload(
            &db_path,
            &secret_item.id,
            app.temp_unchecked_overrides
                .get(&secret_item.id)
                .map(|v| v.as_slice()),
            app.redacted_items.contains(&secret_item.id),
        )
        .is_err());

        // 5. Read-only DB invariant: relay.db still has original unchecked_paths intact
        let db_meta = RelayDb::with_read_only_retry(&db_path, |ro| {
            ro.get_item_meta(&secret_item.id)
        })
        .expect("read db")
        .expect("meta exists");
        assert!(is_plain_text_excluded(&db_meta));
    }

    #[test]
    fn mini_mode_row_expand_and_multipart_expand_switch_nav_to_item_view() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("mini_expand_nav.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let text_item = match ingest_text(&mut db, &mut ra, "hello mini row\n".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;

        // 1. Clicking a row in mini-mode from Overview / Bridge / Preferences exits mini-mode,
        // switches to AllItems, selects the item, and starts loading its inspector detail.
        for start_nav in [
            NavSection::Overview,
            NavSection::Bridge,
            NavSection::Preferences,
            NavSection::Archives, // text item doesn't match Archives filter
        ] {
            app.mini_mode = true;
            app.nav = start_nav;
            app.selected_id = None;
            app.detail_loading_id = None;
            app.expand_to_item_inspector(text_item.id.clone());
            assert!(!app.mini_mode, "row click must exit mini_mode");
            assert_eq!(
                app.nav,
                NavSection::AllItems,
                "row click from {start_nav:?} must switch to AllItems"
            );
            assert_eq!(app.selected_id.as_deref(), Some(text_item.id.as_str()));
            assert_eq!(
                app.detail_loading_id.as_deref(),
                Some(text_item.id.as_str())
            );
        }

        // 2. Expanding mini-mode while multipart is active switches non-item nav to AllItems
        let mut copied = HashSet::new();
        copied.insert(0);
        app.multipart = Some(MultipartState {
            archive_name: "large-repo.zip".to_string(),
            parts: vec!["p1".into(), "p2".into(), "p3".into()],
            copied_parts: copied,
            last_copied_idx: 0,
        });
        for start_nav in [
            NavSection::Overview,
            NavSection::Bridge,
            NavSection::Preferences,
        ] {
            app.mini_mode = true;
            app.nav = start_nav;
            app.set_mini_mode(false);
            assert!(!app.mini_mode);
            assert_eq!(
                app.nav,
                NavSection::AllItems,
                "expanding with active multipart from {start_nav:?} must switch to AllItems"
            );
        }

        // 3. Expanding without multipart preserves Overview nav
        app.multipart = None;
        app.mini_mode = true;
        app.nav = NavSection::Overview;
        app.set_mini_mode(false);
        assert_eq!(app.nav, NavSection::Overview);

        // 4. next_multipart_index picks the next uncopied part
        let mut copied2 = HashSet::new();
        copied2.insert(0);
        copied2.insert(1);
        let mp = MultipartState {
            archive_name: "demo.zip".to_string(),
            parts: vec!["p1".into(), "p2".into(), "p3".into(), "p4".into()],
            copied_parts: copied2,
            last_copied_idx: 1,
        };
        assert_eq!(ClipRelayReaderApp::next_multipart_index(&mp), 2);

        // 5. mini_multipart_window bounds visible parts to at most 10 (2 rows of 5) around focus
        assert_eq!(ClipRelayReaderApp::mini_multipart_window(8, 0, 10), 0..8);
        assert_eq!(ClipRelayReaderApp::mini_multipart_window(10, 9, 10), 0..10);
        assert_eq!(ClipRelayReaderApp::mini_multipart_window(40, 0, 10), 0..10);
        assert_eq!(ClipRelayReaderApp::mini_multipart_window(40, 15, 10), 10..20);
        assert_eq!(ClipRelayReaderApp::mini_multipart_window(40, 39, 10), 30..40);
    }

    #[test]
    fn mini_mode_renders_secret_controls_multipart_bar_and_busy_footer_at_320px_min_width() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("mini_320_render.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_item = match ingest_text(
            &mut db,
            &mut ra,
            format!("PROD_AWS_KEY={aws_key}\n"),
            &settings,
        )
        .expect("ingest secret")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let _ = ingest_text(
            &mut db,
            &mut ra,
            "File: src/main.rs\n```rust\nfn main() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest archive");
        let _ = ingest_text(&mut db, &mut ra, "Regular plain note\n".to_string(), &settings)
            .expect("ingest clean");
        db.prepare_clean_close();
        drop(db);

        // Verify opaque redaction shield button colors and contrast against row_hover_bg in both themes
        for (name, theme) in [("light", theme::macos_light()), ("dark", theme::macos_dark())] {
            let pal = MacPalette::for_theme(&theme);
            for (label, c) in [
                ("pill_danger_bg", pal.pill_danger_bg),
                ("pill_danger_border", pal.pill_danger_border),
                ("pill_danger_fg", pal.pill_danger_fg),
                ("pill_ok_bg", pal.pill_ok_bg),
                ("pill_ok_border", pal.pill_ok_border),
                ("pill_ok_fg", pal.pill_ok_fg),
                ("nav_active_bg", pal.nav_active_bg),
                ("card_bg", pal.card_bg),
            ] {
                assert!(c.a >= 0.99, "{name} {label} must be opaque");
            }
            assert!(
                color_dist(pal.pill_danger_bg, pal.row_hover_bg) >= 0.04,
                "{name} unredacted shield bg must stay distinct from hovered row"
            );
            assert!(
                color_dist(pal.pill_danger_border, pal.row_hover_bg) >= 0.12,
                "{name} unredacted shield hover bg/border must not blend into hovered row"
            );
            assert!(
                color_dist(pal.pill_danger_fg, pal.row_hover_bg) >= 0.25,
                "{name} unredacted shield hover border/icon must stand out on hovered row"
            );
            assert!(
                color_dist(pal.pill_ok_bg, pal.row_hover_bg) >= 0.04,
                "{name} redacted shield bg must stay distinct from hovered row"
            );
            assert!(
                color_dist(pal.pill_ok_border, pal.row_hover_bg) >= 0.12,
                "{name} redacted shield hover bg/border must not blend into hovered row"
            );
            assert!(
                color_dist(pal.pill_ok_fg, pal.row_hover_bg) >= 0.25,
                "{name} redacted shield hover border/icon must stand out on hovered row"
            );
        }

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.mini_mode = true;
        app.bridge_clients = 1;
        app.busy_count = 1;
        app.status_text = "正在导出大归档…".to_string();
        let mut copied = HashSet::new();
        for idx in 0..12 {
            copied.insert(idx);
        }
        app.multipart = Some(MultipartState {
            archive_name: "clip-relay-workspace-archive.zip".to_string(),
            parts: (1..=36).map(|i| format!("part-{i}")).collect(),
            copied_parts: copied,
            last_copied_idx: 11,
        });

        let dump = std::env::var_os("CLIP_RELAY_DUMP_SCREENSHOTS").is_some();
        let dump_dir = std::env::temp_dir();
        let save_png = |target: &Offscreen, filename: &str| {
            let path = dump_dir.join(filename);
            let snap = target.snapshot();
            let mut rgba = Vec::with_capacity((snap.width * snap.height * 4) as usize);
            for &px in &snap.pixels {
                let r = ((px >> 16) & 0xff) as u8;
                let g = ((px >> 8) & 0xff) as u8;
                let b = (px & 0xff) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
            image::save_buffer(
                &path,
                &rgba,
                snap.width,
                snap.height,
                image::ColorType::Rgba8,
            )
            .expect("save screenshot png");
        };

        // Render at minimum width 320x420 (and Comfort font scale) to verify no overflow or list starvation
        let mut target_320 = Offscreen::new(320.0, 460.0, 1.0).expect("320 offscreen");
        let mut ctx_light = Context::new(theme::macos_light_for(theme::FontScalePreset::Comfort));
        let mut ctx_dark = Context::new(theme::macos_dark_for(theme::FontScalePreset::Comfort));
        ctx_light.frame(&mut target_320, &mut app);
        if dump {
            save_png(&target_320, "mini_mode_320_light_unredacted.png");
        }
        ctx_dark.frame(&mut target_320, &mut app);
        if dump {
            save_png(&target_320, "mini_mode_320_dark_unredacted.png");
        }

        // Toggle redaction on secret item and render again at 390x580
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
        let mut target_390 = Offscreen::new(390.0, 580.0, 1.0).expect("390 offscreen");
        let mut ctx_light_std = Context::new(theme::macos_light());
        let mut ctx_dark_std = Context::new(theme::macos_dark());
        ctx_light_std.frame(&mut target_390, &mut app);
        if dump {
            save_png(&target_390, "mini_mode_390_light_redacted.png");
        }
        ctx_dark_std.frame(&mut target_390, &mut app);
        if dump {
            save_png(&target_390, "mini_mode_390_dark_redacted.png");
        }
    }

    fn wait_until_reader_idle(app: &mut ClipRelayReaderApp) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.busy_count > 0 && Instant::now() < deadline {
            app.drain_events();
            if app.busy_count > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        app.drain_events();
        assert_eq!(app.busy_count, 0, "async reader task timed out");
    }

    #[test]
    fn keyboard_list_navigation_and_actions_in_full_and_mini_mode() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_keyboard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let _ = ingest_text(&mut db, &mut ra, "first plain text entry".to_string(), &settings)
            .expect("ingest text 1");
        std::thread::sleep(Duration::from_millis(5));
        let bc = "File: src/lib.rs\n```rust\npub fn hi() {}\n```\n";
        let _ = ingest_text(&mut db, &mut ra, bc.to_string(), &settings).expect("ingest code");
        std::thread::sleep(Duration::from_millis(5));
        let _ = ingest_text(&mut db, &mut ra, "third plain text entry".to_string(), &settings)
            .expect("ingest text 3");
        db.prepare_clean_close();
        drop(db);

        let clip_sink = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.test_clipboard_sink = Some(Arc::clone(&clip_sink));
        app.nav = NavSection::AllItems;
        assert_eq!(app.items.len(), 3);
        let id0 = app.items[0].id.clone();
        let id1 = app.items[1].id.clone();
        let id2 = app.items[2].id.clone();
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

        let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx.frame(&mut target, &mut app);

        // ArrowDown -> id1, ArrowDown -> id2, ArrowDown clamps at id2
        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
        assert!(!app.scroll_to_selected, "scroll_to_selected consumed during settle pass");

        // Direct step_selection sets scroll_to_selected, which the next frame consumes via ui.scroll_to_row
        app.step_selection(ListNavStep::Down);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
        assert!(app.scroll_to_selected);
        ctx.frame(&mut target, &mut app);
        assert!(!app.scroll_to_selected);

        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));

        // Home -> id0, End -> id2, Up -> id1
        ctx.input.push_key(Key::Home);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

        ctx.input.push_key(Key::End);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));

        ctx.input.push_key(Key::Up);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));

        // Absent selected_id fallback: Down -> first, Up -> last
        app.selected_id = None;
        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

        app.selected_id = None;
        ctx.input.push_key(Key::Up);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));

        // Space toggles checked_ids; Escape clears checked_ids
        ctx.input.push_key(Key::Space);
        ctx.frame(&mut target, &mut app);
        assert!(app.checked_ids.contains(&id2));
        ctx.input.push_key(Key::Space);
        ctx.frame(&mut target, &mut app);
        assert!(!app.checked_ids.contains(&id2));
        ctx.input.push_key(Key::Space);
        ctx.frame(&mut target, &mut app);
        assert!(app.checked_ids.contains(&id2));
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(app.checked_ids.is_empty());

        // Full-mode Enter triggers copy_for_ai into test clipboard sink (no OS clipboard pollution)
        wait_until_reader_idle(&mut app);
        clip_sink.lock().unwrap().clear();
        app.status_text.clear();
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(!app.status_is_error, "unexpected error: {:?}", app.status_text);
        assert_eq!(clip_sink.lock().unwrap().len(), 1);
        assert!(clip_sink.lock().unwrap()[0].contains("first plain text entry"));

        // Full-mode Ctrl+Enter triggers send_to_browser (sets bridge status when pipe_server is None)
        app.status_text.clear();
        ctx.input.push_shortcut(Shortcut::command(Key::Enter));
        ctx.frame(&mut target, &mut app);
        assert!(
            app.status_text.contains("本地桥接服务尚未就绪"),
            "Expected bridge status, got {:?}",
            app.status_text
        );

        // Focus search input via Ctrl+F: Up/Down/Enter/Ctrl+Enter work, Space/Home/End do not hijack
        ctx.input.push_shortcut(Shortcut::command('f'));
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app); // focus applied to search text_input

        app.selected_id = Some(id0.clone());
        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));

        ctx.input.push_key(Key::Space);
        ctx.frame(&mut target, &mut app);
        assert!(app.checked_ids.is_empty(), "Space in search input must not toggle selection");

        ctx.input.push_key(Key::End);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()), "End in search input must not jump list");

        // Enter while search query changed before debounce returns must clear stale search_match_ids
        // and export the newly matched item rather than the stale match.
        clip_sink.lock().unwrap().clear();
        app.search_match_ids = Some([id0.clone()].into_iter().collect());
        app.search_query = "first plain".to_string();
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        wait_until_reader_idle(&mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
        assert_eq!(clip_sink.lock().unwrap().len(), 1);
        assert!(clip_sink.lock().unwrap()[0].contains("first plain text entry"));

        // Ctrl+Enter while search input is focused still dispatches send_to_browser (not plain Enter)
        clip_sink.lock().unwrap().clear();
        app.status_text.clear();
        ctx.input.push_shortcut(Shortcut::command(Key::Enter));
        ctx.frame(&mut target, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(
            app.status_text.contains("本地桥接服务尚未就绪"),
            "Expected bridge status on Ctrl+Enter in search input, got {:?}",
            app.status_text
        );
        assert!(
            clip_sink.lock().unwrap().is_empty(),
            "Ctrl+Enter must not also fire plain Enter copy"
        );

        // Non-item views (Bridge, Overview, Preferences) ignore list shortcuts
        app.search_query.clear();
        app.nav = NavSection::Bridge;
        app.selected_id = Some(id0.clone());
        let mut ctx_bridge = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx_bridge.frame(&mut target, &mut app);
        ctx_bridge.input.push_key(Key::Down);
        ctx_bridge.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

        // Empty filtered list safely no-ops (even with stale search_match_ids)
        app.nav = NavSection::AllItems;
        app.search_match_ids = Some([id0.clone()].into_iter().collect());
        app.search_query = "___no_matching_item___".to_string();
        let mut ctx_empty = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx_empty.frame(&mut target, &mut app);
        wait_until_reader_idle(&mut app);
        clip_sink.lock().unwrap().clear();
        app.status_text.clear();
        for key in [Key::Down, Key::Up, Key::Home, Key::End, Key::Space, Key::Enter] {
            ctx_empty.input.push_key(key);
            ctx_empty.frame(&mut target, &mut app);
        }
        wait_until_reader_idle(&mut app);
        assert!(app.checked_ids.is_empty());
        assert!(clip_sink.lock().unwrap().is_empty());
        assert!(!app.status_text.contains("本地桥接服务尚未就绪"));

        // Mini-mode navigation, Space, Enter (native text vs archive AI copy), and Ctrl+Enter
        app.search_query.clear();
        app.mini_mode = true;
        app.selected_id = Some(id0.clone());
        let mut target_mini = Offscreen::new(390.0, 580.0, 1.0).expect("mini offscreen");
        let mut ctx_mini = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx_mini.frame(&mut target_mini, &mut app);

        // Navigate down to code item (id1) and verify Enter triggers AI copy
        app.step_selection(ListNavStep::Down);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
        assert!(app.scroll_to_selected);

        wait_until_reader_idle(&mut app);
        clip_sink.lock().unwrap().clear();
        app.status_text.clear();
        ctx_mini.input.push_key(Key::Enter);
        ctx_mini.frame(&mut target_mini, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(!app.scroll_to_selected, "scroll_to_selected consumed by mini list");
        assert!(!app.status_is_error, "unexpected error: {:?}", app.status_text);
        assert_eq!(clip_sink.lock().unwrap().len(), 1);
        assert!(
            clip_sink.lock().unwrap()[0].contains("<<<CLIP-RELAY-ARCHIVE-V1>>>"),
            "expected CLIP-RELAY-ARCHIVE-V1 payload, got {:?}",
            clip_sink.lock().unwrap()[0]
        );

        // Navigate to text item (id2) and verify Enter triggers native copy
        ctx_mini.input.push_key(Key::Down);
        ctx_mini.frame(&mut target_mini, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
        wait_until_reader_idle(&mut app);
        clip_sink.lock().unwrap().clear();
        app.status_text.clear();
        ctx_mini.input.push_key(Key::Enter);
        ctx_mini.frame(&mut target_mini, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(!app.status_is_error, "unexpected error: {:?}", app.status_text);
        assert_eq!(
            clip_sink.lock().unwrap().as_slice(),
            &["first plain text entry".to_string()]
        );

        // Space and Ctrl+Enter in mini-mode
        ctx_mini.input.push_key(Key::Space);
        ctx_mini.frame(&mut target_mini, &mut app);
        assert!(app.checked_ids.contains(&id2));

        app.status_text.clear();
        ctx_mini.input.push_shortcut(Shortcut::command(Key::Enter));
        ctx_mini.frame(&mut target_mini, &mut app);
        assert!(
            app.status_text.contains("本地桥接服务尚未就绪"),
            "Expected bridge status in mini-mode Ctrl+Enter, got {:?}",
            app.status_text
        );
    }

    #[test]
    fn mini_mode_enter_blocks_secret_plain_text_and_allows_after_redaction() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_mini_secret_enter.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_text = format!("AWS_ACCESS_KEY_ID={aws_key}\n");
        let secret_item = match ingest_text(&mut db, &mut ra, secret_text, &settings)
            .expect("ingest secret text")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored secret item"),
        };
        db.prepare_clean_close();
        drop(db);

        let clip_sink = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.mini_mode = true;
        app.test_clipboard_sink = Some(Arc::clone(&clip_sink));
        app.selected_id = Some(secret_item.id.clone());

        let mut target_mini = Offscreen::new(390.0, 580.0, 1.0).expect("mini offscreen");
        let mut ctx_mini = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx_mini.frame(&mut target_mini, &mut app);

        // 1. Before redaction: pressing Enter in mini-mode must be blocked by secret guard
        app.status_text.clear();
        app.status_is_error = false;
        ctx_mini.input.push_key(Key::Enter);
        ctx_mini.frame(&mut target_mini, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(
            app.status_is_error,
            "Enter on unredacted secret plain text in mini-mode must fail, got status={:?}",
            app.status_text
        );
        assert!(
            app.status_text.contains("默认排除") || app.status_text.contains("一键脱敏"),
            "unexpected secret block status: {:?}",
            app.status_text
        );
        assert!(
            clip_sink.lock().unwrap().is_empty(),
            "blocked secret item must never be written to clipboard"
        );

        // 2. Enable one-click redaction: pressing Enter in mini-mode must succeed with redacted text
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
        app.status_text.clear();
        app.status_is_error = false;
        ctx_mini.input.push_key(Key::Enter);
        ctx_mini.frame(&mut target_mini, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(
            !app.status_is_error,
            "Enter after enabling redaction must succeed, got status={:?}",
            app.status_text
        );
        {
            let captured = clip_sink.lock().unwrap();
            assert_eq!(captured.len(), 1);
            assert!(
                captured[0].contains("[REDACTED:AWS_ACCESS_KEY]"),
                "expected redacted placeholder, got {:?}",
                captured[0]
            );
            assert!(
                !captured[0].contains(&aws_key),
                "raw secret must not appear in redacted clipboard output"
            );
        }

        // 3. Undo redaction: pressing Enter in mini-mode must block again
        app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, false);
        app.status_text.clear();
        app.status_is_error = false;
        ctx_mini.input.push_key(Key::Enter);
        ctx_mini.frame(&mut target_mini, &mut app);
        wait_until_reader_idle(&mut app);
        assert!(app.status_is_error, "Enter after undoing redaction must be blocked again");
        assert_eq!(
            clip_sink.lock().unwrap().len(),
            1,
            "blocked Enter after undoing redaction must not write to clipboard"
        );
    }

    #[test]
    fn plain_text_override_and_batch_combo_redaction_preserve_read_only_db() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_override_batch_redact.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let aws_key_1 = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let aws_key_2 = ["AKIA", "1A2B3C4D5E6F7G8H"].concat();
        let text_1 = format!("export AWS_ACCESS_KEY_ID={aws_key_1}\n");
        let text_2 = format!("export BACKUP_KEY={aws_key_2}\n");

        let secret_1 = match ingest_text(&mut db, &mut ra, text_1.clone(), &settings)
            .expect("ingest secret 1")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let secret_2 = match ingest_text(&mut db, &mut ra, text_2.clone(), &settings)
            .expect("ingest secret 2")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let clean = match ingest_text(
            &mut db,
            &mut ra,
            "clean reader note\n".to_string(),
            &settings,
        )
        .expect("ingest clean")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
        app.bg_started = true;
        app.checked_ids.insert(secret_1.id.clone());
        app.checked_ids.insert(secret_2.id.clone());
        app.checked_ids.insert(clean.id.clone());

        // 1. Both secret plain-text items are reported as blocked in multi-select
        let blocked = app.blocked_checked_plain_text_ids();
        assert_eq!(blocked.len(), 2);
        assert!(blocked.contains(&secret_1.id));
        assert!(blocked.contains(&secret_2.id));

        // Default native copy fails with both recovery paths mentioned
        let copy_err = prepare_native_copy_payload(
            &db_path,
            &secret_1.id,
            app.temp_unchecked_overrides
                .get(&secret_1.id)
                .map(Vec::as_slice),
            app.redacted_items.contains(&secret_1.id),
        )
        .err()
        .expect("blocked native copy must fail");
        assert!(copy_err.contains("一键脱敏") && copy_err.contains("允许原样导出"));

        // 2. Enable session-only plain-text override on secret_1 -> native copy, save, AI copy, browser send succeed UNREDACTED
        app.apply_plain_text_override_toggle(&secret_1.id, true);
        assert!(app.plain_text_override_items.contains(&secret_1.id));
        assert!(!app.redacted_items.contains(&secret_1.id));
        assert_eq!(
            app.temp_unchecked_overrides.get(&secret_1.id),
            Some(&Vec::<String>::new())
        );
        assert_eq!(app.blocked_checked_plain_text_ids(), vec![secret_2.id.clone()]);

        // Native copy succeeds unredacted
        match prepare_native_copy_payload(
            &db_path,
            &secret_1.id,
            app.temp_unchecked_overrides
                .get(&secret_1.id)
                .map(Vec::as_slice),
            app.redacted_items.contains(&secret_1.id),
        )
        .expect("overridden native copy must succeed")
        {
            NativeCopyPayload::Text { text, .. } => assert_eq!(text, text_1),
            _ => panic!("expected Text payload"),
        }

        // Save As succeeds unredacted
        let save_target = tmp.path().join("reader_overridden.txt");
        let (mut meta_for_save, raw_for_save) = RelayDb::with_read_only_retry(&db_path, |db| {
            let mut meta = db.get_item_meta(&secret_1.id)?.unwrap();
            if let Some(ov) = app.temp_unchecked_overrides.get(&secret_1.id) {
                meta.unchecked_paths = ov.clone();
            }
            let raw = db.get_item_bytes(&secret_1.id)?;
            Ok((meta, raw))
        })
        .expect("read-only load");
        save_item_bytes_to_disk(&meta_for_save, raw_for_save.clone(), &save_target)
            .expect("overridden save must succeed");
        assert_eq!(
            std::fs::read_to_string(&save_target).expect("read saved"),
            text_1
        );

        // Browser send (native_host::prepare_export_bytes_with_shutdown) succeeds unredacted
        let browser_raw = native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            std::slice::from_ref(&secret_1.id),
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .expect("overridden browser send must succeed");
        assert!(browser_raw.is_plain_text);
        assert_eq!(String::from_utf8(browser_raw.raw_bytes).unwrap(), text_1);

        // AI copy payload succeeds unredacted
        meta_for_save.unchecked_paths = app
            .temp_unchecked_overrides
            .get(&secret_1.id)
            .cloned()
            .unwrap_or_default();
        let ai_payload = build_outbound_payload_from_loaded(
            vec![LoadedRelayItem {
                meta: meta_for_save,
                raw_bytes: raw_for_save,
            }],
            6 * 1024 * 1024,
            500,
        )
        .expect("overridden AI copy must succeed");
        assert_eq!(ai_payload.parts, vec![text_1.clone()]);

        // 3. Mutual exclusion: enabling redaction clears override; enabling override clears redaction; restore-block re-blocks
        app.apply_redaction_toggle(&secret_1.id, ItemKind::Text, true);
        assert!(app.redacted_items.contains(&secret_1.id));
        assert!(!app.plain_text_override_items.contains(&secret_1.id));

        app.apply_plain_text_override_toggle(&secret_1.id, true);
        assert!(app.plain_text_override_items.contains(&secret_1.id));
        assert!(!app.redacted_items.contains(&secret_1.id));

        app.apply_plain_text_override_toggle(&secret_1.id, false);
        assert!(!app.plain_text_override_items.contains(&secret_1.id));
        assert!(!app.temp_unchecked_overrides.contains_key(&secret_1.id));
        assert!(prepare_native_copy_payload(
            &db_path,
            &secret_1.id,
            app.temp_unchecked_overrides
                .get(&secret_1.id)
                .map(Vec::as_slice),
            app.redacted_items.contains(&secret_1.id),
        )
        .is_err());

        // 4. Batch redact unblocks all checked secret plain-text items without auto-overriding
        let to_batch = app.blocked_checked_plain_text_ids();
        assert_eq!(to_batch.len(), 2);
        let batch_count = app.batch_redact_plain_text_items(&to_batch);
        assert_eq!(batch_count, 2);
        assert!(app.blocked_checked_plain_text_ids().is_empty());
        assert!(app.plain_text_override_items.is_empty());
        assert!(app.redacted_items.contains(&secret_1.id));
        assert!(app.redacted_items.contains(&secret_2.id));

        let combo_raw = native_host::prepare_export_bytes_with_shutdown(
            &db_path,
            &[secret_1.id.clone(), secret_2.id.clone(), clean.id.clone()],
            &app.temp_unchecked_overrides,
            &app.redacted_items,
            false,
            false,
            500,
            None,
        )
        .expect("batch-redacted combo export must succeed");
        assert!(!combo_raw.is_plain_text);
        let entries =
            relay_core::protocol::extract_all_zip_entries(&combo_raw.raw_bytes).expect("unzip");
        let combined_text: String = entries
            .iter()
            .map(|e| String::from_utf8_lossy(&e.bytes).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(combined_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(!combined_text.contains(&aws_key_1));
        assert!(!combined_text.contains(&aws_key_2));

        // 5. relay.db remains strictly untouched (default excluded)
        RelayDb::with_read_only_retry(&db_path, |db| {
            for id in [&secret_1.id, &secret_2.id] {
                let db_meta = db.get_item_meta(id)?.unwrap();
                assert!(is_plain_text_excluded(&db_meta));
            }
            Ok(())
        })
        .expect("verify db untouched");

        // 6. Snapshot eviction and DB switch clean up plain_text_override_items
        app.apply_plain_text_override_toggle(&secret_1.id, true);
        app.apply_plain_text_override_toggle(&secret_2.id, true);
        let kept_items: Vec<RelayItemSummary> = app
            .items
            .iter()
            .filter(|it| it.id != secret_2.id)
            .cloned()
            .collect();
        app.tx
            .send(ReaderEvent::SnapshotLoaded {
                db_path: db_path.clone(),
                items: kept_items,
                stats: app.stats.clone(),
                excluded_apps: app.excluded_apps.clone(),
                fingerprint: app.last_fingerprint.clone(),
                broadcast_to_browser: false,
                silent: true,
            })
            .expect("send snapshot");
        app.drain_events();
        assert!(app.plain_text_override_items.contains(&secret_1.id));
        assert!(!app.plain_text_override_items.contains(&secret_2.id));

        let other_db = tmp.path().join("other.db");
        app.switch_db_path(other_db, false);
        assert!(app.plain_text_override_items.is_empty());
    }

    #[test]
    fn plain_text_override_and_batch_redact_ignore_non_text_archives() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_archive_guard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let settings = RelaySettings::default();
        let src_dir = tmp.path().join("proj");
        std::fs::create_dir_all(&src_dir).expect("mkdir");
        std::fs::write(src_dir.join(".env"), "API_KEY=secret\n").expect("write .env");
        std::fs::write(src_dir.join("main.rs"), "fn main() {}\n").expect("write main.rs");

        let (archive_item, _) =
            relay_core::ingest::ingest_paths(&mut db, &[src_dir], &settings).expect("ingest dir");
        assert_ne!(archive_item.kind, ItemKind::Text);
        assert!(
            archive_item
                .unchecked_paths
                .iter()
                .any(|p| p.ends_with(".env")),
            ".env must be default excluded in archive"
        );
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
        app.bg_started = true;

        // Non-UI callers passing an archive ID must not clear .env exclusions
        app.apply_plain_text_override_toggle(&archive_item.id, true);
        assert!(!app.plain_text_override_items.contains(&archive_item.id));
        assert!(!app.temp_unchecked_overrides.contains_key(&archive_item.id));

        let batch_count =
            app.batch_redact_plain_text_items(std::slice::from_ref(&archive_item.id));
        assert_eq!(batch_count, 0);
        assert!(!app.redacted_items.contains(&archive_item.id));
        assert!(!app.temp_unchecked_overrides.contains_key(&archive_item.id));

        // Even with custom temp_unchecked_overrides on an archive, disable toggle is a no-op
        app.temp_unchecked_overrides.insert(
            archive_item.id.clone(),
            archive_item.unchecked_paths.clone(),
        );
        app.apply_plain_text_override_toggle(&archive_item.id, false);
        assert_eq!(
            app.temp_unchecked_overrides.get(&archive_item.id),
            Some(&archive_item.unchecked_paths)
        );
    }

    #[test]
    fn renders_plain_text_override_and_batch_redaction_in_full_and_mini_modes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_override_batch_ui.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let secret_item = match ingest_text(
            &mut db,
            &mut ra,
            format!("export AWS_ACCESS_KEY_ID={aws_key}\n"),
            &settings,
        )
        .expect("ingest secret")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let clean_item = match ingest_text(&mut db, &mut ra, "Clean note\n".to_string(), &settings)
            .expect("ingest clean")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.nav = NavSection::AllItems;
        app.selected_id = Some(secret_item.id.clone());
        app.checked_ids.insert(secret_item.id.clone());
        app.checked_ids.insert(clean_item.id.clone());
        app.detail_cache.insert(
            secret_item.id.clone(),
            Arc::new(ItemDetail {
                manifest: secret_item.manifest.clone(),
                default_unchecked: secret_item.unchecked_paths.clone(),
            }),
        );
        let preview_text = format!("export AWS_ACCESS_KEY_ID={aws_key}\n");
        let preview_len = preview_text.len();
        app.active_preview = Some(PreviewLoaded {
            seq: app.preview_seq,
            item_id: secret_item.id.clone(),
            entry_path: "text".to_string(),
            is_image: false,
            is_binary: false,
            truncated: false,
            lang: "txt".to_string(),
            mime: "text/plain".to_string(),
            text: preview_text,
            bitmap: None,
            byte_len: preview_len,
        });

        let dump = std::env::var_os("CLIP_RELAY_DUMP_SCREENSHOTS").is_some();
        let save_png = |target: &Offscreen, name: &str| {
            let snap = target.snapshot();
            let mut rgba = Vec::with_capacity((snap.width * snap.height * 4) as usize);
            for &px in &snap.pixels {
                let r = ((px >> 16) & 0xff) as u8;
                let g = ((px >> 8) & 0xff) as u8;
                let b = (px & 0xff) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
            image::save_buffer(
                format!("/tmp/{name}"),
                &rgba,
                snap.width,
                snap.height,
                image::ColorType::Rgba8,
            )
            .expect("save screenshot png");
        };

        let mut full_target = Offscreen::new(1120.0, 680.0, 1.0).expect("full offscreen");
        let mut ctx_light = Context::new(theme::macos_light());
        let mut ctx_dark = Context::new(theme::macos_dark());

        // 1. Full mode: blocked single banner + multi-select blocked toolbar
        ctx_light.frame(&mut full_target, &mut app);
        if dump {
            save_png(&full_target, "reader_full_blocked_light.png");
        }

        // 2. Full mode: active override amber banner
        app.apply_plain_text_override_toggle(&secret_item.id, true);
        ctx_light.frame(&mut full_target, &mut app);
        if dump {
            save_png(&full_target, "reader_full_overridden_light.png");
        }
        ctx_dark.frame(&mut full_target, &mut app);
        if dump {
            save_png(&full_target, "reader_full_overridden_dark.png");
        }

        // 3. Mini mode: blocked multi-select bar + 3-button row (390px and 320px)
        app.apply_plain_text_override_toggle(&secret_item.id, false);
        app.mini_mode = true;
        let mut mini_390 = Offscreen::new(390.0, 560.0, 1.0).expect("390 offscreen");
        ctx_light.frame(&mut mini_390, &mut app);
        if dump {
            save_png(&mini_390, "reader_mini_blocked_390_light.png");
        }
        let mut mini_320 = Offscreen::new(320.0, 480.0, 1.0).expect("320 offscreen");
        ctx_dark.frame(&mut mini_320, &mut app);
        if dump {
            save_png(&mini_320, "reader_mini_blocked_320_dark.png");
        }

        // 4. Mini mode: item overridden from full view shows amber Lock restore-block button (3 buttons)
        app.apply_plain_text_override_toggle(&secret_item.id, true);
        ctx_light.frame(&mut mini_320, &mut app);
        if dump {
            save_png(&mini_320, "reader_mini_overridden_320_light.png");
        }
        ctx_dark.frame(&mut mini_320, &mut app);
        if dump {
            save_png(&mini_320, "reader_mini_overridden_320_dark.png");
        }
    }

    #[test]
    fn global_hotkey_preferences_ui_suspends_app_shortcuts_and_renders_offscreen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_hotkey_ui.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.nav = NavSection::Preferences;
        assert!(app.hotkey_enabled);
        assert_eq!(app.hotkey_input, DEFAULT_READER_HOTKEY);
        assert_eq!(
            app.config.global_hotkey.as_deref(),
            Some(DEFAULT_READER_HOTKEY)
        );

        let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
        let mut ctx_light = Context::new(theme::macos_light());
        let mut ctx_dark = Context::new(theme::macos_dark());

        // While recording a hotkey in Preferences, Ctrl+Shift+M must be captured as the new hotkey
        // and must NOT toggle mini_mode (focused-only shortcuts are suspended via hotkey_recording_this_frame).
        app.ensure_hotkey_manager();
        app.set_hotkey_recording(true);
        assert!(app.hotkey_manager.as_ref().unwrap().is_suspended());
        ctx_light.input.push_shortcut(Shortcut {
            mods: cpui::Mods {
                ctrl: true,
                alt: false,
                shift: true,
                cmd: false,
            },
            key: cpui::KeyCode::Char('m'),
        });
        ctx_light.frame(&mut target, &mut app);
        assert!(!app.mini_mode, "recording hotkey must suspend Ctrl+Shift+M");
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert_eq!(app.hotkey_input, "Ctrl+Shift+M");
        assert_eq!(app.config.global_hotkey.as_deref(), Some("Ctrl+Shift+M"));

        // Bare Enter while recording must not exit recording; sets missing-modifier error
        app.set_hotkey_recording(true);
        ctx_light.input.push_key(Key::Enter);
        ctx_light.frame(&mut target, &mut app);
        assert!(
            app.hotkey_recording,
            "bare Enter must not deactivate recording"
        );
        assert!(app.hotkey_error.is_some());

        // Prior error (e.g. Alt+F4 system-reserved) followed by bare Enter must refresh to MissingModifier
        ctx_light.input.push_shortcut(Shortcut {
            mods: cpui::Mods {
                ctrl: false,
                alt: true,
                shift: false,
                cmd: false,
            },
            key: cpui::KeyCode::Named(Key::F4),
        });
        ctx_light.frame(&mut target, &mut app);
        assert!(app.hotkey_recording);
        assert!(app
            .hotkey_error
            .as_deref()
            .unwrap_or("")
            .contains("系统保留"));
        ctx_light.input.push_key(Key::Enter);
        ctx_light.frame(&mut target, &mut app);
        assert!(app.hotkey_recording);
        assert_eq!(
            app.hotkey_error.as_deref(),
            Some(HotkeyParseError::MissingModifier.to_string().as_str()),
            "bare Enter after prior error must refresh to MissingModifier"
        );

        // Escape cancel after a validation error clears error and unconditionally resyncs hotkey_status
        app.hotkey_status = HotkeyStatus::Disabled;
        ctx_light.input.push_key(Key::Escape);
        ctx_light.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert!(app.hotkey_error.is_none());
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert_eq!(
            &app.hotkey_status,
            app.hotkey_manager.as_ref().unwrap().status(),
            "Escape cancel must resync hotkey_status from manager"
        );

        // Switching away from Preferences while hotkey_error is Some resets recording,
        // restores suspended global hotkey, and unconditionally resyncs hotkey_status.
        app.set_hotkey_recording(true);
        app.hotkey_error = Some("validation error".to_string());
        app.hotkey_status = HotkeyStatus::Disabled;
        app.nav = NavSection::AllItems;
        ctx_light.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert_eq!(
            &app.hotkey_status,
            app.hotkey_manager.as_ref().unwrap().status(),
            "exiting recording with hotkey_error=Some must still resync hotkey_status"
        );
        app.nav = NavSection::Preferences;

        // apply_hotkey_input_text failure while recording must exit recording and unsuspend manager
        app.set_hotkey_recording(true);
        app.hotkey_input = "R".to_string();
        app.apply_hotkey_input_text();
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert!(app.hotkey_error.is_some());

        // Titlebar Minimize and Close (hide-to-tray) while recording must exit recording and restore hotkey
        struct WindowActionHarness {
            app: ClipRelayReaderApp,
            action: fn(&mut ClipRelayReaderApp, &mut Ui<'_>),
        }
        impl cpui::App for WindowActionHarness {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                (self.action)(&mut self.app, ui);
            }
        }

        app.set_hotkey_recording(true);
        assert!(app.hotkey_manager.as_ref().unwrap().is_suspended());
        let mut harness = WindowActionHarness {
            app,
            action: |a, ui| a.minimize_main_window(ui),
        };
        let min_out = ctx_light.frame(&mut target, &mut harness);
        assert!(min_out.minimize_window);
        assert!(!harness.app.hotkey_recording);
        assert!(!harness.app.hotkey_manager.as_ref().unwrap().is_suspended());

        harness.app.set_hotkey_recording(true);
        assert!(harness.app.hotkey_manager.as_ref().unwrap().is_suspended());
        harness.action = |a, ui| a.close_or_hide_main_window_with(true, ui);
        let hide_out = ctx_light.frame(&mut target, &mut harness);
        app = harness.app;
        assert!(hide_out.hide_window);
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());

        // Disable hotkey
        app.apply_global_hotkey(None);
        assert!(!app.hotkey_enabled);
        assert_eq!(app.config.global_hotkey, None);
        assert_eq!(app.hotkey_status, HotkeyStatus::Disabled);

        // Re-enabling switch with leftover invalid text must stay enabled (no snap-back)
        app.hotkey_input = "R".to_string();
        app.toggle_hotkey_enabled(true);
        assert!(
            app.hotkey_enabled,
            "enabling switch with invalid input must keep switch ON so user can edit"
        );
        assert!(app.hotkey_error.is_some());
        app.apply_global_hotkey(None);

        // Render Preferences view in light (active) and dark (conflict) states
        let dump = std::env::var_os("CLIP_RELAY_DUMP_SCREENSHOTS").is_some();
        let dump_dir = std::env::temp_dir();
        let save_png = |target: &Offscreen, filename: &str| {
            let snap = target.snapshot();
            let mut rgba = Vec::with_capacity((snap.width * snap.height * 4) as usize);
            for &px in &snap.pixels {
                rgba.extend_from_slice(&[
                    ((px >> 16) & 0xff) as u8,
                    ((px >> 8) & 0xff) as u8,
                    (px & 0xff) as u8,
                    255,
                ]);
            }
            image::save_buffer(
                dump_dir.join(filename),
                &rgba,
                snap.width,
                snap.height,
                image::ColorType::Rgba8,
            )
            .expect("save screenshot png");
        };

        app.hotkey_enabled = true;
        app.hotkey_input = DEFAULT_READER_HOTKEY.to_string();
        app.hotkey_status = HotkeyStatus::Active(DEFAULT_READER_HOTKEY.to_string());
        ctx_light.frame(&mut target, &mut app);
        if dump {
            save_png(&target, "clip_relay_reader_prefs_hotkey_light_active.png");
        }

        app.hotkey_status = HotkeyStatus::Conflict {
            shortcut: DEFAULT_READER_HOTKEY.to_string(),
            reason: "快捷键 Ctrl+Alt+R 已被其他程序占用，请更换其他组合".to_string(),
        };
        ctx_dark.frame(&mut target, &mut app);
        if dump {
            save_png(&target, "clip_relay_reader_prefs_hotkey_dark_conflict.png");
        }
    }

    #[test]
    fn hotkey_recording_and_exit_frame_block_list_navigation_export_and_view_shortcuts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_hotkey_nav_guard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let _ = ingest_text(&mut db, &mut ra, "first reader note".to_string(), &settings)
            .expect("ingest 1");
        std::thread::sleep(Duration::from_millis(5));
        let _ = ingest_text(&mut db, &mut ra, "second reader note".to_string(), &settings)
            .expect("ingest 2");
        db.prepare_clean_close();
        drop(db);

        let clip_sink = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.test_clipboard_sink = Some(Arc::clone(&clip_sink));
        assert_eq!(app.items.len(), 2);
        let id0 = app.items[0].id.clone();
        let id1 = app.items[1].id.clone();
        app.selected_id = Some(id0.clone());

        let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));

        // 1. During active hotkey recording in Preferences, keys and shortcuts must not bleed through
        app.nav = NavSection::Preferences;
        app.set_hotkey_recording(true);
        ctx.frame(&mut target, &mut app);

        for key in [Key::Down, Key::Up, Key::Space, Key::Enter] {
            ctx.input.push_key(key);
            ctx.frame(&mut target, &mut app);
            assert!(app.hotkey_recording);
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(clip_sink.lock().unwrap().is_empty());
            assert_eq!(app.nav, NavSection::Preferences);
            assert!(!app.mini_mode);
            assert!(!app.focus_search_requested);
        }

        // Recording a shortcut that matches an in-app shortcut (Ctrl+Shift+M / Ctrl+F / Ctrl+Enter)
        // must finish recording cleanly on that frame without triggering mini-mode, search, or export.
        for (shortcut, expected) in [
            (Shortcut::command('m').shift(), "Ctrl+Shift+M"),
            (Shortcut::command('f'), "Ctrl+F"),
            (Shortcut::command(Key::Enter), "Ctrl+Enter"),
        ] {
            app.nav = NavSection::Preferences;
            app.set_hotkey_recording(true);
            ctx.input.push_shortcut(shortcut);
            ctx.frame(&mut target, &mut app);
            assert!(!app.hotkey_recording, "shortcut {expected} should complete recording");
            assert_eq!(app.config.global_hotkey.as_deref(), Some(expected));
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(clip_sink.lock().unwrap().is_empty());
            assert_eq!(app.nav, NavSection::Preferences);
            assert!(!app.mini_mode);
            assert!(!app.focus_search_requested);
            assert_eq!(app.busy_count, 0);
        }

        // 2. Same-frame exit from recording (e.g. leaving Preferences into AllItems while recording)
        // must still suppress list navigation, multiselect, export, and view shortcuts on that frame.
        app.nav = NavSection::AllItems;
        for key in [Key::Down, Key::Up, Key::Space, Key::Enter] {
            app.set_hotkey_recording(true);
            ctx.input.push_key(key);
            ctx.frame(&mut target, &mut app);
            assert!(!app.hotkey_recording, "leaving Preferences must reset hotkey_recording");
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(clip_sink.lock().unwrap().is_empty());
            assert!(!app.mini_mode);
            assert!(!app.focus_search_requested);
            assert_eq!(app.busy_count, 0);
        }
        for shortcut in [
            Shortcut::command(Key::Enter),
            Shortcut::command('f'),
            Shortcut::command('m').shift(),
        ] {
            app.set_hotkey_recording(true);
            ctx.input.push_shortcut(shortcut);
            ctx.frame(&mut target, &mut app);
            assert!(!app.hotkey_recording);
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(clip_sink.lock().unwrap().is_empty());
            assert!(!app.mini_mode);
            assert!(!app.focus_search_requested);
            assert_eq!(app.busy_count, 0);
        }

        // 3. On the next normal frame (not recording), list navigation works as expected
        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
    }

    #[test]
    fn send_status_emits_expected_status_event_flags() {
        let (tx, rx) = mpsc::channel();
        send_status(&tx, &None, "读取详情失败: mock", true, false, false);
        send_status(&tx, &None, "已导出至 test.zip (1 KB)", false, true, true);

        match rx.try_recv().expect("first status event") {
            ReaderEvent::Status {
                text,
                is_error,
                toast,
                clears_busy,
            } => {
                assert_eq!(text, "读取详情失败: mock");
                assert!(is_error);
                assert!(!toast);
                assert!(!clears_busy);
            }
            _ => panic!("expected ReaderEvent::Status"),
        }

        match rx.try_recv().expect("second status event") {
            ReaderEvent::Status {
                text,
                is_error,
                toast,
                clears_busy,
            } => {
                assert_eq!(text, "已导出至 test.zip (1 KB)");
                assert!(!is_error);
                assert!(toast);
                assert!(clears_busy);
            }
            _ => panic!("expected ReaderEvent::Status"),
        }
    }

    #[test]
    fn toggle_theme_choice_updates_choice_pending_appearance_and_config() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("theme_toggle.db");
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;

        app.toggle_theme_choice(true);
        assert_eq!(app.theme_choice, ThemeChoice::Light);
        assert_eq!(
            app.pending_appearance,
            Some(ThemeChoice::Light.to_appearance())
        );
        assert_eq!(app.config.theme_mode, ThemeChoice::Light.as_str());

        app.toggle_theme_choice(false);
        assert_eq!(app.theme_choice, ThemeChoice::Dark);
        assert_eq!(
            app.pending_appearance,
            Some(ThemeChoice::Dark.to_appearance())
        );
        assert_eq!(app.config.theme_mode, ThemeChoice::Dark.as_str());
    }

    #[test]
    fn should_hide_to_tray_respects_quit_flag_config_and_tray_presence() {
        assert!(ClipRelayReaderApp::should_hide_to_tray_when(
            false, true, true
        ));
        assert!(!ClipRelayReaderApp::should_hide_to_tray_when(
            true, true, true
        ));
        assert!(!ClipRelayReaderApp::should_hide_to_tray_when(
            false, false, true
        ));
        assert!(!ClipRelayReaderApp::should_hide_to_tray_when(
            false, true, false
        ));

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("tray_guard.db");
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.config.minimize_to_tray = true;
        app.quit_requested.store(false, Ordering::SeqCst);
        assert!(app.tray.is_none());
        assert!(!app.should_hide_to_tray());
    }

    #[test]
    fn detail_load_failure_clears_loading_state_without_decrementing_busy_count() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_detail_fail.db");
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.busy_count = 1;
        app.detail_seq = 5;
        app.detail_loading_id = Some("item-missing".to_string());

        let _ = app.tx.send(ReaderEvent::ItemDetailFailed {
            seq: 5,
            item_id: "item-missing".to_string(),
            text: "读取详情失败: SQLITE_BUSY".to_string(),
        });
        let _ = app.tx.send(ReaderEvent::Status {
            text: "预览失败: mock".to_string(),
            is_error: true,
            toast: false,
            clears_busy: false,
        });
        app.drain_events();

        assert!(
            app.detail_loading_id.is_none(),
            "ItemDetailFailed must clear detail_loading_id so inspector can retry"
        );
        assert_eq!(
            app.busy_count, 1,
            "non-busy detail/preview errors must not decrement concurrent busy_count"
        );
    }

    #[test]
    fn register_waker_wakes_immediately_when_quit_already_requested() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_waker_quit.db");
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.quit_requested.store(true, Ordering::SeqCst);

        let woke = Arc::new(AtomicBool::new(false));
        let woke_flag = Arc::clone(&woke);
        let waker = Waker::new(move || {
            woke_flag.store(true, Ordering::SeqCst);
        });
        app.register_waker(waker);

        assert!(
            woke.load(Ordering::SeqCst),
            "register_waker must wake immediately if quit_requested was already signaled"
        );
    }

    #[test]
    fn f5_key_triggers_refresh_and_mini_search_matches_full_search_semantics() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_f5_search.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let item1 = match ingest_text(&mut db, &mut ra, "alpha note".to_string(), &settings)
            .expect("ingest 1")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let _item2 = match ingest_text(&mut db, &mut ra, "alpha second".to_string(), &settings)
            .expect("ingest 2")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.search_query = "alpha".to_string();
        app.search_match_ids = Some(HashSet::from([item1.id.clone()]));
        assert_eq!(app.filtered_items().len(), 1);
        assert_eq!(
            app.filtered_mini_items().len(),
            1,
            "mini-mode search must use search_match_ids consistently with full mode"
        );

        let mut target = Offscreen::new(980.0, 640.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx.frame(&mut target, &mut app);
        let busy_before = app.busy_count;
        ctx.input.push_key(Key::F5);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.busy_count > busy_before,
            "pressing F5 unfocused must trigger refresh as advertised in tooltip"
        );
    }

    #[test]
    fn escape_in_focused_search_input_blurs_without_clearing_checked_ids() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_escape_focus_guard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let item = match ingest_text(&mut db, &mut ra, "escape guard item".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        app.nav = NavSection::AllItems;
        app.checked_ids.insert(item.id.clone());

        let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));

        // Full mode: first Escape blurs focused search input without clearing checked_ids
        ctx.frame(&mut target, &mut app);
        ctx.input.push_shortcut(Shortcut::command('f'));
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.input_focused_last_frame,
            "search input should be focused after Ctrl+F in full mode"
        );
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.checked_ids.contains(&item.id),
            "Escape inside focused search input must not clear checked_ids on blur frame (full mode)"
        );
        assert!(
            !app.input_focused_last_frame,
            "search input should be blurred after Escape in full mode"
        );
        // Second Escape clears checked_ids once focus has left the input
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.checked_ids.is_empty(),
            "Escape after search input blurs must clear checked_ids (full mode)"
        );

        // Mini mode: same blur-then-clear behavior
        app.mini_mode = true;
        app.checked_ids.insert(item.id.clone());
        let mut mini_target = Offscreen::new(420.0, 560.0, 1.0).expect("mini offscreen");
        let mut mini_ctx = Context::new(macos_light_for(FontScalePreset::Standard));
        mini_ctx.frame(&mut mini_target, &mut app);
        mini_ctx.input.push_shortcut(Shortcut::command('f'));
        mini_ctx.frame(&mut mini_target, &mut app);
        mini_ctx.frame(&mut mini_target, &mut app);
        assert!(
            app.input_focused_last_frame,
            "search input should be focused after Ctrl+F in mini mode"
        );
        mini_ctx.input.push_key(Key::Escape);
        mini_ctx.frame(&mut mini_target, &mut app);
        assert!(
            app.checked_ids.contains(&item.id),
            "Escape inside focused search input must not clear checked_ids on blur frame (mini mode)"
        );
        assert!(
            !app.input_focused_last_frame,
            "search input should be blurred after Escape in mini mode"
        );
        mini_ctx.input.push_key(Key::Escape);
        mini_ctx.frame(&mut mini_target, &mut app);
        assert!(
            app.checked_ids.is_empty(),
            "Escape after search input blurs must clear checked_ids (mini mode)"
        );
    }

    #[test]
    fn reader_production_hovers_never_use_translucent_muted_alpha() {
        let src = include_str!("main.rs");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            !prod_src.contains("s.bg(t.muted.alpha("),
            "relay-reader hover backgrounds must use opaque MacPalette tokens instead of translucent t.muted.alpha()"
        );
    }

    #[test]
    fn direct_paste_enter_shift_enter_ctrl_c_and_multipart_behavior() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_direct_paste.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let item = match ingest_text(&mut db, &mut ra, "reader direct paste text".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        let item2 = match ingest_text(&mut db, &mut ra, "reader second beta".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        db.prepare_clean_close();
        drop(db);

        let mut cfg = ReaderConfig::default();
        assert!(
            !cfg.direct_paste_on_enter,
            "ReaderConfig::direct_paste_on_enter must default to false (opt-in)"
        );
        cfg.direct_paste_on_enter = true;
        let sink = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut app = ClipRelayReaderApp::new(cfg, Some(db_path));
        app.bg_started = true;
        app.nav = NavSection::AllItems;
        app.selected_id = Some(item.id.clone());
        app.test_clipboard_sink = Some(Arc::clone(&sink));
        app.test_direct_paste_log = Some(Vec::new());
        app.test_has_tray = Some(true);

        let mut target = Offscreen::new(1040.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));
        ctx.frame(&mut target, &mut app);

        let fake_hwnd = TargetWindow::from_raw(0xCAFE).unwrap();

        // 1. Single-part ExportCopied with direct_paste=true + tray hides window and dispatches paste
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(ReaderEvent::ExportCopied {
            archive_name: "note.txt".to_string(),
            parts: vec!["reader direct paste text".to_string()],
            is_plain_text: true,
            file_count: 1,
            media_count: 0,
            direct_paste: true,
        });
        let out = ctx.frame(&mut target, &mut app);
        assert!(
            out.hide_window,
            "single-part ExportCopied with direct_paste=true and tray must hide Window::MAIN"
        );
        assert!(!out.minimize_window);
        assert!(app.paste_target_window.is_none());
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap(), &[fake_hwnd]);

        // 1b. Without tray (tray.is_none()), direct paste MUST degrade to minimize_window
        app.test_has_tray = Some(false);
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(ReaderEvent::ExportCopied {
            archive_name: "note.txt".to_string(),
            parts: vec!["reader direct paste text".to_string()],
            is_plain_text: true,
            file_count: 1,
            media_count: 0,
            direct_paste: true,
        });
        let no_tray_out = ctx.frame(&mut target, &mut app);
        assert!(
            !no_tray_out.hide_window,
            "without tray, reader direct paste must NOT hide window into a black hole"
        );
        assert!(
            no_tray_out.minimize_window,
            "without tray, reader direct paste must degrade to minimize_window"
        );
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);
        app.test_has_tray = Some(true);

        // 2. Multi-part ExportCopied (parts.len() > 1) keeps window open and does NOT paste
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(ReaderEvent::ExportCopied {
            archive_name: "huge.zip".to_string(),
            parts: vec!["part1".to_string(), "part2".to_string()],
            is_plain_text: false,
            file_count: 10,
            media_count: 0,
            direct_paste: true,
        });
        let multi_out = ctx.frame(&mut target, &mut app);
        assert!(
            !multi_out.hide_window,
            "multi-part export must keep reader window open"
        );
        assert!(app.multipart.is_some());
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);

        // 3. Shift+Enter triggers native copy with direct_paste=true and NativeCopyDone hides + pastes
        app.set_paste_target(Some(fake_hwnd));
        ctx.input.push_shortcut(Shortcut::new(Key::Enter).shift());
        ctx.frame(&mut target, &mut app);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_hide = false;
        while Instant::now() < deadline {
            let f_out = ctx.frame(&mut target, &mut app);
            if f_out.hide_window {
                saw_hide = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            saw_hide,
            "Shift+Enter native copy completion must hide window and dispatch direct paste"
        );
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);
        assert_eq!(
            sink.lock().unwrap().last().map(String::as_str),
            Some("reader direct paste text")
        );

        // 4. Ctrl+C unfocused copies without hiding or pasting
        app.set_paste_target(Some(fake_hwnd));
        let sink_before = sink.lock().unwrap().len();
        ctx.input.push_shortcut(Shortcut::command('c'));
        ctx.frame(&mut target, &mut app);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && sink.lock().unwrap().len() == sink_before {
            let f_out = ctx.frame(&mut target, &mut app);
            assert!(!f_out.hide_window, "Ctrl+C must never hide reader window");
            std::thread::sleep(Duration::from_millis(15));
        }
        let post_out = ctx.frame(&mut target, &mut app);
        assert!(!post_out.hide_window);
        assert_eq!(sink.lock().unwrap().len(), sink_before + 1);
        assert_eq!(
            app.test_direct_paste_log.as_ref().unwrap().len(),
            3,
            "Ctrl+C must not dispatch direct paste"
        );

        // 5. Ctrl+C while search input is focused must NOT hijack copy
        ctx.input.push_shortcut(Shortcut::command('f'));
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        let busy_before = app.busy_count;
        ctx.input.push_shortcut(Shortcut::command('c'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.busy_count, busy_before,
            "Ctrl+C must not be hijacked while search input is focused"
        );

        // 6. Hidden-summon focus transition: first frame before Focused(true) preserves target,
        //    second frame with Focused(true) latches focus, subsequent blur invalidates target.
        ctx.set_window_focused(true);
        ctx.frame(&mut target, &mut app);
        app.prepare_hide_main_window();
        app.set_paste_target(Some(fake_hwnd));
        ctx.set_window_focused(false);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.paste_target_window.is_some(),
            "first frame after hidden hotkey summon with window_focused=false must preserve reader paste_target_window"
        );
        assert!(
            !app.paste_target_saw_focus,
            "reader paste_target_saw_focus must remain false until Focused(true) arrives"
        );
        ctx.set_window_focused(true);
        ctx.frame(&mut target, &mut app);
        assert!(app.paste_target_window.is_some());
        assert!(
            app.paste_target_saw_focus,
            "second frame with window_focused=true must latch reader paste_target_saw_focus"
        );
        ctx.set_window_focused(false);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.paste_target_window.is_none(),
            "losing window focus after gaining focus must immediately invalidate reader paste_target_window"
        );
        assert!(!app.paste_target_saw_focus);
        ctx.set_window_focused(true);
        ctx.frame(&mut target, &mut app);

        // 7. TTL expiry invalidates paste_target_window
        app.paste_target_window = Some(CapturedPasteTarget::with_captured_at(
            fake_hwnd,
            Instant::now() - DEFAULT_PASTE_TARGET_TTL - Duration::from_secs(2),
        ));
        let _ = app.tx.send(ReaderEvent::NativeCopyDone {
            status: "copied".to_string(),
            direct_paste: true,
        });
        let expired_out = ctx.frame(&mut target, &mut app);
        assert!(!expired_out.hide_window);
        assert!(!expired_out.minimize_window);
        assert!(app.paste_target_window.is_none());
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

        // 8. Search debounce pending: Enter with direct_paste_on_enter=true must NOT paste stale selection
        let busy_before_search = app.busy_count;
        app.search_query = "beta".to_string();
        app.search_match_ids = None;
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.busy_count, busy_before_search,
            "Enter while search debounce is pending must not direct-paste stale results"
        );
        // Settled search allows Enter to proceed and direct-paste the matched item
        app.search_match_ids = Some([item2.id.clone()].into_iter().collect());
        app.set_paste_target(Some(fake_hwnd));
        let sink_before_settled = sink.lock().unwrap().len();
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_settled_hide = false;
        while Instant::now() < deadline {
            let f_out = ctx.frame(&mut target, &mut app);
            if f_out.hide_window {
                saw_settled_hide = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            saw_settled_hide,
            "Enter after search results settle must proceed with export and direct-paste hide"
        );
        assert_eq!(sink.lock().unwrap().len(), sink_before_settled + 1);
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 4);
        app.search_query.clear();
        app.search_match_ids = None;

        // 8b. SnapshotLoaded syncs custom excluded_apps to UI thread and hide clears pending_direct_paste_dismiss
        let custom_excluded = vec!["my-vault.exe".to_string(), "keepassxc.exe".to_string()];
        let _ = app.tx.send(ReaderEvent::SnapshotLoaded {
            db_path: app.db_path.clone(),
            items: app.items.clone(),
            stats: app.stats.clone(),
            excluded_apps: custom_excluded.clone(),
            fingerprint: app.last_fingerprint.clone(),
            broadcast_to_browser: false,
            silent: true,
        });
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.excluded_apps, custom_excluded,
            "SnapshotLoaded must sync custom excluded_apps to the UI thread"
        );
        app.pending_direct_paste_dismiss = true;
        app.prepare_hide_main_window();
        assert!(
            !app.pending_direct_paste_dismiss,
            "hiding main window must clear pending_direct_paste_dismiss"
        );

        // 9. Disabling direct_paste_on_enter stops direct paste on Enter
        app.config.direct_paste_on_enter = false;
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(ReaderEvent::NativeCopyDone {
            status: "copied".to_string(),
            direct_paste: true,
        });
        let disabled_out = ctx.frame(&mut target, &mut app);
        assert!(!disabled_out.hide_window);
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 4);

        // 10. Preferences view renders cleanly with direct_paste_on_enter toggle
        app.nav = NavSection::Preferences;
        ctx.frame(&mut target, &mut app);
    }

    #[test]
    fn read_only_tags_filtering_watcher_reload_and_legacy_db_compat() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("reader_tags_test.db");

        // 1. Seed DB with tagged items
        let (id1, id2) = {
            let mut db = RelayDb::open_path(&db_path).expect("open db");
            let mut ra = ArchiveReassembler::default();
            let settings = RelaySettings::default();
            let item1 = match ingest_text(&mut db, &mut ra, "Deploy script v1".to_string(), &settings)
                .expect("ingest 1")
            {
                relay_core::ingest::TextIngestOutcome::Stored(it) => it,
                _ => panic!("expected stored"),
            };
            std::thread::sleep(Duration::from_millis(5));
            let item2 = match ingest_text(&mut db, &mut ra, "Prompt template alpha".to_string(), &settings)
                .expect("ingest 2")
            {
                relay_core::ingest::TextIngestOutcome::Stored(it) => it,
                _ => panic!("expected stored"),
            };
            db.set_item_tags(&item1.id, &["devops".into(), "shared".into()])
                .expect("tags 1");
            db.set_item_tags(&item2.id, &["prompt".into(), "shared".into()])
                .expect("tags 2");
            db.prepare_clean_close();
            (item1.id, item2.id)
        };

        // 2. Open read-only in ClipRelayReaderApp
        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
        app.bg_started = true;
        app.nav = NavSection::AllItems;

        let counts = app.tag_counts().to_vec();
        assert_eq!(
            app.cached_tag_counts_rev, app.db_revision,
            "tag_counts must cache by db_revision"
        );
        assert!(counts.iter().any(|(t, c)| t == "shared" && *c == 2));
        assert!(counts.iter().any(|(t, c)| t == "devops" && *c == 1));
        assert!(counts.iter().any(|(t, c)| t == "prompt" && *c == 1));

        // 3. Filter by tag in both full mode and mini mode
        app.selected_tag = Some("devops".to_string());
        assert_eq!(app.filtered_items().len(), 1);
        assert_eq!(app.items[app.filtered_items()[0]].id, id1);
        assert_eq!(app.filtered_mini_items().len(), 1);
        assert_eq!(app.filtered_mini_items()[0].id, id1);

        // Render full mode and mini mode offscreen in light & dark themes
        let mut full_target = Offscreen::new(1120.0, 700.0, 1.0).expect("offscreen full");
        let mut ctx_light = Context::new(macos_light_for(FontScalePreset::Standard));
        let mut ctx_dark = Context::new(macos_dark_for(FontScalePreset::Standard));
        ctx_light.frame(&mut full_target, &mut app);
        ctx_dark.frame(&mut full_target, &mut app);

        app.mini_mode = true;
        let mut mini_target = Offscreen::new(420.0, 620.0, 1.0).expect("offscreen mini");
        ctx_light.frame(&mut mini_target, &mut app);
        ctx_dark.frame(&mut mini_target, &mut app);
        app.mini_mode = false;

        // 4. Verify #tag search works via strictly read-only connection
        let ro_db = RelayDb::open_read_only(&db_path).expect("open read only");
        let tag_hits = ro_db.search_item_ids("#prompt").expect("tag search");
        assert_eq!(tag_hits, vec![id2.clone()]);
        drop(ro_db);

        // 5. Mutate tags & text from main writer and reload snapshot in reader
        {
            let mut db = RelayDb::open_path(&db_path).expect("reopen writer");
            db.set_item_tags(&id2, &["prompt".into(), "release".into()])
                .expect("update tags");
            db.update_text_item_content(&id2, "Prompt template beta updated", true)
                .expect("update text");
            db.prepare_clean_close();
        }
        let snap = read_db_snapshot(&db_path).expect("read updated snapshot");
        let _ = app.tx.send(ReaderEvent::SnapshotLoaded {
            db_path: db_path.clone(),
            items: snap.items,
            stats: snap.stats,
            excluded_apps: snap.excluded_apps,
            fingerprint: snap.fingerprint,
            broadcast_to_browser: false,
            silent: true,
        });
        app.drain_events();
        let reloaded = app.items.iter().find(|it| it.id == id2).expect("reloaded id2");
        assert_eq!(reloaded.tags, vec!["prompt".to_string(), "release".to_string()]);
        assert!(reloaded.preview_text.contains("beta updated"));

        // Verify cached tag_counts refreshes on db_revision bump
        let updated_counts = app.tag_counts().to_vec();
        assert_eq!(app.cached_tag_counts_rev, app.db_revision);
        assert!(updated_counts.iter().any(|(t, c)| t == "release" && *c == 1));
    }

    #[test]
    fn reader_archive_tree_stats_matches_reference_and_caches_across_hits() {
        let make_entry = |path: &str, is_sensitive: bool, secret_match_count: usize| {
            ArchiveEntryMeta {
                path: path.to_string(),
                size: 64,
                estimated_tokens: 20,
                mime: "text/plain".to_string(),
                language: "rs".to_string(),
                is_binary: false,
                is_media: false,
                is_sensitive,
                secret_match_count,
                secret_rules: if secret_match_count > 0 {
                    vec!["GITHUB_PAT".to_string()]
                } else {
                    Vec::new()
                },
            }
        };

        // 1. Empty manifest and saturating_sub parity
        assert_eq!(
            compute_archive_tree_stats(&[], &["extra.rs".to_string()]),
            ArchiveTreeStats {
                total_files: 0,
                checked_total: 0,
                secret_match_total: 0,
            }
        );

        let manifest = vec![
            make_entry("src/lib.rs", false, 0),
            make_entry("src/secret.env", true, 4),
            make_entry("docs/guide.md", false, 1),
        ];
        let default_unchecked = vec!["src/secret.env".to_string()];

        assert_eq!(
            compute_archive_tree_stats(&manifest, &default_unchecked),
            ArchiveTreeStats {
                total_files: 3,
                checked_total: 2,
                secret_match_total: 5,
            }
        );

        // 2. Cache hit / miss / invalidation in ClipRelayReaderApp
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("relay.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        db.prepare_clean_close();
        drop(db);

        let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
        app.bg_started = true;
        let item_id = "reader-archive-stats-test".to_string();
        let detail = Arc::new(ItemDetail {
            manifest,
            default_unchecked,
        });
        app.detail_cache.insert(item_id.clone(), Arc::clone(&detail));

        app.ensure_tree_cache_for(&item_id, &detail);
        assert_eq!(app.tree_cache_rebuilds, 1);
        assert_eq!(
            app.cached_tree_stats,
            ArchiveTreeStats {
                total_files: 3,
                checked_total: 2,
                secret_match_total: 5,
            }
        );

        // Repeated steady-state cache hit must not rebuild
        app.ensure_tree_cache_for(&item_id, &detail);
        app.ensure_tree_cache_for(&item_id, &detail);
        assert_eq!(
            app.tree_cache_rebuilds, 1,
            "steady-state cache hit in relay-reader must not rebuild tree rows or stats"
        );

        // Applying a temporary unchecked override invalidates tree_version and updates stats
        app.apply_temp_unchecked_override(&item_id, Vec::new());
        app.ensure_tree_cache_for(&item_id, &detail);
        assert_eq!(app.tree_cache_rebuilds, 2);
        assert_eq!(
            app.cached_tree_stats,
            ArchiveTreeStats {
                total_files: 3,
                checked_total: 3,
                secret_match_total: 5,
            }
        );

        // Changing tree_filter invalidates cache once
        app.tree_filter = "secret".to_string();
        app.ensure_tree_cache_for(&item_id, &detail);
        assert_eq!(app.tree_cache_rebuilds, 3);
        app.ensure_tree_cache_for(&item_id, &detail);
        assert_eq!(app.tree_cache_rebuilds, 3);
    }
}
