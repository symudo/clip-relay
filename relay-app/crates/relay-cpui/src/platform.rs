use crate::filter::FilterKind;
use crate::theme::{appearance_from_mode, zinc_dark_for, zinc_light_for, FontScalePreset};
use crate::worker::{handle_ingest_pipe_request, AppEvent, SharedCore};
use crate::{ClipRelayApp, APP_ICON_PNG, TRAY_APP_ID};
use cpui::{AppControl, Bitmap, Options, Ui, Waker, Window};
use cpui_desktop::{Tray, TrayEvent, TrayItem, TrayMenu};
use relay_core::direct_paste::{
    capture_external_foreground_window, prepare_foreground_handoff, restore_focus_and_paste,
    CapturedPasteTarget, TargetWindow, DEFAULT_PASTE_TARGET_TTL,
};
use relay_core::hotkey::{
    normalize_optional_hotkey, GlobalHotkeyManager, HotkeySpec, HotkeyStatus,
    DEFAULT_RELAY_HOTKEY,
};
use relay_core::ingest_pipe::{
    ingest_endpoint_path, ingest_pipe_name, IngestPipeServer, IngestPipeState, IngestPipeStatus,
};
use relay_core::ipc::should_start_hidden_from;
use relay_core::register::{
    expected_reader_exe, inspect_registration_status, load_saved_chrome_extension_ids,
    resolve_reader_exe,
};
use relay_core::storage::{RelayItemSummary, RelaySettings};
use relay_ui_common::{app_locale, format_tray_toggle_label};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

impl ClipRelayApp {
    pub(crate) fn ingest_pipe_spawn_config(&self) -> (Option<String>, bool) {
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

    pub(crate) fn start_ingest_pipe(&mut self) {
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

    pub(crate) fn restart_ingest_pipe(&mut self) {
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

    pub(crate) fn current_ingest_pipe_status(&self) -> IngestPipeStatus {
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

    pub(crate) fn item_matches_active_search(&self, item: &RelayItemSummary) -> bool {
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        if let Some(matched) = &self.search_match_ids {
            return matched.contains(&item.id);
        }
        item.title.to_lowercase().contains(&q) || item.preview_text.to_lowercase().contains(&q)
    }

    pub(crate) fn jump_to_ide_ingest_item(&mut self) {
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

    pub(crate) fn dismiss_ide_ingest_banner(&mut self) {
        self.ide_ingest_banner = None;
    }

    pub(crate) fn refresh_browser_bridge_state(&mut self, reload_saved_ids: bool) {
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

    pub(crate) fn build_tray_menu(&self) -> TrayMenu {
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

    pub(crate) fn sync_tray_menu(&mut self) {
        if let Some(tray) = &self.tray {
            tray.set_menu(&self.build_tray_menu());
            self.tray_menu_dirty = false;
        }
    }

    pub(crate) fn ensure_hotkey_manager(&mut self) {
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

    pub(crate) fn set_hotkey_recording(&mut self, recording: bool) {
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

    pub(crate) fn apply_global_hotkey(&mut self, next: Option<HotkeySpec>) {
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

    pub(crate) fn apply_hotkey_input_text(&mut self) {
        match normalize_optional_hotkey(Some(&self.hotkey_input)) {
            Ok(Some(spec)) => self.apply_global_hotkey(Some(spec)),
            Ok(None) => self.apply_global_hotkey(None),
            Err(err) => {
                self.set_hotkey_recording(false);
                self.hotkey_error = Some(err.to_string());
            }
        }
    }

    pub(crate) fn should_hide_to_tray(&self) -> bool {
        !self.quit_requested.load(Ordering::SeqCst)
            && self.settings.minimize_to_tray
            && self.tray.is_some()
    }

    pub(crate) fn has_tray_for_hide(&self) -> bool {
        #[cfg(test)]
        if let Some(has_tray) = self.test_has_tray {
            return has_tray;
        }
        self.tray.is_some()
    }

    pub(crate) fn clear_paste_target(&mut self) {
        self.paste_target_window = None;
        self.paste_target_saw_focus = false;
    }

    pub(crate) fn set_paste_target(&mut self, target: Option<TargetWindow>) {
        self.paste_target_window = target.map(CapturedPasteTarget::new);
        self.paste_target_saw_focus = false;
    }

    pub(crate) fn invalidate_paste_target_if_stale(&mut self, window_focused: bool) {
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

    pub(crate) fn prepare_hide_main_window(&mut self) {
        self.set_hotkey_recording(false);
        self.flush_pending_delete();
        self.flush_pending_excluded_apps_if_dirty();
        self.core.archive_cache.clear();
        self.pending_direct_paste_dismiss = false;
        self.clear_paste_target();
    }

    pub(crate) fn dispatch_pending_direct_paste(&mut self) {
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

    pub(crate) fn hide_main_window_app(&mut self, app: &mut AppControl<'_>) {
        self.prepare_hide_main_window();
        app.hide_window(Window::MAIN);
    }

    pub(crate) fn hide_main_window_ui(&mut self, ui: &mut Ui<'_>) {
        self.prepare_hide_main_window();
        ui.hide_window();
    }

    pub(crate) fn dismiss_for_direct_paste_app(&mut self, app: &mut AppControl<'_>) {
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

    pub(crate) fn dismiss_for_direct_paste_ui(&mut self, ui: &mut Ui<'_>) {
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

    pub(crate) fn handle_pending_window_dismiss_app(&mut self, app: &mut AppControl<'_>) {
        if self.pending_direct_paste_dismiss {
            self.pending_direct_paste_dismiss = false;
            self.dismiss_for_direct_paste_app(app);
        }
        if self.pending_hide_to_tray {
            self.pending_hide_to_tray = false;
            self.hide_main_window_app(app);
        }
    }

    pub(crate) fn handle_pending_window_dismiss_ui(&mut self, ui: &mut Ui<'_>) -> bool {
        if self.pending_direct_paste_dismiss {
            self.pending_direct_paste_dismiss = false;
            self.dismiss_for_direct_paste_ui(ui);
            return true;
        }
        if self.pending_hide_to_tray {
            self.pending_hide_to_tray = false;
            self.hide_main_window_ui(ui);
            return true;
        }
        false
    }

    pub(crate) fn schedule_direct_paste_after_copy(&mut self) {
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

    pub(crate) fn minimize_main_window(&mut self, ui: &mut Ui<'_>) {
        self.prepare_hide_main_window();
        ui.minimize_window();
    }

    pub(crate) fn close_or_hide_main_window(&mut self, ui: &mut Ui<'_>) {
        self.close_or_hide_main_window_with(self.should_hide_to_tray(), ui);
    }

    pub(crate) fn close_or_hide_main_window_with(&mut self, hide_to_tray: bool, ui: &mut Ui<'_>) {
        if hide_to_tray {
            self.pending_direct_paste_target = None;
            self.pending_direct_paste_dismiss = false;
            self.hide_main_window_ui(ui);
        } else {
            ui.request_close();
        }
    }

    pub(crate) fn toggle_hotkey_enabled(&mut self, enable: bool) {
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

    pub(crate) fn stop_ingest_pipe_for_shutdown(&mut self) {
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

    pub(crate) fn perform_clean_shutdown(&mut self, app: &mut AppControl<'_>) {
        self.stop_ingest_pipe_for_shutdown();
        self.hotkey_manager.take();
        self.tray.take();
        self.single_instance.take();
        self.flush_pending_delete_sync();
        self.core.close_cleanly(self.current_persisted_settings());
        app.quit();
    }

    pub(crate) fn init_tray_and_poll_single_instance(&mut self, app: &mut AppControl<'_>) {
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
    }

    pub(crate) fn poll_hotkey_and_tray_events(&mut self, app: &mut AppControl<'_>) -> bool {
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

        self.handle_pending_window_dismiss_app(app);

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
                            return true;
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
        false
    }
}


pub(crate) fn resolve_initial_hotkey_state(
    global_hotkey: Option<&str>,
) -> (bool, String, HotkeyStatus, Option<String>) {
    match normalize_optional_hotkey(global_hotkey) {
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
            let raw = global_hotkey
                .map(str::to_string)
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
    }
}

#[cfg(test)]
pub(crate) fn unique_test_ingest_pipe_name() -> String {
    static NEXT_TEST_PIPE_ID: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);
    let seq = NEXT_TEST_PIPE_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        r"\\.\pipe\ClipRelay_Test_Cpui_{}_{}",
        std::process::id(),
        seq
    )
}

pub(crate) fn wake_shared_waker(shared_waker: &Arc<Mutex<Option<Waker>>>) {
    if let Ok(guard) = shared_waker.lock() {
        if let Some(w) = guard.as_ref() {
            w.wake();
        }
    }
}

pub(crate) fn spawn_ingest_pipe_server_with_options(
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

pub(crate) fn restart_ingest_pipe_toast(status: &IngestPipeStatus) -> (String, bool) {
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

pub(crate) fn build_window_options(
    initial_settings: &RelaySettings,
    start_hidden: bool,
) -> Options {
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
    opts
}
