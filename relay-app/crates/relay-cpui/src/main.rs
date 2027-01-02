#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod events;
mod filter;
#[cfg(test)]
mod highlight;
mod platform;
#[cfg(test)]
mod tests;
mod theme;
mod ui;
mod worker;

use actions::{InlineEditState, PENDING_DELETE_UNDO_WINDOW};
use cpui::{App, AppControl, Appearance, Bitmap, Style, Ui, Waker, Window};
use cpui_desktop::{Acquired, SingleInstance, Tray};
use events::ArchiveTreeStats;
use filter::FilterKind;
use platform::{build_window_options, resolve_initial_hotkey_state};
#[cfg(test)]
use platform::unique_test_ingest_pipe_name;
use relay_core::direct_paste::{CapturedPasteTarget, TargetWindow};
use relay_core::hotkey::{GlobalHotkeyManager, HotkeyStatus};
use relay_core::ingest_pipe::IngestPipeServer;
#[cfg(test)]
use relay_core::ingest_pipe::IngestPipeStatus;
use relay_core::ipc::{
    parse_cli_action, should_start_hidden, signal_graceful_quit_and_wait, spawn_quit_listener,
    CliAction, QuitSignalGuard,
};
use relay_core::register::{
    expected_reader_exe, inspect_registration_status, load_saved_chrome_extension_ids,
    resolve_reader_exe, RegistrationStatus,
};
use relay_core::storage::{
    default_db_path, RelayDb, RelayItemSummary, RelaySettings, StorageStats,
};
use relay_ui_common::tree::FlatTreeRow;
use relay_ui_common::{
    MultipartState, PendingToast, SearchDebounceController, ThemeChoice,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use theme::FontScalePreset;
use worker::{
    spawn_auto_capture_thread, AppEvent, BackgroundIngestNotice, ItemDetail, PreviewLoaded,
    SharedCore,
};

pub(crate) const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-256.png");
pub(crate) const TRAY_APP_ID: &str = "io.cliprelay.main";
const SINGLE_INSTANCE_ID: &str = "io.cliprelay.main.instance";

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
            resolve_initial_hotkey_state(initial_settings.global_hotkey.as_deref());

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
        self.init_tray_and_poll_single_instance(app);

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

        if self.poll_hotkey_and_tray_events(app) {
            return;
        }

        self.check_pending_delete_expiry();
        self.drain_events();
        self.handle_pending_window_dismiss_app(app);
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
        if self.handle_pending_window_dismiss_ui(ui) {
            return;
        }
        self.register_waker(ui.waker());
        self.check_pending_delete_expiry();
        self.drain_events();
        if self.handle_pending_window_dismiss_ui(ui) {
            return;
        }
        self.apply_frame_prelude(ui);
        self.handle_file_drop_and_dialogs(ui);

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
                self.render_drop_overlay(ui);

                // Main resizable split: queue sidebar + inspector
                let mut sidebar_w = self.sidebar_width;
                ui.container(Style::row().fill()).children(|ui| {
                    ui.resizable(&mut sidebar_w)
                        .min(256.0)
                        .max(460.0)
                        .first(|ui| {
                            self.render_sidebar(
                                ui,
                                &mut any_input_focused,
                                &mut search_input_focused,
                            );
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
        self.handle_global_shortcuts(
            ui,
            any_input_focused,
            search_input_focused,
            hotkey_recording_this_frame,
        );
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

    let opts = build_window_options(&initial_settings, start_hidden);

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
