#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clip_relay::storage::{default_db_path, RelayDb};
use clip_relay::ui::RelayApp;

fn main() -> eframe::Result<()> {
    let db_path = default_db_path();
    let initial_settings = RelayDb::open_path(&db_path)
        .map(|db| db.load_settings())
        .unwrap_or_default();

    let viewport = egui::ViewportBuilder::default()
        .with_title("ClipRelay — 全媒体高速中转站")
        .with_inner_size([
            initial_settings.window_width.clamp(680.0, 2400.0),
            initial_settings.window_height.clamp(460.0, 1600.0),
        ])
        .with_min_inner_size([640.0, 420.0])
        .with_drag_and_drop(true);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "ClipRelay",
        options,
        Box::new(move |cc| Ok(Box::new(RelayApp::new(cc, db_path)))),
    )
}
