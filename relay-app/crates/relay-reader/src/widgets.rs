use crate::theme::MacPalette;
use cpui::{IconName, Ui};
use relay_core::hotkey::HotkeyStatus;
use relay_core::storage::ItemKind;

pub(crate) fn reader_hotkey_status_pill(ui: &mut Ui<'_>, status: &HotkeyStatus, pal: &MacPalette) {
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

pub(crate) fn section_label(ui: &mut Ui<'_>, title: &str) {
    ui.row().px(4).children(|ui| {
        ui.text(title).text_sm().font_semibold().muted();
    });
}

pub(crate) fn nav_row(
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

pub(crate) fn tinted_tile(ui: &mut Ui<'_>, icon: IconName, bg: cpui::Color, fg: cpui::Color) {
    ui.row()
        .size(30, 30)
        .center()
        .rounded_md()
        .bg(bg)
        .children(|ui| {
            ui.icon(icon).size(15).text_color(fg);
        });
}

pub(crate) fn metric_card(ui: &mut Ui<'_>, label: &str, value: &str, sub: &str, pal: &MacPalette) {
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

pub(crate) fn status_kv_row(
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

pub(crate) fn kind_tile_colors(kind: ItemKind, pal: &MacPalette) -> (cpui::Color, cpui::Color) {
    match kind {
        ItemKind::Archive | ItemKind::Code => (pal.tile_blue_bg, pal.tile_blue_fg),
        ItemKind::Image => (pal.tile_teal_bg, pal.tile_teal_fg),
        ItemKind::File => (pal.tile_amber_bg, pal.tile_amber_fg),
        ItemKind::Text => (pal.tile_gray_bg, pal.tile_gray_fg),
    }
}
