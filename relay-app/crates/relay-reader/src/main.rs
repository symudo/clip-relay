#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod native_host;
mod pipe;
mod register;
mod state;
mod theme;
mod views;
mod watcher;
mod widgets;
mod window;
mod worker;

#[cfg(test)]
mod tests;

use config::{validate_local_db_path, ReaderConfig};
use cpui::{Bitmap, Options};
use cpui_desktop::{Acquired, SingleInstance};
use register::FIREFOX_EXTENSION_ID;
use relay_core::ipc::{
    parse_cli_action_from, signal_graceful_quit_named, spawn_quit_listener_named, CliAction,
};
use relay_ui_common::app_locale;
use state::ClipRelayReaderApp;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use theme::{appearance_from_mode, macos_dark_for, macos_light_for, FontScalePreset};

pub(crate) const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/reader-icon-256.png");
pub(crate) const READER_QUIT_EVENT_NAME: &str = "Local\\ClipRelay_ReaderQuit_v1";
pub(crate) const READER_TRAY_APP_ID: &str = "io.cliprelay.reader";
const READER_SINGLE_INSTANCE_ID: &str = "io.cliprelay.reader.instance";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReaderLaunchMode {
    QuitRunning,
    NativeHost,
    Gui(Option<PathBuf>),
}

pub(crate) fn parse_launch_mode_from<I, S>(args: I) -> ReaderLaunchMode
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
