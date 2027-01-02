use crate::state::{ClipRelayReaderApp, ListNavStep, NavSection};
use crate::theme::{macos_dark_for, macos_light_for, MacPalette};
use crate::watcher::fingerprint_db;
use crate::worker::{send_status, wake_ui};
use crate::{parse_launch_mode_from, ReaderLaunchMode, APP_ICON_PNG, READER_TRAY_APP_ID};
use cpui::{App, AppControl, Bitmap, IconName, Key, Shortcut, Style, Ui, Waker, Window};
use cpui_desktop::{Tray, TrayEvent, TrayItem, TrayMenu};
use relay_core::direct_paste::{
    capture_external_foreground_window, prepare_foreground_handoff, restore_focus_and_paste,
    CapturedPasteTarget, TargetWindow, DEFAULT_PASTE_TARGET_TTL,
};
use relay_core::hotkey::{
    normalize_optional_hotkey, GlobalHotkeyManager, HotkeySpec, HotkeyStatus, DEFAULT_READER_HOTKEY,
};
use relay_core::storage::RelayDb;
use relay_ui_common::{format_tray_toggle_label, ThemeChoice};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl ClipRelayReaderApp {
    pub(crate) fn register_waker(&mut self, waker: Waker) {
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

    pub(crate) fn set_mini_mode(&mut self, enable: bool) {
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

    pub(crate) fn expand_to_item_inspector(&mut self, item_id: String) {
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

    pub(crate) fn toggle_always_on_top(&mut self) {
        self.config.always_on_top = !self.config.always_on_top;
        self.pending_always_on_top = Some(self.config.always_on_top);
        self.tray_menu_dirty = true;
        self.save_config();
    }

    pub(crate) fn toggle_theme_choice(&mut self, is_dark: bool) {
        self.theme_choice = if is_dark {
            ThemeChoice::Light
        } else {
            ThemeChoice::Dark
        };
        self.pending_appearance = Some(self.theme_choice.to_appearance());
        self.save_config();
    }

    pub(crate) fn should_hide_to_tray(&self) -> bool {
        Self::should_hide_to_tray_when(
            self.quit_requested.load(Ordering::SeqCst),
            self.config.minimize_to_tray,
            self.tray.is_some(),
        )
    }

    pub(crate) fn should_hide_to_tray_when(
        quit_requested: bool,
        minimize_to_tray: bool,
        has_tray: bool,
    ) -> bool {
        !quit_requested && minimize_to_tray && has_tray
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
        self.archive_cache.clear();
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

    pub(crate) fn hide_main_window_app(&mut self, app: &mut AppControl<'_>) {
        self.prepare_hide_main_window();
        app.hide_window(Window::MAIN);
    }

    pub(crate) fn hide_main_window_ui(&mut self, ui: &mut Ui<'_>) {
        self.prepare_hide_main_window();
        ui.hide_window();
    }

    pub(crate) fn dismiss_for_direct_paste_app(&mut self, app: &mut AppControl<'_>) {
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

    pub(crate) fn dismiss_for_direct_paste_ui(&mut self, ui: &mut Ui<'_>) {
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

    pub(crate) fn schedule_direct_paste_after_copy(&mut self) {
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

    pub(crate) fn toggle_main_window_visibility(&mut self, app: &mut AppControl<'_>) {
        if app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN) {
            self.pending_direct_paste_target = None;
            self.pending_direct_paste_dismiss = false;
            self.hide_main_window_app(app);
        } else {
            self.clear_paste_target();
            app.focus_window(Window::MAIN);
        }
    }

    pub(crate) fn build_tray_menu(&self) -> TrayMenu {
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

    pub(crate) fn toggle_hotkey_enabled(&mut self, enable: bool) {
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

    pub(crate) fn release_runtime_resources(&mut self) {
        self.hotkey_manager.take();
        self.archive_cache.clear();
        self.tray.take();
        self.single_instance.take();
        if let Some(ps) = self.pipe_server.take() {
            ps.notify_shutdown();
        }
        self._watcher_guard.take();
    }

    pub(crate) fn perform_clean_shutdown(&mut self, app: &mut AppControl<'_>) {
        self.release_runtime_resources();
        self.save_config();
        app.quit();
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
        self.apply_pending_ui_state(ui);
        self.handle_dropped_and_dialog_files(ui);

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
            self.dispatch_ui_shortcuts(ui, any_input_focused, search_input_focused);
        }
        self.input_focused_last_frame = any_input_focused;
    }
}

impl ClipRelayReaderApp {
    fn apply_pending_ui_state(&mut self, ui: &mut Ui<'_>) {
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
    }

    fn handle_dropped_and_dialog_files(&mut self, ui: &mut Ui<'_>) {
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
    }

    fn dispatch_ui_shortcuts(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: bool,
        search_input_focused: bool,
    ) {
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
}
