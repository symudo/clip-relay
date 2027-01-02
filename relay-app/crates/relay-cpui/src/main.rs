#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(test)]
mod highlight;
mod theme;
mod worker;

use cpui::{
    Align, App, AppControl, Appearance, Bitmap, Color, FileDialog, IconName, Key, Options,
    Shortcut, Sizing, Style, Ui, Waker, Window,
};
use cpui_desktop::{Acquired, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu};
use relay_core::clipboard::parse_excluded_apps_input;
use relay_core::direct_paste::{
    capture_external_foreground_window, prepare_foreground_handoff, restore_focus_and_paste,
    CapturedPasteTarget, TargetWindow, DEFAULT_PASTE_TARGET_TTL,
};
use relay_core::hotkey::{
    normalize_optional_hotkey, GlobalHotkeyManager, HotkeyParseError, HotkeySpec, HotkeyStatus,
    DEFAULT_RELAY_HOTKEY,
};
use relay_core::ingest_pipe::{
    ingest_endpoint_path, ingest_pipe_name, EndpointPublishState, IngestPipeServer,
    IngestPipeState, IngestPipeStatus,
};
use relay_core::ipc::{
    parse_cli_action, should_start_hidden, should_start_hidden_from, signal_graceful_quit_and_wait,
    spawn_quit_listener, CliAction, QuitSignalGuard,
};
use relay_core::protocol::{
    format_bytes, format_tokens, is_image_path, sanitize_suggested_filename, ArchiveEntryMeta,
};
use relay_core::register::{
    expected_reader_exe, inspect_registration_status, load_saved_chrome_extension_ids,
    parse_chrome_extension_ids, register_native_host, resolve_reader_exe,
    save_chrome_extension_ids, unregister_native_host, RegistrationStatus,
};
use relay_core::storage::{
    default_db_path, item_matches_query_fallback, normalize_tags, ItemKind, RelayDb,
    RelayItemSummary, RelaySettings, StorageStats,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use theme::{
    appearance_from_mode, zinc_dark_for, zinc_light_for, FontScalePreset, SemanticPalette,
};
#[cfg(test)]
use theme::{zinc_dark, zinc_light};
use relay_ui_common::tree::{
    build_flat_tree_rows, collect_all_dir_paths, toggle_dir_unchecked, CheckState, FlatTreeRow,
    FlatTreeRowKind,
};
use relay_ui_common::{
    app_locale, cpui_shortcut_to_hotkey_result, format_short_time, format_tray_toggle_label,
    kind_icon, kind_label, render_window_controls, MultipartState, PendingToast,
    SearchDebounceController, SearchSyncOutcome, ThemeChoice, WindowControlAction,
};
use worker::{
    handle_ingest_pipe_request, persist_pinned_async, persist_unchecked_async,
    spawn_auto_capture_thread, spawn_batch_set_items_redacted, spawn_clear_unpinned,
    spawn_copy_native, spawn_copy_part, spawn_copy_text, spawn_delete_item, spawn_export_ai,
    spawn_ingest_clipboard, spawn_ingest_paths, spawn_load_full_text_for_edit,
    spawn_load_item_detail, spawn_load_preview, spawn_save_inline_edit, spawn_save_item,
    spawn_save_settings, spawn_search_items, spawn_set_item_redacted, spawn_set_item_tags,
    spawn_set_plain_text_override, AppEvent, BackgroundIngestNotice, ItemDetail, PreviewLoaded,
    SharedCore, SnapshotPayload,
};

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-256.png");
const TRAY_APP_ID: &str = "io.cliprelay.main";
const SINGLE_INSTANCE_ID: &str = "io.cliprelay.main.instance";
const PENDING_DELETE_UNDO_WINDOW: Duration = Duration::from_secs(10);
const PENDING_DELETE_EXTEND_STEP: Duration = Duration::from_secs(10);
const PENDING_DELETE_MAX_EXTENSIONS: u8 = 10;
const PENDING_DELETE_HARD_CAP: Duration = Duration::from_secs(120);

/// 6 项快捷筛选分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterKind {
    All,
    Archive,
    Image,
    File,
    Text,
    Pinned,
}

impl FilterKind {
    const ALL: [Self; 6] = [
        Self::All,
        Self::Archive,
        Self::Image,
        Self::File,
        Self::Text,
        Self::Pinned,
    ];

    fn from_str(s: &str) -> Self {
        match s {
            "archive" => Self::Archive,
            "image" => Self::Image,
            "file" => Self::File,
            "text" => Self::Text,
            "pinned" => Self::Pinned,
            _ => Self::All,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Archive => "archive",
            Self::Image => "image",
            Self::File => "file",
            Self::Text => "text",
            Self::Pinned => "pinned",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Archive => "归档",
            Self::Image => "图片",
            Self::File => "文件",
            Self::Text => "文本",
            Self::Pinned => "置顶",
        }
    }

    fn matches(self, item: &RelayItemSummary) -> bool {
        match self {
            Self::All => true,
            Self::Archive => matches!(item.kind, ItemKind::Archive | ItemKind::Code),
            Self::Image => item.kind == ItemKind::Image,
            Self::File => item.kind == ItemKind::File,
            Self::Text => item.kind == ItemKind::Text,
            Self::Pinned => item.pinned,
        }
    }
}

struct InlineEditState {
    item_id: String,
    is_text_item: bool,
    title: String,
    body: String,
    original_body: String,
    body_editable: bool,
    body_unavailable_reason: Option<String>,
    body_loading: bool,
    body_load_seq: u64,
    was_redacted_on_open: bool,
    saving: bool,
    focus_title_requested: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ArchiveTreeStats {
    total_files: usize,
    selected_files: usize,
    total_tokens: usize,
    selected_tokens: usize,
    sensitive_count: usize,
    secret_match_total: usize,
}

fn compute_archive_tree_stats(
    manifest: &[ArchiveEntryMeta],
    unchecked_paths: &[String],
) -> ArchiveTreeStats {
    let unchecked_set: HashSet<&str> = unchecked_paths.iter().map(String::as_str).collect();
    let mut stats = ArchiveTreeStats {
        total_files: manifest.len(),
        ..ArchiveTreeStats::default()
    };
    for m in manifest {
        stats.total_tokens = stats.total_tokens.saturating_add(m.estimated_tokens);
        if !unchecked_set.contains(m.path.as_str()) {
            stats.selected_files += 1;
            stats.selected_tokens = stats.selected_tokens.saturating_add(m.estimated_tokens);
        }
        if m.is_sensitive {
            stats.sensitive_count += 1;
        }
        stats.secret_match_total = stats
            .secret_match_total
            .saturating_add(m.secret_match_count);
    }
    stats
}

struct ClipRelayApp {
    core: Arc<SharedCore>,
    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
    waker: Option<Waker>,
    shared_waker: Arc<Mutex<Option<Waker>>>,
    quit_requested: Arc<AtomicBool>,
    // Kept alive until ClipRelayApp drops on process exit so `--quit` callers wait until
    // SQLite WAL and the EXE file lock are cleanly released.
    _quit_guard: Option<QuitSignalGuard>,
    single_instance: Option<SingleInstance>,
    tray: Option<Tray>,
    tray_init_attempted: bool,
    tray_menu_dirty: bool,
    pending_hide_to_tray: bool,
    pending_direct_paste_dismiss: bool,
    paste_target_window: Option<CapturedPasteTarget>,
    paste_target_saw_focus: bool,
    pending_direct_paste_target: Option<TargetWindow>,
    hotkey_manager: Option<GlobalHotkeyManager>,
    hotkey_init_attempted: bool,
    hotkey_toggle_requested: Arc<AtomicBool>,
    hotkey_status: HotkeyStatus,
    hotkey_enabled: bool,
    hotkey_input: String,
    hotkey_error: Option<String>,
    hotkey_recording: bool,
    ingest_pipe: Option<IngestPipeServer>,
    ingest_pipe_restarting: bool,
    ingest_pipe_restart_thread: Option<std::thread::JoinHandle<()>>,
    watcher_started: bool,
    initial_preview_requested: bool,

    // Persistent & mirrored state
    items: Vec<RelayItemSummary>,
    stats: StorageStats,
    settings: RelaySettings,
    theme_choice: ThemeChoice,
    font_scale: FontScalePreset,
    filter_kind: FilterKind,
    selected_tag: Option<String>,

    // UI interaction state
    selected_id: Option<String>,
    checked_ids: HashSet<String>,
    search_query: String,
    search_debounce: SearchDebounceController,
    search_match_ids: Option<HashSet<String>>,
    search_version: u64,
    tree_filter: String,
    collapsed_dirs: HashSet<String>,
    sidebar_width: f32,
    tree_pane_height: f32,
    latest_normal_size: Option<(f32, f32)>,
    tag_input_open: bool,
    tag_input_value: String,
    tag_input_focus_requested: bool,
    inline_edit: Option<InlineEditState>,
    inline_edit_seq: u64,

    // Caches
    app_logo: Option<Bitmap>,
    items_version: u64,
    filter_cache_sig: (FilterKind, Option<String>, String, u64, u64),
    cached_filtered_indices: Vec<usize>,
    cached_filter_counts: [usize; 6],
    cached_tag_counts: Vec<(String, usize)>,
    detail_cache: HashMap<String, Arc<ItemDetail>>,
    detail_seq: u64,
    detail_loading_id: Option<String>,
    tree_cache_sig: (String, String, u64),
    tree_version: u64,
    cached_tree_rows: Vec<FlatTreeRow>,
    cached_tree_stats: ArchiveTreeStats,
    #[cfg(test)]
    tree_cache_rebuilds: usize,

    // Active preview
    preview_seq: u64,
    active_preview: Option<PreviewLoaded>,
    image_actual_size: bool,
    preview_word_wrap: bool,

    // Optimistic mutation tracking
    next_mutation_seq: u64,
    pin_mutation_seq: HashMap<String, u64>,
    unchecked_mutation_seq: HashMap<String, u64>,

    // Status, feedback & modals
    multipart: Option<MultipartState>,
    status_text: String,
    status_is_error: bool,
    busy_count: usize,
    pending_toasts: Vec<PendingToast>,
    pending_save_item_id: Option<String>,
    pending_appearance: Option<Appearance>,
    pending_font_scale: Option<FontScalePreset>,
    pending_always_on_top: Option<bool>,
    focus_search_requested: bool,
    input_focused_last_frame: bool,
    open_settings_requested: bool,
    open_confirm_clear_requested: bool,
    pending_delete: Option<(String, Instant)>,
    pending_delete_window: Duration,
    pending_delete_extensions: u8,
    pending_delete_hovered: bool,
    pending_delete_hover_since: Option<Instant>,
    pending_delete_paused_accum: Duration,
    pending_delete_active: Arc<AtomicBool>,
    pending_delete_ticker_running: Arc<AtomicBool>,
    pending_delete_generation: Arc<AtomicU64>,
    ide_ingest_banner: Option<BackgroundIngestNotice>,
    scroll_to_selected: bool,
    #[cfg(test)]
    ingest_pipe_status_override: Option<IngestPipeStatus>,
    #[cfg(test)]
    ingest_pipe_test_name_override: Option<String>,
    #[cfg(test)]
    ingest_pipe_test_publish_endpoint: bool,

    // Settings dialog editing fields (u32 for CPUI NumberInput)
    set_max_archive_mb: u32,
    set_chunk_size_mb: u32,
    set_max_items: u32,
    set_max_total_mb: u32,
    set_excluded_apps_input: String,
    settings_dialog_open: bool,

    // Unified browser connection pairing state (synchronized with reader-config.json)
    browser_reg_status: RegistrationStatus,
    reader_exe_path: Option<PathBuf>,
    browser_chrome_ids_input: String,
    settings_show_advanced: bool,
    #[cfg(test)]
    test_export_log: Option<Vec<Vec<String>>>,
    #[cfg(test)]
    test_export_direct_paste_log: Option<Vec<bool>>,
    #[cfg(test)]
    test_native_copy_log: Option<Vec<(String, bool)>>,
    #[cfg(test)]
    test_direct_paste_log: Option<Vec<TargetWindow>>,
    #[cfg(test)]
    test_has_tray: Option<bool>,
}

impl ClipRelayApp {
    fn new(core: Arc<SharedCore>, initial_settings: RelaySettings) -> Self {
        let (tx, rx) = mpsc::channel();
        let (items, stats) = core
            .with_db(|db| Ok((db.list_item_summaries()?, db.stats()?)))
            .unwrap_or_else(|_| (Vec::new(), StorageStats::default()));

        let theme_choice = ThemeChoice::from_settings(&initial_settings);
        let font_scale = FontScalePreset::from_str(&initial_settings.font_scale_preset);
        let filter_kind = FilterKind::from_str(&initial_settings.filter_kind);
        let selected_id = initial_settings
            .selected_item_id
            .clone()
            .filter(|id| items.iter().any(|it| it.id == *id))
            .or_else(|| items.first().map(|it| it.id.clone()));

        let sidebar_width = initial_settings.sidebar_width.clamp(256.0, 460.0);
        let tree_pane_height = initial_settings.tree_pane_height.clamp(130.0, 520.0);
        let preview_word_wrap = initial_settings.preview_word_wrap;
        let reader_exe_path = resolve_reader_exe();
        let target_exe = reader_exe_path
            .clone()
            .unwrap_or_else(expected_reader_exe);
        let browser_reg_status = inspect_registration_status(&target_exe);
        let browser_chrome_ids_input = load_saved_chrome_extension_ids().join(", ");

        let (hotkey_enabled, hotkey_input, hotkey_status, hotkey_error) =
            match normalize_optional_hotkey(initial_settings.global_hotkey.as_deref()) {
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
                    DEFAULT_RELAY_HOTKEY.to_string(),
                    HotkeyStatus::Disabled,
                    None,
                ),
                Err(err) => {
                    let raw = initial_settings
                        .global_hotkey
                        .clone()
                        .unwrap_or_else(|| DEFAULT_RELAY_HOTKEY.to_string());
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
            core,
            tx,
            rx,
            waker: None,
            shared_waker: Arc::new(Mutex::new(None)),
            quit_requested: Arc::new(AtomicBool::new(false)),
            _quit_guard: None,
            single_instance: None,
            tray: None,
            tray_init_attempted: false,
            tray_menu_dirty: false,
            pending_hide_to_tray: false,
            pending_direct_paste_dismiss: false,
            paste_target_window: None,
            paste_target_saw_focus: false,
            pending_direct_paste_target: None,
            hotkey_manager: None,
            hotkey_init_attempted: false,
            hotkey_toggle_requested: Arc::new(AtomicBool::new(false)),
            hotkey_status,
            hotkey_enabled,
            hotkey_input,
            hotkey_error,
            hotkey_recording: false,
            ingest_pipe: None,
            ingest_pipe_restarting: false,
            ingest_pipe_restart_thread: None,
            watcher_started: false,
            initial_preview_requested: false,
            items,
            stats,
            set_max_archive_mb: initial_settings.max_archive_mb.clamp(5, 500) as u32,
            set_chunk_size_mb: initial_settings.chunk_size_mb.min(5000) as u32,
            set_max_items: initial_settings.max_items.clamp(10, 5000) as u32,
            set_max_total_mb: initial_settings.max_total_mb.clamp(50, 20_000) as u32,
            set_excluded_apps_input: initial_settings.excluded_apps.join(", "),
            settings_dialog_open: false,
            settings: initial_settings,
            theme_choice,
            font_scale,
            filter_kind,
            selected_tag: None,
            selected_id,
            checked_ids: HashSet::new(),
            search_query: String::new(),
            search_debounce: SearchDebounceController::new(),
            search_match_ids: None,
            search_version: 0,
            tree_filter: String::new(),
            collapsed_dirs: HashSet::new(),
            sidebar_width,
            tree_pane_height,
            latest_normal_size: None,
            tag_input_open: false,
            tag_input_value: String::new(),
            tag_input_focus_requested: false,
            inline_edit: None,
            inline_edit_seq: 0,
            app_logo: Bitmap::from_png(APP_ICON_PNG).ok(),
            items_version: 0,
            filter_cache_sig: (FilterKind::All, None, String::new(), u64::MAX, u64::MAX),
            cached_filtered_indices: Vec::new(),
            cached_filter_counts: [0; 6],
            cached_tag_counts: Vec::new(),
            detail_cache: HashMap::new(),
            detail_seq: 0,
            detail_loading_id: None,
            tree_cache_sig: (String::new(), String::new(), u64::MAX),
            tree_version: 0,
            cached_tree_rows: Vec::new(),
            cached_tree_stats: ArchiveTreeStats::default(),
            #[cfg(test)]
            tree_cache_rebuilds: 0,
            preview_seq: 0,
            active_preview: None,
            image_actual_size: false,
            preview_word_wrap,
            next_mutation_seq: 0,
            pin_mutation_seq: HashMap::new(),
            unchecked_mutation_seq: HashMap::new(),
            multipart: None,
            status_text: "就绪 · 按 Ctrl+V 粘贴入站，按 Enter 复制送入 AI".to_string(),
            status_is_error: false,
            busy_count: 0,
            pending_toasts: Vec::new(),
            pending_save_item_id: None,
            pending_appearance: None,
            pending_font_scale: None,
            pending_always_on_top: None,
            focus_search_requested: false,
            input_focused_last_frame: false,
            open_settings_requested: false,
            open_confirm_clear_requested: false,
            pending_delete: None,
            pending_delete_window: PENDING_DELETE_UNDO_WINDOW,
            pending_delete_extensions: 0,
            pending_delete_hovered: false,
            pending_delete_hover_since: None,
            pending_delete_paused_accum: Duration::ZERO,
            pending_delete_active: Arc::new(AtomicBool::new(false)),
            pending_delete_ticker_running: Arc::new(AtomicBool::new(false)),
            pending_delete_generation: Arc::new(AtomicU64::new(0)),
            ide_ingest_banner: None,
            scroll_to_selected: true,
            #[cfg(test)]
            ingest_pipe_status_override: None,
            #[cfg(test)]
            ingest_pipe_test_name_override: Some(unique_test_ingest_pipe_name()),
            #[cfg(test)]
            ingest_pipe_test_publish_endpoint: false,
            browser_reg_status,
            reader_exe_path,
            browser_chrome_ids_input,
            settings_show_advanced: false,
            #[cfg(test)]
            test_export_log: None,
            #[cfg(test)]
            test_export_direct_paste_log: None,
            #[cfg(test)]
            test_native_copy_log: None,
            #[cfg(test)]
            test_direct_paste_log: None,
            #[cfg(test)]
            test_has_tray: None,
        }
    }

    fn ingest_pipe_spawn_config(&self) -> (Option<String>, bool) {
        #[cfg(test)]
        {
            (
                self.ingest_pipe_test_name_override.clone(),
                self.ingest_pipe_test_publish_endpoint,
            )
        }
        #[cfg(not(test))]
        {
            (None, true)
        }
    }

    fn start_ingest_pipe(&mut self) {
        if self.core.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let (pipe_name_override, publish_endpoint) = self.ingest_pipe_spawn_config();
        self.ingest_pipe = Some(spawn_ingest_pipe_server_with_options(
            Arc::clone(&self.core),
            self.tx.clone(),
            Arc::clone(&self.shared_waker),
            pipe_name_override,
            publish_endpoint,
        ));
    }

    fn restart_ingest_pipe(&mut self) {
        if self.ingest_pipe_restarting || self.core.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        if let Some(prev_handle) = self.ingest_pipe_restart_thread.take() {
            let _ = prev_handle.join();
        }
        self.ingest_pipe_restarting = true;
        // Move the previous server off the UI thread so dropping/joining worker threads
        // (or tearing down an active client pipe) never blocks a UI frame.
        let old_pipe = self.ingest_pipe.take();
        let (pipe_name_override, publish_endpoint) = self.ingest_pipe_spawn_config();
        let core_bg = Arc::clone(&self.core);
        let tx_bg = self.tx.clone();
        let waker_bg = Arc::clone(&self.shared_waker);
        match std::thread::Builder::new()
            .name("clip-relay-ingest-restart".to_string())
            .spawn(move || {
                drop(old_pipe);
                if core_bg.shutting_down.load(Ordering::SeqCst) {
                    return;
                }
                let server = spawn_ingest_pipe_server_with_options(
                    Arc::clone(&core_bg),
                    tx_bg.clone(),
                    Arc::clone(&waker_bg),
                    pipe_name_override,
                    publish_endpoint,
                );
                let status = server.wait_until_settled(Duration::from_secs(5));
                if core_bg.shutting_down.load(Ordering::SeqCst) {
                    drop(server);
                    return;
                }
                let _ = tx_bg.send(AppEvent::IngestPipeRestarted { server, status });
                wake_shared_waker(&waker_bg);
            }) {
            Ok(handle) => {
                self.ingest_pipe_restart_thread = Some(handle);
            }
            Err(err) => {
                self.ingest_pipe_restarting = false;
                self.push_toast(format!("无法启动 IDE 管道重启线程（{err}）"), true);
            }
        }
    }

    fn current_ingest_pipe_status(&self) -> IngestPipeStatus {
        #[cfg(test)]
        if let Some(status) = &self.ingest_pipe_status_override {
            return status.clone();
        }
        let (pipe_name_override, publish_endpoint) = self.ingest_pipe_spawn_config();
        let pipe_name = pipe_name_override.unwrap_or_else(ingest_pipe_name);
        if self.ingest_pipe_restarting {
            return IngestPipeStatus::starting(pipe_name, ingest_endpoint_path(), publish_endpoint);
        }
        if let Some(pipe) = &self.ingest_pipe {
            pipe.status()
        } else {
            #[cfg(windows)]
            {
                IngestPipeStatus::starting(pipe_name, ingest_endpoint_path(), publish_endpoint)
            }
            #[cfg(not(windows))]
            {
                IngestPipeStatus::unsupported(pipe_name, ingest_endpoint_path())
            }
        }
    }

    fn item_matches_active_search(&self, item: &RelayItemSummary) -> bool {
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        if let Some(matched) = &self.search_match_ids {
            return matched.contains(&item.id);
        }
        item.title.to_lowercase().contains(&q) || item.preview_text.to_lowercase().contains(&q)
    }

    fn jump_to_ide_ingest_item(&mut self) {
        let Some(notice) = self.ide_ingest_banner.take() else {
            return;
        };
        let Some(target) = self
            .items
            .iter()
            .find(|it| it.id == notice.item_id && !self.is_pending_delete(&it.id))
            .cloned()
        else {
            return;
        };

        if !self.filter_kind.matches(&target) {
            self.filter_kind = FilterKind::All;
        }
        if !self.search_query.trim().is_empty() && !self.item_matches_active_search(&target) {
            self.search_query.clear();
            self.search_debounce.reset();
            self.search_match_ids = None;
            self.search_version = self.search_version.wrapping_add(1);
        }

        let id = target.id.clone();
        let changed = self.selected_id.as_deref() != Some(id.as_str());
        self.selected_id = Some(id.clone());
        self.settings.selected_item_id = Some(id);
        self.scroll_to_selected = true;
        if changed {
            self.collapsed_dirs.clear();
            self.tree_filter.clear();
            self.tree_version = self.tree_version.wrapping_add(1);
            self.active_preview = None;
            self.sync_archive_cache_for_selection();
            self.save_settings_async(false);
            self.request_default_preview_for_selected();
        }
    }

    fn dismiss_ide_ingest_banner(&mut self) {
        self.ide_ingest_banner = None;
    }

    fn refresh_browser_bridge_state(&mut self, reload_saved_ids: bool) {
        self.reader_exe_path = resolve_reader_exe();
        let target_exe = self
            .reader_exe_path
            .clone()
            .unwrap_or_else(expected_reader_exe);
        self.browser_reg_status = inspect_registration_status(&target_exe);
        if reload_saved_ids {
            self.browser_chrome_ids_input = load_saved_chrome_extension_ids().join(", ");
        }
    }

    fn build_tray_menu(&self) -> TrayMenu {
        let toggle_label = format_tray_toggle_label(self.hotkey_status.active_shortcut());
        TrayMenu::new()
            .item(TrayItem::new("show", "显示主窗口"))
            .item(TrayItem::new("toggle", toggle_label))
            .separator()
            .item(
                TrayItem::new("pin", "窗口始终置顶")
                    .checked(self.settings.always_on_top),
            )
            .item(
                TrayItem::new("auto_capture", "自动监听剪贴板")
                    .checked(self.settings.auto_capture),
            )
            .separator()
            .item(TrayItem::new("clear_unpinned", "清空未置顶记录…"))
            .separator()
            .item(TrayItem::new("quit", "退出 ClipRelay"))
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
        let initial_spec = match normalize_optional_hotkey(self.settings.global_hotkey.as_deref()) {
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
                self.settings.global_hotkey = Some(canonical.clone());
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
                self.settings.global_hotkey = None;
                self.hotkey_status = if let Some(mgr) = self.hotkey_manager.as_mut() {
                    mgr.update(None)
                } else {
                    HotkeyStatus::Disabled
                };
            }
        }
        self.tray_menu_dirty = true;
        self.save_settings_async(false);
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

    fn should_hide_to_tray(&self) -> bool {
        !self.quit_requested.load(Ordering::SeqCst)
            && self.settings.minimize_to_tray
            && self.tray.is_some()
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
        self.flush_pending_delete();
        self.flush_pending_excluded_apps_if_dirty();
        self.core.archive_cache.clear();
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
        let excluded_apps = self.settings.excluded_apps.clone();
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let outcome = restore_focus_and_paste(target, &excluded_apps);
            if let Some(msg) = outcome.failure_status_message() {
                let _ = tx.send(AppEvent::Message {
                    text: msg.to_string(),
                    is_error: true,
                    toast: true,
                    clears_busy: false,
                });
                if let Some(w) = waker {
                    w.wake();
                }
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
        let excluded_apps = self.settings.excluded_apps.clone();
        if let Some(target) = self.pending_direct_paste_target {
            // Hand off foreground activation privilege while ClipRelay is still foreground.
            prepare_foreground_handoff(target, &excluded_apps);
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
        let excluded_apps = self.settings.excluded_apps.clone();
        if let Some(target) = self.pending_direct_paste_target {
            // Hand off foreground activation privilege while ClipRelay is still foreground.
            prepare_foreground_handoff(target, &excluded_apps);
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
        if !self.settings.direct_paste_on_enter {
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
        if let Some(w) = &self.waker {
            w.wake();
        }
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

    fn toggle_hotkey_enabled(&mut self, enable: bool) {
        if enable {
            self.hotkey_enabled = true;
            let candidate = if self.hotkey_input.trim().is_empty() {
                DEFAULT_RELAY_HOTKEY.to_string()
            } else {
                self.hotkey_input.clone()
            };
            self.hotkey_input = candidate;
            self.apply_hotkey_input_text();
        } else {
            self.apply_global_hotkey(None);
        }
    }

    fn stop_ingest_pipe_for_shutdown(&mut self) {
        // Signal shutdown before stopping/joining the pipe restart thread so an in-flight
        // restart cannot spawn a fresh pipe server or publish an endpoint file for an exiting PID.
        self.core.mark_shutting_down();
        self.ingest_pipe.take();
        if let Some(handle) = self.ingest_pipe_restart_thread.take() {
            let _ = handle.join();
        }
        self.ingest_pipe_restarting = false;
        while let Ok(ev) = self.rx.try_recv() {
            if let AppEvent::IngestPipeRestarted { server, .. } = ev {
                drop(server);
            }
        }
    }

    fn perform_clean_shutdown(&mut self, app: &mut AppControl<'_>) {
        self.stop_ingest_pipe_for_shutdown();
        self.hotkey_manager.take();
        self.tray.take();
        self.single_instance.take();
        self.flush_pending_delete_sync();
        self.core.close_cleanly(self.current_persisted_settings());
        app.quit();
    }

    fn push_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.pending_toasts.push(PendingToast {
            text: text.into(),
            is_error,
        });
    }

    fn register_waker(&mut self, w: Waker) {
        if self.waker.is_none() {
            if let Ok(mut slot) = self.shared_waker.lock() {
                *slot = Some(w.clone());
            }
            self.waker = Some(w.clone());
            // Re-check quit_requested after storing the waker so a `--quit` signal arriving
            // during cold start immediately wakes the event loop instead of timing out.
            if self.quit_requested.load(Ordering::SeqCst) {
                w.wake();
            }
        }
        if !self.initial_preview_requested {
            self.initial_preview_requested = true;
            self.request_default_preview_for_selected();
        }
    }

    fn is_pending_delete(&self, id: &str) -> bool {
        self.pending_delete
            .as_ref()
            .map(|(pid, _)| pid == id)
            .unwrap_or(false)
    }

    fn visible_unpinned_count(&self) -> usize {
        self.items
            .iter()
            .filter(|it| !it.pinned && !self.is_pending_delete(&it.id))
            .count()
    }

    fn selected_item(&self) -> Option<&RelayItemSummary> {
        let id = self.selected_id.as_deref()?;
        if self.is_pending_delete(id) {
            return None;
        }
        self.items.iter().find(|it| it.id == id)
    }

    #[cfg(test)]
    fn count_for_filter(&self, filter: FilterKind) -> usize {
        self.items
            .iter()
            .filter(|it| !self.is_pending_delete(&it.id) && filter.matches(it))
            .count()
    }

    fn apply_search_sync_outcome(&mut self, outcome: SearchSyncOutcome) -> bool {
        match outcome {
            SearchSyncOutcome::Idle => false,
            SearchSyncOutcome::Cleared => {
                self.search_match_ids = None;
                self.search_version = self.search_version.wrapping_add(1);
                false
            }
            SearchSyncOutcome::Scheduled => {
                if self.search_match_ids.take().is_some() {
                    self.search_version = self.search_version.wrapping_add(1);
                }
                false
            }
            SearchSyncOutcome::Dispatch { seq, query } => {
                self.search_match_ids = None;
                self.search_version = self.search_version.wrapping_add(1);
                spawn_search_items(
                    Arc::clone(&self.core),
                    seq,
                    query,
                    self.tx.clone(),
                    self.waker.clone(),
                );
                true
            }
        }
    }

    fn dispatch_search_query(&mut self) {
        self.search_match_ids = None;
        self.search_version = self.search_version.wrapping_add(1);
        if let Some((seq, query)) = self.search_debounce.dispatch(&self.search_query) {
            spawn_search_items(
                Arc::clone(&self.core),
                seq,
                query,
                self.tx.clone(),
                self.waker.clone(),
            );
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

    fn ensure_filtered_cache(&mut self) {
        self.sync_search_query();
        let sig = (
            self.filter_kind,
            self.selected_tag.clone(),
            self.search_query.clone(),
            self.items_version,
            self.search_version,
        );
        if self.filter_cache_sig == sig {
            return;
        }
        let mut counts = [0usize; 6];
        let mut tag_map: HashMap<String, usize> = HashMap::new();
        for it in &self.items {
            if self.is_pending_delete(&it.id) {
                continue;
            }
            counts[0] += 1;
            match it.kind {
                ItemKind::Archive | ItemKind::Code => counts[1] += 1,
                ItemKind::Image => counts[2] += 1,
                ItemKind::File => counts[3] += 1,
                ItemKind::Text => counts[4] += 1,
            }
            if it.pinned {
                counts[5] += 1;
            }
            for tag in &it.tags {
                *tag_map.entry(tag.clone()).or_insert(0) += 1;
            }
        }
        self.cached_filter_counts = counts;
        let mut tag_counts: Vec<(String, usize)> = tag_map.into_iter().collect();
        tag_counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if let Some(ref active_tag) = self.selected_tag {
            if !tag_counts.iter().any(|(t, _)| t == active_tag) {
                self.selected_tag = None;
            }
        }
        self.cached_tag_counts = tag_counts;

        let q = self.search_query.trim().to_string();
        let active_tag = self.selected_tag.as_deref();
        self.cached_filtered_indices = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                if self.is_pending_delete(&it.id) {
                    return false;
                }
                if !self.filter_kind.matches(it) {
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
                if let Some(matched) = &self.search_match_ids {
                    return matched.contains(&it.id);
                }
                item_matches_query_fallback(&it.title, &it.preview_text, &it.tags, &q)
            })
            .map(|(i, _)| i)
            .collect();
        self.filter_cache_sig = (
            self.filter_kind,
            self.selected_tag.clone(),
            self.search_query.clone(),
            self.items_version,
            self.search_version,
        );
    }

    fn ensure_tree_cache(&mut self) {
        let Some(item_id) = self.selected_id.as_deref() else {
            self.cached_tree_rows.clear();
            self.cached_tree_stats = ArchiveTreeStats::default();
            self.tree_cache_sig = (String::new(), String::new(), u64::MAX);
            return;
        };
        let Some(detail) = self.detail_cache.get(item_id) else {
            self.cached_tree_rows.clear();
            self.cached_tree_stats = ArchiveTreeStats::default();
            self.tree_cache_sig = (String::new(), String::new(), u64::MAX);
            return;
        };
        if self.tree_cache_sig.0 == item_id
            && self.tree_cache_sig.1 == self.tree_filter
            && self.tree_cache_sig.2 == self.tree_version
        {
            return;
        }
        self.cached_tree_rows = build_flat_tree_rows(
            &detail.manifest,
            &detail.unchecked_paths,
            &self.collapsed_dirs,
            &self.tree_filter,
        );
        self.cached_tree_stats =
            compute_archive_tree_stats(&detail.manifest, &detail.unchecked_paths);
        self.tree_cache_sig = (item_id.to_string(), self.tree_filter.clone(), self.tree_version);
        #[cfg(test)]
        {
            self.tree_cache_rebuilds += 1;
        }
    }

    fn drain_events(&mut self) {
        self.flush_debounced_search_if_due();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::Snapshot {
                    payload,
                    clears_busy,
                } => {
                    if clears_busy {
                        self.busy_count = self.busy_count.saturating_sub(1);
                    }
                    self.apply_snapshot(payload);
                    if !self.search_query.trim().is_empty() {
                        self.dispatch_search_query();
                    }
                }
                AppEvent::FullTextForEditLoaded { seq, item_id, text } => {
                    if let Some(edit) = self.inline_edit.as_mut() {
                        if edit.body_load_seq == seq && edit.item_id == item_id {
                            edit.original_body = text.clone();
                            edit.body = text;
                            edit.body_editable = true;
                            edit.body_unavailable_reason = None;
                            edit.body_loading = false;
                        }
                    }
                }
                AppEvent::FullTextForEditUnavailable {
                    seq,
                    item_id,
                    reason,
                } => {
                    if let Some(edit) = self.inline_edit.as_mut() {
                        if edit.body_load_seq == seq && edit.item_id == item_id {
                            edit.body_editable = false;
                            edit.body_unavailable_reason = Some(reason.clone());
                            edit.body_loading = false;
                            self.status_text = reason;
                            self.status_is_error = false;
                        }
                    }
                }
                AppEvent::FullTextForEditFailed {
                    seq,
                    item_id,
                    error,
                } => {
                    let matches_active = self
                        .inline_edit
                        .as_ref()
                        .map(|e| e.body_load_seq == seq && e.item_id == item_id)
                        .unwrap_or(false);
                    if matches_active {
                        self.inline_edit = None;
                        self.status_text = format!("加载完整正文失败: {error}");
                        self.status_is_error = true;
                        self.pending_toasts.push(PendingToast {
                            text: self.status_text.clone(),
                            is_error: true,
                        });
                    }
                }
                AppEvent::ItemEdited {
                    seq,
                    payload,
                    item_id,
                    detail,
                    reload_preview,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if self
                        .inline_edit
                        .as_ref()
                        .is_some_and(|e| e.item_id == item_id && e.body_load_seq == seq)
                    {
                        self.inline_edit = None;
                    }
                    self.detail_cache.insert(item_id.clone(), Arc::new(detail));
                    self.tree_version = self.tree_version.wrapping_add(1);
                    self.apply_snapshot(payload);
                    if reload_preview && self.selected_id.as_deref() == Some(item_id.as_str()) {
                        self.request_default_preview_for_selected();
                    }
                    if !self.search_query.trim().is_empty() {
                        self.dispatch_search_query();
                    }
                }
                AppEvent::ItemEditFailed {
                    seq,
                    item_id,
                    error,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if let Some(edit) = self.inline_edit.as_mut() {
                        if edit.item_id == item_id && edit.body_load_seq == seq {
                            edit.saving = false;
                        }
                    }
                    let msg = format!("保存修改失败: {error}");
                    self.status_text = msg.clone();
                    self.status_is_error = true;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: true,
                    });
                }
                AppEvent::ItemDetail(loaded) => {
                    if self.items.iter().any(|it| it.id == loaded.item_id) {
                        self.detail_cache
                            .insert(loaded.item_id.clone(), Arc::new(loaded.detail));
                    }
                    if loaded.seq == self.detail_seq
                        && self.selected_id.as_deref() == Some(loaded.item_id.as_str())
                    {
                        self.detail_loading_id = None;
                        self.tree_version = self.tree_version.wrapping_add(1);
                        let first_path = self
                            .detail_cache
                            .get(&loaded.item_id)
                            .and_then(|d| d.manifest.first())
                            .map(|m| m.path.clone());
                        if let Some(path) = first_path {
                            self.request_preview(loaded.item_id, path);
                        } else {
                            self.active_preview = None;
                        }
                    }
                }
                AppEvent::ItemDetailFailed {
                    seq,
                    item_id,
                    error,
                } => {
                    if seq == self.detail_seq
                        && self.detail_loading_id.as_deref() == Some(item_id.as_str())
                    {
                        self.detail_loading_id = None;
                    }
                    self.status_text = format!("读取详情失败: {error}");
                    self.status_is_error = true;
                }
                AppEvent::SearchResults(res) => {
                    if res.seq == self.search_debounce.seq()
                        && res.query == self.search_query.trim()
                    {
                        self.search_match_ids = Some(res.matched_ids.into_iter().collect());
                        self.search_version = self.search_version.wrapping_add(1);
                    }
                }
                AppEvent::ExportDone(out) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.status_text = out.status.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: out.status,
                        is_error: false,
                    });
                    if out.parts.len() > 1 {
                        let mut copied = HashSet::new();
                        copied.insert(0);
                        self.multipart = Some(MultipartState {
                            archive_name: out.archive_name,
                            parts: out.parts,
                            copied_parts: copied,
                            last_copied_idx: 0,
                        });
                    } else {
                        self.multipart = None;
                        if out.direct_paste {
                            self.schedule_direct_paste_after_copy();
                        }
                    }
                }
                AppEvent::NativeCopyDone {
                    status,
                    direct_paste,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.status_text = status.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: status,
                        is_error: false,
                    });
                    if direct_paste {
                        self.schedule_direct_paste_after_copy();
                    }
                }
                AppEvent::ItemRedactionUpdated {
                    item_id,
                    detail,
                    enabled,
                    redacted_count,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.detail_cache
                        .insert(item_id.clone(), Arc::new(detail));
                    self.tree_version = self.tree_version.wrapping_add(1);
                    if self.selected_id.as_deref() == Some(item_id.as_str()) {
                        let preview_path = self
                            .active_preview
                            .as_ref()
                            .filter(|p| p.item_id == item_id)
                            .map(|p| p.entry_path.clone());
                        if let Some(path) = preview_path {
                            self.request_preview(item_id.clone(), path);
                        } else {
                            self.request_default_preview_for_selected();
                        }
                    }
                    let msg = if enabled {
                        if redacted_count > 0 {
                            format!("已开启出站脱敏（{redacted_count} 处密钥将在导出/复制/另存为及预览时自动替换为 [REDACTED:RULE]，原文件不受影响）")
                        } else {
                            "已开启出站脱敏（原文件不受影响）".to_string()
                        }
                    } else {
                        "已撤销脱敏，恢复原始内容".to_string()
                    };
                    self.status_text = msg.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: false,
                    });
                }
                AppEvent::ItemPlainTextOverrideUpdated {
                    item_id,
                    detail,
                    enabled,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if self.items.iter().any(|it| it.id == item_id) {
                        self.detail_cache
                            .insert(item_id.clone(), Arc::new(detail));
                    }
                    self.tree_version = self.tree_version.wrapping_add(1);
                    if self.selected_id.as_deref() == Some(item_id.as_str()) {
                        let preview_path = self
                            .active_preview
                            .as_ref()
                            .filter(|p| p.item_id == item_id)
                            .map(|p| p.entry_path.clone());
                        if let Some(path) = preview_path {
                            self.request_preview(item_id.clone(), path);
                        } else {
                            self.request_default_preview_for_selected();
                        }
                    }
                    let msg = if enabled {
                        "已临时放行原样导出（仅本次会话生效，重启后恢复默认拦截，不修改数据库）"
                            .to_string()
                    } else {
                        "已恢复敏感密钥默认拦截".to_string()
                    };
                    self.status_text = msg.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: false,
                    });
                }
                AppEvent::BatchRedactionUpdated {
                    updated,
                    redacted_count,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    let updated_count = updated.len();
                    let mut selected_affected = false;
                    for (item_id, detail) in updated {
                        if self.items.iter().any(|it| it.id == item_id) {
                            self.detail_cache
                                .insert(item_id.clone(), Arc::new(detail));
                        }
                        if self.selected_id.as_deref() == Some(item_id.as_str()) {
                            selected_affected = true;
                        }
                    }
                    self.tree_version = self.tree_version.wrapping_add(1);
                    if selected_affected {
                        if let Some(sel_id) = self.selected_id.clone() {
                            let preview_path = self
                                .active_preview
                                .as_ref()
                                .filter(|p| p.item_id == sel_id)
                                .map(|p| p.entry_path.clone());
                            if let Some(path) = preview_path {
                                self.request_preview(sel_id, path);
                            } else {
                                self.request_default_preview_for_selected();
                            }
                        }
                    }
                    let msg = if redacted_count > 0 {
                        format!(
                            "已批量为 {updated_count} 条纯文本开启出站脱敏（共 {redacted_count} 处密钥将在导出/复制/另存为时自动替换为 [REDACTED:RULE]，原文件不受影响）"
                        )
                    } else {
                        format!("已批量为 {updated_count} 条纯文本开启出站脱敏（原文件不受影响）")
                    };
                    self.status_text = msg.clone();
                    self.status_is_error = false;
                    self.pending_toasts.push(PendingToast {
                        text: msg,
                        is_error: false,
                    });
                }
                AppEvent::Preview(preview) => {
                    if preview.seq == self.preview_seq
                        && self.selected_id.as_deref() == Some(preview.item_id.as_str())
                    {
                        self.image_actual_size = false;
                        self.active_preview = Some(preview);
                    }
                }
                AppEvent::Message {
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
                AppEvent::RollbackPinned {
                    item_id,
                    pinned,
                    seq,
                    error,
                } => {
                    if self.pin_mutation_seq.get(&item_id) != Some(&seq) {
                        continue;
                    }
                    self.pin_mutation_seq.remove(&item_id);
                    if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
                        item.pinned = pinned;
                        self.stats.pinned_items =
                            self.items.iter().filter(|it| it.pinned).count();
                        self.items.sort_by(|a, b| {
                            b.pinned
                                .cmp(&a.pinned)
                                .then_with(|| b.updated_at.cmp(&a.updated_at))
                        });
                        self.items_version = self.items_version.wrapping_add(1);
                    }
                    self.status_text = error.clone();
                    self.status_is_error = true;
                    self.pending_toasts.push(PendingToast {
                        text: error,
                        is_error: true,
                    });
                }
                AppEvent::RollbackUnchecked {
                    item_id,
                    unchecked,
                    seq,
                    error,
                } => {
                    if self.unchecked_mutation_seq.get(&item_id) != Some(&seq) {
                        continue;
                    }
                    self.unchecked_mutation_seq.remove(&item_id);
                    if let Some(detail) = self.detail_cache.get_mut(&item_id) {
                        Arc::make_mut(detail).unchecked_paths = unchecked;
                        self.tree_version = self.tree_version.wrapping_add(1);
                    }
                    self.status_text = error.clone();
                    self.status_is_error = true;
                    self.pending_toasts.push(PendingToast {
                        text: error,
                        is_error: true,
                    });
                }
                AppEvent::IngestPipeStatusChanged => {}
                AppEvent::IngestPipeRestarted { server, status } => {
                    self.ingest_pipe_restarting = false;
                    if let Some(handle) = self.ingest_pipe_restart_thread.take() {
                        let _ = handle.join();
                    }
                    if self.core.shutting_down.load(Ordering::SeqCst) {
                        drop(server);
                        continue;
                    }
                    self.ingest_pipe = Some(server);
                    let (msg, is_error) = restart_ingest_pipe_toast(&status);
                    self.push_toast(msg, is_error);
                }
            }
        }
    }

    fn apply_snapshot(&mut self, snap: SnapshotPayload) {
        let had_visible_items = self.items.iter().any(|i| !self.is_pending_delete(&i.id));
        self.items = snap.items;
        self.stats = snap.stats;
        self.pin_mutation_seq.clear();
        self.unchecked_mutation_seq.clear();
        self.items_version = self.items_version.wrapping_add(1);
        self.tree_version = self.tree_version.wrapping_add(1);

        let all_db_ids: HashSet<String> = self.items.iter().map(|i| i.id.clone()).collect();
        self.core.retain_redacted_items(&all_db_ids);

        let valid_ids: HashSet<&str> = self
            .items
            .iter()
            .filter(|i| !self.is_pending_delete(&i.id))
            .map(|i| i.id.as_str())
            .collect();
        self.detail_cache
            .retain(|id, _| valid_ids.contains(id.as_str()));

        let mut selection_changed = false;
        if let Some(sel) = snap.select_id {
            if valid_ids.contains(sel.as_str()) {
                // New item pasted or dropped -> clear stale multi-select & ensure visible in list
                self.checked_ids.clear();
                if let Some(new_item) = self.items.iter().find(|i| i.id == sel) {
                    if !self.filter_kind.matches(new_item) {
                        self.filter_kind = FilterKind::All;
                    }
                    if let Some(ref active_tag) = self.selected_tag {
                        if !new_item.tags.iter().any(|t| t == active_tag) {
                            self.selected_tag = None;
                        }
                    }
                    if !self.search_query.trim().is_empty() {
                        self.search_query.clear();
                        self.search_debounce.reset();
                        self.search_match_ids = None;
                        self.search_version = self.search_version.wrapping_add(1);
                    }
                }
                self.selected_id = Some(sel.clone());
                self.settings.selected_item_id = Some(sel);
                self.collapsed_dirs.clear();
                self.tree_filter.clear();
                self.tree_version = self.tree_version.wrapping_add(1);
                self.scroll_to_selected = true;
                selection_changed = true;
                self.save_settings_async(false);
            } else {
                self.checked_ids.retain(|id| valid_ids.contains(id.as_str()));
            }
        } else {
            self.checked_ids.retain(|id| valid_ids.contains(id.as_str()));
            let needs_fallback_selection = !had_visible_items
                || self
                    .selected_id
                    .as_deref()
                    .map(|id| !valid_ids.contains(id))
                    .unwrap_or(true);
            if needs_fallback_selection {
                self.selected_id = self
                    .items
                    .iter()
                    .find(|i| !self.is_pending_delete(&i.id))
                    .map(|i| i.id.clone());
                self.settings.selected_item_id = self.selected_id.clone();
                self.collapsed_dirs.clear();
                self.tree_filter.clear();
                self.tree_version = self.tree_version.wrapping_add(1);
                self.scroll_to_selected = true;
                selection_changed = true;
                self.save_settings_async(false);
            }
        }

        if let Some(notice) = snap.background_ingest {
            let notice_valid = !self.is_pending_delete(&notice.item_id)
                && self.items.iter().any(|i| i.id == notice.item_id);
            if notice_valid {
                self.ide_ingest_banner = Some(notice);
            }
        } else if self
            .ide_ingest_banner
            .as_ref()
            .map(|n| {
                self.is_pending_delete(&n.item_id)
                    || !self.items.iter().any(|i| i.id == n.item_id)
            })
            .unwrap_or(false)
        {
            self.ide_ingest_banner = None;
        }

        if let Some(status) = snap.status {
            self.status_text = status.clone();
            self.status_is_error = snap.is_error;
            if snap.toast || snap.is_error {
                self.pending_toasts.push(PendingToast {
                    text: status,
                    is_error: snap.is_error,
                });
            }
        }

        if !self.search_query.trim().is_empty() {
            self.dispatch_search_query();
        }

        self.sync_archive_cache_for_selection();

        if selection_changed {
            self.request_default_preview_for_selected();
        }
    }

    fn sync_archive_cache_for_selection(&self) {
        let active_sha = self
            .selected_item()
            .filter(|it| matches!(it.kind, ItemKind::Archive | ItemKind::Code))
            .map(|it| it.blob_sha256.as_str());
        self.core.archive_cache.retain_sha256(active_sha);
    }

    fn select_item(&mut self, id: String) {
        if self.selected_id.as_deref() == Some(id.as_str()) {
            return;
        }
        self.inline_edit = None;
        self.tag_input_open = false;
        self.tag_input_value.clear();
        self.selected_id = Some(id.clone());
        self.settings.selected_item_id = Some(id);
        self.collapsed_dirs.clear();
        self.tree_filter.clear();
        self.tree_version = self.tree_version.wrapping_add(1);
        self.active_preview = None;
        self.sync_archive_cache_for_selection();
        self.save_settings_async(false);
        self.request_default_preview_for_selected();
    }

    fn start_inline_edit_for_selected(&mut self) {
        let Some(item_id) = self.selected_id.clone() else {
            return;
        };
        let Some(item) = self.items.iter().find(|it| it.id == item_id).cloned() else {
            return;
        };
        let is_text_item = item.kind == ItemKind::Text;
        let was_redacted_on_open = is_text_item && self.core.is_item_redacted(&item.id);
        self.inline_edit_seq = self.inline_edit_seq.wrapping_add(1);
        let seq = self.inline_edit_seq;
        self.inline_edit = Some(InlineEditState {
            item_id: item.id.clone(),
            is_text_item,
            title: item.title,
            body: String::new(),
            original_body: String::new(),
            body_editable: false,
            body_unavailable_reason: None,
            body_loading: is_text_item,
            body_load_seq: seq,
            was_redacted_on_open,
            saving: false,
            focus_title_requested: true,
        });
        if is_text_item {
            spawn_load_full_text_for_edit(
                Arc::clone(&self.core),
                seq,
                item.id,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    fn cancel_inline_edit(&mut self) {
        if self.inline_edit.as_ref().is_some_and(|e| e.saving) {
            return;
        }
        self.inline_edit = None;
    }

    fn save_inline_edit(&mut self) {
        let (seq, item_id, trimmed_title, new_text) = {
            let Some(edit) = self.inline_edit.as_mut() else {
                return;
            };
            if edit.saving {
                return;
            }
            if edit.is_text_item && edit.body_loading {
                self.status_text = "正在加载完整未截断正文，请稍候再保存".to_string();
                self.status_is_error = false;
                return;
            }
            let trimmed_title = edit.title.trim().to_string();
            if trimmed_title.is_empty() {
                self.status_text = "标题不能为空".to_string();
                self.status_is_error = true;
                self.pending_toasts.push(PendingToast {
                    text: "标题不能为空".to_string(),
                    is_error: true,
                });
                return;
            }
            let new_text = if edit.is_text_item && edit.body_editable && edit.body != edit.original_body {
                Some(edit.body.clone())
            } else {
                None
            };
            edit.saving = true;
            (edit.body_load_seq, edit.item_id.clone(), trimmed_title, new_text)
        };
        self.busy_count += 1;
        spawn_save_inline_edit(
            Arc::clone(&self.core),
            seq,
            item_id,
            trimmed_title,
            new_text,
            self.settings.exclude_sensitive_by_default,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn add_tags_to_item(&mut self, item_id: &str, raw_input: &str) {
        let Some(item) = self.items.iter().find(|it| it.id == item_id) else {
            return;
        };
        let mut next_tags = item.tags.clone();
        for token in raw_input.split(|c: char| c.is_whitespace() || c == ',' || c == '，') {
            let cleaned = token.trim().trim_start_matches('#').trim();
            if !cleaned.is_empty() {
                next_tags.push(cleaned.to_string());
            }
        }
        let normalized = normalize_tags(&next_tags);
        if normalized == item.tags {
            return;
        }
        self.busy_count += 1;
        spawn_set_item_tags(
            Arc::clone(&self.core),
            item_id.to_string(),
            normalized,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn remove_tag_from_item(&mut self, item_id: &str, tag_to_remove: &str) {
        let Some(item) = self.items.iter().find(|it| it.id == item_id) else {
            return;
        };
        let next_tags: Vec<String> = item
            .tags
            .iter()
            .filter(|t| t.as_str() != tag_to_remove)
            .cloned()
            .collect();
        if next_tags.len() == item.tags.len() {
            return;
        }
        self.busy_count += 1;
        spawn_set_item_tags(
            Arc::clone(&self.core),
            item_id.to_string(),
            next_tags,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn step_selection(&mut self, step: ListNavStep) {
        self.ensure_filtered_cache();
        let len = self.cached_filtered_indices.len();
        if len == 0 {
            return;
        }
        let current_pos = self.selected_id.as_deref().and_then(|sel| {
            self.cached_filtered_indices
                .iter()
                .position(|&idx| self.items[idx].id == sel)
        });
        let next_pos = match step {
            ListNavStep::Down => current_pos.map_or(0, |pos| (pos + 1).min(len - 1)),
            ListNavStep::Up => current_pos.map_or(len - 1, |pos| pos.saturating_sub(1)),
            ListNavStep::Home => 0,
            ListNavStep::End => len - 1,
        };
        let next_id = self.items[self.cached_filtered_indices[next_pos]]
            .id
            .clone();
        self.select_item(next_id);
        self.scroll_to_selected = true;
    }

    fn active_filtered_selected_id(&mut self) -> Option<String> {
        self.ensure_filtered_cache();
        let sel = self.selected_id.as_deref()?;
        self.cached_filtered_indices
            .iter()
            .any(|&idx| self.items[idx].id == sel)
            .then(|| sel.to_string())
    }

    fn toggle_selected_checked(&mut self) {
        let Some(id) = self.active_filtered_selected_id() else {
            return;
        };
        if !self.checked_ids.remove(&id) {
            self.checked_ids.insert(id);
        }
    }

    fn delete_selected_item(&mut self) {
        let Some(id) = self.active_filtered_selected_id() else {
            return;
        };
        self.schedule_delete(id);
    }

    fn is_search_settling(&self) -> bool {
        self.search_debounce.has_pending()
            || (!self.search_query.trim().is_empty() && self.search_match_ids.is_none())
    }

    fn trigger_keyboard_export(&mut self, direct_paste: bool) {
        self.ensure_filtered_cache();
        if direct_paste && self.is_search_settling() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if self.cached_filtered_indices.is_empty() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if self.checked_ids.is_empty() && self.active_filtered_selected_id().is_none() {
            let first_id = self.items[self.cached_filtered_indices[0]].id.clone();
            self.select_item(first_id);
            self.scroll_to_selected = true;
        }
        self.trigger_export_ai_with_paste(None, direct_paste);
    }

    fn trigger_keyboard_native_copy(&mut self, direct_paste: bool) {
        self.ensure_filtered_cache();
        if direct_paste && self.is_search_settling() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        if self.cached_filtered_indices.is_empty() {
            if self.search_debounce.has_pending() {
                self.dispatch_search_query();
            }
            return;
        }
        let target_id = if let Some(id) = self.active_filtered_selected_id() {
            id
        } else {
            let first_id = self.items[self.cached_filtered_indices[0]].id.clone();
            self.select_item(first_id.clone());
            self.scroll_to_selected = true;
            first_id
        };
        self.trigger_copy_native(target_id, direct_paste);
    }

    fn trigger_copy_native(&mut self, item_id: String, direct_paste: bool) {
        #[cfg(test)]
        if let Some(log) = &mut self.test_native_copy_log {
            log.push((item_id, direct_paste));
            self.status_text = "测试桩：已捕获原生复制请求".to_string();
            self.status_is_error = false;
            return;
        }
        self.busy_count += 1;
        spawn_copy_native(
            Arc::clone(&self.core),
            item_id,
            direct_paste,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn request_preview(&mut self, item_id: String, entry_path: String) {
        self.preview_seq = self.preview_seq.wrapping_add(1);
        let seq = self.preview_seq;
        spawn_load_preview(
            Arc::clone(&self.core),
            seq,
            item_id,
            entry_path,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn request_item_detail(&mut self, item_id: String) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        let seq = self.detail_seq;
        self.detail_loading_id = Some(item_id.clone());
        spawn_load_item_detail(
            Arc::clone(&self.core),
            seq,
            item_id,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn request_default_preview_for_selected(&mut self) {
        let Some(item) = self.selected_item().cloned() else {
            self.detail_seq = self.detail_seq.wrapping_add(1);
            self.detail_loading_id = None;
            self.active_preview = None;
            return;
        };
        match item.kind {
            ItemKind::Image => {
                self.detail_seq = self.detail_seq.wrapping_add(1);
                self.detail_loading_id = None;
                self.request_preview(item.id, item.title);
            }
            ItemKind::Text => {
                self.request_preview(item.id.clone(), "text".to_string());
                if !self.detail_cache.contains_key(&item.id) {
                    self.request_item_detail(item.id);
                }
            }
            ItemKind::Archive | ItemKind::Code => {
                if let Some(detail) = self.detail_cache.get(&item.id) {
                    self.detail_seq = self.detail_seq.wrapping_add(1);
                    self.detail_loading_id = None;
                    if let Some(first) = detail.manifest.first() {
                        let first_path = first.path.clone();
                        self.request_preview(item.id, first_path);
                    } else {
                        self.active_preview = None;
                    }
                } else {
                    self.active_preview = None;
                    self.request_item_detail(item.id);
                }
            }
            ItemKind::File => {
                self.detail_seq = self.detail_seq.wrapping_add(1);
                self.detail_loading_id = None;
                self.active_preview = None;
            }
        }
    }

    fn trigger_paste_ingest(&mut self) {
        self.busy_count += 1;
        self.status_text = "正在读取剪贴板并入库…".to_string();
        self.status_is_error = false;
        spawn_ingest_clipboard(Arc::clone(&self.core), self.tx.clone(), self.waker.clone());
    }

    fn trigger_ingest_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.busy_count += 1;
        self.status_text = format!("正在打包入库 {} 项…", paths.len());
        self.status_is_error = false;
        spawn_ingest_paths(
            Arc::clone(&self.core),
            paths,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn trigger_export_ai(&mut self, explicit_ids: Option<Vec<String>>) {
        self.trigger_export_ai_with_paste(explicit_ids, false);
    }

    fn trigger_export_ai_with_paste(
        &mut self,
        explicit_ids: Option<Vec<String>>,
        direct_paste: bool,
    ) {
        let ids = if let Some(list) = explicit_ids {
            list
        } else if !self.checked_ids.is_empty() {
            self.items
                .iter()
                .filter(|it| self.checked_ids.contains(&it.id))
                .map(|it| it.id.clone())
                .collect()
        } else if let Some(sel) = &self.selected_id {
            vec![sel.clone()]
        } else if let Some(first) = self.items.first() {
            vec![first.id.clone()]
        } else {
            Vec::new()
        };

        if ids.is_empty() {
            self.status_text = "请先粘贴或拖入至少 1 条记录".to_string();
            self.status_is_error = true;
            self.pending_toasts.push(PendingToast {
                text: self.status_text.clone(),
                is_error: true,
            });
            return;
        }

        #[cfg(test)]
        if let Some(log) = &mut self.test_export_log {
            log.push(ids);
            if let Some(dp_log) = &mut self.test_export_direct_paste_log {
                dp_log.push(direct_paste);
            }
            self.status_text = "测试桩：已捕获导出请求".to_string();
            self.status_is_error = false;
            return;
        }

        self.busy_count += 1;
        self.status_text = if ids.len() > 1 {
            format!("正在合并打包 {} 项并写入剪贴板…", ids.len())
        } else {
            "正在编码并写入剪贴板…".to_string()
        };
        self.status_is_error = false;
        spawn_export_ai(
            Arc::clone(&self.core),
            ids,
            direct_paste,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn current_persisted_settings(&self) -> RelaySettings {
        let mut s = self.settings.clone();
        if let Some((w, h)) = self.latest_normal_size {
            s.window_width = w;
            s.window_height = h;
        }
        s.sidebar_width = self.sidebar_width.clamp(256.0, 460.0);
        s.tree_pane_height = self.tree_pane_height.clamp(130.0, 520.0);
        s.preview_word_wrap = self.preview_word_wrap;
        s.font_scale_preset = self.font_scale.as_str().to_string();
        s.theme_mode = Some(self.theme_choice.as_str().to_string());
        s.dark_mode = self.theme_choice != ThemeChoice::Light;
        s.filter_kind = self.filter_kind.as_str().to_string();
        s.selected_item_id = self.selected_id.clone();
        s.max_archive_mb = self.set_max_archive_mb.clamp(5, 500) as usize;
        s.chunk_size_mb = self.set_chunk_size_mb.min(5000) as usize;
        s.max_items = self.set_max_items.clamp(10, 5000) as usize;
        s.max_total_mb = self.set_max_total_mb.clamp(50, 20_000) as usize;
        s.excluded_apps = parse_excluded_apps_input(&self.set_excluded_apps_input);
        s
    }

    fn save_settings_async(&mut self, enforce_retention: bool) {
        let s = self.current_persisted_settings();
        self.settings = s.clone();
        spawn_save_settings(
            Arc::clone(&self.core),
            s,
            enforce_retention,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn flush_pending_excluded_apps_if_dirty(&mut self) {
        if parse_excluded_apps_input(&self.set_excluded_apps_input) != self.settings.excluded_apps {
            self.save_settings_async(false);
        }
    }

    fn update_unchecked(&mut self, item_id: &str, next: Vec<String>) {
        if let Some(detail) = self.detail_cache.get_mut(item_id) {
            let detail = Arc::make_mut(detail);
            let prev = detail.unchecked_paths.clone();
            detail.unchecked_paths = next.clone();
            self.tree_version = self.tree_version.wrapping_add(1);
            self.next_mutation_seq = self.next_mutation_seq.wrapping_add(1);
            let seq = self.next_mutation_seq;
            self.unchecked_mutation_seq.insert(item_id.to_string(), seq);
            persist_unchecked_async(
                Arc::clone(&self.core),
                item_id.to_string(),
                next,
                prev,
                seq,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    fn toggle_pin(&mut self, item_id: &str) {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
            let prev = item.pinned;
            let next = !prev;
            item.pinned = next;
            self.stats.pinned_items = self.items.iter().filter(|it| it.pinned).count();
            self.items.sort_by(|a, b| {
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
            });
            self.items_version = self.items_version.wrapping_add(1);
            self.next_mutation_seq = self.next_mutation_seq.wrapping_add(1);
            let seq = self.next_mutation_seq;
            self.pin_mutation_seq.insert(item_id.to_string(), seq);
            persist_pinned_async(
                Arc::clone(&self.core),
                item_id.to_string(),
                next,
                prev,
                seq,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
    }

    fn reset_pending_delete_timer_state(&mut self) {
        self.pending_delete_window = PENDING_DELETE_UNDO_WINDOW;
        self.pending_delete_extensions = 0;
        self.pending_delete_hovered = false;
        self.pending_delete_hover_since = None;
        self.pending_delete_paused_accum = Duration::ZERO;
        self.pending_delete_active.store(false, Ordering::SeqCst);
    }

    fn pending_delete_remaining(&self, started: Instant) -> Duration {
        let total_elapsed = started.elapsed();
        let hard_remaining = PENDING_DELETE_HARD_CAP.saturating_sub(total_elapsed);
        let live_pause = self
            .pending_delete_hover_since
            .map(|t| t.elapsed())
            .unwrap_or(Duration::ZERO);
        let effective_elapsed =
            total_elapsed.saturating_sub(self.pending_delete_paused_accum.saturating_add(live_pause));
        let window_remaining = self.pending_delete_window.saturating_sub(effective_elapsed);
        window_remaining.min(hard_remaining)
    }

    fn extend_pending_delete(&mut self) {
        if self.pending_delete.is_some()
            && self.pending_delete_extensions < PENDING_DELETE_MAX_EXTENSIONS
        {
            self.pending_delete_extensions += 1;
            self.pending_delete_window = self
                .pending_delete_window
                .saturating_add(PENDING_DELETE_EXTEND_STEP)
                .min(PENDING_DELETE_HARD_CAP);
        }
    }

    fn check_pending_delete_expiry(&mut self) {
        let Some((_, started)) = self.pending_delete else {
            return;
        };
        let total_elapsed = started.elapsed();
        if total_elapsed >= PENDING_DELETE_HARD_CAP {
            self.flush_pending_delete();
            return;
        }
        if self.pending_delete_hovered {
            if let Some(prev) = self.pending_delete_hover_since.replace(Instant::now()) {
                self.pending_delete_paused_accum = self
                    .pending_delete_paused_accum
                    .saturating_add(prev.elapsed());
            }
            return;
        } else if let Some(prev) = self.pending_delete_hover_since.take() {
            self.pending_delete_paused_accum = self
                .pending_delete_paused_accum
                .saturating_add(prev.elapsed());
        }
        let effective_elapsed = total_elapsed.saturating_sub(self.pending_delete_paused_accum);
        if effective_elapsed >= self.pending_delete_window {
            self.flush_pending_delete();
        }
    }

    fn spawn_pending_delete_ticker(&self) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        if self
            .pending_delete_ticker_running
            .swap(true, Ordering::SeqCst)
        {
            return;
        }
        let active = Arc::clone(&self.pending_delete_active);
        let running = Arc::clone(&self.pending_delete_ticker_running);
        let generation = Arc::clone(&self.pending_delete_generation);
        let max_ticks = PENDING_DELETE_HARD_CAP.as_secs() + 2;
        std::thread::spawn(move || {
            run_pending_delete_ticker_loop(
                active,
                running,
                generation,
                Duration::from_secs(1),
                max_ticks,
                move || waker.wake(),
            );
        });
    }

    fn schedule_delete(&mut self, id: String) {
        let Some(target) = self.items.iter().find(|it| it.id == id) else {
            return;
        };
        if target.pinned {
            let msg = "已置顶条目受保护，请先取消置顶后再删除".to_string();
            self.status_text = msg.clone();
            self.status_is_error = true;
            self.pending_toasts.push(PendingToast {
                text: msg,
                is_error: true,
            });
            return;
        }
        let title = target.title.clone();
        let deleted_sha = target.blob_sha256.clone();
        self.flush_pending_delete();
        self.core.archive_cache.evict_sha256(&deleted_sha);
        self.checked_ids.remove(&id);
        self.multipart = None;
        self.reset_pending_delete_timer_state();
        self.pending_delete = Some((id.clone(), Instant::now()));
        self.pending_delete_generation
            .fetch_add(1, Ordering::SeqCst);
        self.pending_delete_active.store(true, Ordering::SeqCst);
        self.items_version = self.items_version.wrapping_add(1);

        if self.selected_id.as_deref() == Some(id.as_str()) {
            self.selected_id = self
                .items
                .iter()
                .find(|it| it.id != id)
                .map(|it| it.id.clone());
            self.settings.selected_item_id = self.selected_id.clone();
            self.collapsed_dirs.clear();
            self.tree_filter.clear();
            self.tree_version = self.tree_version.wrapping_add(1);
            self.active_preview = None;
            self.sync_archive_cache_for_selection();
            self.request_default_preview_for_selected();
        }

        self.status_text = format!(
            "已删除「{title}」（{} 秒内可撤销，悬停暂停或按 Ctrl+Z 恢复）",
            PENDING_DELETE_UNDO_WINDOW.as_secs()
        );
        self.status_is_error = false;
        self.spawn_pending_delete_ticker();
    }

    fn undo_pending_delete(&mut self) {
        let Some((id, _)) = self.pending_delete.take() else {
            return;
        };
        self.reset_pending_delete_timer_state();
        self.items_version = self.items_version.wrapping_add(1);
        if self.selected_id.is_none() && self.items.iter().any(|it| it.id == id) {
            self.selected_id = Some(id.clone());
            self.settings.selected_item_id = Some(id);
            self.request_default_preview_for_selected();
        }
        self.status_text = "已撤销删除".to_string();
        self.status_is_error = false;
        self.pending_toasts.push(PendingToast {
            text: "已撤销删除".to_string(),
            is_error: false,
        });
    }

    fn flush_pending_delete(&mut self) {
        let Some((id, _)) = self.pending_delete.take() else {
            return;
        };
        self.reset_pending_delete_timer_state();
        self.items_version = self.items_version.wrapping_add(1);
        self.busy_count += 1;
        spawn_delete_item(
            Arc::clone(&self.core),
            id,
            self.tx.clone(),
            self.waker.clone(),
        );
    }

    fn flush_pending_delete_sync(&mut self) {
        let Some((id, _)) = self.pending_delete.take() else {
            return;
        };
        self.reset_pending_delete_timer_state();
        self.items_version = self.items_version.wrapping_add(1);
        let _ = self.core.with_db(|db| {
            let deleted_sha = db
                .get_item_blob_ref(&id)
                .ok()
                .flatten()
                .map(|r| r.blob_sha256);
            db.delete_item(&id)?;
            if let Some(sha) = deleted_sha {
                self.core.archive_cache.evict_sha256(&sha);
            }
            Ok(())
        });
    }

    /// 顶部栏（无边框自定义标题栏：品牌 + 并排快进快出双主按钮 + 右侧高频工具键 + 自绘窗口三键）
    fn render_title_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let bar_height = 50.0;
        let export_label = if self.checked_ids.len() > 1 {
            format!("合并 {} 项送入 AI  Enter", self.checked_ids.len())
        } else {
            "复制送入 AI  Enter".to_string()
        };
        let can_export = !self.items.is_empty();
        let pin_on = self.settings.always_on_top;
        let is_dark = t.is_dark();
        let maximized = ui.window_maximized();
        let mut window_action = WindowControlAction::None;

        ui.row()
            .w_fill()
            .h(bar_height)
            .pl(14.0)
            .pr(8.0)
            .gap(8)
            .items_center()
            .bg(t.background)
            .drag_window()
            .children(|ui| {
                // Brand
                ui.row().gap(8).items_center().children(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image(logo).size(22, 22);
                    }
                    ui.text("ClipRelay").text_size(t.font_size_heading).font_semibold();
                });

                ui.vertical_separator();

                // Side-by-side quick relay actions ("快进快出")
                if ui
                    .button("粘贴入站  Ctrl+V")
                    .icon(IconName::Download)
                    .outline()
                    .tooltip("从系统剪贴板读取文件夹/文件/截图/代码/文本并作为独立项入库 (Ctrl+V)")
                    .clicked()
                {
                    self.trigger_paste_ingest();
                }

                if ui
                    .button(export_label)
                    .icon(IconName::Upload)
                    .primary()
                    .disabled(!can_export)
                    .tooltip("将当前选中项（或勾选的多项组合）无损打包复制到剪贴板送入 AI (Enter)")
                    .clicked()
                {
                    self.trigger_export_ai(None);
                }

                ui.spacer();

                // Right utility controls (no overlapping tooltip on dropdown trigger so menu never clips white edge)
                let add_btn = ui
                    .button("添加")
                    .icon(IconName::Plus)
                    .icon_end(IconName::ChevronDown)
                    .outline()
                    .response();
                ui.dropdown_menu(&add_btn).children(|ui| {
                    if ui
                        .menu_item("选择项目文件夹")
                        .icon(IconName::FolderPlus)
                        .description("自动遵循 .gitignore 保留完整目录层级")
                        .clicked()
                    {
                        ui.show_file_dialog(
                            "pick-folder",
                            FileDialog::open_folder().title("选择要打包入库的文件夹"),
                        );
                    }
                    if ui
                        .menu_item("选择任意文件")
                        .icon(IconName::FilePlus)
                        .description("支持图片、PDF、Office 及任意二进制")
                        .clicked()
                    {
                        ui.show_file_dialog(
                            "pick-files",
                            FileDialog::open_files().title("选择要入库的文件"),
                        );
                    }
                });

                let pin_btn = if pin_on {
                    ui.button("窗口总在最前")
                        .icon(IconName::Pin)
                        .icon_only()
                        .primary()
                        .tooltip("取消窗口总在最前")
                } else {
                    ui.button("窗口总在最前")
                        .icon(IconName::Pin)
                        .icon_only()
                        .outline()
                        .tooltip("窗口总在最前")
                };
                if pin_btn.clicked() {
                    self.settings.always_on_top = !self.settings.always_on_top;
                    self.pending_always_on_top = Some(self.settings.always_on_top);
                    self.tray_menu_dirty = true;
                    self.save_settings_async(false);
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
                    .tooltip("切换深色 / 浅色主题（设置中可恢复跟随系统）")
                    .clicked()
                {
                    self.theme_choice = if is_dark {
                        ThemeChoice::Light
                    } else {
                        ThemeChoice::Dark
                    };
                    self.pending_appearance = Some(self.theme_choice.to_appearance());
                    self.save_settings_async(false);
                }

                if ui
                    .button("设置")
                    .icon(IconName::Settings)
                    .icon_only()
                    .outline()
                    .tooltip("管理本地资料库、浏览器连接与外观主题")
                    .clicked()
                {
                    self.refresh_browser_bridge_state(true);
                    ui.open_dialog("settings");
                }

                ui.vertical_separator();

                // Custom shadcn window controls (Minimize / Maximize-Restore / Close)
                let sem = SemanticPalette::for_theme(&t);
                let close_tooltip = if self.settings.minimize_to_tray && self.tray.is_some() {
                    "最小化到系统托盘（托盘右键可彻底退出）"
                } else {
                    "关闭（彻底退出）"
                };
                window_action = render_window_controls(
                    ui,
                    maximized,
                    sem.red_bg,
                    sem.red_fg,
                    close_tooltip,
                );
            });
        ui.separator();

        match window_action {
            WindowControlAction::Minimize => self.minimize_main_window(ui),
            WindowControlAction::ToggleMaximize => {
                ui.set_window_maximized(!maximized);
            }
            WindowControlAction::Close => self.close_or_hide_main_window(ui),
            WindowControlAction::None => {}
        }
    }

    /// 左侧中转队列栏（搜索 + 6 项带计数快捷筛选 + 多选横幅 + 卡片式队列 + 底脚自动捕获/清未置顶）
    fn render_sidebar(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        self.ensure_filtered_cache();
        let counts = self.cached_filter_counts;
        let filtered_len = self.cached_filtered_indices.len();

        ui.column()
            .fill()
            .bg(sem.sidebar_bg)
            .children(|ui| {
                // Top search + 6-way segmented filter grid + combo banner
                ui.column().w_fill().p(10).gap(8).children(|ui| {
                    let search_resp = ui
                        .text_input(&mut self.search_query)
                        .placeholder("搜索队列条目或归档路径… (Ctrl+F)")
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

                    // 6-item quick filter bar with live counts (same-hue alpha prevents dark flash on hover!)
                    let mut picked_filter: Option<FilterKind> = None;
                    ui.grid_cols(3)
                        .w_fill()
                        .p(3)
                        .gap(3)
                        .bg(t.muted)
                        .rounded_md()
                        .children(|ui| {
                            for (i, fk) in FilterKind::ALL.iter().copied().enumerate() {
                                let active = self.filter_kind == fk;
                                let cnt = counts[i];
                                let bg = if active {
                                    t.background
                                } else {
                                    t.background.alpha(0.0)
                                };
                                let border = if active {
                                    t.border
                                } else {
                                    t.border.alpha(0.0)
                                };
                                let fg = if active {
                                    t.foreground
                                } else {
                                    t.muted_foreground
                                };
                                let (_, resp) = ui
                                    .row()
                                    .w_fill()
                                    .h(28)
                                    .px(6)
                                    .gap(4)
                                    .center()
                                    .bg(bg)
                                    .border(1, border)
                                    .rounded_sm()
                                    .hover(|s| {
                                        if active {
                                            s
                                        } else {
                                            s.bg(t.background.alpha(0.65))
                                        }
                                    })
                                    .children_with_response(|ui| {
                                        ui.text(fk.label())
                                            .text_sm()
                                            .font_medium()
                                            .text_color(fg);
                                        ui.text(format!("{cnt}"))
                                            .text_sm()
                                            .text_color(t.muted_foreground)
                                            .tabular_nums(true);
                                    });
                                if resp.clicked() && !active {
                                    picked_filter = Some(fk);
                                }
                            }
                        });
                    if let Some(fk) = picked_filter {
                        self.filter_kind = fk;
                        self.save_settings_async(false);
                    }

                    // Tag filter chips below the six-way FilterKind bar
                    if !self.cached_tag_counts.is_empty() {
                        let tag_counts = self.cached_tag_counts.clone();
                        let active_tag = self.selected_tag.clone();
                        let mut next_tag_action: Option<Option<String>> = None;
                        ui.row()
                            .flex_wrap()
                            .w_fill()
                            .gap(4)
                            .items_center()
                            .children(|ui| {
                                for (tag, cnt) in &tag_counts {
                                    let is_active = active_tag.as_deref() == Some(tag.as_str());
                                    let bg = if is_active { t.accent } else { t.surface };
                                    let border = if is_active { t.accent } else { t.border };
                                    let fg = if is_active {
                                        t.accent_foreground
                                    } else {
                                        t.foreground
                                    };
                                    let cnt_fg = if is_active {
                                        t.accent_foreground
                                    } else {
                                        t.muted_foreground
                                    };
                                    let (_, chip_resp) = ui
                                        .row()
                                        .px(7)
                                        .py(3)
                                        .gap(4)
                                        .items_center()
                                        .bg(bg)
                                        .border(1, border)
                                        .rounded_sm()
                                        .hover(|s| {
                                            if is_active {
                                                s.bg(t.accent_hover).border(1, t.accent_hover)
                                            } else {
                                                s.bg(sem.btn_hover_bg)
                                                    .border(1, sem.btn_hover_border)
                                            }
                                        })
                                        .children_with_response(|ui| {
                                            ui.text(format!("#{tag}"))
                                                .text_sm()
                                                .font_medium()
                                                .text_color(fg);
                                            ui.text(format!("{cnt}"))
                                                .text_sm()
                                                .text_color(cnt_fg)
                                                .tabular_nums(true);
                                        });
                                    if chip_resp.clicked() {
                                        if is_active {
                                            next_tag_action = Some(None);
                                        } else {
                                            next_tag_action = Some(Some(tag.clone()));
                                        }
                                    }
                                }
                            });
                        if let Some(next_tag) = next_tag_action {
                            self.selected_tag = next_tag;
                        }
                    }

                    // High-contrast multi-select combo banner
                    if !self.checked_ids.is_empty() {
                        let count = self.checked_ids.len();
                        let mut clear_checked = false;
                        ui.row()
                            .w_fill()
                            .px(10)
                            .py(6)
                            .gap(6)
                            .items_center()
                            .justify_between()
                            .bg(t.accent)
                            .rounded_md()
                            .children(|ui| {
                                ui.text(format!("已勾选 {count} 项组合打包"))
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.accent_foreground);
                                let (_, clear_resp) = ui
                                    .row()
                                    .px(8)
                                    .py(3)
                                    .bg(t.accent)
                                    .rounded_sm()
                                    .hover(|s| s.bg(t.accent_hover))
                                    .children_with_response(|ui| {
                                        ui.text("取消多选")
                                            .text_sm()
                                            .text_color(t.accent_foreground);
                                    });
                                if clear_resp.clicked() {
                                    clear_checked = true;
                                }
                            });
                        if clear_checked {
                            self.checked_ids.clear();
                        }
                    }
                });
                ui.separator();

                // Virtualized queue list
                if filtered_len == 0 {
                    ui.column().fill().center().p(20).gap(10).children(|ui| {
                        ui.row()
                            .size(44, 44)
                            .center()
                            .bg(t.muted)
                            .border(1, t.border)
                            .rounded_lg()
                            .children(|ui| {
                                ui.icon(if self.items.is_empty() {
                                    IconName::Upload
                                } else {
                                    IconName::Search
                                })
                                .size(20)
                                .text_color(t.foreground);
                            });
                        ui.text(if self.items.is_empty() {
                            "中转队列为空"
                        } else {
                            "无匹配条目"
                        })
                        .font_semibold();
                        ui.text(if self.items.is_empty() {
                            "按 Ctrl+V 粘贴剪贴板，或直接拖入项目文件夹 / 图片 / PDF"
                        } else {
                            "试试切换上方筛选分类或清空搜索词"
                        })
                        .text_sm()
                        .muted();
                    });
                } else {
                    let mut action_select: Option<String> = None;
                    let mut action_export: Option<String> = None;
                    let mut action_toggle_check: Option<String> = None;
                    let mut action_pin: Option<String> = None;
                    let mut action_delete: Option<String> = None;

                    let list_resp = ui
                        .list(filtered_len)
                        .row_height(74.0)
                        .fill()
                        .show(|ui, row_idx| {
                            let item_idx = self.cached_filtered_indices[row_idx];
                            let item = &self.items[item_idx];
                            let is_selected =
                                self.selected_id.as_deref() == Some(item.id.as_str());
                            let is_checked = self.checked_ids.contains(&item.id);
                            let card_bg = if is_selected { t.muted } else { sem.card_bg };
                            let card_border = if is_selected { t.border_strong } else { t.border };
                            let indicator_color = if is_selected {
                                t.accent
                            } else {
                                t.accent.alpha(0.0)
                            };
                            let token_part = if item.estimated_tokens > 0 {
                                format!(" · {}", format_tokens(item.estimated_tokens))
                            } else {
                                String::new()
                            };
                            let tag_suffix = if item.tags.is_empty() {
                                String::new()
                            } else {
                                let shown: Vec<String> = item
                                    .tags
                                    .iter()
                                    .take(2)
                                    .map(|tag| format!("#{tag}"))
                                    .collect();
                                format!(" · {}", shown.join(" "))
                            };
                            let sub_meta = if item.file_count > 1 {
                                format!(
                                    "{} 文件 · {}{} · {}{}",
                                    item.file_count,
                                    format_bytes(item.raw_size),
                                    token_part,
                                    format_short_time(item.updated_at),
                                    tag_suffix
                                )
                            } else {
                                format!(
                                    "{} · {}{} · {}{}",
                                    kind_label(item.kind),
                                    format_bytes(item.raw_size),
                                    token_part,
                                    format_short_time(item.updated_at),
                                    tag_suffix
                                )
                            };

                            ui.key(&item.id, |ui| {
                                ui.column().w_fill().px(10).py(3).children(|ui| {
                                    let (_, card_resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(68)
                                        .pl(6)
                                        .pr(10)
                                        .py(8)
                                        .gap(8)
                                        .items_center()
                                        .bg(card_bg)
                                        .border(1.0, card_border)
                                        .rounded_md()
                                        .hover(|s| s.bg(t.muted))
                                        .children_with_response(|ui| {
                                            // Prominent left selection indicator bar
                                            ui.container(
                                                Style::column()
                                                    .size(3, 36)
                                                    .rounded(2)
                                                    .bg(indicator_color),
                                            );

                                            let mut chk = is_checked;
                                            if ui.checkbox(&mut chk, "").changed() {
                                                action_toggle_check = Some(item.id.clone());
                                            }

                                            // Fixed type icon box (fast, consistent, no thumbnail decoding overhead)
                                            ui.row()
                                                .size(36, 36)
                                                .center()
                                                .bg(t.muted)
                                                .border(1, t.border)
                                                .rounded_sm()
                                                .children(|ui| {
                                                    ui.icon(kind_icon(item.kind))
                                                        .size(16)
                                                        .text_color(t.foreground);
                                                });

                                            // Title & subtitle
                                            ui.column().w_fill().gap(3).children(|ui| {
                                                ui.text(&item.title)
                                                    .font_semibold()
                                                    .truncate_middle()
                                                    .w_fill();
                                                ui.text(sub_meta)
                                                    .text_sm()
                                                    .muted()
                                                    .tabular_nums(true)
                                                    .truncate()
                                                    .w_fill();
                                            });

                                            // 3 prominent high-frequency action buttons (Export / Pin / Delete)
                                            ui.row().gap(4).items_center().children(|ui| {
                                                let (_, exp_resp) = ui
                                                    .row()
                                                    .size(28, 28)
                                                    .center()
                                                    .bg(t.background)
                                                    .border(1, t.border)
                                                    .rounded_sm()
                                                    .hover(|s| {
                                                        s.bg(sem.btn_hover_bg)
                                                            .border(1, sem.btn_hover_border)
                                                    })
                                                    .children_with_response(|ui| {
                                                        ui.icon(IconName::Zap)
                                                            .size(14)
                                                            .text_color(t.foreground);
                                                    });
                                                ui.tooltip_with(&exp_resp, "一键复制此项送入 AI")
                                                    .align(Align::Center);
                                                if exp_resp.clicked() {
                                                    action_export = Some(item.id.clone());
                                                }

                                                let pin_bg = if item.pinned {
                                                    sem.amber_bg
                                                } else {
                                                    t.background
                                                };
                                                let pin_border = if item.pinned {
                                                    sem.amber_border
                                                } else {
                                                    t.border
                                                };
                                                let pin_hover_bg = if item.pinned {
                                                    sem.amber_hover
                                                } else {
                                                    sem.btn_hover_bg
                                                };
                                                let pin_hover_border = if item.pinned {
                                                    sem.amber_hover_border
                                                } else {
                                                    sem.btn_hover_border
                                                };
                                                let (_, pin_resp) = ui
                                                    .row()
                                                    .size(28, 28)
                                                    .center()
                                                    .bg(pin_bg)
                                                    .border(1, pin_border)
                                                    .rounded_sm()
                                                    .hover(|s| {
                                                        s.bg(pin_hover_bg)
                                                            .border(1, pin_hover_border)
                                                    })
                                                    .children_with_response(|ui| {
                                                        ui.icon(IconName::Star)
                                                            .size(14)
                                                            .text_color(if item.pinned {
                                                                sem.amber_fg
                                                            } else {
                                                                t.foreground
                                                            });
                                                    });
                                                ui.tooltip_with(
                                                    &pin_resp,
                                                    if item.pinned {
                                                        "取消置顶"
                                                    } else {
                                                        "置顶（永不自动淘汰）"
                                                    },
                                                )
                                                .align(Align::Center);
                                                if pin_resp.clicked() {
                                                    action_pin = Some(item.id.clone());
                                                }

                                                if item.pinned {
                                                    let (_, del_resp) = ui
                                                        .row()
                                                        .size(28, 28)
                                                        .center()
                                                        .bg(t.muted)
                                                        .border(1, t.border.alpha(0.5))
                                                        .rounded_sm()
                                                        .children_with_response(|ui| {
                                                            ui.icon(IconName::Trash)
                                                                .size(14)
                                                                .text_color(
                                                                    t.muted_foreground.alpha(0.45),
                                                                );
                                                        });
                                                    ui.tooltip_with(
                                                        &del_resp,
                                                        "已置顶，请先取消置顶后再删除",
                                                    )
                                                    .align(Align::Center);
                                                } else {
                                                    let (_, del_resp) = ui
                                                        .row()
                                                        .size(28, 28)
                                                        .center()
                                                        .bg(t.background)
                                                        .border(1, t.border)
                                                        .rounded_sm()
                                                        .hover(|s| {
                                                            s.bg(sem.red_bg)
                                                                .border(1, sem.red_border)
                                                        })
                                                        .children_with_response(|ui| {
                                                            ui.icon(IconName::Trash)
                                                                .size(14)
                                                                .text_color(t.muted_foreground);
                                                        });
                                                    ui.tooltip_with(&del_resp, "删除此项")
                                                        .align(Align::Center);
                                                    if del_resp.clicked() {
                                                        action_delete = Some(item.id.clone());
                                                    }
                                                }
                                            });
                                        });

                                    if card_resp.double_clicked() {
                                        action_export = Some(item.id.clone());
                                    } else if card_resp.clicked() {
                                        action_select = Some(item.id.clone());
                                    }
                                });
                            });
                        });

                    if self.scroll_to_selected {
                        self.scroll_to_selected = false;
                        if let Some(sel) = self.selected_id.as_deref() {
                            if let Some(row_idx) = self
                                .cached_filtered_indices
                                .iter()
                                .position(|&item_idx| self.items[item_idx].id == sel)
                            {
                                ui.scroll_to_row(&list_resp, row_idx);
                            }
                        }
                    }

                    if let Some(id) = action_toggle_check {
                        if !self.checked_ids.remove(&id) {
                            self.checked_ids.insert(id);
                        }
                    } else if let Some(id) = action_pin {
                        self.toggle_pin(&id);
                    } else if let Some(id) = action_delete {
                        self.schedule_delete(id);
                    } else if let Some(id) = action_export {
                        self.select_item(id.clone());
                        self.trigger_export_ai(Some(vec![id]));
                    } else if let Some(id) = action_select {
                        self.select_item(id);
                    }
                }

                // Sidebar footer: Auto-capture pill toggle + Clear unpinned
                ui.separator();
                let auto_on = self.settings.auto_capture;
                let mut toggle_auto = false;
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .gap(8)
                    .items_center()
                    .justify_between()
                    .children(|ui| {
                        let pill_bg = if auto_on {
                            sem.emerald_bg
                        } else {
                            t.background
                        };
                        let pill_border = if auto_on {
                            sem.emerald_border
                        } else {
                            t.border
                        };
                        let pill_fg = if auto_on {
                            sem.emerald_fg
                        } else {
                            t.muted_foreground
                        };
                        let (_, pill_resp) = ui
                            .row()
                            .h(26)
                            .px(10)
                            .gap(6)
                            .items_center()
                            .bg(pill_bg)
                            .border(1, pill_border)
                            .rounded_full()
                            .hover(|s| {
                                if auto_on {
                                    s
                                } else {
                                    s.bg(t.muted)
                                }
                            })
                            .children_with_response(|ui| {
                                ui.container(
                                    Style::row().size(6, 6).rounded(3).bg(pill_fg),
                                );
                                ui.text(if auto_on {
                                    "自动捕获: 开"
                                } else {
                                    "自动捕获: 关"
                                })
                                .text_sm()
                                .font_medium()
                                .text_color(pill_fg);
                            });
                        ui.tooltip(
                            &pill_resp,
                            "开启后自动捕获系统剪贴板的新复制内容与截图（默认关闭）",
                        );
                        if pill_resp.clicked() {
                            toggle_auto = true;
                        }

                        let clear_btn = ui
                            .button("清未置顶")
                            .icon(IconName::Trash)
                            .ghost()
                            .small()
                            .response();
                        ui.tooltip_with(
                            &clear_btn,
                            "清空所有未置顶记录（保留置顶项并立即缩容数据库）",
                        )
                        .align(Align::Center);
                        if clear_btn.clicked() {
                            if self.visible_unpinned_count() == 0 {
                                let msg = "没有可清空的未置顶记录".to_string();
                                self.status_text = msg.clone();
                                self.status_is_error = false;
                                self.pending_toasts.push(PendingToast {
                                    text: msg,
                                    is_error: false,
                                });
                            } else {
                                self.open_confirm_clear_requested = true;
                            }
                        }
                    });
                if toggle_auto {
                    self.settings.auto_capture = !self.settings.auto_capture;
                    self.core
                        .auto_capture
                        .store(self.settings.auto_capture, Ordering::SeqCst);
                    self.tray_menu_dirty = true;
                    self.save_settings_async(false);
                }
            });
    }

    /// 右侧顶部多分片传输条（带进度计数 + 逐片按钮 + 「复制下一片」主按钮）
    fn render_multipart_panel(&mut self, ui: &mut Ui<'_>) {
        let Some(mp) = &self.multipart else {
            return;
        };
        let t = ui.theme();
        let total = mp.parts.len();
        let archive_name = mp.archive_name.clone();
        let last_idx = mp.last_copied_idx;
        let next_idx = (last_idx + 1) % total;
        let copied_snapshot = mp.copied_parts.clone();
        let mut copy_idx: Option<usize> = None;
        let mut dismiss = false;

        ui.column().w_fill().px(18).pt(12).children(|ui| {
            ui.row()
                .w_fill()
                .px(12)
                .py(8)
                .gap(8)
                .items_center()
                .bg(t.muted)
                .border(1, t.border)
                .rounded_lg()
                .children(|ui| {
                    ui.icon(IconName::Layers).size(14).text_color(t.foreground);
                    ui.text(format!(
                        "分片传输（{archive_name} · {}/{total} 已复制）",
                        copied_snapshot.len()
                    ))
                    .text_sm()
                    .font_semibold();

                    ui.flow().w_fill().gap(4).children(|ui| {
                        for idx in 0..total {
                            let done = copied_snapshot.contains(&idx);
                            let active = idx == last_idx;
                            let label = if done {
                                format!("✓ 片 {}", idx + 1)
                            } else {
                                format!("片 {}", idx + 1)
                            };
                            let btn = if active {
                                ui.button(label).primary().small()
                            } else {
                                ui.button(label).outline().small()
                            };
                            if btn.clicked() {
                                copy_idx = Some(idx);
                            }
                        }
                    });

                    if ui
                        .button(format!("复制下一片 ({}/{total})", next_idx + 1))
                        .primary()
                        .small()
                        .clicked()
                    {
                        copy_idx = Some(next_idx);
                    }

                    if ui
                        .button("关闭")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("关闭分片引导")
                        .clicked()
                    {
                        dismiss = true;
                    }
                });
        });

        if let Some(idx) = copy_idx {
            if let Some(mp_mut) = &mut self.multipart {
                if let Some(part_text) = mp_mut.parts.get(idx).cloned() {
                    mp_mut.copied_parts.insert(idx);
                    mp_mut.last_copied_idx = idx;
                    self.busy_count += 1;
                    spawn_copy_part(
                        Arc::clone(&self.core),
                        idx,
                        total,
                        part_text,
                        self.tx.clone(),
                        self.waker.clone(),
                    );
                }
            }
        }
        if dismiss {
            self.multipart = None;
        }
    }

    fn is_plain_text_blocked(&self, item: &RelayItemSummary) -> bool {
        item.kind == ItemKind::Text
            && item.plain_text_secret_excluded
            && !self.core.is_item_redacted(&item.id)
            && !self.core.is_plain_text_overridden(&item.id)
    }

    fn render_inspector(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);

        ui.column().fill().bg(t.background).children(|ui| {
            self.render_multipart_panel(ui);

            // Multi-item combo mode
            if self.checked_ids.len() > 1 {
                let targets: Vec<RelayItemSummary> = self
                    .items
                    .iter()
                    .filter(|it| self.checked_ids.contains(&it.id))
                    .cloned()
                    .collect();
                let blocked_ids: Vec<String> = targets
                    .iter()
                    .filter(|it| self.is_plain_text_blocked(it))
                    .map(|it| it.id.clone())
                    .collect();
                let mut trigger_batch_redact = false;
                ui.column().fill().px(20).py(16).gap(12).children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.badge("组合打包");
                        ui.heading(format!("多条混合封装模式（已选 {} 项）", targets.len()));
                        if !blocked_ids.is_empty() {
                            ui.row()
                                .px(8)
                                .py(3)
                                .gap(4)
                                .items_center()
                                .rounded_md()
                                .bg(sem.red_bg)
                                .border(1, sem.red_border)
                                .children(|ui| {
                                    ui.icon(IconName::Shield)
                                        .size(12)
                                        .text_color(sem.red_fg);
                                    ui.text(format!("{} 项含密钥已拦截", blocked_ids.len()))
                                        .text_sm()
                                        .font_medium()
                                        .text_color(sem.red_fg);
                                });
                        }
                    });
                    ui.text("目录归档保留原始相对层级，截图/单文件自动归入 attachments/，文本笔记归入 notes/，点击顶部「合并送入 AI」一次导出。")
                        .text_sm()
                        .muted();
                    if !blocked_ids.is_empty() {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(8)
                            .gap(8)
                            .items_center()
                            .bg(sem.red_bg)
                            .border(1, sem.red_border)
                            .rounded_lg()
                            .children(|ui| {
                                ui.icon(IconName::Shield)
                                    .size(14)
                                    .text_color(sem.red_fg);
                                ui.text(format!(
                                    "已勾选 {} 条含敏感密钥的纯文本（已默认拦截），合并导出前请先一键批量脱敏；如需原样放行请在单条视图单独确认",
                                    blocked_ids.len()
                                ))
                                .text_sm()
                                .font_medium()
                                .text_color(sem.red_fg)
                                .truncate()
                                .w_fill();
                                if ui
                                    .button(format!("一键批量脱敏 ({})", blocked_ids.len()))
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    trigger_batch_redact = true;
                                }
                            });
                    }
                    ui.separator();
                    ui.scroll().fill().children(|ui| {
                        ui.column().w_fill().gap(8).children(|ui| {
                            for it in &targets {
                                let is_blocked = self.is_plain_text_blocked(it);
                                let is_redacted =
                                    it.kind == ItemKind::Text && self.core.is_item_redacted(&it.id);
                                let is_overridden = it.kind == ItemKind::Text
                                    && self.core.is_plain_text_overridden(&it.id);
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(10)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.card_bg)
                                    .border(1, if is_blocked { sem.red_border } else { t.border })
                                    .rounded_md()
                                    .children(|ui| {
                                        ui.badge(kind_label(it.kind));
                                        if is_blocked {
                                            ui.row()
                                                .px(6)
                                                .py(2)
                                                .gap(4)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(sem.red_bg)
                                                .border(1, sem.red_border)
                                                .children(|ui| {
                                                    ui.icon(IconName::Shield)
                                                        .size(11)
                                                        .text_color(sem.red_fg);
                                                    ui.text("含密钥 · 已拦截")
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(sem.red_fg);
                                                });
                                        } else if is_redacted {
                                            ui.row()
                                                .px(6)
                                                .py(2)
                                                .gap(4)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(sem.emerald_bg)
                                                .border(1, sem.emerald_border)
                                                .children(|ui| {
                                                    ui.icon(IconName::ShieldCheck)
                                                        .size(11)
                                                        .text_color(sem.emerald_fg);
                                                    ui.text("已脱敏")
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(sem.emerald_fg);
                                                });
                                        } else if is_overridden {
                                            ui.row()
                                                .px(6)
                                                .py(2)
                                                .gap(4)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(sem.amber_bg)
                                                .border(1, sem.amber_border)
                                                .children(|ui| {
                                                    ui.icon(IconName::Unlock)
                                                        .size(11)
                                                        .text_color(sem.amber_fg);
                                                    ui.text("已放行原样")
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(sem.amber_fg);
                                                });
                                        }
                                        ui.text(&it.title).font_medium().truncate().w_fill();
                                        ui.text(format!(
                                            "{} 文件 · {}",
                                            it.file_count,
                                            format_bytes(it.raw_size)
                                        ))
                                        .text_sm()
                                        .muted()
                                        .tabular_nums(true);
                                    });
                            }
                        });
                    });
                });
                if trigger_batch_redact && !blocked_ids.is_empty() {
                    self.busy_count += 1;
                    spawn_batch_set_items_redacted(
                        Arc::clone(&self.core),
                        blocked_ids,
                        self.tx.clone(),
                        self.waker.clone(),
                    );
                }
                return;
            }

            let Some(item) = self.selected_item().cloned() else {
                ui.column().fill().center().p(24).gap(10).children(|ui| {
                    ui.row()
                        .size(52, 52)
                        .center()
                        .bg(t.muted)
                        .border(1, t.border)
                        .rounded_lg()
                        .children(|ui| {
                            ui.icon(IconName::Upload)
                                .size(22)
                                .text_color(t.foreground);
                        });
                    ui.text("准备就绪 · 快进快出")
                        .text_size(t.font_size_heading)
                        .font_semibold();
                    ui.text("点击顶部「粘贴入站」(Ctrl+V) 或直接拖入文件夹/图片，然后点「复制送入 AI」(Enter) 即可一气呵成")
                        .text_sm()
                        .muted();
                });
                return;
            };

            let media_note = if item.media_count > 0 {
                format!("（含 {} 媒体/非文本）", item.media_count)
            } else {
                String::new()
            };

            let is_editing_this = self
                .inline_edit
                .as_ref()
                .map(|e| e.item_id == item.id)
                .unwrap_or(false);
            let mut action_enter_edit = false;
            let mut action_save_edit = false;
            let mut action_cancel_edit = false;
            let mut action_add_tag_text: Option<String> = None;
            let mut action_remove_tag: Option<String> = None;
            let mut action_filter_tag: Option<String> = None;

            ui.column().fill().px(20).pt(14).pb(12).gap(12).children(|ui| {
                // Item header
                ui.column().w_fill().gap(8).children(|ui| {
                    ui.row()
                        .w_fill()
                        .gap(12)
                        .items_center()
                        .children(|ui| {
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    ui.badge(kind_label(item.kind));
                                    if is_editing_this {
                                        if let Some(edit) = self.inline_edit.as_mut() {
                                            let title_resp = ui
                                                .text_input(&mut edit.title)
                                                .placeholder("输入条目名称…")
                                                .small()
                                                .w_fill()
                                                .response();
                                            if title_resp.focused() {
                                                *any_input_focused = true;
                                            }
                                            if edit.focus_title_requested {
                                                edit.focus_title_requested = false;
                                                ui.focus(&title_resp);
                                            }
                                            if title_resp.submitted()
                                                && (!edit.is_text_item
                                                    || (!edit.body_loading && !edit.body_editable))
                                            {
                                                action_save_edit = true;
                                            }
                                        }
                                    } else {
                                        ui.heading(&item.title).truncate().w_fill();
                                    }
                                });
                                ui.text(format!(
                                    "{} · {} 文件{} · 更新于 {}",
                                    format_bytes(item.raw_size),
                                    item.file_count,
                                    media_note,
                                    format_short_time(item.updated_at)
                                ))
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                            });

                            ui.row().gap(8).items_center().children(|ui| {
                                if is_editing_this {
                                    let (body_loading, saving) = self
                                        .inline_edit
                                        .as_ref()
                                        .map(|e| (e.is_text_item && e.body_loading, e.saving))
                                        .unwrap_or((false, false));
                                    let save_edit_btn = ui
                                        .button(if saving { "保存中…" } else { "保存" })
                                        .icon(IconName::Check)
                                        .primary()
                                        .disabled(body_loading || saving)
                                        .response();
                                    ui.tooltip_with(&save_edit_btn, "保存修改 (Ctrl+S)")
                                        .align(Align::Center);
                                    if save_edit_btn.clicked() {
                                        action_save_edit = true;
                                    }

                                    let cancel_edit_btn = ui
                                        .button("取消")
                                        .icon(IconName::Close)
                                        .outline()
                                        .disabled(saving)
                                        .response();
                                    ui.tooltip_with(&cancel_edit_btn, "放弃未保存修改 (Esc)")
                                        .align(Align::End);
                                    if cancel_edit_btn.clicked() {
                                        action_cancel_edit = true;
                                    }
                                } else {
                                    let edit_btn = ui
                                        .button("编辑")
                                        .icon(IconName::Edit)
                                        .outline()
                                        .response();
                                    ui.tooltip_with(
                                        &edit_btn,
                                        if item.kind == ItemKind::Text {
                                            "编辑标题与纯文本正文 (F2)"
                                        } else {
                                            "重命名条目 (F2)"
                                        },
                                    )
                                    .align(Align::Center);
                                    if edit_btn.clicked() {
                                        action_enter_edit = true;
                                    }

                                    if matches!(item.kind, ItemKind::Image | ItemKind::Text) {
                                        let copy_native_btn = ui
                                            .button("原生复制")
                                            .icon(IconName::Copy)
                                            .outline()
                                            .response();
                                        ui.tooltip_with(
                                            &copy_native_btn,
                                            "图片按原生位图、文本按纯文本复制给本地其他软件",
                                        )
                                        .align(Align::Center);
                                        if copy_native_btn.clicked() {
                                            self.trigger_copy_native(item.id.clone(), false);
                                        }
                                    }
                                    let save_btn = ui
                                        .button("另存为")
                                        .icon(IconName::Save)
                                        .outline()
                                        .response();
                                    ui.tooltip_with(&save_btn, "另存原始文件或归档到磁盘")
                                        .align(Align::End);
                                    if save_btn.clicked() {
                                        let suggested = sanitize_suggested_filename(
                                            &item.title,
                                            item.kind == ItemKind::Text,
                                        );
                                        self.pending_save_item_id = Some(item.id.clone());
                                        ui.show_file_dialog(
                                            "save-item",
                                            FileDialog::save_file()
                                                .title("另存为")
                                                .file_name(&suggested),
                                        );
                                    }
                                }
                            });
                        });

                    // Inspector tag chips & inline add/remove control
                    ui.row()
                        .flex_wrap()
                        .w_fill()
                        .gap(6)
                        .items_center()
                        .children(|ui| {
                            ui.icon(IconName::Tag)
                                .size(13)
                                .text_color(t.muted_foreground);

                            for tag in &item.tags {
                                let is_filtered =
                                    self.selected_tag.as_deref() == Some(tag.as_str());
                                let chip_bg = if is_filtered { t.accent } else { t.surface };
                                let chip_border = if is_filtered { t.accent } else { t.border };
                                let chip_fg = if is_filtered {
                                    t.accent_foreground
                                } else {
                                    t.foreground
                                };
                                ui.row()
                                    .pl(7)
                                    .pr(3)
                                    .py(2)
                                    .gap(4)
                                    .items_center()
                                    .bg(chip_bg)
                                    .border(1, chip_border)
                                    .rounded_sm()
                                    .children(|ui| {
                                        let (_, lbl_resp) = ui
                                            .row()
                                            .px(2)
                                            .py(1)
                                            .rounded_sm()
                                            .bg(chip_bg)
                                            .hover(|s| {
                                                if is_filtered {
                                                    s.bg(t.accent_hover)
                                                } else {
                                                    s.bg(sem.btn_hover_bg)
                                                }
                                            })
                                            .children_with_response(|ui| {
                                                ui.text(format!("#{tag}"))
                                                    .text_sm()
                                                    .font_medium()
                                                    .text_color(chip_fg);
                                            });
                                        if lbl_resp.clicked() {
                                            action_filter_tag = Some(tag.clone());
                                        }

                                        let (_, rm_resp) = ui
                                            .row()
                                            .size(18, 18)
                                            .center()
                                            .rounded_sm()
                                            .bg(chip_bg)
                                            .hover(|s| {
                                                if is_filtered {
                                                    s.bg(t.accent_hover)
                                                        .border(1, sem.btn_hover_border)
                                                } else {
                                                    s.bg(sem.btn_hover_bg)
                                                        .border(1, sem.btn_hover_border)
                                                }
                                            })
                                            .children_with_response(|ui| {
                                                ui.icon(IconName::Close)
                                                    .size(10)
                                                    .text_color(chip_fg);
                                            });
                                        ui.tooltip_with(&rm_resp, format!("移除标签 #{tag}"))
                                            .align(Align::Center);
                                        if rm_resp.clicked() {
                                            action_remove_tag = Some(tag.clone());
                                        }
                                    });
                            }

                            if self.tag_input_open {
                                let tag_resp = ui
                                    .text_input(&mut self.tag_input_value)
                                    .placeholder("输入标签后回车…")
                                    .small()
                                    .w(150)
                                    .response();
                                if tag_resp.focused() {
                                    *any_input_focused = true;
                                }
                                if self.tag_input_focus_requested {
                                    self.tag_input_focus_requested = false;
                                    ui.focus(&tag_resp);
                                }
                                if tag_resp.submitted() {
                                    let val = self.tag_input_value.trim().to_string();
                                    if !val.is_empty() {
                                        action_add_tag_text = Some(val);
                                    }
                                    self.tag_input_value.clear();
                                    self.tag_input_open = false;
                                } else if tag_resp.focused() && ui.take_key(Key::Escape) {
                                    self.tag_input_value.clear();
                                    self.tag_input_open = false;
                                }

                                let confirm_tag_btn = ui
                                    .button("添加")
                                    .icon(IconName::Plus)
                                    .icon_only()
                                    .outline()
                                    .small()
                                    .tooltip("确认添加标签")
                                    .response();
                                if confirm_tag_btn.clicked() {
                                    let val = self.tag_input_value.trim().to_string();
                                    if !val.is_empty() {
                                        action_add_tag_text = Some(val);
                                    }
                                    self.tag_input_value.clear();
                                    self.tag_input_open = false;
                                }

                                let cancel_tag_btn = ui
                                    .button("关闭")
                                    .icon(IconName::Close)
                                    .icon_only()
                                    .outline()
                                    .small()
                                    .tooltip("取消添加标签")
                                    .response();
                                if cancel_tag_btn.clicked() {
                                    self.tag_input_value.clear();
                                    self.tag_input_open = false;
                                }
                            } else {
                                let add_tag_btn = ui
                                    .button("添加标签")
                                    .icon(IconName::Plus)
                                    .outline()
                                    .small()
                                    .response();
                                ui.tooltip_with(
                                    &add_tag_btn,
                                    "为当前条目添加自定义标签（支持空格或逗号分隔多个标签）",
                                )
                                .align(Align::Start);
                                if add_tag_btn.clicked() {
                                    self.tag_input_open = true;
                                    self.tag_input_focus_requested = true;
                                }
                            }
                        });
                });

                if action_enter_edit {
                    self.start_inline_edit_for_selected();
                } else if action_save_edit {
                    self.save_inline_edit();
                } else if action_cancel_edit {
                    self.cancel_inline_edit();
                }
                if let Some(raw_tags) = action_add_tag_text {
                    self.add_tags_to_item(&item.id, &raw_tags);
                }
                if let Some(rm_tag) = action_remove_tag {
                    self.remove_tag_from_item(&item.id, &rm_tag);
                }
                if let Some(ftag) = action_filter_tag {
                    if self.selected_tag.as_deref() == Some(ftag.as_str()) {
                        self.selected_tag = None;
                    } else {
                        self.selected_tag = Some(ftag);
                    }
                }

                ui.separator();

                // Main inspector body
                match item.kind {
                    ItemKind::Archive | ItemKind::Code => {
                        self.ensure_tree_cache();
                        let mut pane_h = self.tree_pane_height;
                        ui.resizable(&mut pane_h)
                            .vertical()
                            .min(130.0)
                            .max(520.0)
                            .first(|ui| {
                                ui.column().fill().pb(4).children(|ui| {
                                    self.render_archive_tree_card(ui, &item, any_input_focused);
                                });
                            })
                            .second(|ui| {
                                ui.column().fill().pt(4).children(|ui| {
                                    self.render_preview_card(ui, any_input_focused);
                                });
                            });
                        self.tree_pane_height = pane_h;
                    }
                    ItemKind::Image | ItemKind::Text => {
                        if item.kind == ItemKind::Text {
                            let is_redacted = self.core.is_item_redacted(&item.id);
                            let is_overridden = self.core.is_plain_text_overridden(&item.id);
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
                                let t = ui.theme();
                                let sem = SemanticPalette::for_theme(&t);
                                let mut undo_redact = false;
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.emerald_bg)
                                    .border(1, sem.emerald_border)
                                    .rounded_lg()
                                    .children(|ui| {
                                        ui.icon(IconName::ShieldCheck)
                                            .size(14)
                                            .text_color(sem.emerald_fg);
                                        ui.text("已开启出站脱敏：预览、复制、送入 AI 与另存为均会自动替换为 [REDACTED:RULE]")
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.emerald_fg)
                                            .truncate()
                                            .w_fill();
                                        if ui.button("撤销脱敏").outline().small().clicked() {
                                            undo_redact = true;
                                        }
                                    });
                                if undo_redact {
                                    self.busy_count += 1;
                                    spawn_set_item_redacted(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        false,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            } else if is_overridden {
                                let t = ui.theme();
                                let sem = SemanticPalette::for_theme(&t);
                                let mut trigger_redact = false;
                                let mut restore_block = false;
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.amber_bg)
                                    .border(1, sem.amber_border)
                                    .rounded_lg()
                                    .children(|ui| {
                                        ui.icon(IconName::Unlock)
                                            .size(14)
                                            .text_color(sem.amber_fg);
                                        ui.text("已临时放行原样导出（仅本次会话生效，重启后自动恢复默认拦截）")
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.amber_fg)
                                            .truncate()
                                            .w_fill();
                                        if ui.button("一键脱敏").outline().small().clicked() {
                                            trigger_redact = true;
                                        }
                                        if ui.button("恢复拦截").outline().small().clicked() {
                                            restore_block = true;
                                        }
                                    });
                                if trigger_redact {
                                    self.busy_count += 1;
                                    spawn_set_item_redacted(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        true,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                } else if restore_block {
                                    self.busy_count += 1;
                                    spawn_set_plain_text_override(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        false,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            } else if text_secret_info.is_some() || item.plain_text_secret_excluded {
                                let t = ui.theme();
                                let sem = SemanticPalette::for_theme(&t);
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
                                let mut trigger_redact = false;
                                let mut trigger_override = false;
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.red_bg)
                                    .border(1, sem.red_border)
                                    .rounded_lg()
                                    .children(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(14)
                                            .text_color(sem.red_fg);
                                        ui.text(banner_text)
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.red_fg)
                                            .truncate()
                                            .w_fill();
                                        if ui.button("一键脱敏").outline().small().clicked() {
                                            trigger_redact = true;
                                        }
                                        if item.plain_text_secret_excluded {
                                            let allow_btn = ui
                                                .button("允许原样导出")
                                                .ghost()
                                                .small()
                                                .response();
                                            ui.tooltip_with(
                                                &allow_btn,
                                                "误报放行：仅本次会话允许原样导出/复制/另存为，不修改本地数据库",
                                            )
                                            .align(Align::End);
                                            if allow_btn.clicked() {
                                                trigger_override = true;
                                            }
                                        }
                                    });
                                if trigger_redact {
                                    self.busy_count += 1;
                                    spawn_set_item_redacted(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        true,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                } else if trigger_override {
                                    self.busy_count += 1;
                                    spawn_set_plain_text_override(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        true,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            }
                        }
                        self.render_preview_card(ui, any_input_focused);
                    }
                    ItemKind::File => {
                        ui.column().fill().children(|ui| {
                            ui.card().w_fill().gap(10).children(|ui| {
                                kv_row(ui, "文件名", &item.title);
                                kv_row(ui, "文件类型", &item.mime);
                                kv_row(ui, "原始体积", &format_bytes(item.raw_size));
                                ui.separator();
                                ui.text("点击顶部「复制送入 AI」(Enter) 即可封装为无损纯文本载荷，在浏览器扩展中还原为原始文件附件。")
                                    .text_sm()
                                    .muted();
                            });
                        });
                    }
                }
            });
        });
    }

    /// 目录树独立圆角卡片（带柔和「排除敏感」按钮）
    fn render_archive_tree_card(
        &mut self,
        ui: &mut Ui<'_>,
        item: &RelayItemSummary,
        any_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let Some(detail) = self.detail_cache.get(&item.id).map(Arc::clone) else {
            let loading_msg = if self.detail_loading_id.as_deref() == Some(item.id.as_str()) {
                "正在加载目录树…"
            } else {
                "暂无文件列表"
            };
            ui.column()
                .fill()
                .center()
                .p(16)
                .bg(sem.card_bg)
                .border(1, t.border)
                .rounded_lg()
                .children(|ui| {
                    ui.text(loading_msg).text_sm().muted();
                });
            return;
        };

        let ArchiveTreeStats {
            total_files,
            selected_files,
            total_tokens,
            selected_tokens,
            sensitive_count,
            secret_match_total,
        } = self.cached_tree_stats;
        let has_collapsed = !self.collapsed_dirs.is_empty();

        let is_redacted = self.core.is_item_redacted(&item.id);
        let mut next_unchecked: Option<Vec<String>> = None;
        let mut toggle_redact_to: Option<bool> = None;
        let mut toggle_collapse_dir: Option<String> = None;
        let mut preview_file_path: Option<String> = None;

        ui.column()
            .fill()
            .bg(sem.card_bg)
            .border(1, t.border)
            .rounded_lg()
            .children(|ui| {
                // Tree toolbar with graceful wrapping
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .gap(8)
                    .items_center()
                    .bg(t.surface)
                    .children(|ui| {
                        let filter_resp = ui
                            .text_input(&mut self.tree_filter)
                            .placeholder("筛选归档内路径…")
                            .icon(IconName::Filter)
                            .clearable()
                            .small()
                            .w(200)
                            .response();
                        if filter_resp.focused() {
                            *any_input_focused = true;
                        }

                        ui.flow().w_fill().gap(6).children(|ui| {
                            if ui.button("全选").outline().small().clicked() {
                                next_unchecked = Some(Vec::new());
                            }
                            if ui.button("反选").outline().small().clicked() {
                                let cur: HashSet<&str> =
                                    detail.unchecked_paths.iter().map(String::as_str).collect();
                                let inv: Vec<String> = detail
                                    .manifest
                                    .iter()
                                    .filter(|m| !cur.contains(m.path.as_str()))
                                    .map(|m| m.path.clone())
                                    .collect();
                                next_unchecked = Some(inv);
                            }
                            if ui
                                .button(if has_collapsed {
                                    "全部展开"
                                } else {
                                    "全部折叠"
                                })
                                .icon(if has_collapsed {
                                    IconName::ExpandAll
                                } else {
                                    IconName::CollapseAll
                                })
                                .outline()
                                .small()
                                .clicked()
                            {
                                if has_collapsed {
                                    self.collapsed_dirs.clear();
                                } else {
                                    self.collapsed_dirs = collect_all_dir_paths(&detail.manifest);
                                }
                                self.tree_version = self.tree_version.wrapping_add(1);
                            }
                            if is_redacted {
                                let (_, undo_resp) = ui
                                    .row()
                                    .h(26)
                                    .px(9)
                                    .gap(5)
                                    .items_center()
                                    .bg(sem.emerald_bg)
                                    .border(1, sem.emerald_border)
                                    .rounded_sm()
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(12)
                                            .text_color(sem.emerald_fg);
                                        ui.text("已脱敏 · 撤销")
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.emerald_fg);
                                    });
                                if undo_resp.clicked() {
                                    toggle_redact_to = Some(false);
                                }
                            } else if secret_match_total > 0 {
                                let (_, redact_resp) = ui
                                    .row()
                                    .h(26)
                                    .px(9)
                                    .gap(5)
                                    .items_center()
                                    .bg(sem.red_bg)
                                    .border(1, sem.red_border)
                                    .rounded_sm()
                                    .hover(|s| s.bg(sem.red_hover))
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(12)
                                            .text_color(sem.red_fg);
                                        ui.text(format!("一键脱敏 ({secret_match_total})"))
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.red_fg);
                                    });
                                if redact_resp.clicked() {
                                    toggle_redact_to = Some(true);
                                }
                            }
                            if sensitive_count > 0 {
                                let (_, sens_resp) = ui
                                    .row()
                                    .h(26)
                                    .px(9)
                                    .gap(5)
                                    .items_center()
                                    .bg(sem.red_bg)
                                    .border(1, sem.red_border)
                                    .rounded_sm()
                                    .hover(|s| s.bg(sem.red_hover))
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(12)
                                            .text_color(sem.red_fg);
                                        ui.text(format!("排除敏感 ({sensitive_count})"))
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.red_fg);
                                    });
                                if sens_resp.clicked() {
                                    let mut set: HashSet<String> =
                                        detail.unchecked_paths.iter().cloned().collect();
                                    for m in &detail.manifest {
                                        if m.is_sensitive {
                                            set.insert(m.path.clone());
                                        }
                                    }
                                    next_unchecked = Some(set.into_iter().collect());
                                }
                            }
                        });

                        let header_summary = if total_tokens > 0 {
                            format!(
                                "已选 {selected_files}/{total_files} 文件 · {}",
                                format_tokens(selected_tokens)
                            )
                        } else {
                            format!("已选 {selected_files}/{total_files} 文件")
                        };
                        ui.text(header_summary)
                            .text_sm()
                            .muted()
                            .tabular_nums(true);
                    });
                ui.separator();

                // Virtualized directory tree rows (scroll state natively preserved by CPUI)
                let active_preview_path = self
                    .active_preview
                    .as_ref()
                    .filter(|p| p.item_id == item.id)
                    .map(|p| p.entry_path.as_str())
                    .unwrap_or("");
                let rows = &self.cached_tree_rows;

                if rows.is_empty() {
                    ui.column().fill().center().p(12).children(|ui| {
                        ui.text("没有匹配的归档路径").text_sm().muted();
                    });
                } else {
                    ui.list(rows.len())
                        .row_height(27.0)
                        .fill()
                        .show(|ui, idx| {
                            let row = &rows[idx];
                            let indent = 10.0 + (row.depth as f32) * 16.0;
                            match &row.kind {
                                FlatTreeRowKind::Dir {
                                    full_path,
                                    collapsed,
                                    checked_count,
                                    total_count,
                                    checked_tokens,
                                    total_tokens: dir_total_tokens,
                                    check_state,
                                } => {
                                    let mut box_changed = false;
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(27)
                                        .pl(indent)
                                        .pr(12)
                                        .gap(6)
                                        .items_center()
                                        .bg(t.muted.alpha(0.0))
                                        .hover(|s| s.bg(t.muted))
                                        .children_with_response(|ui| {
                                            ui.icon(if *collapsed {
                                                IconName::ChevronRight
                                            } else {
                                                IconName::ChevronDown
                                            })
                                            .size(12)
                                            .text_color(t.muted_foreground);

                                            let mut chk = *check_state == CheckState::All;
                                            let mixed = *check_state == CheckState::Mixed;
                                            if ui
                                                .checkbox(&mut chk, "")
                                                .indeterminate(mixed)
                                                .changed()
                                            {
                                                box_changed = true;
                                                next_unchecked = Some(toggle_dir_unchecked(
                                                    &detail.manifest,
                                                    &detail.unchecked_paths,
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
                                            .size(14)
                                            .text_color(t.muted_foreground);

                                            ui.text(&row.name)
                                                .font_medium()
                                                .truncate()
                                                .w_fill();
                                            let dir_meta = if *dir_total_tokens > 0 {
                                                format!(
                                                    "{checked_count}/{total_count} · {}",
                                                    format_tokens(*checked_tokens)
                                                )
                                            } else {
                                                format!("{checked_count}/{total_count}")
                                            };
                                            ui.text(dir_meta)
                                                .text_sm()
                                                .muted()
                                                .tabular_nums(true);
                                        });
                                    if !box_changed && resp.clicked() {
                                        toggle_collapse_dir = Some(full_path.clone());
                                    }
                                }
                                FlatTreeRowKind::File {
                                    full_path,
                                    size,
                                    estimated_tokens,
                                    checked,
                                    is_binary,
                                    is_media,
                                    is_sensitive,
                                    secret_match_count,
                                    secret_rules,
                                } => {
                                    let is_active = active_preview_path == full_path;
                                    let row_bg = if is_active {
                                        t.muted
                                    } else {
                                        t.muted.alpha(0.0)
                                    };
                                    let mut box_changed = false;
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(27)
                                        .pl(indent + 18.0)
                                        .pr(12)
                                        .gap(6)
                                        .items_center()
                                        .bg(row_bg)
                                        .hover(|s| s.bg(t.muted))
                                        .children_with_response(|ui| {
                                            let mut chk = *checked;
                                            if ui.checkbox(&mut chk, "").changed() {
                                                box_changed = true;
                                                let mut set: HashSet<String> = detail
                                                    .unchecked_paths
                                                    .iter()
                                                    .cloned()
                                                    .collect();
                                                if chk {
                                                    set.remove(full_path);
                                                } else {
                                                    set.insert(full_path.clone());
                                                }
                                                next_unchecked = Some(set.into_iter().collect());
                                            }

                                            let icon_name = if is_image_path(full_path) {
                                                IconName::FileImage
                                            } else if full_path.to_lowercase().ends_with(".pdf") {
                                                IconName::FileText
                                            } else if *is_binary || *is_media {
                                                IconName::FileBinary
                                            } else {
                                                IconName::FileCode
                                            };
                                            ui.icon(icon_name)
                                                .size(14)
                                                .text_color(t.muted_foreground);

                                            ui.text(&row.name).truncate().w_fill();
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
                                                    .px(6)
                                                    .py(1)
                                                    .bg(sem.red_bg)
                                                    .border(1, sem.red_border)
                                                    .rounded_sm()
                                                    .children(|ui| {
                                                        ui.text(badge_label)
                                                            .text_sm()
                                                            .font_medium()
                                                            .text_color(sem.red_fg);
                                                    });
                                            }
                                            if *estimated_tokens > 0 {
                                                ui.text(format_tokens(*estimated_tokens))
                                                    .text_sm()
                                                    .muted()
                                                    .tabular_nums(true);
                                            }
                                            ui.text(format_bytes(*size))
                                                .text_sm()
                                                .muted()
                                                .tabular_nums(true);
                                        });
                                    if !box_changed && resp.clicked() {
                                        preview_file_path = Some(full_path.clone());
                                    }
                                }
                            }
                        });
                }
            });

        // Release the temporary Arc handle before mutating detail_cache via update_unchecked
        // so Arc::make_mut stays copy-free.
        drop(detail);

        if let Some(enable_redact) = toggle_redact_to {
            self.busy_count += 1;
            spawn_set_item_redacted(
                Arc::clone(&self.core),
                item.id.clone(),
                enable_redact,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
        if let Some(next) = next_unchecked {
            self.update_unchecked(&item.id, next);
        }
        if let Some(dir) = toggle_collapse_dir {
            if !self.collapsed_dirs.remove(&dir) {
                self.collapsed_dirs.insert(dir);
            }
            self.tree_version = self.tree_version.wrapping_add(1);
        }
        if let Some(path) = preview_file_path {
            self.request_preview(item.id.clone(), path);
        }
    }

    /// 预览区独立圆角卡片（原生只读多行编辑框：支持跨任意多行自由选择、Ctrl+A/C、自动换行与横向滚动一键切换 / 图片缩放；纯文本条目在 F2 编辑模式下切换为可编辑多行框）
    fn render_preview_card(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let mut toggle_wrap = false;

        let editing_text_item = self
            .inline_edit
            .as_ref()
            .map(|e| e.is_text_item && self.selected_id.as_deref() == Some(e.item_id.as_str()))
            .unwrap_or(false);

        ui.column()
            .fill()
            .bg(sem.card_bg)
            .border(1, if editing_text_item { t.accent } else { t.border })
            .rounded_lg()
            .children(|ui| {
                if editing_text_item {
                    let word_wrap = self.preview_word_wrap;
                    let (
                        body_loading,
                        body_editable,
                        unavailable_reason,
                        was_redacted_on_open,
                        line_count,
                    ) = self
                        .inline_edit
                        .as_ref()
                        .map(|e| {
                            (
                                e.body_loading,
                                e.body_editable,
                                e.body_unavailable_reason.clone(),
                                e.was_redacted_on_open,
                                e.body.lines().count().max(1),
                            )
                        })
                        .unwrap_or((true, false, None, false, 0));

                    ui.row()
                        .w_fill()
                        .px(12)
                        .py(7)
                        .gap(8)
                        .items_center()
                        .bg(t.surface)
                        .children(|ui| {
                            ui.icon(IconName::Edit)
                                .size(13)
                                .text_color(t.accent);
                            let header_label = if !body_loading && !body_editable {
                                "标题内联编辑模式（正文只读） · Enter / Ctrl+S 保存 · Esc 取消"
                            } else {
                                "正文内联编辑模式 · Ctrl+S 保存 · Esc 取消"
                            };
                            ui.text(header_label)
                                .text_sm()
                                .font_medium()
                                .truncate()
                                .w_fill();
                            if !body_loading && body_editable {
                                ui.text(format!("{line_count} 行"))
                                    .text_sm()
                                    .muted()
                                    .tabular_nums(true);
                                let wrap_btn = if self.preview_word_wrap {
                                    ui.button("自动换行").primary().small().response()
                                } else {
                                    ui.button("自动换行").outline().small().response()
                                };
                                ui.tooltip_with(&wrap_btn, "切换自动换行 / 横向滚动")
                                    .align(Align::End);
                                if wrap_btn.clicked() {
                                    toggle_wrap = true;
                                }
                            }
                        });
                    ui.separator();

                    if body_loading {
                        ui.column().fill().center().p(16).children(|ui| {
                            ui.text("正在从数据库加载完整未截断正文…")
                                .text_sm()
                                .muted();
                        });
                    } else if !body_editable {
                        let reason = unavailable_reason.unwrap_or_else(|| {
                            "当前条目正文不支持内联编辑，仅支持修改上方标题".to_string()
                        });
                        ui.column().fill().p(14).gap(10).children(|ui| {
                            ui.row()
                                .w_fill()
                                .px(12)
                                .py(10)
                                .gap(8)
                                .items_center()
                                .bg(sem.amber_bg)
                                .border(1, sem.amber_border)
                                .rounded_sm()
                                .children(|ui| {
                                    ui.icon(IconName::Shield)
                                        .size(14)
                                        .text_color(sem.amber_fg);
                                    ui.text(reason)
                                        .text_sm()
                                        .font_medium()
                                        .text_color(sem.amber_fg)
                                        .w_fill();
                                });
                            ui.text("可在上方标题输入框中重命名此条目，按 Enter 或 Ctrl+S 保存，不会修改或损坏原始正文。")
                                .text_sm()
                                .muted();
                        });
                    } else {
                        if was_redacted_on_open {
                            ui.row()
                                .w_fill()
                                .px(12)
                                .py(8)
                                .gap(8)
                                .items_center()
                                .bg(sem.amber_bg)
                                .border(1, sem.amber_border)
                                .children(|ui| {
                                    ui.icon(IconName::Shield)
                                        .size(14)
                                        .text_color(sem.amber_fg);
                                    ui.text("注意：当前条目原处于脱敏状态，编辑框已加载原始未脱敏明文；保存正文修改后将重新扫描敏感信息并重置脱敏状态。")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(sem.amber_fg)
                                        .w_fill();
                                });
                            ui.separator();
                        }
                        if let Some(edit_mut) = self.inline_edit.as_mut() {
                            ui.column().fill().p(6).children(|ui| {
                                let mut area = ui
                                    .textarea(&mut edit_mut.body)
                                    .mono()
                                    .unframed()
                                    .w_fill()
                                    .h_fill();
                                if !word_wrap {
                                    area = area.no_wrap();
                                }
                                let resp = area.response();
                                if resp.focused() {
                                    *any_input_focused = true;
                                }
                            });
                        }
                    }
                    if toggle_wrap {
                        self.preview_word_wrap = !self.preview_word_wrap;
                        self.settings.preview_word_wrap = self.preview_word_wrap;
                        self.save_settings_async(false);
                    }
                    return;
                }

                let Some(p) = self.active_preview.as_ref() else {
                    ui.column().fill().center().p(16).children(|ui| {
                        ui.text("点击上方目录树中的任意文件即可实时预览代码或图片")
                            .text_sm()
                            .muted();
                    });
                    return;
                };

                let is_image = p.is_image;
                let entry_path = p.entry_path.clone();
                let lang = p.lang.clone();
                let truncated = p.truncated;
                let dims = p.image_dims;
                let line_count = p.line_count;

                // Preview card header
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(7)
                    .gap(8)
                    .items_center()
                    .bg(t.surface)
                    .children(|ui| {
                        ui.icon(if is_image {
                            IconName::Image
                        } else {
                            IconName::FileCode
                        })
                        .size(13)
                        .text_color(t.muted_foreground);
                        ui.text(&entry_path)
                            .text_sm()
                            .font_medium()
                            .truncate()
                            .w_fill();

                        if is_image {
                            if let Some((w, h)) = dims {
                                ui.text(format!("{w} × {h}"))
                                    .text_sm()
                                    .muted()
                                    .tabular_nums(true);
                            }
                            if ui
                                .button(if self.image_actual_size {
                                    "适应窗口"
                                } else {
                                    "100% 原图"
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
                        } else {
                            if !lang.is_empty() {
                                ui.badge(&lang);
                            }
                            ui.text(format!("{line_count} 行"))
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                            let wrap_btn = if self.preview_word_wrap {
                                ui.button("自动换行").primary().small().response()
                            } else {
                                ui.button("自动换行").outline().small().response()
                            };
                            ui.tooltip_with(
                                &wrap_btn,
                                "切换自动换行 / 横向滚动（支持跨行拖选与 Ctrl+A 全选复制）",
                            )
                            .align(Align::End);
                            if wrap_btn.clicked() {
                                toggle_wrap = true;
                            }
                        }
                    });
                ui.separator();

                // Preview body
                if is_image {
                    let bmp_opt = self.active_preview.as_ref().and_then(|x| x.bitmap.as_ref());
                    if let Some(bmp) = bmp_opt {
                        let (bw, bh) = bmp.size();
                        let actual = self.image_actual_size;
                        let mut toggle_zoom = false;
                        ui.scroll().both_axes().fill().p(14).children(|ui| {
                            let resp = if actual {
                                ui.image(bmp).size(bw as f32, bh as f32).response()
                            } else {
                                let max_w = (ui.available_width() - 28.0).clamp(160.0, 920.0);
                                let scale = (max_w / (bw.max(1) as f32)).min(1.0);
                                ui.image(bmp)
                                    .size((bw as f32) * scale, (bh as f32) * scale)
                                    .response()
                            };
                            if resp.clicked() {
                                toggle_zoom = true;
                            }
                        });
                        if toggle_zoom {
                            self.image_actual_size = !self.image_actual_size;
                        }
                    } else {
                        ui.column().fill().center().p(16).children(|ui| {
                            ui.text("图片解码失败，原图字节仍无损保留在归档中")
                                .text_sm()
                                .muted();
                        });
                    }
                } else {
                    if truncated {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(5)
                            .bg(t.muted)
                            .children(|ui| {
                                ui.text("预览已截断前 80 KB，完整原始文件无损保留在归档中")
                                    .text_sm()
                                    .muted();
                            });
                        ui.separator();
                    }

                    let word_wrap = self.preview_word_wrap;
                    if let Some(preview_mut) = self.active_preview.as_mut() {
                        ui.column().fill().p(6).children(|ui| {
                            let mut area = ui
                                .textarea(&mut preview_mut.text)
                                .read_only()
                                .mono()
                                .unframed()
                                .w_fill()
                                .h_fill();
                            if !word_wrap {
                                area = area.no_wrap();
                            }
                            let resp = area.response();
                            if resp.focused() {
                                *any_input_focused = true;
                            }
                        });
                    }
                }
            });

        if toggle_wrap {
            self.preview_word_wrap = !self.preview_word_wrap;
            self.save_settings_async(false);
        }
    }

    fn render_status_bar(&self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        ui.separator();
        ui.row()
            .w_fill()
            .h(28)
            .px(14)
            .gap(8)
            .items_center()
            .bg(t.surface)
            .children(|ui| {
                if self.busy_count > 0 {
                    ui.spinner().size(12);
                }
                let status_color = if self.status_is_error {
                    t.danger
                } else {
                    t.muted_foreground
                };
                ui.text(&self.status_text)
                    .text_sm()
                    .text_color(status_color)
                    .truncate()
                    .w_fill();
                let visible_total = self
                    .stats
                    .total_items
                    .saturating_sub(usize::from(self.pending_delete.is_some()));
                ui.text(format!(
                    "{} 条 ({} 置顶) · 占用 {} / 原始 {}",
                    visible_total,
                    self.stats.pinned_items,
                    format_bytes(self.stats.total_stored_bytes),
                    format_bytes(self.stats.total_raw_bytes),
                ))
                .text_sm()
                .muted()
                .tabular_nums(true);
            });
    }

    /// 设置弹窗（自带右上角关闭 `×` + 严格居中全宽布局 + 统一浏览器连接 + 大号清晰「完成」按钮）
    fn render_settings_dialog(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let db_path_str = self.core.db_path.display().to_string();
        let reader_exe_display = self
            .reader_exe_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("未找到（预期位于 {}）", expected_reader_exe().display()));
        let chrome_manifest_display = self
            .browser_reg_status
            .chrome_manifest_path
            .display()
            .to_string();
        let firefox_manifest_display = self
            .browser_reg_status
            .firefox_manifest_path
            .display()
            .to_string();
        let ide_pipe_status = self.current_ingest_pipe_status();
        let ide_pipe_name_display = ide_pipe_status.pipe_name.clone();
        let ide_endpoint_path_display = ide_pipe_status.endpoint_path.display().to_string();

        let mut save_regular = false;
        let mut save_with_retention = false;
        let mut excluded_apps_commit = false;
        let mut close_now = false;
        let mut do_browser_connect = false;
        let mut do_browser_recheck = false;
        let mut do_browser_disconnect = false;
        let mut do_copy_ide_pipe = false;
        let mut do_restart_ide_pipe = false;
        let mut do_hotkey_toggle: Option<bool> = None;
        let mut do_hotkey_apply = false;
        let mut do_hotkey_reset = false;
        let mut do_hotkey_captured: Option<HotkeySpec> = None;

        if self.hotkey_recording && ui.is_dialog_open("settings") {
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

        ui.dialog("settings")
            .panel(|s| s.h(Sizing::Percent(0.84)).max_h(680).p(0).gap(0))
            .children(|ui| {
                ui.column().w_fill().h_fill().gap(0).children(|ui| {
                    // Fixed dialog header with clear title, description, and top-right close button (×)
                    ui.row()
                        .w_fill()
                        .px(20)
                        .py(14)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .children(|ui| {
                            ui.column().w_fill().gap(3).children(|ui| {
                                ui.heading("设置");
                                ui.text("管理本地资料库、浏览器连接、传输设置与外观主题")
                                    .text_sm()
                                    .muted();
                            });
                            let (_, x_resp) = ui
                                .row()
                                .size(30, 30)
                                .center()
                                .bg(t.muted.alpha(0.0))
                                .border(1, t.border)
                                .rounded_sm()
                                .hover(|s| s.bg(t.muted))
                                .children_with_response(|ui| {
                                    ui.icon(IconName::Close)
                                        .size(14)
                                        .text_color(t.foreground);
                                });
                            ui.tooltip_with(&x_resp, "关闭设置 (Esc)")
                                .align(Align::End);
                            if x_resp.clicked() {
                                close_now = true;
                            }
                        });

                    ui.separator();

                    ui.scroll().fill().children(|ui| {
                        ui.column().w_fill().px(20).py(16).gap(14).children(|ui| {
                        // Global summon hotkey card (immediately visible without scrolling)
                        ui.column()
                            .w_fill()
                            .p(12)
                            .gap(8)
                            .bg(t.muted)
                            .border(1, t.border)
                            .rounded_md()
                            .children(|ui| {
                                ui.row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(8)
                                    .children(|ui| {
                                        let mut hk_on = self.hotkey_enabled;
                                        if ui
                                            .switch(&mut hk_on, "全局呼出快捷键")
                                            .changed()
                                        {
                                            do_hotkey_toggle = Some(hk_on);
                                        }
                                        hotkey_status_badge(ui, &self.hotkey_status, &sem);
                                    });

                                ui.text("任意窗口按快捷键显示 / 隐藏主窗口并自动聚焦搜索栏")
                                    .text_sm()
                                    .muted();

                                if self.hotkey_enabled {
                                    ui.row()
                                        .w_fill()
                                        .items_center()
                                        .gap(6)
                                        .children(|ui| {
                                            let hk_resp = ui
                                                .text_input(&mut self.hotkey_input)
                                                .placeholder("例如：Ctrl+Alt+V")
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
                                                opaque_muted_card_button(
                                                    ui,
                                                    Some(IconName::Keyboard),
                                                    rec_label,
                                                    false,
                                                    &t,
                                                    &sem,
                                                )
                                            };
                                            if rec_clicked {
                                                let next = !self.hotkey_recording;
                                                self.set_hotkey_recording(next);
                                            }
                                            if opaque_muted_card_button(
                                                ui, None, "应用", false, &t, &sem,
                                            ) {
                                                do_hotkey_apply = true;
                                            }
                                            if opaque_muted_card_button(
                                                ui,
                                                Some(IconName::RotateCcw),
                                                "重置",
                                                false,
                                                &t,
                                                &sem,
                                            ) {
                                                do_hotkey_reset = true;
                                            }
                                        });
                                }

                                let conflict_msg = self.hotkey_error.as_deref().or(
                                    match &self.hotkey_status {
                                        HotkeyStatus::Conflict { reason, .. } => {
                                            Some(reason.as_str())
                                        }
                                        _ => None,
                                    },
                                );
                                if let Some(msg) = conflict_msg {
                                    ui.row()
                                        .w_fill()
                                        .px(8)
                                        .py(6)
                                        .gap(6)
                                        .items_center()
                                        .rounded_sm()
                                        .bg(sem.red_bg)
                                        .border(1, sem.red_border)
                                        .children(|ui| {
                                            ui.icon(IconName::Alert)
                                                .size(13)
                                                .text_color(sem.red_fg);
                                            ui.text(msg)
                                                .text_sm()
                                                .text_color(sem.red_fg)
                                                .w_fill();
                                        });
                                }
                            });

                        // Browser Connection unified pairing card
                        let any_reg = self.browser_reg_status.any_registered();
                        let stale_path = any_reg && !self.browser_reg_status.exe_matches;
                        ui.column()
                            .w_fill()
                            .p(12)
                            .gap(10)
                            .bg(t.muted)
                            .border(1, t.border)
                            .rounded_md()
                            .children(|ui| {
                                ui.row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(8)
                                    .children(|ui| {
                                        ui.column().gap(2).children(|ui| {
                                            ui.text("浏览器连接").font_semibold();
                                            ui.text("无需开放网络端口，连接后可在浏览器扩展中直接读取本地资料库")
                                                .text_sm()
                                                .muted();
                                        });
                                    });

                                // Status pills for Chrome, Edge, Firefox
                                ui.row().w_fill().gap(8).children(|ui| {
                                    browser_status_badge(
                                        ui,
                                        "Chrome",
                                        self.browser_reg_status.chrome_registered,
                                        &sem,
                                    );
                                    browser_status_badge(
                                        ui,
                                        "Edge",
                                        self.browser_reg_status.edge_registered,
                                        &sem,
                                    );
                                    browser_status_badge(
                                        ui,
                                        "Firefox",
                                        self.browser_reg_status.firefox_registered,
                                        &sem,
                                    );
                                });

                                if stale_path {
                                    ui.row()
                                        .w_fill()
                                        .px(10)
                                        .py(8)
                                        .rounded_sm()
                                        .bg(sem.amber_bg)
                                        .border(1, sem.amber_border)
                                        .children(|ui| {
                                            ui.text("检测到应用文件夹位置已变化，请点击下方「一键修复连接」自动更新。")
                                                .text_sm()
                                                .text_color(sem.amber_fg);
                                        });
                                } else if self.reader_exe_path.is_none() {
                                    ui.row()
                                        .w_fill()
                                        .px(10)
                                        .py(8)
                                        .rounded_sm()
                                        .bg(sem.amber_bg)
                                        .border(1, sem.amber_border)
                                        .children(|ui| {
                                            ui.text("当前目录未找到浏览器连接配套组件，请确认程序包文件完整。")
                                                .text_sm()
                                                .text_color(sem.amber_fg);
                                        });
                                }

                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.text("Chrome / Edge 扩展 ID（在浏览器扩展「本地库」页点击「复制浏览器 ID」后粘贴）")
                                        .text_sm()
                                        .font_medium();
                                    let id_resp = ui
                                        .text_input(&mut self.browser_chrome_ids_input)
                                        .placeholder("例如：abcdefghijklmnopabcdefghijklmnop（支持逗号分隔多个）")
                                        .w_fill()
                                        .response();
                                    if id_resp.focused() {
                                        *any_input_focused = true;
                                    }
                                    let parsed_cnt =
                                        parse_chrome_extension_ids(&self.browser_chrome_ids_input)
                                            .len();
                                    ui.text(format!(
                                        "已识别 {parsed_cnt} 个有效扩展 ID（Firefox 会自动配对，无需手填）"
                                    ))
                                    .text_sm()
                                    .muted();
                                });

                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    let connect_label = if stale_path {
                                        "一键修复连接"
                                    } else if any_reg {
                                        "更新连接"
                                    } else {
                                        "连接浏览器"
                                    };
                                    if ui
                                        .button(connect_label)
                                        .icon(IconName::Shield)
                                        .primary()
                                        .small()
                                        .clicked()
                                    {
                                        do_browser_connect = true;
                                    }
                                    if opaque_muted_card_button(
                                        ui, None, "检查状态", false, &t, &sem,
                                    ) {
                                        do_browser_recheck = true;
                                    }
                                    ui.spacer();
                                    if any_reg
                                        && opaque_muted_card_button(
                                            ui, None, "断开连接", false, &t, &sem,
                                        )
                                    {
                                        do_browser_disconnect = true;
                                    }
                                });
                            });

                        // IDE Direct Ingest pipe diagnostics card
                        ui.column()
                            .w_fill()
                            .p(12)
                            .gap(10)
                            .bg(t.muted)
                            .border(1, t.border)
                            .rounded_md()
                            .children(|ui| {
                                ui.row()
                                    .w_fill()
                                    .items_center()
                                    .justify_between()
                                    .gap(8)
                                    .children(|ui| {
                                        ui.column().w_fill().gap(2).children(|ui| {
                                            ui.text("IDE 直推连接").font_semibold();
                                            ui.text("供 VS Code / JetBrains 插件通过本地命名管道直推代码与文件，无需开放网络端口")
                                                .text_sm()
                                                .muted();
                                        });
                                        ide_pipe_status_badge(ui, ide_pipe_status.state, &sem);
                                    });

                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    let endpoint_hint = match ide_pipe_status.endpoint_state {
                                        EndpointPublishState::Published => "端点发现文件已就绪",
                                        EndpointPublishState::Failed => "端点发现文件写入失败",
                                        EndpointPublishState::Disabled => "已禁用端点发现文件写入",
                                        EndpointPublishState::NotPublished => match ide_pipe_status.state {
                                            IngestPipeState::Unsupported => {
                                                "仅 Windows 平台支持本地命名管道直推"
                                            }
                                            IngestPipeState::Starting => "正在初始化本地命名管道…",
                                            _ => "端点发现文件尚未生成",
                                        },
                                    };
                                    ui.text(endpoint_hint).text_sm().muted();
                                });

                                if ide_pipe_status.state == IngestPipeState::Degraded {
                                    let guidance = ide_pipe_status
                                        .last_error
                                        .as_deref()
                                        .unwrap_or("命名管道已监听，但端点发现文件写入失败，IDE 插件可能无法自动发现当前实例。");
                                    ui.row()
                                        .w_fill()
                                        .px(10)
                                        .py(8)
                                        .rounded_sm()
                                        .bg(sem.amber_bg)
                                        .border(1, sem.amber_border)
                                        .children(|ui| {
                                            ui.text(guidance)
                                                .text_sm()
                                                .text_color(sem.amber_fg)
                                                .w_fill();
                                        });
                                } else if ide_pipe_status.state == IngestPipeState::Failed {
                                    let guidance = ide_pipe_status
                                        .last_error
                                        .as_deref()
                                        .unwrap_or("IDE 命名管道未能正常启动，请点击下方「重启管道」重试。");
                                    ui.row()
                                        .w_fill()
                                        .px(10)
                                        .py(8)
                                        .rounded_sm()
                                        .bg(sem.red_bg)
                                        .border(1, sem.red_border)
                                        .children(|ui| {
                                            ui.text(guidance)
                                                .text_sm()
                                                .text_color(sem.red_fg)
                                                .w_fill();
                                        });
                                }

                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    if opaque_muted_card_button(
                                        ui,
                                        Some(IconName::Copy),
                                        "复制管道名称",
                                        false,
                                        &t,
                                        &sem,
                                    ) {
                                        do_copy_ide_pipe = true;
                                    }
                                    let restart_label = if self.ingest_pipe_restarting {
                                        "重启中…"
                                    } else {
                                        "重启管道"
                                    };
                                    let emphasize_restart = !self.ingest_pipe_restarting
                                        && matches!(
                                            ide_pipe_status.state,
                                            IngestPipeState::Failed
                                                | IngestPipeState::Degraded
                                                | IngestPipeState::Stopped
                                        );
                                    let restart_clicked = if emphasize_restart {
                                        ui.button(restart_label).primary().small().clicked()
                                    } else {
                                        opaque_muted_card_button(
                                            ui,
                                            None,
                                            restart_label,
                                            self.ingest_pipe_restarting,
                                            &t,
                                            &sem,
                                        )
                                    };
                                    if restart_clicked {
                                        do_restart_ide_pipe = true;
                                    }
                                });
                            });

                        // Appearance setting row
                        ui.row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(12)
                            .children(|ui| {
                                ui.text("外观主题").font_medium();
                                let mut tc = self.theme_choice;
                                ui.column().w(240).children(|ui| {
                                    if ui.segmented(&mut tc).small().w_fill().children(|g| {
                                        g.item(ThemeChoice::System, "跟随系统");
                                        g.item(ThemeChoice::Light, "浅色");
                                        g.item(ThemeChoice::Dark, "深色");
                                    }) {
                                        self.theme_choice = tc;
                                        self.pending_appearance = Some(tc.to_appearance());
                                        save_regular = true;
                                    }
                                });
                            });

                        // Font clarity & size preset (integer logical pixels for crisp Windows Hinting)
                        ui.row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(12)
                            .children(|ui| {
                                ui.column().gap(2).children(|ui| {
                                    ui.text("界面字号").font_medium();
                                    ui.text("均采用整像素对齐；125% 缩放屏推荐「清晰」")
                                        .text_sm()
                                        .muted();
                                });
                                let mut fs = self.font_scale;
                                ui.column().w(240).children(|ui| {
                                    if ui.segmented(&mut fs).small().w_fill().children(|g| {
                                        g.item(FontScalePreset::Compact, "紧凑");
                                        g.item(FontScalePreset::Standard, "标准");
                                        g.item(FontScalePreset::Comfort, "清晰");
                                    }) {
                                        self.font_scale = fs;
                                        self.pending_font_scale = Some(fs);
                                        save_regular = true;
                                    }
                                });
                            });

                        // Numeric setting rows (uniform right-aligned inputs)
                        if setting_number_row(
                            ui,
                            "单归档体积上限 (MB)",
                            Some("文件夹扫描先遵循 .gitignore，最终按压缩后归档体积校验"),
                            &mut self.set_max_archive_mb,
                            5..=500,
                            5,
                            any_input_focused,
                        ) {
                            save_regular = true;
                        }
                        if setting_number_row(
                            ui,
                            "自动分片阈值 (MB)",
                            Some("设为 0 不分片直出；默认 6 MB 兼顾浏览器与远程桌面粘贴流畅度"),
                            &mut self.set_chunk_size_mb,
                            0..=5000,
                            1,
                            any_input_focused,
                        ) {
                            save_regular = true;
                        }
                        if setting_number_row(
                            ui,
                            "历史最多保留条数",
                            None,
                            &mut self.set_max_items,
                            10..=5000,
                            10,
                            any_input_focused,
                        ) {
                            save_with_retention = true;
                        }
                        if setting_number_row(
                            ui,
                            "单库最大总容量 (MB)",
                            None,
                            &mut self.set_max_total_mb,
                            50..=20_000,
                            50,
                            any_input_focused,
                        ) {
                            save_with_retention = true;
                        }

                        ui.separator();

                        if ui
                            .switch(
                                &mut self.settings.exclude_sensitive_by_default,
                                "入库归档时默认取消勾选敏感文件（.env / 私钥 / 凭证）",
                            )
                            .changed()
                        {
                            save_regular = true;
                        }

                        if ui
                            .switch(
                                &mut self.settings.minimize_to_tray,
                                "点击关闭按钮 (×) 时最小化到系统托盘常驻（托盘右键可退出）",
                            )
                            .changed()
                        {
                            save_regular = true;
                        }

                        if ui
                            .switch(
                                &mut self.settings.direct_paste_on_enter,
                                "按 Enter / Shift+Enter 后自动隐藏窗口并直接粘贴到上一个应用",
                            )
                            .changed()
                        {
                            save_regular = true;
                        }

                        if ui
                            .switch(
                                &mut self.settings.respect_privacy_formats,
                                "自动捕获时跳过 Windows 隐私格式（密码管理器 / 隐藏剪贴板项）",
                            )
                            .changed()
                        {
                            save_regular = true;
                        }

                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text("自动捕获排除应用（可执行文件名，逗号分隔）")
                                .text_sm()
                                .font_medium();
                            let excluded_resp = ui
                                .text_input(&mut self.set_excluded_apps_input)
                                .placeholder("例如：1password.exe, bitwarden.exe, keepass.exe")
                                .w_fill()
                                .response();
                            if excluded_resp.focused() {
                                *any_input_focused = true;
                            }
                            let parsed_excluded =
                                parse_excluded_apps_input(&self.set_excluded_apps_input);
                            if excluded_resp.submitted() || excluded_resp.lost_focus() {
                                excluded_apps_commit = true;
                            }
                            ui.text(format!(
                                "已配置 {} 个排除进程（回车、失焦或关闭设置后生效；仅对自动捕获生效）",
                                parsed_excluded.len()
                            ))
                            .text_sm()
                            .muted();
                        });
                        // Expandable Advanced details (collapsed by default)
                        ui.column()
                            .w_fill()
                            .bg(t.muted)
                            .border(1, t.border)
                            .rounded_md()
                            .children(|ui| {
                                let (_, toggle_resp) = ui
                                    .row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(6)
                                    .items_center()
                                    .hover(|s| s.bg(sem.btn_hover_bg))
                                    .children_with_response(|ui| {
                                        ui.icon(if self.settings_show_advanced {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size(13)
                                        .text_color(t.muted_foreground);
                                        ui.text("高级详情").text_sm().font_medium();
                                        ui.spacer();
                                        ui.text(if self.settings_show_advanced {
                                            "收起"
                                        } else {
                                            "查看本地路径与诊断信息"
                                        })
                                        .text_sm()
                                        .muted();
                                    });
                                if toggle_resp.clicked() {
                                    self.settings_show_advanced = !self.settings_show_advanced;
                                }
                                if self.settings_show_advanced {
                                    ui.separator();
                                    ui.column().w_fill().px(12).py(10).gap(6).children(|ui| {
                                        ui.text("本地资料库位置").text_sm().muted();
                                        ui.text(&db_path_str)
                                            .mono()
                                            .text_sm()
                                            .selectable()
                                            .w_fill();
                                        ui.text("浏览器连接宿主程序").text_sm().muted();
                                        ui.text(&reader_exe_display)
                                            .mono()
                                            .text_sm()
                                            .selectable()
                                            .w_fill();
                                        ui.text("Chrome / Edge 连接清单").text_sm().muted();
                                        ui.text(&chrome_manifest_display)
                                            .mono()
                                            .text_sm()
                                            .selectable()
                                            .w_fill();
                                        ui.text("Firefox 连接清单").text_sm().muted();
                                        ui.text(&firefox_manifest_display)
                                            .mono()
                                            .text_sm()
                                            .selectable()
                                            .w_fill();
                                        ui.text("IDE 直推管道名称").text_sm().muted();
                                        ui.text(&ide_pipe_name_display)
                                            .mono()
                                            .text_sm()
                                            .selectable()
                                            .w_fill();
                                        ui.text("IDE 端点发现文件").text_sm().muted();
                                        ui.text(&ide_endpoint_path_display)
                                            .mono()
                                            .text_sm()
                                            .selectable()
                                            .w_fill();
                                    });
                                }
                            });
                        });
                    });

                    ui.separator();

                    ui.row()
                        .w_fill()
                        .px(20)
                        .py(12)
                        .justify_end()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("完成").primary().w(104).clicked() {
                                close_now = true;
                            }
                        });
                });
            });

        if do_browser_connect {
            let ids = parse_chrome_extension_ids(&self.browser_chrome_ids_input);
            if let Err(err) = save_chrome_extension_ids(&ids) {
                self.push_toast(err, true);
            } else if let Some(reader_exe) = resolve_reader_exe() {
                match register_native_host(&reader_exe, &ids) {
                    Ok(msg) => {
                        self.refresh_browser_bridge_state(false);
                        self.push_toast(msg, false);
                    }
                    Err(err) => self.push_toast(err, true),
                }
            } else {
                self.push_toast(
                    "未在当前目录找到浏览器连接配套组件，请确认应用文件完整后再试",
                    true,
                );
            }
        }
        if do_browser_recheck {
            self.refresh_browser_bridge_state(true);
            self.push_toast("已更新浏览器连接状态", false);
        }
        if do_browser_disconnect {
            match unregister_native_host() {
                Ok(msg) => {
                    self.refresh_browser_bridge_state(false);
                    self.push_toast(msg, false);
                }
                Err(err) => self.push_toast(err, true),
            }
        }
        if do_copy_ide_pipe {
            spawn_copy_text(
                Arc::clone(&self.core),
                ide_pipe_name_display,
                "已复制 IDE 直推管道名称".to_string(),
                self.tx.clone(),
                self.waker.clone(),
            );
        }
        if do_restart_ide_pipe {
            self.restart_ingest_pipe();
        }

        if let Some(spec) = do_hotkey_captured {
            self.apply_global_hotkey(Some(spec));
        } else if let Some(enable) = do_hotkey_toggle {
            self.toggle_hotkey_enabled(enable);
        } else if do_hotkey_apply {
            self.apply_hotkey_input_text();
        } else if do_hotkey_reset {
            if let Ok(spec) = HotkeySpec::parse(DEFAULT_RELAY_HOTKEY) {
                self.apply_global_hotkey(Some(spec));
            }
        }

        if close_now {
            ui.close_dialog("settings");
        }
        let dialog_open_now = ui.is_dialog_open("settings");
        let dialog_just_closed = self.settings_dialog_open && !dialog_open_now;
        self.settings_dialog_open = dialog_open_now;
        if !dialog_open_now {
            self.set_hotkey_recording(false);
        }

        if (excluded_apps_commit || close_now || dialog_just_closed)
            && parse_excluded_apps_input(&self.set_excluded_apps_input)
                != self.settings.excluded_apps
        {
            save_regular = true;
        }
        if save_with_retention {
            self.save_settings_async(true);
        } else if save_regular {
            self.save_settings_async(false);
        }
    }

    /// 后台 IDE 直推到达时的非侵入式内联提示条（不打断当前勾选、筛选、搜索与选中项）
    fn render_ide_ingest_banner(&mut self, ui: &mut Ui<'_>) {
        let Some(notice) = self.ide_ingest_banner.clone() else {
            return;
        };
        if self.is_pending_delete(&notice.item_id)
            || !self.items.iter().any(|it| it.id == notice.item_id)
        {
            self.ide_ingest_banner = None;
            return;
        }
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let mut do_jump = false;
        let mut do_dismiss = false;

        ui.separator();
        ui.row()
            .w_fill()
            .px(14)
            .py(7)
            .gap(10)
            .items_center()
            .justify_between()
            .bg(sem.emerald_bg)
            .children(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::Zap)
                        .size(14)
                        .text_color(sem.emerald_fg);
                    ui.text(format!(
                        "收到 {} 直推：「{}」",
                        notice.source, notice.title
                    ))
                    .text_sm()
                    .font_medium()
                    .text_color(t.foreground)
                    .truncate()
                    .w_fill();
                });
                ui.row().gap(6).items_center().children(|ui| {
                    if ui.button("跳转到条目").primary().small().clicked() {
                        do_jump = true;
                    }
                    if opaque_emerald_banner_button(ui, "忽略", &t, &sem) {
                        do_dismiss = true;
                    }
                });
            });

        if do_jump {
            self.jump_to_ide_ingest_item();
        } else if do_dismiss {
            self.dismiss_ide_ingest_banner();
        }
    }

    /// 有界可撤销单条删除的内联提示条（悬停暂停、可延长、超时/隐藏到托盘/下一次删除/退出时落库）
    fn render_pending_delete_bar(&mut self, ui: &mut Ui<'_>) {
        let Some((pending_id, started)) = &self.pending_delete else {
            return;
        };
        let remaining = self.pending_delete_remaining(*started).as_secs().max(1);
        let can_extend = self.pending_delete_extensions < PENDING_DELETE_MAX_EXTENSIONS
            && remaining < PENDING_DELETE_HARD_CAP.as_secs();
        let title = self
            .items
            .iter()
            .find(|it| it.id == *pending_id)
            .map(|it| it.title.clone())
            .unwrap_or_else(|| "条目".to_string());
        let label = if self.pending_delete_hovered {
            format!("已删除「{title}」· 悬停暂停中（{remaining} 秒后永久移除 · Ctrl+Z 撤销）")
        } else {
            format!("已删除「{title}」· {remaining} 秒后永久移除（Ctrl+Z 撤销）")
        };
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let mut do_undo = false;
        let mut do_extend = false;
        let mut do_flush = false;

        ui.separator();
        let (_, bar_resp) = ui
            .row()
            .w_fill()
            .px(14)
            .py(7)
            .gap(10)
            .items_center()
            .justify_between()
            .bg(sem.amber_bg)
            .children_with_response(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::Trash)
                        .size(14)
                        .text_color(sem.amber_fg);
                    ui.text(label)
                        .text_sm()
                        .font_medium()
                        .text_color(t.foreground)
                        .truncate()
                        .w_fill();
                });
                ui.row().gap(6).items_center().children(|ui| {
                    if ui.button("撤销").primary().small().clicked() {
                        do_undo = true;
                    }
                    if can_extend && opaque_amber_banner_button(ui, "延长", &t, &sem) {
                        do_extend = true;
                    }
                    if opaque_amber_banner_button(ui, "立即删除", &t, &sem) {
                        do_flush = true;
                    }
                });
            });

        if do_undo {
            self.undo_pending_delete();
        } else if do_flush {
            self.flush_pending_delete();
        } else {
            if do_extend {
                self.extend_pending_delete();
            }
            self.pending_delete_hovered = bar_resp.hovered();
        }
    }

    /// 清空未置顶记录确认弹窗
    fn render_confirm_clear_dialog(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let unpinned_count = self.visible_unpinned_count();
        let mut close_now = false;
        let mut confirm_now = false;

        ui.dialog("confirm-clear").children(|ui| {
            ui.column().w_fill().gap(14).children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(12)
                    .children(|ui| {
                        ui.column().w_fill().gap(3).children(|ui| {
                            ui.heading("确认清空未置顶记录");
                            ui.text("所有已置顶条目将继续保留").text_sm().muted();
                        });
                        let (_, x_resp) = ui
                            .row()
                            .size(30, 30)
                            .center()
                            .bg(t.muted.alpha(0.0))
                            .border(1, t.border)
                            .rounded_sm()
                            .hover(|s| s.bg(t.muted))
                            .children_with_response(|ui| {
                                ui.icon(IconName::Close)
                                    .size(14)
                                    .text_color(t.foreground);
                            });
                        ui.tooltip(&x_resp, "取消 (Esc)");
                        if x_resp.clicked() {
                            close_now = true;
                        }
                    });

                ui.separator();

                ui.text(format!(
                    "将永久删除 {unpinned_count} 条未置顶记录并立即清理数据库空间，此操作无法撤销。"
                ))
                .w_fill();

                ui.separator();

                ui.row()
                    .w_fill()
                    .justify_end()
                    .gap(8)
                    .children(|ui| {
                        if ui.button("取消").outline().w(88).clicked() {
                            close_now = true;
                        }
                        let (_, confirm_resp) = ui
                            .row()
                            .h(34)
                            .px(16)
                            .center()
                            .bg(sem.red_bg)
                            .border(1, sem.red_border)
                            .rounded_md()
                            .hover(|s| s.bg(t.danger))
                            .children_with_response(|ui| {
                                ui.text("确认清空")
                                    .font_semibold()
                                    .text_color(sem.red_fg);
                            });
                        if confirm_resp.clicked() {
                            confirm_now = true;
                        }
                    });
            });
        });

        if confirm_now {
            ui.close_dialog("confirm-clear");
            self.flush_pending_delete();
            self.multipart = None;
            self.busy_count += 1;
            spawn_clear_unpinned(
                Arc::clone(&self.core),
                self.tx.clone(),
                self.waker.clone(),
            );
        } else if close_now {
            ui.close_dialog("confirm-clear");
        }
    }
}

impl App for ClipRelayApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        // Handle external CLI `--quit` graceful shutdown OR normal window close (when not tray-resident).
        // Leave `_quit_guard` intact until process teardown releases the named event handle.
        if self.quit_requested.load(Ordering::SeqCst) || app.windows().is_empty() {
            self.perform_clean_shutdown(app);
            return;
        }
        self.register_waker(app.waker());
        if !self.tray_init_attempted {
            self.tray_init_attempted = true;
            if let Ok(icon_bmp) = Bitmap::from_png(APP_ICON_PNG) {
                if let Ok(tray) = Tray::new(TRAY_APP_ID, &icon_bmp) {
                    tray.wake_with(app.waker());
                    tray.set_tooltip("ClipRelay — 全媒体高速中转站");
                    tray.set_menu(&self.build_tray_menu());
                    self.tray = Some(tray);
                }
            }
        }
        if let Some(inst) = &self.single_instance {
            inst.wake_with(app.waker());
            let activations: Vec<_> = inst.activations().collect();
            for act in activations {
                let start_hidden = should_start_hidden_from(
                    std::iter::once("clip-relay".to_string())
                        .chain(act.args().iter().map(|s| s.to_string_lossy().into_owned())),
                );
                if !start_hidden {
                    self.clear_paste_target();
                    app.focus_window_with_token(Window::MAIN, act.activation_token());
                }
            }
        }
        if !self.watcher_started {
            self.watcher_started = true;
            spawn_auto_capture_thread(
                Arc::clone(&self.core),
                self.tx.clone(),
                self.waker.clone(),
            );
        }
        if self.ingest_pipe.is_none()
            && !self.ingest_pipe_restarting
            && !self.core.shutting_down.load(Ordering::SeqCst)
        {
            self.start_ingest_pipe();
        }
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
                        if app.is_window_visible(Window::MAIN)
                            && !app.is_window_minimized(Window::MAIN)
                        {
                            self.pending_direct_paste_target = None;
                            self.pending_direct_paste_dismiss = false;
                            self.hide_main_window_app(app);
                        } else {
                            self.clear_paste_target();
                            app.focus_window(Window::MAIN);
                        }
                    }
                    TrayEvent::Menu(id) => match id.as_str() {
                        "show" => {
                            self.clear_paste_target();
                            app.focus_window(Window::MAIN);
                        }
                        "toggle" => {
                            if app.is_window_visible(Window::MAIN)
                                && !app.is_window_minimized(Window::MAIN)
                            {
                                self.pending_direct_paste_target = None;
                                self.pending_direct_paste_dismiss = false;
                                self.hide_main_window_app(app);
                            } else {
                                self.clear_paste_target();
                                app.focus_window(Window::MAIN);
                            }
                        }
                        "pin" => {
                            self.settings.always_on_top = !self.settings.always_on_top;
                            self.pending_always_on_top = Some(self.settings.always_on_top);
                            self.tray_menu_dirty = true;
                            self.save_settings_async(false);
                        }
                        "auto_capture" => {
                            self.settings.auto_capture = !self.settings.auto_capture;
                            self.core
                                .auto_capture
                                .store(self.settings.auto_capture, Ordering::SeqCst);
                            self.tray_menu_dirty = true;
                            self.save_settings_async(false);
                        }
                        "clear_unpinned" => {
                            self.clear_paste_target();
                            self.open_confirm_clear_requested = true;
                            app.focus_window(Window::MAIN);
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

        self.check_pending_delete_expiry();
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
        if !self.quit_requested.load(Ordering::SeqCst)
            && self.settings.minimize_to_tray
            && self.tray.is_some()
        {
            self.set_hotkey_recording(false);
            self.pending_hide_to_tray = true;
            if let Some(w) = &self.waker {
                w.wake();
            }
            return false;
        }
        // Only signal background workers here so the OS window hides/destroys immediately;
        // actual SQLite flush + WAL truncate runs right after in `update()` once no window is open.
        self.core.mark_shutting_down();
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
        self.check_pending_delete_expiry();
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

        if self.open_settings_requested {
            self.open_settings_requested = false;
            self.refresh_browser_bridge_state(true);
            ui.open_dialog("settings");
        }
        if self.open_confirm_clear_requested {
            self.open_confirm_clear_requested = false;
            ui.open_dialog("confirm-clear");
        }

        // Track normal (non-maximized) window geometry for persistence on exit
        if !ui.window_maximized() {
            let (w, h) = ui.window_size();
            if w >= 600.0 && h >= 400.0 {
                self.latest_normal_size = Some((w, h));
            }
        }

        // Apply pending appearance / font-scale / always-on-top changes
        if let Some(app_mode) = self.pending_appearance.take() {
            ui.set_appearance(app_mode);
        }
        if let Some(preset) = self.pending_font_scale.take() {
            ui.set_themes(zinc_light_for(preset), zinc_dark_for(preset));
        }
        if let Some(on_top) = self.pending_always_on_top.take() {
            ui.set_always_on_top(on_top);
        }

        // Emit queued toasts
        for toast in self.pending_toasts.drain(..) {
            if toast.is_error {
                ui.toast(&toast.text).danger();
            } else {
                ui.toast(&toast.text).success();
            }
        }

        // Handle OS file drag-and-drop
        let dropped: Vec<std::path::PathBuf> = ui.dropped_files().to_vec();
        if !dropped.is_empty() {
            self.trigger_ingest_paths(dropped);
        }

        // Handle asynchronous native file dialog results
        if let Some(paths) = ui.file_dialog_result("pick-folder").map(|s| s.to_vec()) {
            self.trigger_ingest_paths(paths);
        }
        if let Some(paths) = ui.file_dialog_result("pick-files").map(|s| s.to_vec()) {
            self.trigger_ingest_paths(paths);
        }
        if let Some([target]) = ui.file_dialog_result("save-item") {
            let target_path = target.clone();
            if let Some(item_id) = self.pending_save_item_id.take() {
                self.busy_count += 1;
                spawn_save_item(
                    Arc::clone(&self.core),
                    item_id,
                    target_path,
                    self.tx.clone(),
                    self.waker.clone(),
                );
            }
        }

        let mut any_input_focused = false;
        let mut search_input_focused = false;
        let mut hotkey_recording_this_frame = self.hotkey_recording;
        let t = ui.theme();
        let outer_border = if ui.window_maximized() {
            t.border.alpha(0.0)
        } else {
            t.border
        };

        ui.column()
            .fill()
            .bg(t.background)
            .border(1, outer_border)
            .children(|ui| {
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
                        ui.icon(IconName::Upload)
                            .size(16)
                            .text_color(t.accent_foreground);
                        ui.text("松开鼠标，立即将文件或完整项目文件夹作为独立项无损入库")
                            .font_medium()
                            .text_color(t.accent_foreground);
                    });
            }

            // Main resizable split: queue sidebar + inspector
            let mut sidebar_w = self.sidebar_width;
            ui.container(Style::row().fill()).children(|ui| {
                ui.resizable(&mut sidebar_w)
                    .min(256.0)
                    .max(460.0)
                    .first(|ui| {
                        self.render_sidebar(ui, &mut any_input_focused, &mut search_input_focused);
                    })
                    .second(|ui| {
                        self.render_inspector(ui, &mut any_input_focused);
                    });
            });
            self.sidebar_width = sidebar_w;

            self.render_ide_ingest_banner(ui);
            self.render_pending_delete_bar(ui);
            self.render_status_bar(ui);
        });

        self.render_settings_dialog(ui, &mut any_input_focused);
        self.render_confirm_clear_dialog(ui);

        hotkey_recording_this_frame |= self.hotkey_recording;

        // Global shortcuts (never hijack active text/number inputs, open modals, or hotkey recording)
        let dialog_open = ui.is_dialog_open("settings") || ui.is_dialog_open("confirm-clear");
        if !dialog_open && !self.hotkey_recording && !hotkey_recording_this_frame {
            let shift_enter_pressed = ui.shortcut_pressed(Shortcut::new(Key::Enter).shift())
                || (search_input_focused
                    && ui
                        .input()
                        .shortcuts
                        .contains(&Shortcut::new(Key::Enter).shift()));
            if self.inline_edit.is_some() {
                if ui.shortcut_pressed(Shortcut::command('s')) {
                    self.save_inline_edit();
                } else if ui.take_key(Key::Escape) {
                    self.cancel_inline_edit();
                }
            } else if ui.shortcut_pressed(Shortcut::command('f')) {
                self.focus_search_requested = true;
            } else if !any_input_focused
                && self.pending_delete.is_some()
                && ui.shortcut_pressed(Shortcut::command('z'))
            {
                self.undo_pending_delete();
            } else if !any_input_focused && ui.take_key(Key::F2) {
                self.start_inline_edit_for_selected();
            } else if !any_input_focused && ui.shortcut_pressed(Shortcut::command('c')) {
                self.trigger_keyboard_export(false);
            } else if !any_input_focused && ui.shortcut_pressed(Shortcut::command('v')) {
                self.trigger_paste_ingest();
            } else if (!any_input_focused || search_input_focused) && ui.take_key(Key::Up) {
                self.step_selection(ListNavStep::Up);
            } else if (!any_input_focused || search_input_focused) && ui.take_key(Key::Down) {
                self.step_selection(ListNavStep::Down);
            } else if !any_input_focused && ui.take_key(Key::Home) {
                self.step_selection(ListNavStep::Home);
            } else if !any_input_focused && ui.take_key(Key::End) {
                self.step_selection(ListNavStep::End);
            } else if !any_input_focused && ui.take_key(Key::Space) {
                self.toggle_selected_checked();
            } else if !any_input_focused && ui.take_key(Key::Delete) {
                self.delete_selected_item();
            } else if (!any_input_focused || search_input_focused) && shift_enter_pressed {
                let _ = ui.take_key(Key::Enter);
                self.trigger_keyboard_native_copy(self.settings.direct_paste_on_enter);
            } else if (!any_input_focused || search_input_focused) && ui.take_key(Key::Enter) {
                self.trigger_keyboard_export(self.settings.direct_paste_on_enter);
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

impl Drop for ClipRelayApp {
    fn drop(&mut self) {
        if self.ingest_pipe_restart_thread.is_some() || self.ingest_pipe.is_some() {
            self.stop_ingest_pipe_for_shutdown();
        }
    }
}

fn hotkey_status_badge_style(
    status: &HotkeyStatus,
    t: &cpui::Theme,
    sem: &SemanticPalette,
) -> (Color, Color, Color, String) {
    match status {
        HotkeyStatus::Active(sc) => (
            sem.emerald_bg,
            sem.emerald_border,
            sem.emerald_fg,
            format!("已生效 · {sc}"),
        ),
        HotkeyStatus::Conflict { .. } => (
            sem.red_bg,
            sem.red_border,
            sem.red_fg,
            "快捷键冲突".to_string(),
        ),
        HotkeyStatus::Disabled => (
            t.surface,
            t.border_strong,
            t.muted_foreground,
            "已关闭".to_string(),
        ),
        HotkeyStatus::UnsupportedPlatform { configured } => (
            t.surface,
            t.border_strong,
            t.muted_foreground,
            match configured {
                Some(sc) => format!("仅 Windows · {sc}"),
                None => "仅 Windows".to_string(),
            },
        ),
    }
}

fn hotkey_status_badge(ui: &mut Ui<'_>, status: &HotkeyStatus, sem: &SemanticPalette) {
    let t = ui.theme();
    let (bg, border, fg, label) = hotkey_status_badge_style(status, &t, sem);
    ui.row()
        .px(8)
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
fn unique_test_ingest_pipe_name() -> String {
    static NEXT_TEST_PIPE_ID: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);
    let seq = NEXT_TEST_PIPE_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        r"\\.\pipe\ClipRelay_Test_Cpui_{}_{}",
        std::process::id(),
        seq
    )
}

fn wake_shared_waker(shared_waker: &Arc<Mutex<Option<Waker>>>) {
    if let Ok(guard) = shared_waker.lock() {
        if let Some(w) = guard.as_ref() {
            w.wake();
        }
    }
}

fn spawn_ingest_pipe_server_with_options(
    core: Arc<SharedCore>,
    tx: mpsc::Sender<AppEvent>,
    shared_waker: Arc<Mutex<Option<Waker>>>,
    pipe_name_override: Option<String>,
    publish_endpoint: bool,
) -> IngestPipeServer {
    let tx_status = tx.clone();
    let waker_status = Arc::clone(&shared_waker);
    IngestPipeServer::start_with_options_and_callback(
        pipe_name_override,
        publish_endpoint,
        move |req| handle_ingest_pipe_request(&core, req, &tx, &shared_waker),
        move |_| {
            let _ = tx_status.send(AppEvent::IngestPipeStatusChanged);
            wake_shared_waker(&waker_status);
        },
    )
}

fn restart_ingest_pipe_toast(status: &IngestPipeStatus) -> (String, bool) {
    match status.state {
        IngestPipeState::Listening => ("已重启 IDE 直推命名管道，当前监听正常".to_string(), false),
        IngestPipeState::Degraded => (
            status.last_error.clone().unwrap_or_else(|| {
                "管道已监听，但端点发现文件写入失败，IDE 插件可能无法自动发现当前实例".to_string()
            }),
            true,
        ),
        IngestPipeState::Failed => (
            status
                .last_error
                .clone()
                .unwrap_or_else(|| "重启 IDE 命名管道失败".to_string()),
            true,
        ),
        IngestPipeState::Unsupported => ("当前平台不支持 IDE 命名管道直推".to_string(), true),
        IngestPipeState::Starting => (
            "IDE 命名管道仍在启动中，请稍候查看设置页状态".to_string(),
            false,
        ),
        IngestPipeState::Stopped => ("IDE 命名管道已停止".to_string(), true),
    }
}

/// Secondary button inside `.bg(t.muted)` cards with explicit opaque hover bg & border
/// so hovering never blends into `t.muted` in light or dark mode.
fn opaque_muted_card_button(
    ui: &mut Ui<'_>,
    icon: Option<IconName>,
    label: &str,
    disabled: bool,
    t: &cpui::Theme,
    sem: &SemanticPalette,
) -> bool {
    let bg = if disabled { t.surface } else { t.background };
    let border = if disabled { t.border } else { t.border_strong };
    let hover_bg = if disabled { bg } else { sem.btn_hover_bg };
    let hover_border = if disabled {
        border
    } else {
        sem.btn_hover_border
    };
    let fg = if disabled {
        t.muted_foreground
    } else {
        t.foreground
    };
    let (_, resp) = ui
        .row()
        .h(t.control_height_sm)
        .px(10)
        .gap(6)
        .center()
        .bg(bg)
        .border(1, border)
        .rounded_sm()
        .hover(|s| s.bg(hover_bg).border(1, hover_border))
        .children_with_response(|ui| {
            if let Some(ic) = icon {
                ui.icon(ic).size(13).text_color(fg);
            }
            ui.text(label).text_sm().text_color(fg);
        });
    !disabled && resp.clicked()
}

/// Secondary dismiss button inside `.bg(sem.emerald_bg)` banner with explicit opaque hover
/// bg & border (zero transparent alpha mixing).
fn opaque_emerald_banner_button(
    ui: &mut Ui<'_>,
    label: &str,
    t: &cpui::Theme,
    sem: &SemanticPalette,
) -> bool {
    let (_, resp) = ui
        .row()
        .h(t.control_height_sm)
        .px(10)
        .center()
        .bg(sem.emerald_bg)
        .border(1, sem.emerald_border)
        .rounded_sm()
        .hover(|s| s.bg(sem.emerald_hover).border(1, sem.emerald_hover_border))
        .children_with_response(|ui| {
            ui.text(label).text_sm().text_color(t.foreground);
        });
    resp.clicked()
}

/// Secondary action button inside `.bg(sem.amber_bg)` banner with explicit opaque hover
/// bg & border (zero transparent alpha mixing, avoiding dark-mode blend with `t.muted`).
fn opaque_amber_banner_button(
    ui: &mut Ui<'_>,
    label: &str,
    t: &cpui::Theme,
    sem: &SemanticPalette,
) -> bool {
    let (_, resp) = ui
        .row()
        .h(t.control_height_sm)
        .px(10)
        .center()
        .bg(sem.amber_bg)
        .border(1, sem.amber_border)
        .rounded_sm()
        .hover(|s| s.bg(sem.amber_hover).border(1, sem.amber_hover_border))
        .children_with_response(|ui| {
            ui.text(label).text_sm().text_color(t.foreground);
        });
    resp.clicked()
}

/// Bounded ticker loop for pending-delete auto-expiry wakeups.
/// Uses a monotonic `generation` counter so consecutive deletes reset the per-delete tick budget,
/// and double-checks `active` / `generation` after releasing `running` to close the TOCTOU race.
fn run_pending_delete_ticker_loop<F>(
    active: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    tick_interval: Duration,
    max_ticks_per_gen: u64,
    mut on_tick: F,
) where
    F: FnMut(),
{
    loop {
        let mut current_gen = generation.load(Ordering::SeqCst);
        let mut ticks_in_gen: u64 = 0;
        let mut broke_on_inactive = false;

        while ticks_in_gen < max_ticks_per_gen {
            std::thread::sleep(tick_interval);
            if !active.load(Ordering::SeqCst) {
                broke_on_inactive = true;
                break;
            }
            let observed_gen = generation.load(Ordering::SeqCst);
            if observed_gen != current_gen {
                current_gen = observed_gen;
                ticks_in_gen = 0;
            }
            ticks_in_gen += 1;
            on_tick();
        }

        running.store(false, Ordering::SeqCst);

        if active.load(Ordering::SeqCst)
            && (broke_on_inactive || generation.load(Ordering::SeqCst) != current_gen)
            && running
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            continue;
        }
        break;
    }
}

fn ide_pipe_status_badge(
    ui: &mut Ui<'_>,
    state: IngestPipeState,
    sem: &SemanticPalette,
) {
    let t = ui.theme();
    let (bg, border, fg, label) = match state {
        IngestPipeState::Listening => (sem.emerald_bg, sem.emerald_border, sem.emerald_fg, "监听中"),
        IngestPipeState::Starting => (t.surface, t.border, t.muted_foreground, "启动中"),
        IngestPipeState::Degraded => (sem.amber_bg, sem.amber_border, sem.amber_fg, "部分异常"),
        IngestPipeState::Failed => (sem.red_bg, sem.red_border, sem.red_fg, "启动失败"),
        IngestPipeState::Stopped => (t.surface, t.border, t.muted_foreground, "已停止"),
        IngestPipeState::Unsupported => (t.surface, t.border, t.muted_foreground, "当前平台不支持"),
    };
    ui.row()
        .px(10)
        .py(5)
        .gap(6)
        .items_center()
        .rounded_sm()
        .bg(bg)
        .border(1, border)
        .children(|ui| {
            ui.text(label).text_sm().font_medium().text_color(fg);
        });
}

fn browser_status_badge(
    ui: &mut Ui<'_>,
    browser_name: &str,
    connected: bool,
    sem: &SemanticPalette,
) {
    let t = ui.theme();
    let (bg, border, fg, label) = if connected {
        (sem.emerald_bg, sem.emerald_border, sem.emerald_fg, "已连接")
    } else {
        (t.surface, t.border, t.muted_foreground, "未连接")
    };
    ui.row()
        .px(10)
        .py(5)
        .gap(6)
        .items_center()
        .rounded_sm()
        .bg(bg)
        .border(1, border)
        .children(|ui| {
            ui.text(browser_name).text_sm().font_medium();
            ui.text(label).text_sm().text_color(fg);
        });
}

fn setting_number_row(
    ui: &mut Ui<'_>,
    label: &str,
    hint: Option<&str>,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    step: u32,
    any_input_focused: &mut bool,
) -> bool {
    let mut changed = false;
    ui.row()
        .w_fill()
        .items_center()
        .justify_between()
        .gap(12)
        .children(|ui| {
            if let Some(sub) = hint {
                ui.column().gap(2).children(|ui| {
                    ui.text(label).font_medium();
                    ui.text(sub).text_sm().muted();
                });
            } else {
                ui.text(label).font_medium();
            }
            let resp = ui
                .number_input(value, range)
                .step(step)
                .small()
                .w(128)
                .response();
            if resp.focused() {
                *any_input_focused = true;
            }
            if resp.changed() {
                changed = true;
            }
        });
    changed
}

fn kv_row(ui: &mut Ui<'_>, label: &str, value: &str) {
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text(label).text_sm().muted().w(90);
        ui.text(value).font_medium().selectable().w_fill();
    });
}

fn main() -> Result<(), cpui::Error> {
    if parse_cli_action() == CliAction::QuitRunning {
        match signal_graceful_quit_and_wait(Duration::from_secs(4)) {
            Ok(_) => std::process::exit(0),
            Err(_) => std::process::exit(1),
        }
    }

    let single_instance = match SingleInstance::acquire(SINGLE_INSTANCE_ID) {
        Ok(Acquired::Held(inst)) => Some(inst),
        Ok(Acquired::Forwarded) => return Ok(()),
        Err(_) => None,
    };

    let start_hidden = should_start_hidden();
    let db_path = default_db_path();
    let db = RelayDb::open_path(&db_path).expect("failed to open ClipRelay SQLite database");
    let initial_settings = db.load_settings();
    let core = SharedCore::new(db_path, db, initial_settings.auto_capture);

    let w = initial_settings.window_width.clamp(740.0, 2400.0);
    let h = initial_settings.window_height.clamp(460.0, 1600.0);
    let appearance = appearance_from_mode(
        initial_settings.theme_mode.as_deref(),
        initial_settings.dark_mode,
    );
    let font_scale = FontScalePreset::from_str(&initial_settings.font_scale_preset);

    let mut opts = Options::new("ClipRelay — 全媒体高速中转站")
        .size(w, h)
        .min_size(740.0, 460.0)
        .centered()
        .decorations(false)
        .always_on_top(initial_settings.always_on_top)
        .pause_loading_when_unfocused(true)
        .visible(!start_hidden)
        .themes(zinc_light_for(font_scale), zinc_dark_for(font_scale))
        .appearance(appearance)
        .locale(app_locale());

    if let Ok(icon_bmp) = Bitmap::from_png(APP_ICON_PNG) {
        opts = opts.icon(icon_bmp);
    }

    let mut app = ClipRelayApp::new(core, initial_settings);
    app.single_instance = single_instance;
    let quit_flag = Arc::clone(&app.quit_requested);
    let quit_waker = Arc::clone(&app.shared_waker);
    app._quit_guard = spawn_quit_listener(move || {
        quit_flag.store(true, Ordering::SeqCst);
        if let Ok(slot) = quit_waker.lock() {
            if let Some(w) = slot.as_ref() {
                w.wake();
            }
        }
    });
    cpui::run(opts, app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{Context, Offscreen};
    use relay_core::ingest::ingest_text;
    use relay_core::protocol::ArchiveReassembler;

    #[test]
    fn filters_all_six_categories_and_renders_centered_dialog_offscreen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_test.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        // Populate sample code archive + plain text, pin the text item
        let bc = "File: src/app.rs\n```rust\n#[derive(Debug)]\npub struct Demo { pub id: u32 }\n```\n\nFile: src/.env\n```dotenv\nSECRET=123\n```\n";
        let _ = ingest_text(&mut db, &mut ra, bc.to_string(), &settings).expect("ingest code");
        let text_item = match ingest_text(&mut db, &mut ra, "测试普通文本条目".to_string(), &settings)
            .expect("ingest text")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        db.set_pinned(&text_item.id, true).expect("pin");

        let core = SharedCore::new(db_path.clone(), db, false);
        let mut app = ClipRelayApp::new(core, settings);

        // Verify 6-category filter counts
        assert_eq!(app.count_for_filter(FilterKind::All), 2);
        assert_eq!(app.count_for_filter(FilterKind::Archive), 1);
        assert_eq!(app.count_for_filter(FilterKind::Text), 1);
        assert_eq!(app.count_for_filter(FilterKind::Pinned), 1);
        assert_eq!(app.count_for_filter(FilterKind::Image), 0);
        assert_eq!(app.count_for_filter(FilterKind::File), 0);

        // Render main window in dark & light themes
        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx_dark = Context::new(zinc_dark());
        ctx_dark.frame(&mut target, &mut app);
        assert_eq!((target.snapshot().width, target.snapshot().height), (1060, 680));

        // Open settings dialog and render frames in light theme
        app.open_settings_requested = true;
        let mut ctx_light = Context::new(zinc_light());
        ctx_light.frame(&mut target, &mut app);
        ctx_light.frame(&mut target, &mut app);

        // Multi-select combo render
        for item in &app.items {
            app.checked_ids.insert(item.id.clone());
        }
        ctx_dark.frame(&mut target, &mut app);

        // Simulate pasting a new item while on an unrelated filter & with stale multi-select
        app.filter_kind = FilterKind::Image;
        app.search_query = "unrelated".to_string();
        let new_id = app.items[1].id.clone();
        app.apply_snapshot(SnapshotPayload {
            items: app.items.clone(),
            stats: app.stats.clone(),
            select_id: Some(new_id.clone()),
            background_ingest: None,
            status: Some("已入库".to_string()),
            is_error: false,
            toast: true,
        });
        assert_eq!(app.selected_id.as_deref(), Some(new_id.as_str()));
        assert!(app.checked_ids.is_empty());
        assert_eq!(app.filter_kind, FilterKind::All);
        assert!(app.search_query.is_empty());

        // Verify built-in Chinese locale covers stepper tooltips & Windows-idiomatic copy label
        let loc = app_locale();
        assert_eq!(loc.decrease, "减少");
        assert_eq!(loc.increase, "增加");
        assert_eq!(loc.copy, "复制");

        // Clean shutdown must persist selected_item_id, pane ratios, font preset, and wrap mode
        app.latest_normal_size = Some((1060.0, 680.0));
        app.sidebar_width = 360.0;
        app.tree_pane_height = 310.0;
        app.preview_word_wrap = true;
        app.font_scale = FontScalePreset::Comfort;
        for preset in [
            FontScalePreset::Compact,
            FontScalePreset::Standard,
            FontScalePreset::Comfort,
        ] {
            let lt = zinc_light_for(preset);
            assert_eq!(lt.font_size.fract(), 0.0);
            assert_eq!(lt.font_size_sm.fract(), 0.0);
            assert_eq!(lt.font_size_heading.fract(), 0.0);
        }
        // SemanticPalette must crossfade smoothly with intermediate theme_fade frames (no midpoint snap)
        let lt_sem = SemanticPalette::for_theme(&zinc_light());
        let dk_sem = SemanticPalette::for_theme(&zinc_dark());
        let mid_theme = cpui::Theme {
            background: Color::hex(0x808080),
            surface: Color::hex(0x7a7a7a),
            ..zinc_light()
        };
        let mid_sem = SemanticPalette::for_theme(&mid_theme);
        assert!(mid_sem.red_bg.r < lt_sem.red_bg.r && mid_sem.red_bg.r > dk_sem.red_bg.r);
        assert_eq!(mid_sem.red_bg.a, 1.0);
        app.core.close_cleanly(app.current_persisted_settings());
        assert!(!tmp.path().join("cpui_test.db-wal").exists());
        assert!(!tmp.path().join("cpui_test.db-shm").exists());

        // Reopen DB & app -> previously selected item, font preset, and layout ratios must be restored!
        let db2 = RelayDb::open_path(&db_path).expect("reopen db");
        let s2 = db2.load_settings();
        assert_eq!(s2.selected_item_id.as_deref(), Some(new_id.as_str()));
        assert!((s2.sidebar_width - 360.0).abs() < 0.1);
        assert!((s2.tree_pane_height - 310.0).abs() < 0.1);
        assert!(s2.preview_word_wrap);
        assert_eq!(s2.font_scale_preset, "comfort");
        let core2 = SharedCore::new(db_path, db2, false);
        let app2 = ClipRelayApp::new(core2, s2);
        assert_eq!(app2.selected_id.as_deref(), Some(new_id.as_str()));
        assert!((app2.sidebar_width - 360.0).abs() < 0.1);
        assert!((app2.tree_pane_height - 310.0).abs() < 0.1);
        assert!(app2.preview_word_wrap);
        assert_eq!(app2.font_scale, FontScalePreset::Comfort);
    }

    #[test]
    fn loads_detail_on_demand_searches_archive_paths_and_cancels_stale_responses() {
        use worker::{ItemDetailLoaded, SearchResultsLoaded};

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_lazy_detail.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let bc1 = "File: crates/billing/src/invoice_calc.rs\n```rust\npub fn total() -> u32 { 42 }\n```\n\nFile: crates/billing/.env\n```dotenv\nKEY=secret\n```\n";
        let archive1 = match ingest_text(&mut db, &mut ra, bc1.to_string(), &settings).unwrap() {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };

        std::thread::sleep(Duration::from_millis(5));
        let bc2 = "File: frontend/widgets/chart_view.ts\n```ts\nexport const chart = true\n```\n";
        let archive2 = match ingest_text(&mut db, &mut ra, bc2.to_string(), &settings).unwrap() {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);

        // Startup uses summaries only; detail_cache starts empty until requested
        assert_eq!(app.items.len(), 2);
        assert!(app.detail_cache.is_empty());

        // Select archive1 and wait for on-demand detail + default preview from worker
        app.select_item(archive1.id.clone());
        assert_eq!(app.detail_loading_id.as_deref(), Some(archive1.id.as_str()));

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            app.drain_events();
            if app.detail_cache.contains_key(&archive1.id)
                && app
                    .active_preview
                    .as_ref()
                    .map(|p| p.item_id == archive1.id)
                    .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let detail1 = app
            .detail_cache
            .get(&archive1.id)
            .expect("archive1 detail loaded");
        assert_eq!(detail1.manifest.len(), 2);
        assert!(detail1.unchecked_paths.contains(&"crates/billing/.env".to_string()));
        assert_eq!(
            app.active_preview.as_ref().map(|p| p.entry_path.as_str()),
            Some("crates/billing/src/invoice_calc.rs")
        );

        // Optimistic unchecked update stays in sync with detail_cache
        app.update_unchecked(&archive1.id, vec![]);
        assert!(app.detail_cache.get(&archive1.id).unwrap().unchecked_paths.is_empty());

        // Backend search matches path that only exists inside archive1's manifest
        app.search_query = "invoice_calc.rs".to_string();
        app.ensure_filtered_cache();
        let search_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < search_deadline {
            app.drain_events();
            if app.search_match_ids.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        app.ensure_filtered_cache();
        assert_eq!(app.cached_filtered_indices.len(), 1);
        assert_eq!(app.items[app.cached_filtered_indices[0]].id, archive1.id);

        // Stale SearchResults with older seq must be ignored
        let stale_search_seq = app.search_debounce.seq().wrapping_sub(1);
        app.tx
            .send(AppEvent::SearchResults(SearchResultsLoaded {
                seq: stale_search_seq,
                query: "invoice_calc.rs".to_string(),
                matched_ids: vec![archive2.id.clone()],
            }))
            .unwrap();
        app.drain_events();
        app.ensure_filtered_cache();
        assert_eq!(app.cached_filtered_indices.len(), 1);
        assert_eq!(app.items[app.cached_filtered_indices[0]].id, archive1.id);

        // Stale ItemDetail with older seq must NOT overwrite newer selection's loading state or preview
        app.select_item(archive2.id.clone());
        let newer_detail_seq = app.detail_seq;
        let stale_detail_seq = newer_detail_seq.wrapping_sub(1);
        app.tx
            .send(AppEvent::ItemDetail(ItemDetailLoaded {
                seq: stale_detail_seq,
                item_id: archive1.id.clone(),
                detail: ItemDetail {
                    manifest: vec![],
                    unchecked_paths: vec![],
                },
            }))
            .unwrap();
        app.drain_events();
        assert_eq!(app.selected_id.as_deref(), Some(archive2.id.as_str()));
        assert!(app
            .active_preview
            .as_ref()
            .map(|p| p.item_id != archive1.id)
            .unwrap_or(true));
    }

    #[test]
    fn guards_pinned_delete_supports_undo_and_renders_confirm_clear_dialog() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_delete_guard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let pinned_item = match ingest_text(&mut db, &mut ra, "置顶保护内容".to_string(), &settings)
            .expect("ingest pinned")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        db.set_pinned(&pinned_item.id, true).expect("pin");

        let unpinned_item =
            match ingest_text(&mut db, &mut ra, "待删除普通内容".to_string(), &settings)
                .expect("ingest unpinned")
            {
                relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
                _ => panic!("expected stored"),
            };

        let core = SharedCore::new(db_path.clone(), db, false);
        let mut app = ClipRelayApp::new(core, settings);
        assert_eq!(app.count_for_filter(FilterKind::All), 2);
        assert_eq!(app.visible_unpinned_count(), 1);

        // 1. Pinned item cannot be scheduled for delete
        app.schedule_delete(pinned_item.id.clone());
        assert!(app.pending_delete.is_none());
        assert!(app.status_is_error);
        assert_eq!(app.count_for_filter(FilterKind::All), 2);

        // 2. Unpinned item enters 5-second undo window and is hidden from visible list
        app.schedule_delete(unpinned_item.id.clone());
        assert!(app.pending_delete.is_some());
        assert!(!app.status_is_error);
        assert_eq!(app.count_for_filter(FilterKind::All), 1);
        assert_eq!(app.visible_unpinned_count(), 0);

        // Render offscreen with inline undo bar visible
        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx_light = Context::new(zinc_light());
        ctx_light.frame(&mut target, &mut app);

        // 3. Undo restores the item locally without touching DB
        app.undo_pending_delete();
        assert!(app.pending_delete.is_none());
        assert_eq!(app.count_for_filter(FilterKind::All), 2);
        assert_eq!(app.visible_unpinned_count(), 1);

        // 4. Open confirm-clear dialog and render offscreen
        app.open_confirm_clear_requested = true;
        ctx_light.frame(&mut target, &mut app);
        ctx_light.frame(&mut target, &mut app);

        // 5. Pending delete is flushed synchronously on clean shutdown
        app.schedule_delete(unpinned_item.id.clone());
        assert!(app.pending_delete.is_some());
        app.flush_pending_delete_sync();
        assert!(app.pending_delete.is_none());
        app.core.close_cleanly(app.current_persisted_settings());

        let db2 = RelayDb::open_path(&db_path).expect("reopen db");
        assert!(db2.get_item_meta(&pinned_item.id).expect("meta").is_some());
        assert!(db2.get_item_meta(&unpinned_item.id).expect("meta").is_none());
    }

    #[test]
    fn reverts_pin_and_unchecked_state_when_sqlite_write_fails() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("rollback_test.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let bc = "File: src/app.rs\n```rust\npub fn hi() {}\n```\n\nFile: src/lib.rs\n```rust\npub fn lib() {}\n```\n";
        let archive_item = match ingest_text(&mut db, &mut ra, bc.to_string(), &settings)
            .expect("ingest code")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored archive"),
        };
        std::thread::sleep(Duration::from_millis(5));
        let text_item = match ingest_text(&mut db, &mut ra, "第二条文本".to_string(), &settings)
            .expect("ingest text")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored text"),
        };
        let archive_id = archive_item.id.clone();
        let text_id = text_item.id.clone();

        // Install a SQLite trigger via a separate connection so UPDATE on items always fails,
        // while SELECT still succeeds (exercising the refreshed rollback path).
        {
            let conn = rusqlite::Connection::open(&db_path).expect("raw sqlite");
            conn.execute_batch(
                "CREATE TRIGGER fail_items_update BEFORE UPDATE ON items
                 BEGIN
                   SELECT RAISE(ABORT, 'simulated sqlite write failure');
                 END;",
            )
            .expect("create trigger");
        }

        let core = SharedCore::new(db_path.clone(), db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings.clone());
        let initial_order: Vec<String> = app.items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(app.stats.pinned_items, 0);

        // 1. Toggle pin on the second item -> optimistic update moves it to top & increments pinned_items
        let target_pin_id = initial_order[1].clone();
        app.toggle_pin(&target_pin_id);
        assert_eq!(app.stats.pinned_items, 1);
        assert_eq!(app.items[0].id, target_pin_id);
        assert!(app.items[0].pinned);

        // Wait for async worker failure event and drain
        let ev = app
            .rx
            .recv_timeout(Duration::from_secs(3))
            .expect("expected rollback snapshot event for pin failure");
        app.tx.send(ev).expect("requeue");
        app.drain_events();

        // Must revert pin status, pin count, sort order, and emit error toast + status
        assert_eq!(app.stats.pinned_items, 0);
        let reverted_order: Vec<String> = app.items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(reverted_order, initial_order);
        assert!(!app.items.iter().any(|i| i.pinned));
        assert!(app.status_is_error);
        assert!(app.status_text.contains("simulated sqlite write failure"));
        assert!(app
            .pending_toasts
            .iter()
            .any(|t| t.is_error && t.text.contains("simulated sqlite write failure")));
        app.pending_toasts.clear();

        // Load archive detail + preview on demand before toggling unchecked paths
        app.select_item(archive_id.clone());
        let detail_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < detail_deadline {
            app.drain_events();
            if app.detail_cache.contains_key(&archive_id)
                && app
                    .active_preview
                    .as_ref()
                    .map(|p| p.item_id == archive_id)
                    .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.detail_cache.contains_key(&archive_id));
        app.pending_toasts.clear();

        // 2. Toggle unchecked paths on archive -> optimistic update adds path, then reverts on failure
        app.update_unchecked(&archive_id, vec!["src/app.rs".to_string()]);
        assert_eq!(
            app.detail_cache
                .get(&archive_id)
                .unwrap()
                .unchecked_paths,
            vec!["src/app.rs".to_string()]
        );

        let rb1_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < rb1_deadline {
            app.drain_events();
            if app
                .detail_cache
                .get(&archive_id)
                .unwrap()
                .unchecked_paths
                .is_empty()
                && !app.pending_toasts.is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(app
            .detail_cache
            .get(&archive_id)
            .unwrap()
            .unchecked_paths
            .is_empty());
        assert!(app.status_is_error);
        assert!(app
            .pending_toasts
            .iter()
            .any(|t| t.is_error && t.text.contains("simulated sqlite write failure")));
        app.pending_toasts.clear();

        // 3. Fallback path when DB handle is unavailable (closed) -> AppEvent::Rollback* reverts state
        core.close_cleanly(settings);
        app.toggle_pin(&text_id);
        assert_eq!(app.stats.pinned_items, 1);
        let rb2_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < rb2_deadline {
            app.drain_events();
            if app.stats.pinned_items == 0 && !app.pending_toasts.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.stats.pinned_items, 0);
        assert!(!app.items.iter().find(|i| i.id == text_id).unwrap().pinned);
        assert!(app.pending_toasts.iter().any(|t| t.is_error));
        app.pending_toasts.clear();

        app.update_unchecked(&archive_id, vec!["src/lib.rs".to_string()]);
        let rb3_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < rb3_deadline {
            app.drain_events();
            if app
                .detail_cache
                .get(&archive_id)
                .unwrap()
                .unchecked_paths
                .is_empty()
                && !app.pending_toasts.is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app
            .detail_cache
            .get(&archive_id)
            .unwrap()
            .unchecked_paths
            .is_empty());
        assert!(app.pending_toasts.iter().any(|t| t.is_error));
    }

    #[test]
    fn persists_privacy_settings_and_updates_worker_filter_immediately() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_privacy_settings.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        assert!(settings.respect_privacy_formats);
        assert!(settings.excluded_apps.contains(&"keepass.exe".to_string()));

        let core = SharedCore::new(db_path.clone(), db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

        // Open settings dialog and edit excluded apps + privacy format toggle
        app.open_settings_requested = true;
        app.set_excluded_apps_input = "KeePass.exe, 1Password.exe, company-vault.exe".to_string();
        app.settings.respect_privacy_formats = false;

        let mut target = Offscreen::new(1060.0, 760.0, 1.0).expect("offscreen");
        let mut ctx_light = Context::new(zinc_light());
        let t0 = Instant::now();
        ctx_light.input.time = Some(t0);
        ctx_light.frame(&mut target, &mut app);
        ctx_light.input.time = Some(t0 + Duration::from_millis(500));
        ctx_light.frame(&mut target, &mut app);
        ctx_light.input.pointer = Some((530.0, 380.0));
        ctx_light.input.scroll = 500.0;
        ctx_light.input.time = Some(t0 + Duration::from_millis(600));
        ctx_light.frame(&mut target, &mut app);
        ctx_light.input.scroll = 0.0;
        ctx_light.input.time = Some(t0 + Duration::from_millis(1200));
        ctx_light.frame(&mut target, &mut app);

        // Editing excluded_apps without blur/Enter/dialog-close must NOT spawn per-keystroke saves
        assert_eq!(
            core.settings_save_seq.load(Ordering::SeqCst),
            0,
            "typing in excluded_apps must not spawn SQLite saves on every frame/keystroke"
        );

        // Closing the settings dialog via Esc commits the edited excluded_apps once and syncs worker filter immediately
        ctx_light.input.keys.push(Key::Escape);
        ctx_light.input.time = Some(t0 + Duration::from_millis(1300));
        ctx_light.frame(&mut target, &mut app);
        ctx_light.input.keys.clear();
        ctx_light.input.time = Some(t0 + Duration::from_millis(1400));
        ctx_light.frame(&mut target, &mut app);

        assert_eq!(
            core.settings_save_seq.load(Ordering::SeqCst),
            1,
            "closing the settings dialog should persist excluded_apps exactly once"
        );
        let live_filter = core.privacy_filter();
        assert!(!live_filter.respect_privacy_formats);
        assert_eq!(
            live_filter.excluded_apps,
            vec![
                "keepass.exe".to_string(),
                "1password.exe".to_string(),
                "company-vault.exe".to_string(),
            ]
        );

        // Close cleanly and reopen DB -> settings must persist across restart
        app.core.close_cleanly(app.current_persisted_settings());
        let db2 = RelayDb::open_path(&db_path).expect("reopen db");
        let s2 = db2.load_settings();
        assert!(!s2.respect_privacy_formats);
        assert_eq!(
            s2.excluded_apps,
            vec![
                "keepass.exe".to_string(),
                "1password.exe".to_string(),
                "company-vault.exe".to_string(),
            ]
        );
        let core2 = SharedCore::new(db_path, db2, false);
        let app2 = ClipRelayApp::new(core2, s2);
        assert_eq!(
            app2.set_excluded_apps_input,
            "keepass.exe, 1password.exe, company-vault.exe"
        );
    }

    #[test]
    fn flushes_uncommitted_excluded_apps_before_hiding_to_tray() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_tray_hide_flush.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

        // No-op when input matches current settings
        app.flush_pending_excluded_apps_if_dirty();
        assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 0);

        // Simulate editing excluded_apps in the open settings dialog without blurring or closing it
        app.set_excluded_apps_input = "keepass.exe, SecretVault.exe".to_string();
        assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 0);

        // Hiding to tray flushes the pending edit immediately so background auto-capture sees it
        app.flush_pending_excluded_apps_if_dirty();
        assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 1);
        assert_eq!(
            app.settings.excluded_apps,
            vec!["keepass.exe".to_string(), "secretvault.exe".to_string()]
        );
        assert_eq!(
            core.privacy_filter().excluded_apps,
            vec!["keepass.exe".to_string(), "secretvault.exe".to_string()]
        );

        // Subsequent flush without further edits is a no-op
        app.flush_pending_excluded_apps_if_dirty();
        assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn debounces_rapid_search_input_and_clears_immediately_on_empty_query() {
        use relay_core::ingest::TextIngestOutcome;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_search_debounce.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let archive1 = match ingest_text(
            &mut db,
            &mut ra,
            "File: crates/billing/src/invoice_calc.rs\n```rust\npub fn total() -> i32 { 42 }\n```\n"
                .to_string(),
            &settings,
        )
        .unwrap()
        {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let _text = match ingest_text(
            &mut db,
            &mut ra,
            "Unrelated plain note".to_string(),
            &settings,
        )
        .unwrap()
        {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        let t0 = Instant::now();

        // Rapid keystrokes within debounce window must coalesce without dispatching
        for (idx, partial) in ["i", "in", "inv", "invo", "invoice_calc.rs"]
            .into_iter()
            .enumerate()
        {
            app.search_query = partial.to_string();
            let dispatched = app.sync_search_query_at(t0 + Duration::from_millis((idx as u64) * 30));
            assert!(!dispatched, "should not dispatch during rapid typing at step {idx}");
            assert_eq!(app.search_debounce.seq(), 0);
        }

        // Still before debounce expiry (last edit was at t0 + 120ms, window is 175ms -> due at t0 + 295ms)
        assert!(!app.sync_search_query_at(t0 + Duration::from_millis(250)));
        assert_eq!(app.search_debounce.seq(), 0);

        // Once debounce window elapses, exactly one search is dispatched
        assert!(app.sync_search_query_at(t0 + Duration::from_millis(300)));
        assert_eq!(app.search_debounce.seq(), 1);
        assert_eq!(app.search_debounce.last_dispatched(), "invoice_calc.rs");

        // Wait for worker result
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
            .map(|ids| ids.contains(&archive1.id) && ids.len() == 1)
            .unwrap_or(false));

        // Edit and backspace back to the prior query within the debounce window:
        // Scheduled clears search_match_ids, so backspacing must re-schedule and re-dispatch.
        app.search_query = "invoice_calc.rsx".to_string();
        assert!(!app.sync_search_query_at(t0 + Duration::from_millis(310)));
        assert!(app.search_match_ids.is_none());
        assert_eq!(app.search_debounce.pending_query(), Some("invoice_calc.rsx"));

        app.search_query = "invoice_calc.rs".to_string();
        let backspace_at = t0 + Duration::from_millis(360);
        assert!(!app.sync_search_query_at(backspace_at));
        assert!(app.search_match_ids.is_none());
        assert_eq!(app.search_debounce.pending_query(), Some("invoice_calc.rs"));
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
        assert_eq!(app.search_debounce.last_dispatched(), "invoice_calc.rs");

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
            .map(|ids| ids.contains(&archive1.id) && ids.len() == 1)
            .unwrap_or(false));

        // Clearing search resets results immediately without waiting for debounce
        app.search_query.clear();
        assert!(!app.sync_search_query_at(
            backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW + Duration::from_millis(10)
        ));
        assert!(app.search_match_ids.is_none());
        assert!(app.search_debounce.last_dispatched().is_empty());
        assert!(app.search_debounce.pending_query().is_none());
        assert!(app.search_debounce.pending_deadline().is_none());
    }

    fn color_dist(a: Color, b: Color) -> f32 {
        let dr = a.r - b.r;
        let dg = a.g - b.g;
        let db = a.b - b.b;
        (dr * dr + dg * dg + db * db).sqrt()
    }

    #[test]
    fn dark_and_light_hover_button_tokens_stay_distinct_from_card_and_muted_surfaces() {
        for (name, theme) in [("light", zinc_light()), ("dark", zinc_dark())] {
            let sem = SemanticPalette::for_theme(&theme);
            for (label, c) in [
                ("emerald_hover", sem.emerald_hover),
                ("emerald_hover_border", sem.emerald_hover_border),
                ("amber_hover", sem.amber_hover),
                ("amber_hover_border", sem.amber_hover_border),
                ("btn_hover_bg", sem.btn_hover_bg),
                ("btn_hover_border", sem.btn_hover_border),
                ("red_hover", sem.red_hover),
            ] {
                assert!(
                    c.a >= 0.99,
                    "{name} {label} must be opaque to prevent alpha hover flash"
                );
            }
            assert!(
                color_dist(sem.emerald_hover, sem.emerald_bg) >= 0.06,
                "{name} emerald banner button hover bg must not blend into emerald_bg"
            );
            assert!(
                color_dist(sem.emerald_hover_border, sem.emerald_bg) >= 0.15,
                "{name} emerald banner button hover border must stay clearly visible"
            );
            assert!(
                color_dist(sem.amber_hover, sem.amber_bg) >= 0.06,
                "{name} amber banner button hover bg must not blend into amber_bg"
            );
            assert!(
                color_dist(sem.amber_hover_border, sem.amber_bg) >= 0.15,
                "{name} amber banner button hover border must stay clearly visible"
            );
            assert!(
                color_dist(sem.amber_hover, theme.muted) >= 0.06,
                "{name} pinned star hover bg must not blend into hovered card (theme.muted)"
            );
            assert!(
                color_dist(sem.amber_hover_border, theme.muted) >= 0.15,
                "{name} pinned star hover border must stay clearly visible"
            );
            assert!(
                color_dist(sem.btn_hover_bg, theme.muted) >= 0.05,
                "{name} card action button hover bg must not blend into hovered card"
            );
            assert!(
                color_dist(sem.btn_hover_border, theme.muted) >= 0.15,
                "{name} card action button hover border must stay clearly visible"
            );
        }
    }

    #[test]
    fn pending_hide_to_tray_is_consumed_in_ui_frame_and_flushes_state() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_close_regression.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();
        let item = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/app.rs\n```rust\nfn main() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let blob_ref = db.get_item_blob_ref(&item.id).unwrap().unwrap();
        let raw_bytes = db.get_blob_by_sha256(&blob_ref.blob_sha256).unwrap();

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
        // Render one normal frame first (window is open and settled), then seed cache & trigger hide
        let mut target = Offscreen::new(980.0, 640.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_dark());
        let open_out = ctx.frame(&mut target, &mut app);
        assert!(!open_out.hide_window);
        // Drain any initial async preview spawned during first frame before seeding cache
        let drain_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < drain_deadline {
            app.drain_events();
            if app.detail_cache.contains_key(&item.id) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = core
            .archive_cache
            .get_or_load(&blob_ref.blob_sha256, || {
                relay_core::protocol::IndexedZipArchive::new(raw_bytes.clone())
            })
            .expect("seed cache");
        assert_eq!(
            core.archive_cache.cached_sha256().as_deref(),
            Some(blob_ref.blob_sha256.as_str())
        );

        app.set_excluded_apps_input = "keepass.exe, bitwarden.exe".to_string();
        app.pending_hide_to_tray = true;

        // Next ui() frame must immediately emit FrameOutput::hide_window, consume pending_hide_to_tray,
        // flush excluded_apps, and evict active archive cache (never waiting on App::update()).
        let hide_out = ctx.frame(&mut target, &mut app);
        assert!(
            hide_out.hide_window,
            "ui() must emit hide_window=true immediately on pending_hide_to_tray"
        );
        assert!(
            !app.pending_hide_to_tray,
            "ui() must consume pending_hide_to_tray on the very next frame"
        );
        assert!(
            core.archive_cache.cached_sha256().is_none(),
            "hiding to tray must evict active archive cache"
        );
        assert_eq!(
            core.settings_save_seq.load(Ordering::SeqCst),
            1,
            "hiding to tray must flush pending excluded_apps edits"
        );

        // Without tray initialized, close_requested() allows closing and marks shutdown
        assert!(app.close_requested(Window::MAIN));
        assert!(core.shutting_down.load(Ordering::SeqCst));
    }

    #[test]
    fn settings_dialog_uses_fixed_header_footer_with_single_inner_scroll() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_settings_single_scroll.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.open_settings_requested = true;
        app.settings_show_advanced = true;

        // Exercise short, standard, and tall viewports across both themes so the fixed-height
        // dialog panel + single inner scroll body never panics or regresses layout.
        for (w, h) in [(820.0, 480.0), (980.0, 620.0), (1200.0, 900.0)] {
            for theme in [zinc_dark(), zinc_light()] {
                app.open_settings_requested = true;
                let mut target = Offscreen::new(w, h, 1.0).expect("offscreen");
                let mut ctx = Context::new(theme);
                ctx.frame(&mut target, &mut app);
                ctx.frame(&mut target, &mut app);
            }
        }

        // Static guard: settings dialog must pin height on `.panel(...)`, lay out a 3-part
        // `ui.column().w_fill().h_fill().gap(0)`, and keep exactly one `ui.scroll().fill()`
        // strictly between the fixed Header and Footer (preventing double scrollbars).
        let src = include_str!("main.rs");
        let start = src
            .find("fn render_settings_dialog(")
            .expect("render_settings_dialog present");
        let end = src[start..]
            .find("fn render_pending_delete_bar(")
            .expect("render_pending_delete_bar present");
        let body = &src[start..start + end];

        assert!(
            body.contains(".panel(|s| s.h(Sizing::Percent(0.84)).max_h(680).p(0).gap(0))"),
            "settings dialog must size its panel explicitly to prevent outer dialog scrollbar"
        );
        assert!(
            body.contains("ui.column().w_fill().h_fill().gap(0)"),
            "settings dialog must use a 3-part w_fill/h_fill column to pin header and footer"
        );
        assert_eq!(
            body.matches("ui.scroll()").count(),
            1,
            "settings dialog must contain exactly one inner ui.scroll() region"
        );
        let scroll_pos = body
            .find("ui.scroll().fill()")
            .expect("settings dialog body must use ui.scroll().fill()");
        let header_pos = body
            .find("ui.heading(\"设置\")")
            .expect("settings dialog header present");
        let footer_pos = body
            .find("ui.button(\"完成\")")
            .expect("settings dialog footer present");
        assert!(
            header_pos < scroll_pos && scroll_pos < footer_pos,
            "Header must stay above ui.scroll().fill() and Footer must stay below it"
        );
    }

    #[test]
    fn main_window_multipart_bar_and_all_icon_only_buttons_render_safely_without_popups_outside() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_icon_only_and_popups.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();
        let item = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/main.rs\n```rust\nfn main() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.selected_id = Some(item.id.clone());
        app.multipart = Some(MultipartState {
            archive_name: "demo.zip".to_string(),
            parts: vec!["part-1".to_string(), "part-2".to_string()],
            copied_parts: HashSet::from([0]),
            last_copied_idx: 0,
        });
        app.pending_delete = Some((item.id, Instant::now()));

        // Rendering with multipart bar, pending delete bar, and selected item exercises every
        // icon_only button in debug mode (cpui panics if any icon_only button lacks .tooltip()).
        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        for theme in [zinc_light(), zinc_dark()] {
            let mut ctx = Context::new(theme);
            ctx.frame(&mut target, &mut app);
        }

        let src = include_str!("main.rs");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            !prod_src.contains(".popups_outside(true)"),
            "relay-cpui must keep popups_outside disabled so tooltips stay anchored inside window"
        );
    }

    #[test]
    fn workspace_ui_crates_pin_matching_cpui_versions() {
        fn extract_dep_version(toml: &str, dep: &str) -> String {
            for line in toml.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix(&format!("{dep} =")) {
                    let rest = rest.trim();
                    if let Some(q) = rest.strip_prefix('"') {
                        return q.split('"').next().unwrap_or("").to_string();
                    }
                    if let Some(idx) = rest.find("version = \"") {
                        let after = &rest[idx + "version = \"".len()..];
                        return after.split('"').next().unwrap_or("").to_string();
                    }
                }
            }
            panic!("dependency {dep} not found");
        }

        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let common_toml =
            std::fs::read_to_string(manifest_dir.join("../relay-ui-common/Cargo.toml"))
                .expect("read relay-ui-common Cargo.toml");
        let cpui_toml = std::fs::read_to_string(manifest_dir.join("Cargo.toml"))
            .expect("read relay-cpui Cargo.toml");
        let reader_toml = std::fs::read_to_string(manifest_dir.join("../relay-reader/Cargo.toml"))
            .expect("read relay-reader Cargo.toml");

        let v_common = extract_dep_version(&common_toml, "cpui");
        let v_cpui = extract_dep_version(&cpui_toml, "cpui");
        let v_reader = extract_dep_version(&reader_toml, "cpui");
        assert_eq!(
            v_common, v_cpui,
            "relay-ui-common cpui version must match relay-cpui"
        );
        assert_eq!(
            v_reader, v_cpui,
            "relay-reader cpui version must match relay-cpui"
        );

        let d_cpui = extract_dep_version(&cpui_toml, "cpui-desktop");
        let d_reader = extract_dep_version(&reader_toml, "cpui-desktop");
        assert_eq!(
            d_cpui, d_reader,
            "relay-cpui and relay-reader must pin the same cpui-desktop version"
        );
    }

    #[test]
    fn global_hotkey_settings_ui_rebinds_disables_handles_conflicts_and_renders_offscreen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_hotkey_test.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        assert_eq!(
            settings.global_hotkey.as_deref(),
            Some(DEFAULT_RELAY_HOTKEY)
        );
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        assert!(app.hotkey_enabled);
        assert_eq!(app.hotkey_input, DEFAULT_RELAY_HOTKEY);

        // Invalid bare key sets inline error and preserves previous setting
        app.hotkey_input = "V".to_string();
        app.apply_hotkey_input_text();
        assert!(app.hotkey_error.is_some());
        assert_eq!(
            app.settings.global_hotkey.as_deref(),
            Some(DEFAULT_RELAY_HOTKEY)
        );

        // Valid rebind canonicalizes, clears error, updates persisted settings, and marks tray dirty
        app.hotkey_input = "alt + shift + k".to_string();
        app.apply_hotkey_input_text();
        assert!(app.hotkey_error.is_none());
        assert_eq!(app.hotkey_input, "Alt+Shift+K");
        assert_eq!(app.settings.global_hotkey.as_deref(), Some("Alt+Shift+K"));
        assert!(app.tray_menu_dirty);

        // Disable hotkey clears persisted value and sets Disabled status
        app.apply_global_hotkey(None);
        assert!(!app.hotkey_enabled);
        assert_eq!(app.settings.global_hotkey, None);
        assert_eq!(app.hotkey_status, HotkeyStatus::Disabled);

        // Re-enabling switch with leftover invalid text must stay enabled (no snap-back)
        app.hotkey_input = "V".to_string();
        app.toggle_hotkey_enabled(true);
        assert!(
            app.hotkey_enabled,
            "enabling switch with invalid input must keep switch ON so user can edit"
        );
        assert!(app.hotkey_error.is_some());
        app.apply_global_hotkey(None);

        // Open settings dialog and test shortcut recording + Escape cancellation
        app.open_settings_requested = true;
        let mut target = Offscreen::new(1060.0, 740.0, 1.0).expect("offscreen");
        let mut ctx_dark = Context::new(zinc_dark());
        ctx_dark.frame(&mut target, &mut app);
        ctx_dark.frame(&mut target, &mut app);

        app.hotkey_enabled = true;
        app.hotkey_recording = true;
        ctx_dark.input.push_key(Key::Escape);
        ctx_dark.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording, "Escape must cancel hotkey recording");
        assert!(
            app.settings_dialog_open,
            "Escape during recording must not close settings dialog"
        );

        // Recording a valid modifier+key combination applies it immediately
        app.set_hotkey_recording(true);
        ctx_dark.input.push_shortcut(Shortcut {
            mods: cpui::Mods {
                ctrl: true,
                alt: false,
                shift: true,
                cmd: false,
            },
            key: cpui::KeyCode::Char('j'),
        });
        ctx_dark.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert_eq!(app.hotkey_input, "Ctrl+Shift+J");
        assert_eq!(app.settings.global_hotkey.as_deref(), Some("Ctrl+Shift+J"));

        // Recording a Shift-produced character ('!' for Ctrl+Shift+1) maps to Ctrl+Shift+1
        app.set_hotkey_recording(true);
        ctx_dark.input.push_shortcut(Shortcut {
            mods: cpui::Mods {
                ctrl: true,
                alt: false,
                shift: true,
                cmd: false,
            },
            key: cpui::KeyCode::Char('!'),
        });
        ctx_dark.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert_eq!(app.hotkey_input, "Ctrl+Shift+1");

        // Bare Space/Enter while recording must NOT exit recording; shows missing-modifier error
        app.set_hotkey_recording(true);
        ctx_dark.input.push_key(Key::Space);
        ctx_dark.frame(&mut target, &mut app);
        assert!(
            app.hotkey_recording,
            "bare Space must not deactivate recording"
        );
        assert!(app.hotkey_error.is_some());

        // Windows system-reserved combo (Alt+F4) during recording is rejected with specific error
        ctx_dark.input.push_shortcut(Shortcut {
            mods: cpui::Mods {
                ctrl: false,
                alt: true,
                shift: false,
                cmd: false,
            },
            key: cpui::KeyCode::Named(Key::F4),
        });
        ctx_dark.frame(&mut target, &mut app);
        assert!(app.hotkey_recording);
        assert!(
            app.hotkey_error
                .as_deref()
                .unwrap_or("")
                .contains("系统保留"),
            "Alt+F4 must report system-reserved error"
        );

        // Pressing bare Space when a prior hotkey_error is already present must refresh the error
        // to MissingModifier instead of leaving the stale system-reserved message.
        ctx_dark.input.push_key(Key::Space);
        ctx_dark.frame(&mut target, &mut app);
        assert!(app.hotkey_recording);
        assert_eq!(
            app.hotkey_error.as_deref(),
            Some(HotkeyParseError::MissingModifier.to_string().as_str()),
            "bare Space after prior error must refresh to MissingModifier"
        );

        // Exiting recording via Escape after a validation error must clear the error and
        // unconditionally resync hotkey_status from GlobalHotkeyManager::set_suspended(false).
        app.ensure_hotkey_manager();
        app.set_hotkey_recording(false);
        app.set_hotkey_recording(true);
        app.hotkey_error = Some("stale error".to_string());
        app.hotkey_status = HotkeyStatus::Disabled;
        ctx_dark.input.push_key(Key::Escape);
        ctx_dark.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert!(app.hotkey_error.is_none());
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert_eq!(
            &app.hotkey_status,
            app.hotkey_manager.as_ref().unwrap().status(),
            "Escape cancel must resync hotkey_status from manager"
        );

        // Exiting recording while hotkey_error is still Some (e.g. closing dialog / switching away)
        // must still unconditionally resync hotkey_status from manager.
        app.set_hotkey_recording(true);
        app.hotkey_error = Some("validation error".to_string());
        app.hotkey_status = HotkeyStatus::Disabled;
        app.set_hotkey_recording(false);
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert_eq!(
            &app.hotkey_status,
            app.hotkey_manager.as_ref().unwrap().status(),
            "set_hotkey_recording(false) must resync hotkey_status even when hotkey_error is Some"
        );

        // apply_hotkey_input_text failure while recording must exit recording and unsuspend manager
        app.set_hotkey_recording(true);
        app.hotkey_input = "V".to_string();
        app.apply_hotkey_input_text();
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
        assert!(app.hotkey_error.is_some());

        // Titlebar Minimize and Close (hide-to-tray) while recording must exit recording and restore hotkey
        struct WindowActionHarness {
            app: ClipRelayApp,
            action: fn(&mut ClipRelayApp, &mut Ui<'_>),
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
        let min_out = ctx_dark.frame(&mut target, &mut harness);
        assert!(min_out.minimize_window);
        assert!(!harness.app.hotkey_recording);
        assert!(!harness.app.hotkey_manager.as_ref().unwrap().is_suspended());

        harness.app.set_hotkey_recording(true);
        assert!(harness.app.hotkey_manager.as_ref().unwrap().is_suspended());
        harness.action = |a, ui| a.close_or_hide_main_window_with(true, ui);
        let hide_out = ctx_dark.frame(&mut target, &mut harness);
        app = harness.app;
        assert!(hide_out.hide_window);
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());

        // Recording suspends GlobalHotkeyManager and restores it on pending_hide_to_tray
        app.set_hotkey_recording(true);
        assert!(app.hotkey_manager.as_ref().unwrap().is_suspended());
        app.pending_hide_to_tray = true;
        ctx_dark.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());

        // Re-open settings dialog and verify dark/light badge border contrast against card bg
        for (name, theme) in [("light", zinc_light()), ("dark", zinc_dark())] {
            let sem = SemanticPalette::for_theme(&theme);
            for status in [
                HotkeyStatus::Disabled,
                HotkeyStatus::UnsupportedPlatform {
                    configured: Some("Ctrl+Alt+V".to_string()),
                },
            ] {
                let (bg, border, _, _) = hotkey_status_badge_style(&status, &theme, &sem);
                assert_ne!(
                    border, theme.muted,
                    "{name} theme hotkey badge border must contrast against t.muted card bg"
                );
                assert_ne!(
                    border, bg,
                    "{name} theme hotkey badge border must contrast against badge bg"
                );
            }
        }

        // Render both Active and Conflict visual states in dark & light themes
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
            let png = relay_core::ingest::encode_rgba_to_png(
                snap.width as usize,
                snap.height as usize,
                rgba,
            )
            .expect("encode png");
            std::fs::write(dump_dir.join(filename), png).expect("write png");
        };

        app.hotkey_status = HotkeyStatus::Active("Ctrl+Alt+V".to_string());
        app.hotkey_input = "Ctrl+Alt+V".to_string();
        if dump {
            std::thread::sleep(Duration::from_millis(260));
            ctx_dark.frame(&mut target, &mut app);
            save_png(&target, "clip_relay_settings_hotkey_dark_active.png");
        } else {
            ctx_dark.frame(&mut target, &mut app);
        }

        let mut ctx_light = Context::new(zinc_light());
        app.open_settings_requested = true;
        app.hotkey_status = HotkeyStatus::Conflict {
            shortcut: "Ctrl+Alt+V".to_string(),
            reason: "快捷键 Ctrl+Alt+V 已被其他程序占用，请更换其他组合".to_string(),
        };
        ctx_light.frame(&mut target, &mut app);
        if dump {
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(16));
                ctx_light.frame(&mut target, &mut app);
            }
            save_png(&target, "clip_relay_settings_hotkey_light_conflict.png");
        } else {
            ctx_light.frame(&mut target, &mut app);
        }
    }

    #[test]
    fn background_ide_push_preserves_curation_state_and_supports_one_click_jump() {
        use relay_core::ingest::TextIngestOutcome;
        use relay_core::ingest_pipe::IngestPipeRequest;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_ide_non_intrusive.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();

        let existing_archive = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/app.rs\n```rust\npub fn curating() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest archive")
        {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored archive"),
        };
        let existing_note = match ingest_text(
            &mut db,
            &mut ra,
            "Existing text note for multi-select".to_string(),
            &settings,
        )
        .expect("ingest note")
        {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored note"),
        };

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

        // User is actively curating: selected archive, multi-selected checkboxes, filtered by Archive,
        // searching, with collapsed directory and tree filter active.
        app.selected_id = Some(existing_archive.id.clone());
        app.checked_ids.insert(existing_archive.id.clone());
        app.checked_ids.insert(existing_note.id.clone());
        app.filter_kind = FilterKind::Archive;
        app.search_query = "curating".to_string();
        app.collapsed_dirs.insert("src".to_string());
        app.tree_filter = "app".to_string();

        // Background IDE push arrives via handle_ingest_pipe_request
        let resp = handle_ingest_pipe_request(
            &core,
            IngestPipeRequest::IngestText {
                text: "fn from_vscode() -> i32 { 7 }".to_string(),
                title: Some("vscode_snippet.rs".to_string()),
                source: Some("VS Code".to_string()),
            },
            &app.tx,
            &app.shared_waker,
        );
        assert!(resp.ok);
        let pushed_id = resp.item_id.expect("pushed item_id");

        app.drain_events();

        // Background IDE push must preserve all active curation state and populate inline banner
        assert_eq!(app.selected_id.as_deref(), Some(existing_archive.id.as_str()));
        assert_eq!(app.checked_ids.len(), 2);
        assert!(app.checked_ids.contains(&existing_archive.id));
        assert!(app.checked_ids.contains(&existing_note.id));
        assert_eq!(app.filter_kind, FilterKind::Archive);
        assert_eq!(app.search_query, "curating");
        assert!(app.collapsed_dirs.contains("src"));
        assert_eq!(app.tree_filter, "app");
        let banner = app
            .ide_ingest_banner
            .as_ref()
            .expect("expected inline IDE ingest banner");
        assert_eq!(banner.item_id, pushed_id);
        assert_eq!(banner.title, "vscode_snippet.rs");
        assert_eq!(banner.source, "VS Code");

        // Clicking Jump to item selects the pushed item, resets incompatible filter/search,
        // requests scroll, and dismisses the banner.
        app.scroll_to_selected = false;
        app.jump_to_ide_ingest_item();
        assert_eq!(app.selected_id.as_deref(), Some(pushed_id.as_str()));
        assert_eq!(app.filter_kind, FilterKind::All);
        assert!(app.search_query.is_empty());
        assert!(app.scroll_to_selected);
        assert!(app.ide_ingest_banner.is_none());

        // Foreground paste snapshot still selects the new item, clears checked_ids, and resets filters
        app.checked_ids.insert(existing_note.id.clone());
        app.filter_kind = FilterKind::Image;
        app.search_query = "other".to_string();
        app.apply_snapshot(SnapshotPayload {
            items: app.items.clone(),
            stats: app.stats.clone(),
            select_id: Some(existing_note.id.clone()),
            background_ingest: None,
            status: Some("已从剪贴板入库".to_string()),
            is_error: false,
            toast: true,
        });
        assert_eq!(app.selected_id.as_deref(), Some(existing_note.id.as_str()));
        assert!(app.checked_ids.is_empty());
        assert_eq!(app.filter_kind, FilterKind::All);
        assert!(app.search_query.is_empty());
    }

    #[test]
    fn background_ide_push_on_empty_list_selects_new_item() {
        use relay_core::ingest_pipe::IngestPipeRequest;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_ide_empty_list.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
        assert!(app.items.is_empty());
        assert!(app.selected_id.is_none());

        let resp = handle_ingest_pipe_request(
            &core,
            IngestPipeRequest::IngestText {
                text: "first ide item".to_string(),
                title: Some("first.rs".to_string()),
                source: Some("JetBrains".to_string()),
            },
            &app.tx,
            &app.shared_waker,
        );
        assert!(resp.ok);
        let pushed_id = resp.item_id.expect("pushed id");

        app.drain_events();
        assert_eq!(app.selected_id.as_deref(), Some(pushed_id.as_str()));
        assert!(app.ide_ingest_banner.is_some());
    }

    #[test]
    fn offscreen_renders_ide_ingest_banner_and_settings_pipe_diagnostics_in_light_and_dark() {
        use relay_core::ingest::TextIngestOutcome;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_ide_ui_render.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();

        let item = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/lib.rs\n```rust\npub fn demo() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest")
        {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.ide_ingest_banner = Some(BackgroundIngestNotice {
            item_id: item.id.clone(),
            title: item.title.clone(),
            source: "VS Code".to_string(),
            summary: "已接收 VS Code 直推".to_string(),
        });

        let states = [
            IngestPipeStatus {
                state: IngestPipeState::Listening,
                pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
                endpoint_path: tmp.path().join("ingest-endpoint.json"),
                endpoint_state: EndpointPublishState::Published,
                last_error: None,
            },
            IngestPipeStatus {
                state: IngestPipeState::Degraded,
                pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
                endpoint_path: tmp.path().join("ingest-endpoint.json"),
                endpoint_state: EndpointPublishState::Failed,
                last_error: Some("管道已监听，但写入发现文件失败".to_string()),
            },
            IngestPipeStatus {
                state: IngestPipeState::Failed,
                pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
                endpoint_path: tmp.path().join("ingest-endpoint.json"),
                endpoint_state: EndpointPublishState::NotPublished,
                last_error: Some("命名管道创建被拒绝，请关闭重复实例后点击「重启管道」".to_string()),
            },
            IngestPipeStatus::unsupported(
                r"\\.\pipe\ClipRelay_Ingest_v1".to_string(),
                tmp.path().join("ingest-endpoint.json"),
            ),
        ];

        let dump_dir = std::env::var("CLIP_RELAY_DUMP_SCREENSHOTS").ok();
        let save_snap = |target: &Offscreen, name: &str| {
            if let Some(dir) = &dump_dir {
                let snap = target.snapshot();
                let mut rgba = Vec::with_capacity(snap.pixels.len() * 4);
                for &p in &snap.pixels {
                    rgba.push(((p >> 16) & 0xff) as u8);
                    rgba.push(((p >> 8) & 0xff) as u8);
                    rgba.push((p & 0xff) as u8);
                    rgba.push(255);
                }
                let png = relay_core::ingest::encode_rgba_to_png(
                    snap.width as usize,
                    snap.height as usize,
                    rgba,
                )
                .expect("encode png");
                let out = std::path::Path::new(dir).join(name);
                std::fs::write(out, png).expect("write screenshot");
            }
        };

        let mut target = Offscreen::new(1060.0, 740.0, 1.0).expect("offscreen");
        for (theme_name, theme) in [("light", zinc_light()), ("dark", zinc_dark())] {
            let mut ctx = Context::new(theme);
            let mut now = Instant::now();
            ctx.input.time = Some(now);
            // Render main window with inline IDE ingest banner visible
            app.open_settings_requested = false;
            ctx.frame(&mut target, &mut app);
            save_snap(&target, &format!("ide_banner_{theme_name}.png"));

            // Render Settings dialog with IDE diagnostics card + expanded Advanced details
            app.open_settings_requested = true;
            app.settings_show_advanced = true;
            for (idx, st) in states.iter().enumerate() {
                app.ingest_pipe_status_override = Some(st.clone());
                now += Duration::from_millis(500);
                ctx.input.time = Some(now);
                ctx.frame(&mut target, &mut app);
                now += Duration::from_millis(500);
                ctx.input.time = Some(now);
                ctx.frame(&mut target, &mut app);
                if idx == 0 || idx == 2 {
                    let state_name = if idx == 0 { "listening" } else { "failed" };
                    save_snap(
                        &target,
                        &format!("settings_ide_pipe_{state_name}_{theme_name}.png"),
                    );
                }
            }
            // Also verify rendering while async restart is in progress
            app.ingest_pipe_status_override = None;
            app.ingest_pipe_restarting = true;
            now += Duration::from_millis(500);
            ctx.input.time = Some(now);
            ctx.frame(&mut target, &mut app);
            app.ingest_pipe_restarting = false;

            // Verify opaque hover contrast for both .bg(t.muted) card secondary buttons and
            // .bg(sem.emerald_bg) banner dismiss button in both light and dark themes.
            let sem = SemanticPalette::for_theme(&theme);
            assert!(sem.btn_hover_bg.a >= 0.99 && sem.btn_hover_border.a >= 0.99);
            assert!(sem.emerald_hover.a >= 0.99 && sem.emerald_hover_border.a >= 0.99);
            assert!(
                color_dist(sem.btn_hover_bg, theme.muted) >= 0.05
                    && color_dist(sem.btn_hover_border, theme.muted) >= 0.15,
                "{theme_name} IDE diagnostics card secondary button hover must stay distinct from t.muted"
            );
            assert!(
                color_dist(sem.emerald_hover, sem.emerald_bg) >= 0.06
                    && color_dist(sem.emerald_hover_border, sem.emerald_bg) >= 0.15,
                "{theme_name} IDE banner dismiss button hover must stay distinct from emerald_bg"
            );
        }

        // Static guard: IDE banner & diagnostics card secondary buttons must use explicit opaque
        // hover helpers instead of default `.ghost().small()` / `.outline().small()`.
        let src = include_str!("main.rs");
        let ide_card_start = src
            .find("// IDE Direct Ingest pipe diagnostics card")
            .expect("IDE diagnostics card present");
        let ide_card_end = src[ide_card_start..]
            .find("// Appearance setting row")
            .expect("Appearance setting row present");
        let ide_card_src = &src[ide_card_start..ide_card_start + ide_card_end];
        assert!(
            !ide_card_src.contains(".outline().small()"),
            "IDE diagnostics card inside .bg(t.muted) must not use default .outline().small()"
        );
        let banner_start = src
            .find("fn render_ide_ingest_banner(")
            .expect("render_ide_ingest_banner present");
        let banner_end = src[banner_start..]
            .find("fn render_pending_delete_bar(")
            .expect("render_pending_delete_bar present");
        let banner_src = &src[banner_start..banner_start + banner_end];
        assert!(
            !banner_src.contains(".ghost().small()"),
            "render_ide_ingest_banner inside .bg(sem.emerald_bg) must not use default .ghost().small()"
        );
    }

    #[test]
    fn async_restart_ingest_pipe_guards_duplicate_clicks_and_emits_settled_toasts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_async_restart_pipe.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);

        // 1. Verify restart_ingest_pipe_toast never emits false success for Degraded/Failed/Unsupported
        let pipe_name = r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string();
        let ep = tmp.path().join("ingest-endpoint.json");

        let (msg, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus {
            state: IngestPipeState::Listening,
            pipe_name: pipe_name.clone(),
            endpoint_path: ep.clone(),
            endpoint_state: EndpointPublishState::Published,
            last_error: None,
        });
        assert!(!is_err);
        assert!(msg.contains("已重启"));

        let (msg, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus {
            state: IngestPipeState::Degraded,
            pipe_name: pipe_name.clone(),
            endpoint_path: ep.clone(),
            endpoint_state: EndpointPublishState::Failed,
            last_error: Some("写入发现文件失败".to_string()),
        });
        assert!(is_err, "Degraded restart must emit error/warning toast, never false green success");
        assert!(msg.contains("写入发现文件失败"));

        let (msg, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus {
            state: IngestPipeState::Failed,
            pipe_name: pipe_name.clone(),
            endpoint_path: ep.clone(),
            endpoint_state: EndpointPublishState::NotPublished,
            last_error: Some("命名管道创建被拒绝".to_string()),
        });
        assert!(is_err);
        assert!(msg.contains("命名管道创建被拒绝"));

        let (_, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus::unsupported(pipe_name, ep));
        assert!(is_err);

        // 2. Verify async restart runs off UI thread with isolated test pipe config (never touching
        // host production pipe or %APPDATA% endpoint file), guards duplicate calls, and settles cleanly
        let expected_test_pipe = app
            .ingest_pipe_test_name_override
            .clone()
            .expect("tests must default to an isolated random pipe name");
        assert!(
            expected_test_pipe.contains("ClipRelay_Test_Cpui_"),
            "test pipe name must be isolated from production pipe"
        );
        assert!(
            !app.ingest_pipe_test_publish_endpoint,
            "tests must disable publishing to %APPDATA% ingest-endpoint.json"
        );
        app.start_ingest_pipe();
        assert_eq!(app.current_ingest_pipe_status().pipe_name, expected_test_pipe);
        assert_ne!(
            app.current_ingest_pipe_status().endpoint_state,
            EndpointPublishState::Published
        );
        app.restart_ingest_pipe();
        assert!(app.ingest_pipe_restarting);
        assert!(app.ingest_pipe_restart_thread.is_some());
        assert_eq!(app.current_ingest_pipe_status().state, IngestPipeState::Starting);
        assert_eq!(app.current_ingest_pipe_status().pipe_name, expected_test_pipe);
        assert!(
            app.pending_toasts.is_empty(),
            "restart_ingest_pipe must not emit a premature toast before background thread settles"
        );

        // Duplicate click while restarting is ignored
        app.restart_ingest_pipe();
        assert!(app.ingest_pipe_restarting);

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && app.ingest_pipe_restarting {
            app.drain_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.ingest_pipe_restarting, "async restart must complete and clear flag");
        assert!(
            app.ingest_pipe_restart_thread.is_none(),
            "completed restart thread handle must be joined and cleared"
        );
        assert!(app.ingest_pipe.is_some());
        assert_eq!(app.current_ingest_pipe_status().pipe_name, expected_test_pipe);
        assert_ne!(
            app.current_ingest_pipe_status().endpoint_state,
            EndpointPublishState::Published
        );
        assert_eq!(app.pending_toasts.len(), 1);
        #[cfg(not(windows))]
        assert!(
            app.pending_toasts[0].is_error,
            "non-Windows settled restart must report Unsupported error toast"
        );
        #[cfg(windows)]
        assert!(
            !app.pending_toasts[0].is_error
                || app.current_ingest_pipe_status().state != IngestPipeState::Listening
        );
    }

    #[test]
    fn clean_shutdown_marks_shutting_down_joins_restart_thread_and_drops_residual_events() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_shutdown_pipe_race.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

        // 1. Trigger an async restart and immediately invoke the shutdown cleanup path
        app.start_ingest_pipe();
        app.restart_ingest_pipe();
        assert!(app.ingest_pipe_restarting);
        assert!(app.ingest_pipe_restart_thread.is_some());

        app.stop_ingest_pipe_for_shutdown();

        assert!(
            core.shutting_down.load(Ordering::SeqCst),
            "shutdown must mark core.shutting_down immediately"
        );
        assert!(
            app.ingest_pipe.is_none(),
            "shutdown must drop active ingest pipe"
        );
        assert!(
            app.ingest_pipe_restart_thread.is_none(),
            "shutdown must join and clear the async restart thread before releasing single_instance"
        );
        assert!(!app.ingest_pipe_restarting);
        assert!(
            app.rx.try_recv().is_err(),
            "shutdown must drain residual IngestPipeRestarted events so no server lingers in channel"
        );

        // 2. Subsequent start/restart calls after shutting_down must be no-ops
        app.start_ingest_pipe();
        app.restart_ingest_pipe();
        assert!(app.ingest_pipe.is_none());
        assert!(app.ingest_pipe_restart_thread.is_none());
        assert!(!app.ingest_pipe_restarting);
    }

    #[test]
    fn renders_plain_text_override_banner_and_combo_batch_redaction_offscreen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_override_combo_ui.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();

        let aws_key_1 = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
        let aws_key_2 = ["AKIA", "1A2B3C4D5E6F7G8H"].concat();
        let secret_1 = match relay_core::ingest::ingest_text(
            &mut db,
            &mut ra,
            format!("export AWS_ACCESS_KEY_ID={aws_key_1}\n# sample doc token\n"),
            &settings,
        )
        .expect("ingest secret 1")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let secret_2 = match relay_core::ingest::ingest_text(
            &mut db,
            &mut ra,
            format!("BACKUP_KEY={aws_key_2}\n"),
            &settings,
        )
        .expect("ingest secret 2")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let clean = match relay_core::ingest::ingest_text(
            &mut db,
            &mut ra,
            "Regular architecture notes\n".to_string(),
            &settings,
        )
        .expect("ingest clean")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
        app.selected_id = Some(secret_1.id.clone());
        app.detail_cache.insert(
            secret_1.id.clone(),
            Arc::new(ItemDetail {
                manifest: secret_1.manifest.clone(),
                unchecked_paths: secret_1.unchecked_paths.clone(),
            }),
        );
        app.active_preview = Some(PreviewLoaded {
            seq: app.preview_seq,
            item_id: secret_1.id.clone(),
            entry_path: "text".to_string(),
            is_image: false,
            text: format!("export AWS_ACCESS_KEY_ID={aws_key_1}\n# sample doc token\n"),
            line_count: 2,
            bitmap: None,
            image_dims: None,
            lang: "txt".to_string(),
            truncated: false,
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

        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());

        // 1. Single plain-text blocked state (shows 一键脱敏 + 允许原样导出)
        ctx.frame(&mut target, &mut app);
        if dump {
            save_png(&target, "cpui_single_blocked_light.png");
        }

        // 2. Single plain-text active override state (shows amber banner + 一键脱敏 + 恢复拦截)
        core.set_plain_text_overridden(&secret_1.id, true);
        ctx.frame(&mut target, &mut app);
        if dump {
            save_png(&target, "cpui_single_overridden_light.png");
        }

        // 3. Combo view with 2 blocked plain-text items + 1 clean note
        core.set_plain_text_overridden(&secret_1.id, false);
        app.checked_ids.insert(secret_1.id.clone());
        app.checked_ids.insert(secret_2.id.clone());
        app.checked_ids.insert(clean.id.clone());
        ctx.frame(&mut target, &mut app);
        if dump {
            save_png(&target, "cpui_combo_blocked_light.png");
        }
        let mut ctx_dark = Context::new(zinc_dark());
        ctx_dark.frame(&mut target, &mut app);
        if dump {
            save_png(&target, "cpui_combo_blocked_dark.png");
        }
    }

    #[test]
    fn keyboard_list_navigation_multiselect_delete_and_search_non_interference() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_keyboard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let item_a = match ingest_text(&mut db, &mut ra, "alpha text note".to_string(), &settings)
            .expect("ingest a")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        std::thread::sleep(Duration::from_millis(5));
        let item_b = match ingest_text(&mut db, &mut ra, "beta text note".to_string(), &settings)
            .expect("ingest b")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        std::thread::sleep(Duration::from_millis(5));
        let item_c = match ingest_text(&mut db, &mut ra, "gamma text note".to_string(), &settings)
            .expect("ingest c")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        // Pin item_a so it sorts first and lets us test pinned Delete protection
        db.set_pinned(&item_a.id, true).expect("pin a");

        let core = SharedCore::new(db_path.clone(), db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.test_export_log = Some(Vec::new());
        assert_eq!(app.items.len(), 3);
        let id0 = app.items[0].id.clone(); // pinned item_a
        let id1 = app.items[1].id.clone(); // item_c (newest unpinned)
        let id2 = app.items[2].id.clone(); // item_b (oldest unpinned)
        assert_eq!(id0, item_a.id);
        assert_eq!(id1, item_c.id);
        assert_eq!(id2, item_b.id);

        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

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

        // Delete on pinned item_a preserves pinned protection
        ctx.input.push_key(Key::Home);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        ctx.input.push_key(Key::Delete);
        ctx.frame(&mut target, &mut app);
        assert!(app.pending_delete.is_none());
        assert!(app.status_is_error);
        assert!(app.status_text.contains("已置顶条目受保护"));

        // Delete on unpinned item schedules soft delete
        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
        ctx.input.push_key(Key::Delete);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(id1.as_str())
        );
        app.undo_pending_delete();
        app.select_item(id1.clone());

        // Enter triggers export when unfocused (verified via side-effect-free test export log)
        app.drain_events();
        app.status_text.clear();
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_export_log.as_deref(),
            Some([vec![id1.clone()]].as_slice()),
            "Enter unfocused must export selected item without touching OS clipboard"
        );

        // Focus search input via Ctrl+F: Up/Down and Enter work; Home/End/Space/Delete do not interfere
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

        ctx.input.push_key(Key::Delete);
        ctx.frame(&mut target, &mut app);
        assert!(app.pending_delete.is_none(), "Delete in search input must not delete list item");

        // Enter while search input is focused with a newly edited query before debounce completes:
        // stale search_match_ids from an earlier query must be cleared so Enter never exports stale results.
        app.drain_events();
        app.search_match_ids = Some([id0.clone()].into_iter().collect());
        app.search_query = "beta".to_string();
        app.status_text.clear();
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
        assert_eq!(
            app.test_export_log.as_deref(),
            Some([vec![id1.clone()], vec![id2.clone()]].as_slice()),
            "Enter in search input must export newly matched item, not stale debounced match"
        );

        // Empty filtered list safely no-ops on navigation, Space, Delete, Enter (even with stale search_match_ids)
        app.search_match_ids = Some([id0.clone()].into_iter().collect());
        app.search_query = "___no_matching_item___".to_string();
        let mut ctx_empty = Context::new(zinc_light());
        ctx_empty.frame(&mut target, &mut app);
        app.drain_events();
        app.status_text.clear();
        for key in [Key::Down, Key::Up, Key::Home, Key::End, Key::Space, Key::Delete, Key::Enter] {
            ctx_empty.input.push_key(key);
            ctx_empty.frame(&mut target, &mut app);
        }
        assert!(app.checked_ids.is_empty());
        assert!(app.pending_delete.is_none());
        assert_eq!(
            app.test_export_log.as_ref().map(Vec::len),
            Some(2),
            "Empty filtered list must not trigger export"
        );

        // Open settings dialog blocks list shortcuts
        app.search_query.clear();
        app.selected_id = Some(id0.clone());
        app.open_settings_requested = true;
        let mut ctx_modal = Context::new(zinc_light());
        ctx_modal.frame(&mut target, &mut app);
        ctx_modal.input.push_key(Key::Down);
        ctx_modal.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
    }

    #[test]
    fn hotkey_recording_and_exit_frame_block_list_navigation_delete_export_and_shortcuts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_hotkey_nav_guard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let _ = ingest_text(&mut db, &mut ra, "first relay note".to_string(), &settings)
            .expect("ingest 1");
        std::thread::sleep(Duration::from_millis(5));
        let _ = ingest_text(&mut db, &mut ra, "second relay note".to_string(), &settings)
            .expect("ingest 2");

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.test_export_log = Some(Vec::new());
        assert_eq!(app.items.len(), 2);
        let id0 = app.items[0].id.clone();
        let id1 = app.items[1].id.clone();
        app.selected_id = Some(id0.clone());

        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());
        ctx.frame(&mut target, &mut app);

        // 1. Same-frame exit from hotkey recording (dialog closed while hotkey_recording was true)
        // must still block Up/Down/Space/Enter/Delete/Ctrl+F on that frame via hotkey_recording_this_frame.
        for key in [Key::Down, Key::Up, Key::Space, Key::Enter, Key::Delete] {
            app.set_hotkey_recording(true);
            ctx.input.push_key(key);
            ctx.frame(&mut target, &mut app);
            assert!(!app.hotkey_recording, "closed settings dialog must reset hotkey_recording");
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(app.pending_delete.is_none());
            assert!(app.test_export_log.as_ref().unwrap().is_empty());
            assert!(!app.focus_search_requested);
        }
        for shortcut in [
            Shortcut::command('f'),
            Shortcut::command(Key::Enter),
            Shortcut::command('m').shift(),
        ] {
            app.set_hotkey_recording(true);
            ctx.input.push_shortcut(shortcut);
            ctx.frame(&mut target, &mut app);
            assert!(!app.hotkey_recording);
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(app.pending_delete.is_none());
            assert!(app.test_export_log.as_ref().unwrap().is_empty());
            assert!(!app.focus_search_requested);
        }

        // 2. While Settings dialog is open and recording, keys & shortcuts also never bleed through.
        app.open_settings_requested = true;
        ctx.frame(&mut target, &mut app);
        app.set_hotkey_recording(true);
        for key in [Key::Down, Key::Up, Key::Space, Key::Enter, Key::Delete] {
            ctx.input.push_key(key);
            ctx.frame(&mut target, &mut app);
            assert!(app.hotkey_recording);
            assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
            assert!(app.checked_ids.is_empty());
            assert!(app.pending_delete.is_none());
            assert!(app.test_export_log.as_ref().unwrap().is_empty());
            assert!(!app.focus_search_requested);
        }

        // 3. After closing dialog on a normal frame, list navigation works normally.
        let mut ctx_normal = Context::new(zinc_light());
        ctx_normal.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        ctx_normal.input.push_key(Key::Down);
        ctx_normal.frame(&mut target, &mut app);
        assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
    }

    #[test]
    fn detail_load_failure_clears_loading_id_and_escape_respects_focused_input() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_detail_fail_and_esc.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();
        let item = match ingest_text(&mut db, &mut ra, "sample text".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);

        // 1. ItemDetailFailed clears detail_loading_id so inspector never gets stuck
        app.detail_seq = 7;
        app.detail_loading_id = Some(item.id.clone());
        let _ = app.tx.send(AppEvent::ItemDetailFailed {
            seq: 7,
            item_id: item.id.clone(),
            error: "mock busy".to_string(),
        });
        app.drain_events();
        assert!(app.detail_loading_id.is_none());
        assert!(app.status_is_error);

        // 2. Escape while search input is focused must NOT clear multi-select checked_ids
        app.checked_ids.insert(item.id.clone());
        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());
        ctx.frame(&mut target, &mut app);
        ctx.input.push_shortcut(Shortcut::command('f'));
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.checked_ids.contains(&item.id),
            "Escape inside focused search input must not clear checked_ids on blur frame"
        );
        // Pressing Escape again once focus has left the input clears checked_ids
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.checked_ids.is_empty(),
            "Escape after search input blurs must clear checked_ids"
        );

        // 3. No translucent hover backgrounds remain in production UI code
        let src = include_str!("main.rs");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(!prod_src.contains("t.accent_foreground.alpha(0.16)"));
        assert!(!prod_src.contains("t.border.alpha(0.35)"));
    }

    #[test]
    fn pending_delete_has_bounded_expiry_hover_pause_extension_tray_flush_and_cmd_z_undo() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_bounded_delete_undo.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();

        let item1 = match ingest_text(&mut db, &mut ra, "first item to delete".to_string(), &settings)
            .expect("ingest item1")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        let item2 = match ingest_text(&mut db, &mut ra, "second item to delete".to_string(), &settings)
            .expect("ingest item2")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        let item3 = match ingest_text(&mut db, &mut ra, "third item to delete".to_string(), &settings)
            .expect("ingest item3")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };

        let core = SharedCore::new(db_path.clone(), db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());
        ctx.frame(&mut target, &mut app);

        // 1. Schedule delete: Cmd/Ctrl+Z is ignored in focused search input, inline edit, and open modal dialog
        app.schedule_delete(item1.id.clone());
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(item1.id.as_str())
        );

        ctx.input.push_shortcut(Shortcut::command('f'));
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        ctx.input.push_shortcut(Shortcut::command('z'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(item1.id.as_str()),
            "Cmd/Ctrl+Z in focused search input must not hijack text undo"
        );

        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // Inline edit must take priority over Cmd/Ctrl+Z delete undo
        app.selected_id = Some(item2.id.clone());
        app.start_inline_edit_for_selected();
        assert!(app.inline_edit.is_some());
        ctx.frame(&mut target, &mut app);
        ctx.input.push_shortcut(Shortcut::command('z'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(item1.id.as_str()),
            "Cmd/Ctrl+Z while inline_edit is active must not undo pending_delete"
        );
        app.cancel_inline_edit();
        ctx.frame(&mut target, &mut app);

        app.open_settings_requested = true;
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        ctx.input.push_shortcut(Shortcut::command('z'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(item1.id.as_str()),
            "Cmd/Ctrl+Z while settings modal is open must not undo pending_delete"
        );

        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        // 2. Cmd/Ctrl+Z when unfocused and no modal is open undoes pending_delete
        ctx.input.push_shortcut(Shortcut::command('z'));
        ctx.frame(&mut target, &mut app);
        assert!(
            app.pending_delete.is_none(),
            "Cmd/Ctrl+Z when unfocused must undo pending_delete"
        );
        assert_eq!(app.count_for_filter(FilterKind::All), 3);

        // 3. Hover pause prevents expiry past initial 10s window, extend adds bounded time,
        //    and unhovering after window expiry commits SQLite DELETE
        app.schedule_delete(item1.id.clone());
        app.pending_delete_hovered = true;
        if let Some(old_ts) = Instant::now().checked_sub(Duration::from_secs(15)) {
            app.pending_delete = Some((item1.id.clone(), old_ts));
        }
        app.check_pending_delete_expiry();
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(item1.id.as_str()),
            "Hovering the pending-delete bar must pause auto-expiry below hard cap"
        );

        // Hard cap (120s) still flushes even if hovered so deletion cannot hang indefinitely
        if let Some(old_ts) = Instant::now().checked_sub(PENDING_DELETE_HARD_CAP + Duration::from_secs(1)) {
            app.pending_delete = Some((item1.id.clone(), old_ts));
        }
        app.check_pending_delete_expiry();
        assert!(
            app.pending_delete.is_none(),
            "Hard cap must flush pending_delete even while hovered"
        );

        // Wait for async SQLite delete of item1 to complete
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            let exists = core
                .with_db(|db| Ok(db.get_item_blob_ref(&item1.id)?.is_some()))
                .unwrap_or(true);
            if !exists {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !core
                .with_db(|db| Ok(db.get_item_blob_ref(&item1.id)?.is_some()))
                .unwrap(),
            "Expired pending_delete must be committed to SQLite"
        );

        // 4. Extend increases window up to bounded max, and normal expiry without hover flushes
        app.schedule_delete(item2.id.clone());
        app.extend_pending_delete();
        assert_eq!(app.pending_delete_extensions, 1);
        assert_eq!(
            app.pending_delete_window,
            PENDING_DELETE_UNDO_WINDOW + PENDING_DELETE_EXTEND_STEP
        );
        if let Some(old_ts) = Instant::now().checked_sub(Duration::from_secs(12)) {
            app.pending_delete = Some((item2.id.clone(), old_ts));
        }
        app.check_pending_delete_expiry();
        assert_eq!(
            app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
            Some(item2.id.as_str()),
            "Extended window (20s) must keep pending_delete active at 12s"
        );
        if let Some(old_ts) = Instant::now().checked_sub(Duration::from_secs(25)) {
            app.pending_delete = Some((item2.id.clone(), old_ts));
        }
        app.check_pending_delete_expiry();
        assert!(
            app.pending_delete.is_none(),
            "Pending delete must flush once extended window expires"
        );

        // 5. Hiding to tray immediately flushes pending_delete to SQLite so companion/extension stay consistent
        app.schedule_delete(item3.id.clone());
        assert!(app.pending_delete.is_some());
        app.pending_hide_to_tray = true;
        let hide_out = ctx.frame(&mut target, &mut app);
        assert!(hide_out.hide_window);
        assert!(
            app.pending_delete.is_none(),
            "Hiding to tray must immediately flush pending_delete"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            let exists = core
                .with_db(|db| Ok(db.get_item_blob_ref(&item3.id)?.is_some()))
                .unwrap_or(true);
            if !exists {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !core
                .with_db(|db| Ok(db.get_item_blob_ref(&item3.id)?.is_some()))
                .unwrap(),
            "Hiding to tray must commit SQLite DELETE for pending_delete item"
        );
    }

    #[test]
    fn pending_delete_ticker_resets_budget_on_generation_switch_and_handles_toctou_race() {
        // 1. Consecutive delete A -> B while worker is alive resets the per-delete tick budget
        {
            let active = Arc::new(AtomicBool::new(true));
            let running = Arc::new(AtomicBool::new(true));
            let generation = Arc::new(AtomicU64::new(1));
            let ticks = Arc::new(AtomicU64::new(0));

            let gen_cb = Arc::clone(&generation);
            let ticks_cb = Arc::clone(&ticks);
            run_pending_delete_ticker_loop(
                Arc::clone(&active),
                Arc::clone(&running),
                Arc::clone(&generation),
                Duration::from_millis(2),
                3,
                move || {
                    let n = ticks_cb.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 2 {
                        // Simulate consecutive delete B right before delete A's 3-tick budget expires
                        gen_cb.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );

            assert_eq!(
                ticks.load(Ordering::SeqCst),
                5,
                "Delete B must receive a full 3-tick budget after delete A's 2 ticks"
            );
            assert!(
                !running.load(Ordering::SeqCst),
                "Ticker must release running flag once the latest generation exhausts its budget"
            );
        }

        // 2. Generation bump on the final tick (right before running.store(false)) must re-enter via CAS
        {
            let active = Arc::new(AtomicBool::new(true));
            let running = Arc::new(AtomicBool::new(true));
            let generation = Arc::new(AtomicU64::new(1));
            let ticks = Arc::new(AtomicU64::new(0));

            let gen_cb = Arc::clone(&generation);
            let ticks_cb = Arc::clone(&ticks);
            run_pending_delete_ticker_loop(
                Arc::clone(&active),
                Arc::clone(&running),
                Arc::clone(&generation),
                Duration::from_millis(2),
                3,
                move || {
                    let n = ticks_cb.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 3 {
                        // Arrives after inner loop reaches max_ticks_per_gen, before running.store(false)
                        gen_cb.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );

            assert_eq!(
                ticks.load(Ordering::SeqCst),
                6,
                "Post-exhaustion generation bump must re-acquire running and deliver a full 3-tick budget"
            );
            assert!(!running.load(Ordering::SeqCst));
        }

        // 3. Consecutive schedule_delete calls on ClipRelayApp increment generation monotonically
        //    and reset window/extensions for the new pending item
        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let db_path = tmp.path().join("cpui_delete_gen.db");
            let mut db = RelayDb::open_path(&db_path).expect("open db");
            let mut ra = ArchiveReassembler::default();
            let settings = db.load_settings();
            let item_a = match ingest_text(
                &mut db,
                &mut ra,
                "File: src/gen_a.rs\n```rust\nfn a() {}\n```\n".to_string(),
                &settings,
            )
            .expect("ingest a")
            {
                relay_core::ingest::TextIngestOutcome::Stored(it) => it,
                _ => panic!("expected Stored"),
            };
            let item_b = match ingest_text(
                &mut db,
                &mut ra,
                "File: src/gen_b.rs\n```rust\nfn b() {}\n```\n".to_string(),
                &settings,
            )
            .expect("ingest b")
            {
                relay_core::ingest::TextIngestOutcome::Stored(it) => it,
                _ => panic!("expected Stored"),
            };

            let core = SharedCore::new(db_path, db, false);
            let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

            assert_eq!(app.pending_delete_generation.load(Ordering::SeqCst), 0);
            app.schedule_delete(item_a.id.clone());
            assert_eq!(app.pending_delete_generation.load(Ordering::SeqCst), 1);
            app.extend_pending_delete();
            assert_eq!(app.pending_delete_extensions, 1);

            app.schedule_delete(item_b.id.clone());
            assert_eq!(
                app.pending_delete_generation.load(Ordering::SeqCst),
                2,
                "Consecutive schedule_delete must bump pending_delete_generation"
            );
            assert_eq!(app.pending_delete_extensions, 0);
            assert_eq!(app.pending_delete_window, PENDING_DELETE_UNDO_WINDOW);
            assert!(app.pending_delete_active.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn direct_paste_enter_shift_enter_ctrl_c_and_multipart_behavior() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_direct_paste.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let mut settings = db.load_settings();
        assert!(
            !settings.direct_paste_on_enter,
            "direct_paste_on_enter must default to false (opt-in)"
        );
        let item = match ingest_text(&mut db, &mut ra, "hello direct paste".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        let item2 = match ingest_text(&mut db, &mut ra, "second clip beta".to_string(), &settings)
            .expect("ingest")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };

        // Opt-in to direct_paste_on_enter for direct-paste workflow tests
        settings.direct_paste_on_enter = true;
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.test_export_log = Some(Vec::new());
        app.test_export_direct_paste_log = Some(Vec::new());
        app.test_native_copy_log = Some(Vec::new());
        app.test_direct_paste_log = Some(Vec::new());
        app.test_has_tray = Some(true);
        app.selected_id = Some(item.id.clone());

        let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());
        ctx.frame(&mut target, &mut app);

        // 1. Enter triggers export with direct_paste = true when opted in
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.test_export_log.as_ref().unwrap().len(), 1);
        assert_eq!(app.test_export_direct_paste_log.as_ref().unwrap(), &[true]);

        // Single-part ExportDone with saved external TargetWindow + tray hides window and dispatches paste
        let fake_hwnd = TargetWindow::from_raw(0xBEEF).unwrap();
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
            archive_name: "note.txt".to_string(),
            parts: Vec::new(),
            status: "copied".to_string(),
            direct_paste: true,
        }));
        let out = ctx.frame(&mut target, &mut app);
        assert!(
            out.hide_window,
            "single-part direct paste completion with tray must hide Window::MAIN"
        );
        assert!(!out.minimize_window);
        assert!(
            app.paste_target_window.is_none(),
            "saved target window handle must be cleared after hiding"
        );
        assert_eq!(
            app.test_direct_paste_log.as_ref().unwrap(),
            &[fake_hwnd],
            "direct paste must dispatch with the captured TargetWindow"
        );

        // 1b. Without tray (tray.is_none()), direct paste MUST degrade to minimize_window instead of hide_window
        app.test_has_tray = Some(false);
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
            archive_name: "note.txt".to_string(),
            parts: Vec::new(),
            status: "copied".to_string(),
            direct_paste: true,
        }));
        let no_tray_out = ctx.frame(&mut target, &mut app);
        assert!(
            !no_tray_out.hide_window,
            "without tray, direct paste must NOT hide window into a black hole"
        );
        assert!(
            no_tray_out.minimize_window,
            "without tray, direct paste must degrade to minimize_window"
        );
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);
        app.test_has_tray = Some(true);

        // 2. Multi-part ExportDone (parts.len() > 1) must NOT hide or paste
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
            archive_name: "big.zip".to_string(),
            parts: vec!["p1".to_string(), "p2".to_string()],
            status: "multipart".to_string(),
            direct_paste: true,
        }));
        let multi_out = ctx.frame(&mut target, &mut app);
        assert!(
            !multi_out.hide_window,
            "multi-part export must keep window open"
        );
        assert!(app.multipart.is_some());
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);

        // 3. Shift+Enter (both unfocused and with search input focused) triggers native copy + direct paste
        ctx.input.push_shortcut(Shortcut::new(Key::Enter).shift());
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_native_copy_log.as_ref().unwrap(),
            &[(item.id.clone(), true)]
        );
        // Also when search input is focused (with empty/settled search)
        ctx.input.push_shortcut(Shortcut::command('f'));
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        ctx.input.push_shortcut(Shortcut::new(Key::Enter).shift());
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_native_copy_log.as_ref().unwrap().len(),
            2,
            "Shift+Enter must also trigger native direct paste while search input is focused"
        );
        // NativeCopyDone with saved TargetWindow hides and pastes
        app.set_paste_target(Some(fake_hwnd));
        let _ = app.tx.send(AppEvent::NativeCopyDone {
            status: "native copied".to_string(),
            direct_paste: true,
        });
        let native_out = ctx.frame(&mut target, &mut app);
        assert!(native_out.hide_window);
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

        // 4. Ctrl+C while search input is focused must NOT hijack text selection copy
        let exports_before = app.test_export_log.as_ref().unwrap().len();
        ctx.input.push_shortcut(Shortcut::command('c'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_export_log.as_ref().unwrap().len(),
            exports_before,
            "Ctrl+C must not be hijacked while search input is focused"
        );

        // Blur search input, then Ctrl+C triggers copy-only (direct_paste = false) without hiding
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        app.set_paste_target(Some(fake_hwnd));
        ctx.input.push_shortcut(Shortcut::command('c'));
        let ctrl_c_out = ctx.frame(&mut target, &mut app);
        assert!(!ctrl_c_out.hide_window);
        assert_eq!(
            app.test_export_direct_paste_log
                .as_ref()
                .unwrap()
                .last()
                .copied(),
            Some(false),
            "Ctrl+C must trigger copy-only with direct_paste = false"
        );
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

        // 5. Hidden-summon focus transition: first frame before Focused(true) preserves target,
        //    second frame with Focused(true) latches focus, subsequent blur invalidates target.
        ctx.set_window_focused(true);
        ctx.frame(&mut target, &mut app);
        app.prepare_hide_main_window();
        app.set_paste_target(Some(fake_hwnd));
        ctx.set_window_focused(false);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.paste_target_window.is_some(),
            "first frame after hidden hotkey summon with window_focused=false must preserve paste_target_window"
        );
        assert!(
            !app.paste_target_saw_focus,
            "paste_target_saw_focus must remain false until Focused(true) arrives"
        );
        ctx.set_window_focused(true);
        ctx.frame(&mut target, &mut app);
        assert!(app.paste_target_window.is_some());
        assert!(
            app.paste_target_saw_focus,
            "second frame with window_focused=true must latch paste_target_saw_focus"
        );
        ctx.set_window_focused(false);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.paste_target_window.is_none(),
            "losing window focus after gaining focus must immediately invalidate paste_target_window"
        );
        assert!(!app.paste_target_saw_focus);
        ctx.set_window_focused(true);
        ctx.frame(&mut target, &mut app);

        // 6. TTL expiry invalidates paste_target_window
        app.paste_target_window = Some(CapturedPasteTarget::with_captured_at(
            fake_hwnd,
            Instant::now() - DEFAULT_PASTE_TARGET_TTL - Duration::from_secs(2),
        ));
        let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
            archive_name: "note.txt".to_string(),
            parts: Vec::new(),
            status: "copied".to_string(),
            direct_paste: true,
        }));
        let expired_out = ctx.frame(&mut target, &mut app);
        assert!(!expired_out.hide_window);
        assert!(!expired_out.minimize_window);
        assert!(app.paste_target_window.is_none());
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

        // 7. Search debounce pending: pressing Enter with direct_paste_on_enter=true must NOT paste stale selection
        let exports_before_search = app.test_export_log.as_ref().unwrap().len();
        app.search_query = "beta".to_string();
        app.search_match_ids = None;
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_export_log.as_ref().unwrap().len(),
            exports_before_search,
            "Enter while search debounce is pending must not direct-paste stale results"
        );
        // Once search results settle, Enter exports the settled match
        app.search_match_ids = Some([item2.id.clone()].into_iter().collect());
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_export_log.as_ref().unwrap().len(),
            exports_before_search + 1
        );
        app.search_query.clear();
        app.search_match_ids = None;

        // 8. Disabling direct_paste_on_enter stops direct paste on Enter
        app.settings.direct_paste_on_enter = false;
        ctx.input.push_key(Key::Enter);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.test_export_direct_paste_log
                .as_ref()
                .unwrap()
                .last()
                .copied(),
            Some(false),
            "Enter with direct_paste_on_enter=false must not request direct paste"
        );
        let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
            archive_name: "note.txt".to_string(),
            parts: Vec::new(),
            status: "copied".to_string(),
            direct_paste: true,
        }));
        let disabled_out = ctx.frame(&mut target, &mut app);
        assert!(!disabled_out.hide_window);
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

        // 9. No saved TargetWindow (e.g. tray summon) keeps window open and skips paste
        app.settings.direct_paste_on_enter = true;
        app.clear_paste_target();
        let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
            archive_name: "note.txt".to_string(),
            parts: Vec::new(),
            status: "copied".to_string(),
            direct_paste: true,
        }));
        let no_target_out = ctx.frame(&mut target, &mut app);
        assert!(!no_target_out.hide_window);
        assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);
    }

    #[test]
    fn tags_and_f2_inline_edit_workflow_and_input_focus_guards() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_tags_and_f2.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();

        let item1 = match ingest_text(
            &mut db,
            &mut ra,
            "SELECT * FROM deployments WHERE env = 'prod';".to_string(),
            &settings,
        )
        .expect("ingest 1")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        std::thread::sleep(Duration::from_millis(5));
        let item2 = match ingest_text(
            &mut db,
            &mut ra,
            "Summarize release notes for sprint 42".to_string(),
            &settings,
        )
        .expect("ingest 2")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };

        db.rename_item(&item1.id, "Prod SQL Query").expect("rename 1");
        db.rename_item(&item2.id, "Release Notes Prompt").expect("rename 2");
        db.set_item_tags(&item1.id, &["SQL".into(), "backend".into()])
            .expect("tags 1");
        db.set_item_tags(&item2.id, &["prompt".into(), "backend".into()])
            .expect("tags 2");

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);
        app.test_export_log = Some(Vec::new());
        app.test_native_copy_log = Some(Vec::new());

        // 1. Tag counts & sidebar tag filter
        app.ensure_filtered_cache();
        assert!(app.cached_tag_counts.iter().any(|(t, c)| t == "backend" && *c == 2));
        assert!(app.cached_tag_counts.iter().any(|(t, c)| t == "sql" && *c == 1));
        assert!(app.cached_tag_counts.iter().any(|(t, c)| t == "prompt" && *c == 1));

        app.selected_tag = Some("sql".to_string());
        app.ensure_filtered_cache();
        assert_eq!(app.cached_filtered_indices.len(), 1);
        assert_eq!(app.items[app.cached_filtered_indices[0]].id, item1.id);

        app.selected_tag = None;
        app.ensure_filtered_cache();
        assert_eq!(app.cached_filtered_indices.len(), 2);

        // 2. Select item2 and press F2 to enter inline edit mode
        app.selected_id = Some(item2.id.clone());
        let mut target = Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
        let mut ctx = Context::new(zinc_light());
        ctx.frame(&mut target, &mut app);

        ctx.input.push_key(Key::F2);
        ctx.frame(&mut target, &mut app);
        assert!(app.inline_edit.is_some(), "F2 must open inline editor");
        assert_eq!(
            app.inline_edit.as_ref().unwrap().item_id,
            item2.id
        );

        // Wait for worker to load full untruncated text
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.inline_edit.as_ref().is_some_and(|e| !e.body_loading) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.inline_edit.as_ref().is_some_and(|e| !e.body_loading),
            "full text must load for inline editing"
        );

        // Render inline edit mode in both light and dark themes
        ctx.frame(&mut target, &mut app);
        let mut ctx_dark = Context::new(zinc_dark());
        ctx_dark.frame(&mut target, &mut app);

        // 3. Global shortcuts (Delete, Space, Enter, F2, Ctrl+C, Shift+Enter) must stay disabled while inline_edit is active
        for key in [Key::Delete, Key::Space, Key::Enter, Key::F2] {
            ctx.input.push_key(key);
            ctx.frame(&mut target, &mut app);
            assert!(app.inline_edit.is_some());
            assert!(app.pending_delete.is_none());
            assert!(app.checked_ids.is_empty());
            assert!(app.test_export_log.as_ref().unwrap().is_empty());
            assert!(app.test_native_copy_log.as_ref().unwrap().is_empty());
        }
        for shortcut in [Shortcut::command('c'), Shortcut::new(Key::Enter).shift()] {
            ctx.input.push_shortcut(shortcut);
            ctx.frame(&mut target, &mut app);
            assert!(app.inline_edit.is_some());
            assert!(app.test_export_log.as_ref().unwrap().is_empty());
            assert!(app.test_native_copy_log.as_ref().unwrap().is_empty());
        }

        // 4. Modify draft and press Escape -> discards unsaved changes
        if let Some(edit) = app.inline_edit.as_mut() {
            edit.title = "Discarded Title".to_string();
            edit.body = "Discarded body".to_string();
        }
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(app.inline_edit.is_none(), "Escape must cancel inline edit");
        assert_eq!(
            app.items.iter().find(|it| it.id == item2.id).unwrap().title,
            "Release Notes Prompt"
        );

        // 5. Re-enter inline edit with F2, edit title + body, save with Ctrl+S
        ctx.input.push_key(Key::F2);
        ctx.frame(&mut target, &mut app);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.inline_edit.as_ref().is_some_and(|e| !e.body_loading) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(edit) = app.inline_edit.as_mut() {
            edit.title = "Sprint 43 Release Prompt".to_string();
            edit.body = "Summarize release notes for sprint 43 with unicorn_token".to_string();
        }
        ctx.input.push_shortcut(Shortcut::command('s'));
        ctx.frame(&mut target, &mut app);
        // `cpui::Context::frame` may run a settle pass inside the same frame after `Ctrl+S`
        // triggers `save_inline_edit()`, allowing a fast background save's `AppEvent::ItemEdited`
        // to be drained before `frame()` returns. Either the draft is still retained with
        // `saving == true`, or `ItemEdited` has already committed and closed the draft.
        assert!(
            app.inline_edit.as_ref().is_some_and(|e| e.saving)
                || (app.inline_edit.is_none()
                    && app
                        .items
                        .iter()
                        .any(|it| it.id == item2.id && it.title == "Sprint 43 Release Prompt")),
            "Ctrl+S must retain draft with saving=true until ItemEdited commits"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.inline_edit.is_none()
                && app
                    .items
                    .iter()
                    .any(|it| it.id == item2.id && it.title == "Sprint 43 Release Prompt")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.inline_edit.is_none(),
            "inline edit draft must close after ItemEdited succeeds"
        );
        let saved = app.items.iter().find(|it| it.id == item2.id).unwrap();
        assert_eq!(saved.title, "Sprint 43 Release Prompt");
        assert!(saved.preview_text.contains("unicorn_token"));

        // Verify FTS search finds the updated content and #tag filter works
        let fts_hits = app
            .core
            .with_db(|db| db.search_item_ids("#prompt unicorn_token"))
            .expect("fts search");
        assert_eq!(fts_hits, vec![item2.id.clone()]);

        // 6. While tag input is open & focused, F2 and Delete must not fire
        app.tag_input_open = true;
        app.tag_input_focus_requested = true;
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        ctx.input.push_key(Key::F2);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.inline_edit.is_none(),
            "F2 must stay disabled while inline tag input has focus"
        );
        ctx.input.push_key(Key::Delete);
        ctx.frame(&mut target, &mut app);
        assert!(
            app.pending_delete.is_none(),
            "Delete must stay disabled while inline tag input has focus"
        );
    }

    #[test]
    fn inline_edit_preserves_draft_on_failure_and_keeps_title_only_mode_for_unavailable_body() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_inline_edit_draft_guard.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let settings = RelaySettings::default();
        let item = db
            .insert_item(relay_core::storage::NewItemInput {
                kind: ItemKind::Text,
                title: "Redacted Note".to_string(),
                mime: "text/plain; charset=utf-8".to_string(),
                raw_bytes: b"Original secret body".to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 4,
                preview_text: "Original secret body".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert");
        let core = SharedCore::new(db_path, db, false);
        core.set_item_redacted(&item.id, true);
        let mut app = ClipRelayApp::new(core, settings);
        app.selected_id = Some(item.id.clone());

        // 1. Opening F2 on a redacted item sets was_redacted_on_open = true
        app.start_inline_edit_for_selected();
        let seq = app.inline_edit.as_ref().expect("inline_edit").body_load_seq;
        assert!(app.inline_edit.as_ref().unwrap().was_redacted_on_open);

        // Wait for body to load
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.inline_edit.as_ref().is_some_and(|e| !e.body_loading) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.inline_edit.as_ref().unwrap().body_editable);

        // Render redacted-item warning banner in light & dark themes
        let mut target = Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
        let mut ctx_light = Context::new(zinc_light());
        let mut ctx_dark = Context::new(zinc_dark());
        ctx_light.frame(&mut target, &mut app);
        ctx_dark.frame(&mut target, &mut app);

        // 2. Title-only edit (body == original_body) must NOT clear redaction state
        if let Some(edit) = app.inline_edit.as_mut() {
            edit.title = "Renamed Redacted Note".to_string();
        }
        app.save_inline_edit();
        assert!(app.inline_edit.as_ref().is_some_and(|e| e.saving));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            app.drain_events();
            if app.inline_edit.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.core.is_item_redacted(&item.id),
            "title-only save must preserve session redaction state"
        );
        assert_eq!(
            app.items.iter().find(|it| it.id == item.id).unwrap().title,
            "Renamed Redacted Note"
        );

        // 3. ItemEditFailed must preserve user draft and reset saving=false
        app.start_inline_edit_for_selected();
        let fail_seq = app.inline_edit.as_ref().unwrap().body_load_seq;
        if let Some(edit) = app.inline_edit.as_mut() {
            edit.body_loading = false;
            edit.body_editable = true;
            edit.title = "Unsaved Draft Title".to_string();
            edit.body = "Unsaved Draft Body".to_string();
            edit.saving = true;
        }
        app.busy_count += 1;
        let _ = app.tx.send(AppEvent::ItemEditFailed {
            seq: fail_seq,
            item_id: item.id.clone(),
            error: "simulated write error".to_string(),
        });
        app.drain_events();
        let preserved = app
            .inline_edit
            .as_ref()
            .expect("draft must be preserved on save failure");
        assert!(!preserved.saving, "saving flag must reset on failure");
        assert_eq!(preserved.title, "Unsaved Draft Title");
        assert_eq!(preserved.body, "Unsaved Draft Body");

        // 4. FullTextForEditUnavailable keeps inline editor open in title-only mode
        let _ = app.tx.send(AppEvent::FullTextForEditUnavailable {
            seq: fail_seq,
            item_id: item.id.clone(),
            reason: "正文超过上限，仅支持编辑标题".to_string(),
        });
        app.drain_events();
        let title_only = app
            .inline_edit
            .as_ref()
            .expect("inline edit must remain open in title-only mode");
        assert!(!title_only.body_editable);
        assert!(!title_only.body_loading);
        assert!(title_only.body_unavailable_reason.is_some());
        ctx_light.frame(&mut target, &mut app);
        ctx_dark.frame(&mut target, &mut app);
        let _ = seq;
    }

    #[test]
    fn apply_snapshot_resets_mismatched_selected_tag_for_newly_selected_item() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_apply_snapshot_tag_reset.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let settings = RelaySettings::default();
        let it1 = db
            .insert_item(relay_core::storage::NewItemInput {
                kind: ItemKind::Text,
                title: "Tagged Clip".to_string(),
                mime: "text/plain; charset=utf-8".to_string(),
                raw_bytes: b"tagged".to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 1,
                preview_text: "tagged".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert 1");
        db.set_item_tags(&it1.id, &["backend".into()])
            .expect("tag 1");
        let it2 = db
            .insert_item(relay_core::storage::NewItemInput {
                kind: ItemKind::Text,
                title: "Fresh Paste".to_string(),
                mime: "text/plain; charset=utf-8".to_string(),
                raw_bytes: b"fresh".to_vec(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 1,
                preview_text: "fresh".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert 2");
        let id1 = it1.id;
        let id2 = it2.id;
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(core, settings);

        app.selected_tag = Some("backend".to_string());
        // Selecting id1 (which HAS #backend) preserves selected_tag
        let (items1, stats1) = app
            .core
            .with_db(|db| Ok((db.list_item_summaries()?, db.stats()?)))
            .expect("snap1");
        app.apply_snapshot(SnapshotPayload {
            items: items1,
            stats: stats1,
            select_id: Some(id1.clone()),
            status: None,
            is_error: false,
            toast: false,
            background_ingest: None,
        });
        assert_eq!(app.selected_tag.as_deref(), Some("backend"));

        // Selecting newly pasted id2 (which does NOT have #backend) resets selected_tag so it's visible
        let (items2, stats2) = app
            .core
            .with_db(|db| Ok((db.list_item_summaries()?, db.stats()?)))
            .expect("snap2");
        app.apply_snapshot(SnapshotPayload {
            items: items2,
            stats: stats2,
            select_id: Some(id2.clone()),
            status: None,
            is_error: false,
            toast: false,
            background_ingest: None,
        });
        assert_eq!(
            app.selected_tag, None,
            "mismatched selected_tag must reset when newly pasted item is selected"
        );
        app.ensure_filtered_cache();
        assert!(
            app.cached_filtered_indices
                .iter()
                .any(|&idx| app.items[idx].id == id2),
            "newly pasted item must be visible in filtered list"
        );
    }

    #[test]
    fn archive_tree_stats_matches_multipass_reference_and_caches_across_hits() {
        let make_entry = |path: &str,
                          tokens: usize,
                          is_sensitive: bool,
                          secret_match_count: usize| {
            ArchiveEntryMeta {
                path: path.to_string(),
                size: 128,
                estimated_tokens: tokens,
                mime: "text/plain".to_string(),
                language: "rs".to_string(),
                is_binary: false,
                is_media: false,
                is_sensitive,
                secret_match_count,
                secret_rules: if secret_match_count > 0 {
                    vec!["AWS_ACCESS_KEY".to_string()]
                } else {
                    Vec::new()
                },
            }
        };

        // 1. Empty manifest parity
        assert_eq!(
            compute_archive_tree_stats(&[], &[]),
            ArchiveTreeStats::default()
        );

        // 2. Non-empty manifest parity with sensitive files, secret matches, unchecked paths, and saturating_add
        let manifest = vec![
            make_entry("src/main.rs", 120, false, 0),
            make_entry("src/secrets.env", 45, true, 3),
            make_entry("src/config.toml", usize::MAX - 10, true, 2),
            make_entry("README.md", 80, false, 0),
        ];
        let unchecked = vec!["src/secrets.env".to_string(), "README.md".to_string()];

        let unchecked_set: HashSet<&str> = unchecked.iter().map(String::as_str).collect();
        let expected = ArchiveTreeStats {
            total_files: manifest.len(),
            selected_files: manifest
                .iter()
                .filter(|m| !unchecked_set.contains(m.path.as_str()))
                .count(),
            total_tokens: manifest
                .iter()
                .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens)),
            selected_tokens: manifest
                .iter()
                .filter(|m| !unchecked_set.contains(m.path.as_str()))
                .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens)),
            sensitive_count: manifest.iter().filter(|m| m.is_sensitive).count(),
            secret_match_total: manifest.iter().map(|m| m.secret_match_count).sum(),
        };
        assert_eq!(compute_archive_tree_stats(&manifest, &unchecked), expected);

        // 3. Cache hit / miss / invalidation / rollback / clear in ClipRelayApp::ensure_tree_cache
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("relay.db");
        let db = RelayDb::open_path(&db_path).expect("open db");
        let settings = db.load_settings();
        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

        let item_id = "archive-stats-test".to_string();
        app.selected_id = Some(item_id.clone());
        app.detail_cache.insert(
            item_id.clone(),
            Arc::new(ItemDetail {
                manifest: manifest.clone(),
                unchecked_paths: unchecked.clone(),
            }),
        );

        app.ensure_tree_cache();
        assert_eq!(app.tree_cache_rebuilds, 1);
        assert_eq!(app.cached_tree_stats, expected);

        // Repeated cache hit must not recompute stats or tree rows
        app.ensure_tree_cache();
        app.ensure_tree_cache();
        assert_eq!(
            app.tree_cache_rebuilds, 1,
            "steady-state cache hit must not rebuild tree cache or stats"
        );
        assert_eq!(app.cached_tree_stats, expected);

        // Mutating unchecked paths via update_unchecked increments tree_version and stays copy-free
        assert_eq!(
            Arc::strong_count(app.detail_cache.get(&item_id).unwrap()),
            1
        );
        let ptr_before = Arc::as_ptr(app.detail_cache.get(&item_id).unwrap());
        app.update_unchecked(&item_id, Vec::new());
        let ptr_after = Arc::as_ptr(app.detail_cache.get(&item_id).unwrap());
        assert_eq!(
            ptr_before, ptr_after,
            "Arc::make_mut in update_unchecked must mutate in place when strong_count == 1"
        );

        app.ensure_tree_cache();
        assert_eq!(app.tree_cache_rebuilds, 2);
        assert_eq!(app.cached_tree_stats.selected_files, 4);
        assert_eq!(app.cached_tree_stats.selected_tokens, usize::MAX);

        // RollbackUnchecked restores unchecked_paths and invalidates cached stats
        let rollback_seq = *app.unchecked_mutation_seq.get(&item_id).unwrap();
        let _ = app.tx.send(AppEvent::RollbackUnchecked {
            item_id: item_id.clone(),
            unchecked: unchecked.clone(),
            seq: rollback_seq,
            error: "simulated persist error".to_string(),
        });
        app.drain_events();
        app.ensure_tree_cache();
        assert_eq!(app.tree_cache_rebuilds, 3);
        assert_eq!(app.cached_tree_stats, expected);

        // Manual tree_version increment triggers a single recompute
        app.tree_version = app.tree_version.wrapping_add(1);
        app.ensure_tree_cache();
        assert_eq!(app.tree_cache_rebuilds, 4);
        app.ensure_tree_cache();
        assert_eq!(app.tree_cache_rebuilds, 4);

        // Clearing selection resets cached_tree_stats and cached_tree_rows
        app.selected_id = None;
        app.ensure_tree_cache();
        assert_eq!(app.cached_tree_stats, ArchiveTreeStats::default());
        assert!(app.cached_tree_rows.is_empty());

        // Re-selecting the same item recomputes cleanly (no stale tree_cache_sig)
        app.selected_id = Some(item_id);
        app.ensure_tree_cache();
        assert_eq!(app.tree_cache_rebuilds, 5);
        assert_eq!(app.cached_tree_stats, expected);
    }
}
