#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clip_relay::storage::{default_db_path, RelayDb};
use clip_relay::ui::RelayApp;

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon-256.png");

fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let db_path = default_db_path();
    let initial_settings = RelayDb::open_path(&db_path)
        .map(|db| db.load_settings())
        .unwrap_or_default();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("ClipRelay — 全媒体高速中转站")
        .with_inner_size([
            initial_settings.window_width.clamp(680.0, 2400.0),
            initial_settings.window_height.clamp(460.0, 1600.0),
        ])
        .with_min_inner_size([640.0, 420.0])
        .with_drag_and_drop(true);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }
    if initial_settings.always_on_top {
        viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnTop);
    }

    let mut wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    #[cfg(windows)]
    {
        // Prefer DX12 + integrated/low-power GPU on Windows to avoid dual-GPU cross-copy stalls
        // during window dragging while still allowing WGPU_BACKEND / WGPU_POWER_PREF overrides.
        wgpu_setup.instance_descriptor.backends =
            eframe::wgpu::Backends::from_env().unwrap_or(eframe::wgpu::Backends::DX12);
        wgpu_setup.power_preference = eframe::wgpu::PowerPreference::from_env()
            .unwrap_or(eframe::wgpu::PowerPreference::LowPower);
    }

    let wgpu_options = eframe::WgpuConfiguration {
        surface: eframe::SurfaceConfig::LOW_LATENCY,
        wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(wgpu_setup),
        ..Default::default()
    };

    let options = eframe::NativeOptions {
        viewport,
        wgpu_options,
        ..Default::default()
    };

    eframe::run_native(
        "ClipRelay",
        options,
        Box::new(move |cc| Ok(Box::new(RelayApp::new(cc, db_path)))),
    )
}
