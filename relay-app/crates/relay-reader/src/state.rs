use crate::config::ReaderConfig;
use crate::pipe::PipeServer;
use crate::register::{inspect_registration_status, RegistrationStatus};
use crate::theme::FontScalePreset;
use crate::watcher::{fingerprint_db, read_db_snapshot, DbFingerprint, DbWatcherGuard};
use crate::APP_ICON_PNG;
use chrono::Local;
use cpui::{Appearance, Bitmap, Waker};
use cpui_desktop::{SingleInstance, Tray};
use relay_core::clipboard::write_clipboard_text;
use relay_core::direct_paste::{CapturedPasteTarget, TargetWindow};
use relay_core::hotkey::{
    normalize_optional_hotkey, GlobalHotkeyManager, HotkeyStatus, DEFAULT_READER_HOTKEY,
};
use relay_core::ingest::collect_redaction_auto_recheck_paths;
use relay_core::ipc::QuitSignalGuard;
use relay_core::protocol::{ActiveArchiveCache, ArchiveEntryMeta};
use relay_core::storage::{
    default_excluded_apps, item_matches_query_fallback, ItemKind, RelayItemSummary, StorageStats,
};
use relay_ui_common::tree::{build_flat_tree_rows, FlatTreeRow};
use relay_ui_common::{
    MultipartState, PendingToast, SearchDebounceController, ThemeChoice,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavSection {
    Overview,
    AllItems,
    Archives,
    MediaFiles,
    TextPinned,
    Bridge,
    Preferences,
}

impl NavSection {
    pub(crate) fn is_item_view(self) -> bool {
        matches!(
            self,
            Self::AllItems | Self::Archives | Self::MediaFiles | Self::TextPinned
        )
    }

    pub(crate) fn matches_item(self, item: &RelayItemSummary) -> bool {
        match self {
            Self::Archives => matches!(item.kind, ItemKind::Archive | ItemKind::Code),
            Self::MediaFiles => matches!(item.kind, ItemKind::Image | ItemKind::File),
            Self::TextPinned => item.kind == ItemKind::Text || item.pinned,
            _ => true,
        }
    }

    pub(crate) fn title(self) -> &'static str {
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
pub(crate) enum MiniFilter {
    All,
    Pinned,
    Code,
    Media,
    Text,
}

impl MiniFilter {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Pinned => "置顶",
            Self::Code => "归档",
            Self::Media => "图片",
            Self::Text => "文本",
        }
    }

    pub(crate) fn matches(self, item: &RelayItemSummary) -> bool {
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
pub(crate) struct ItemDetail {
    pub(crate) manifest: Vec<ArchiveEntryMeta>,
    pub(crate) default_unchecked: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ArchiveTreeStats {
    pub(crate) total_files: usize,
    pub(crate) checked_total: usize,
    pub(crate) secret_match_total: usize,
}

pub(crate) fn compute_archive_tree_stats(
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

pub(crate) struct PreviewLoaded {
    pub(crate) seq: u64,
    pub(crate) item_id: String,
    pub(crate) entry_path: String,
    pub(crate) is_image: bool,
    pub(crate) is_binary: bool,
    pub(crate) truncated: bool,
    pub(crate) lang: String,
    pub(crate) mime: String,
    pub(crate) text: String,
    pub(crate) bitmap: Option<Bitmap>,
    pub(crate) byte_len: usize,
}

pub(crate) enum ReaderEvent {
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

#[derive(Debug)]
pub(crate) enum ReaderPreviewError {
    Db(String),
    Preview(String),
}

pub(crate) enum NativeCopyPayload {
    Image { bytes: Vec<u8>, title: String },
    Text { text: String, title: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListNavStep {
    Up,
    Down,
    Home,
    End,
}

pub(crate) struct ClipRelayReaderApp {
    pub(crate) config: ReaderConfig,
    pub(crate) db_path: PathBuf,
    pub(crate) shared_watch_path: Arc<Mutex<PathBuf>>,
    pub(crate) auto_refresh_flag: Arc<AtomicBool>,
    pub(crate) archive_cache: Arc<ActiveArchiveCache>,
    pub(crate) tx: Sender<ReaderEvent>,
    pub(crate) rx: Receiver<ReaderEvent>,
    pub(crate) waker: Option<Waker>,
    pub(crate) shared_waker: Arc<Mutex<Option<Waker>>>,
    pub(crate) quit_requested: Arc<AtomicBool>,
    pub(crate) _watcher_guard: Option<DbWatcherGuard>,
    pub(crate) pipe_server: Option<Arc<PipeServer>>,
    pub(crate) bg_started: bool,

    // Read-only DB snapshot & state
    pub(crate) items: Vec<RelayItemSummary>,
    pub(crate) stats: StorageStats,
    pub(crate) last_fingerprint: DbFingerprint,
    pub(crate) db_revision: u64,
    pub(crate) db_error: Option<String>,
    pub(crate) last_refresh_at: Option<String>,
    pub(crate) last_focus_check: Instant,

    // Navigation & Theme
    pub(crate) nav: NavSection,
    pub(crate) mini_mode: bool,
    pub(crate) mini_filter: MiniFilter,
    pub(crate) selected_tag: Option<String>,
    pub(crate) cached_tag_counts: Vec<(String, usize)>,
    pub(crate) cached_tag_counts_rev: u64,
    pub(crate) theme_choice: ThemeChoice,
    pub(crate) font_scale: FontScalePreset,
    pub(crate) pending_appearance: Option<Appearance>,
    pub(crate) pending_font_scale: Option<FontScalePreset>,
    pub(crate) pending_always_on_top: Option<bool>,
    pub(crate) pending_window_size: Option<(f32, f32)>,
    pub(crate) pending_unmaximize_for_mini: bool,
    pub(crate) pending_hide_to_tray: bool,
    pub(crate) pending_direct_paste_dismiss: bool,
    pub(crate) paste_target_window: Option<CapturedPasteTarget>,
    pub(crate) paste_target_saw_focus: bool,
    pub(crate) pending_direct_paste_target: Option<TargetWindow>,
    pub(crate) excluded_apps: Vec<String>,
    pub(crate) single_instance: Option<SingleInstance>,
    pub(crate) tray: Option<Tray>,
    pub(crate) tray_init_attempted: bool,
    pub(crate) tray_menu_dirty: bool,
    pub(crate) hotkey_manager: Option<GlobalHotkeyManager>,
    pub(crate) hotkey_init_attempted: bool,
    pub(crate) hotkey_toggle_requested: Arc<AtomicBool>,
    pub(crate) hotkey_status: HotkeyStatus,
    pub(crate) hotkey_enabled: bool,
    pub(crate) hotkey_input: String,
    pub(crate) hotkey_error: Option<String>,
    pub(crate) hotkey_recording: bool,
    pub(crate) app_logo: Option<Bitmap>,
    pub(crate) latest_normal_size: Option<(f32, f32)>,
    pub(crate) latest_mini_size: Option<(f32, f32)>,

    // Item browsing, temporary filter & preview
    pub(crate) selected_id: Option<String>,
    pub(crate) scroll_to_selected: bool,
    pub(crate) checked_ids: HashSet<String>,
    pub(crate) search_query: String,
    pub(crate) search_debounce: SearchDebounceController,
    pub(crate) search_match_ids: Option<HashSet<String>>,
    pub(crate) detail_cache: HashMap<String, Arc<ItemDetail>>,
    pub(crate) detail_seq: u64,
    pub(crate) detail_loading_id: Option<String>,
    // Session-only temporary unchecked overrides, export-time redaction flags & plain-text false-positive overrides (NEVER persisted to relay.db)
    pub(crate) temp_unchecked_overrides: HashMap<String, Vec<String>>,
    pub(crate) redacted_items: HashSet<String>,
    pub(crate) plain_text_override_items: HashSet<String>,
    pub(crate) redaction_auto_rechecked: HashMap<String, Vec<String>>,
    pub(crate) tree_filter: String,
    pub(crate) collapsed_dirs: HashSet<String>,
    pub(crate) tree_cache_sig: (String, String, u64),
    pub(crate) tree_version: u64,
    pub(crate) cached_tree_rows: Vec<FlatTreeRow>,
    pub(crate) cached_tree_stats: ArchiveTreeStats,
    #[cfg(test)]
    pub(crate) tree_cache_rebuilds: usize,
    pub(crate) preview_seq: u64,
    pub(crate) active_preview: Option<PreviewLoaded>,
    pub(crate) image_actual_size: bool,
    pub(crate) preview_word_wrap: bool,

    // Bridge & Registration UI state
    pub(crate) bridge_clients: usize,
    pub(crate) reg_status: RegistrationStatus,
    pub(crate) chrome_ids_input: String,
    pub(crate) chunk_size_mb_input: u32,
    pub(crate) show_bridge_tech_details: bool,

    // Feedback & transfers
    pub(crate) multipart: Option<MultipartState>,
    pub(crate) status_text: String,
    pub(crate) status_is_error: bool,
    pub(crate) busy_count: usize,
    pub(crate) pending_toasts: Vec<PendingToast>,
    pub(crate) pending_save_item_id: Option<String>,
    pub(crate) focus_search_requested: bool,
    pub(crate) input_focused_last_frame: bool,
    #[cfg(test)]
    pub(crate) test_clipboard_sink: Option<Arc<Mutex<Vec<String>>>>,
    #[cfg(test)]
    pub(crate) test_direct_paste_log: Option<Vec<TargetWindow>>,
    #[cfg(test)]
    pub(crate) test_has_tray: Option<bool>,
    // Declared last so Drop releases runtime handles (pipe/tray/single_instance/hotkey/watcher)
    // before releasing the named quit event handle.
    pub(crate) _quit_guard: Option<QuitSignalGuard>,
}

impl ClipRelayReaderApp {
    pub(crate) fn new(config: ReaderConfig, override_db: Option<PathBuf>) -> Self {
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

    pub(crate) fn sync_config_fields(&mut self) {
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

    pub(crate) fn save_config(&mut self) {
        self.sync_config_fields();
        let _ = self.config.save_preserving_extension_ids();
    }

    pub(crate) fn save_config_with_extension_ids(&mut self) {
        self.sync_config_fields();
        let _ = self.config.save();
    }
}

impl ClipRelayReaderApp {
    pub(crate) fn effective_unchecked_for(&self, item_id: &str) -> Vec<String> {
        if let Some(ov) = self.temp_unchecked_overrides.get(item_id) {
            return ov.clone();
        }
        self.detail_cache
            .get(item_id)
            .map(|d| d.default_unchecked.clone())
            .unwrap_or_default()
    }

    pub(crate) fn ensure_tree_cache_for(&mut self, item_id: &str, detail: &ItemDetail) {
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

    pub(crate) fn select_item(&mut self, item_id: String) {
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

    pub(crate) fn visible_filtered_item_ids(&self) -> Vec<String> {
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

    pub(crate) fn step_selection(&mut self, step: ListNavStep) {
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

    pub(crate) fn toggle_selected_checked(&mut self) {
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

    pub(crate) fn ensure_visible_target_for_action(&mut self) -> bool {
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

    pub(crate) fn is_search_settling(&self) -> bool {
        self.search_debounce.has_pending()
            || (!self.search_query.trim().is_empty() && self.search_match_ids.is_none())
    }

    pub(crate) fn trigger_keyboard_enter(&mut self, direct_paste: bool) {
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

    pub(crate) fn trigger_keyboard_shift_enter(&mut self, direct_paste: bool) {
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

    pub(crate) fn trigger_keyboard_send_to_browser(&mut self) {
        if !self.ensure_visible_target_for_action() {
            return;
        }
        self.trigger_send_to_browser();
    }

    pub(crate) fn sync_archive_cache_for_selection(&self) {
        let active_sha = self
            .selected_id
            .as_deref()
            .and_then(|id| self.items.iter().find(|it| it.id == id))
            .filter(|it| matches!(it.kind, ItemKind::Archive | ItemKind::Code))
            .map(|it| it.blob_sha256.as_str());
        self.archive_cache.retain_sha256(active_sha);
    }

    pub(crate) fn ensure_tag_counts_cache(&mut self) {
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
    pub(crate) fn tag_counts(&mut self) -> &[(String, usize)] {
        self.ensure_tag_counts_cache();
        &self.cached_tag_counts
    }

    pub(crate) fn filtered_items(&self) -> Vec<usize> {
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

    pub(crate) fn count_for_nav(&self, nav: NavSection) -> usize {
        self.items
            .iter()
            .filter(|it| nav.matches_item(it))
            .count()
    }

    pub(crate) fn filtered_mini_items(&self) -> Vec<RelayItemSummary> {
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
}

impl ClipRelayReaderApp {
    pub(crate) fn next_multipart_index(mp: &MultipartState) -> usize {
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

    pub(crate) fn copy_multipart_index(&mut self, idx: usize) {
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

    pub(crate) fn mini_multipart_window(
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

    pub(crate) fn apply_temp_unchecked_override(&mut self, item_id: &str, next_unchecked: Vec<String>) {
        // Do NOT prune `redaction_auto_rechecked` here: it tracks the original DB-protected
        // content-secret paths for this item so unchecking and then re-checking a secret file
        // while redaction is active still restores its exclusion when redaction is undone.
        self.temp_unchecked_overrides
            .insert(item_id.to_string(), next_unchecked);
        self.tree_version = self.tree_version.wrapping_add(1);
    }

    pub(crate) fn is_plain_text_blocked(&self, item: &RelayItemSummary) -> bool {
        item.kind == ItemKind::Text
            && item.plain_text_secret_excluded
            && !self.redacted_items.contains(&item.id)
            && !self.plain_text_override_items.contains(&item.id)
    }

    pub(crate) fn blocked_checked_plain_text_ids(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|it| self.checked_ids.contains(&it.id) && self.is_plain_text_blocked(it))
            .map(|it| it.id.clone())
            .collect()
    }

    pub(crate) fn apply_plain_text_override_toggle(&mut self, item_id: &str, allow_original: bool) {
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

    pub(crate) fn batch_redact_plain_text_items(&mut self, ids: &[String]) -> usize {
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

    pub(crate) fn apply_redaction_toggle(&mut self, item_id: &str, item_kind: ItemKind, enable_redact: bool) {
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
}

impl Drop for ClipRelayReaderApp {
    fn drop(&mut self) {
        self.release_runtime_resources();
    }
}
