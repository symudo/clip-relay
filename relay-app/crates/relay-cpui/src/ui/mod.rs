mod inspector;
mod overlays;
mod settings_dialog;
mod sidebar;
mod title_bar;

use crate::theme::{zinc_dark_for, zinc_light_for, SemanticPalette};
use crate::ClipRelayApp;
use cpui::{Color, IconName, Ui};
use relay_core::hotkey::HotkeyStatus;
use relay_core::ingest_pipe::IngestPipeState;

impl ClipRelayApp {
    pub(crate) fn apply_frame_prelude(&mut self, ui: &mut Ui<'_>) {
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
    }
}

pub(crate) fn hotkey_status_badge_style(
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

pub(crate) fn hotkey_status_badge(ui: &mut Ui<'_>, status: &HotkeyStatus, sem: &SemanticPalette) {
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

/// Secondary button inside `.bg(t.muted)` cards with explicit opaque hover bg & border
/// so hovering never blends into `t.muted` in light or dark mode.
pub(crate) fn opaque_muted_card_button(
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
pub(crate) fn opaque_emerald_banner_button(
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
pub(crate) fn opaque_amber_banner_button(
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

pub(crate) fn ide_pipe_status_badge(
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

pub(crate) fn browser_status_badge(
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

pub(crate) fn setting_number_row(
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

pub(crate) fn kv_row(ui: &mut Ui<'_>, label: &str, value: &str) {
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.text(label).text_sm().muted().w(90);
        ui.text(value).font_medium().selectable().w_fill();
    });
}
