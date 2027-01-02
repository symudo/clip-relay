use crate::actions::{PENDING_DELETE_HARD_CAP, PENDING_DELETE_MAX_EXTENSIONS};
use crate::theme::SemanticPalette;
use crate::ui::{opaque_amber_banner_button, opaque_emerald_banner_button};
use crate::worker::spawn_clear_unpinned;
use crate::ClipRelayApp;
use cpui::{IconName, Ui};
use std::sync::Arc;

impl ClipRelayApp {
    /// 后台 IDE 直推到达时的非侵入式内联提示条（不打断当前勾选、筛选、搜索与选中项）
    pub(crate) fn render_ide_ingest_banner(&mut self, ui: &mut Ui<'_>) {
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
    pub(crate) fn render_pending_delete_bar(&mut self, ui: &mut Ui<'_>) {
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
    pub(crate) fn render_confirm_clear_dialog(&mut self, ui: &mut Ui<'_>) {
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

    pub(crate) fn render_drop_overlay(&self, ui: &mut Ui<'_>) {
        if ui.files_hovering() {
            let t = ui.theme();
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
    }
}
