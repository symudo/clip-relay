use crate::state::ClipRelayReaderApp;
use crate::theme::MacPalette;
use crate::widgets::{kind_tile_colors, tinted_tile};
use cpui::{Align, IconName, Ui};
use relay_core::protocol::format_bytes;
use relay_core::storage::ItemKind;
use relay_ui_common::{format_short_time, kind_icon, kind_label};

#[derive(Default)]
struct ItemsViewActions {
    trigger_send: bool,
    trigger_copy_ai: bool,
    clear_checked: bool,
    trigger_batch_redact: bool,
}

struct ItemsToolbarContext<'a> {
    pal: &'a MacPalette,
    selected_count: usize,
    can_send: bool,
}

struct ItemListRowContext<'a> {
    pal: &'a MacPalette,
    fg_color: cpui::Color,
    selected_cur: Option<&'a str>,
}

#[derive(Default)]
struct ItemListRowActions {
    toggled_check: Option<(String, bool)>,
    clicked_id: Option<String>,
}

impl ClipRelayReaderApp {
    pub(crate) fn render_items_view(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let filtered = self.filtered_items();
        let selected_count = self.checked_ids.len();
        let blocked_checked_ids = self.blocked_checked_plain_text_ids();
        let can_send = !self.target_item_ids().is_empty();

        let mut actions = ItemsViewActions::default();
        let toolbar_ctx = ItemsToolbarContext {
            pal: &pal,
            selected_count,
            can_send,
        };

        ui.column().fill().bg(pal.canvas_bg).children(|ui| {
            self.render_items_toolbar(
                ui,
                &toolbar_ctx,
                any_input_focused,
                search_input_focused,
                &mut actions,
            );

            if selected_count > 0 && !blocked_checked_ids.is_empty() {
                Self::render_items_blocked_banner(
                    ui,
                    &pal,
                    blocked_checked_ids.len(),
                    &mut actions.trigger_batch_redact,
                );
            }

            // Optional multipart copy helper bar
            self.render_multipart_bar(ui);

            // Split pane: Item list + Inspector card
            ui.row().fill().p(12).gap(12).children(|ui| {
                self.render_items_list_pane(ui, &pal, t.foreground, &filtered);
                self.render_inspector_card(ui, any_input_focused);
            });
        });

        if actions.clear_checked {
            self.checked_ids.clear();
        }
        if actions.trigger_batch_redact && !blocked_checked_ids.is_empty() {
            let count = self.batch_redact_plain_text_items(&blocked_checked_ids);
            if count > 0 {
                self.push_toast(
                    format!("已批量为 {count} 条含密钥纯文本开启出站脱敏（仅作用于预览与导出，不修改本地数据库）"),
                    false,
                );
            }
        }
        if actions.trigger_copy_ai {
            self.trigger_copy_for_ai();
        }
        if actions.trigger_send {
            self.trigger_send_to_browser();
        }
    }

    fn render_items_toolbar(
        &mut self,
        ui: &mut Ui<'_>,
        ctx: &ItemsToolbarContext<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
        actions: &mut ItemsViewActions,
    ) {
        let pal = ctx.pal;
        let selected_count = ctx.selected_count;
        let can_send = ctx.can_send;
        let send_label = if selected_count > 1 {
            format!("发送 {selected_count} 项到浏览器 AI")
        } else {
            "发送到浏览器 AI 对话".to_string()
        };
        let copy_label = if selected_count > 1 {
            format!("复制 {selected_count} 项送入 AI")
        } else {
            "复制送入 AI".to_string()
        };

        ui.row()
            .w_fill()
            .px(16)
            .py(10)
            .gap(8)
            .items_center()
            .bg(pal.card_bg)
            .border(1, pal.divider)
            .children(|ui| {
                let search_resp = ui
                    .text_input(&mut self.search_query)
                    .placeholder("搜索标题、正文或归档内部文件路径… (Ctrl+F)")
                    .icon(IconName::Search)
                    .clearable()
                    .small()
                    .w(290)
                    .response();
                if search_resp.focused() {
                    *any_input_focused = true;
                    *search_input_focused = true;
                }
                if self.focus_search_requested {
                    self.focus_search_requested = false;
                    ui.focus(&search_resp);
                }
                self.sync_search_query();

                if selected_count > 0 {
                    ui.row()
                        .px(8)
                        .py(4)
                        .gap(6)
                        .items_center()
                        .rounded_md()
                        .bg(pal.nav_active_bg)
                        .children(|ui| {
                            ui.text(format!("已勾选 {selected_count} 项"))
                                .text_sm()
                                .font_medium()
                                .text_color(pal.nav_active_fg);
                            if ui.button("清空").ghost().small().clicked() {
                                actions.clear_checked = true;
                            }
                        });
                }

                ui.spacer();

                let copy_ai_btn = ui
                    .button(copy_label)
                    .icon(IconName::Copy)
                    .outline()
                    .small()
                    .disabled(!can_send)
                    .response();
                ui.tooltip_with(&copy_ai_btn, "编码为 ClipRelay 归档并复制到系统剪贴板")
                    .align(Align::Center);
                if copy_ai_btn.clicked() {
                    actions.trigger_copy_ai = true;
                }

                let send_ai_btn = ui
                    .button(send_label)
                    .icon(IconName::Upload)
                    .primary()
                    .small()
                    .disabled(!can_send)
                    .response();
                ui.tooltip_with(&send_ai_btn, "通过本地安全通道直接发送到当前 AI 对话")
                    .align(Align::End);
                if send_ai_btn.clicked() {
                    actions.trigger_send = true;
                }
            });
    }

    fn render_items_blocked_banner(
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        blocked_count: usize,
        trigger_batch_redact: &mut bool,
    ) {
        ui.row()
            .w_fill()
            .px(16)
            .py(6)
            .gap(8)
            .items_center()
            .bg(pal.pill_danger_bg)
            .border(1, pal.pill_danger_border)
            .children(|ui| {
                ui.icon(IconName::Shield)
                    .size(14)
                    .text_color(pal.pill_danger_fg);
                ui.text(format!(
                    "已勾选 {blocked_count} 项含敏感密钥的纯文本（已默认拦截），合并导出前请先一键批量脱敏；如需原样放行请在单条详情页确认"
                ))
                .text_sm()
                .font_medium()
                .text_color(pal.pill_danger_fg)
                .truncate()
                .w_fill();
                if ui
                    .button(format!("一键批量脱敏 ({blocked_count})"))
                    .outline()
                    .small()
                    .clicked()
                {
                    *trigger_batch_redact = true;
                }
            });
    }

    fn render_items_list_pane(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        fg_color: cpui::Color,
        filtered: &[usize],
    ) {
        let mut row_actions = ItemListRowActions::default();

        ui.column()
            .w(300)
            .h_fill()
            .rounded_lg()
            .bg(pal.card_bg)
            .border(1, pal.card_border)
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .items_center()
                    .justify_between()
                    .children(|ui| {
                        ui.text(format!("{} ({})", self.nav.title(), filtered.len()))
                            .text_sm()
                            .font_semibold()
                            .muted();
                        ui.text("可多选组合").text_sm().muted();
                    });
                ui.separator();

                if filtered.is_empty() {
                    ui.column().fill().center().p(16).gap(6).children(|ui| {
                        ui.text("没有匹配的记录").font_medium().muted();
                        ui.text("可切换分类、清空搜索词或点击顶部刷新")
                            .text_sm()
                            .muted();
                    });
                } else {
                    let selected_cur = self.selected_id.clone();
                    let row_ctx = ItemListRowContext {
                        pal,
                        fg_color,
                        selected_cur: selected_cur.as_deref(),
                    };
                    let list_resp = ui
                        .list(filtered.len())
                        .row_height(64.0)
                        .fill()
                        .show(|ui, row_idx| {
                            self.render_item_list_row(
                                ui,
                                &row_ctx,
                                filtered[row_idx],
                                &mut row_actions,
                            );
                        });

                    if self.scroll_to_selected {
                        self.scroll_to_selected = false;
                        if let Some(sel) = self.selected_id.as_deref() {
                            if let Some(row_idx) = filtered
                                .iter()
                                .position(|&item_idx| self.items[item_idx].id == sel)
                            {
                                ui.scroll_to_row(&list_resp, row_idx);
                            }
                        }
                    }
                }
            });

        if let Some((id, chk)) = row_actions.toggled_check {
            if chk {
                self.checked_ids.insert(id);
            } else {
                self.checked_ids.remove(&id);
            }
        } else if let Some(id) = row_actions.clicked_id {
            self.select_item(id);
        }
    }

    fn render_item_list_row(
        &self,
        ui: &mut Ui<'_>,
        ctx: &ItemListRowContext<'_>,
        item_idx: usize,
        actions: &mut ItemListRowActions,
    ) {
        let pal = ctx.pal;
        let item = &self.items[item_idx];
        let is_selected = ctx.selected_cur == Some(item.id.as_str());
        let mut is_checked = self.checked_ids.contains(&item.id);
        let row_bg = if is_selected {
            pal.nav_active_bg
        } else {
            pal.card_bg
        };
        let (_, resp) = ui
            .row()
            .w_fill()
            .h(64)
            .px(10)
            .gap(8)
            .items_center()
            .bg(row_bg)
            .hover(|s| {
                if is_selected {
                    s.bg(pal.nav_active_bg)
                } else {
                    s.bg(pal.row_hover_bg)
                }
            })
            .children_with_response(|ui| {
                if ui.checkbox(&mut is_checked, "").changed() {
                    actions.toggled_check = Some((item.id.clone(), is_checked));
                }
                let (tbg, tfg) = kind_tile_colors(item.kind, pal);
                tinted_tile(ui, kind_icon(item.kind), tbg, tfg);
                ui.column().w_fill().gap(2).children(|ui| {
                    let is_blocked = self.is_plain_text_blocked(item);
                    let is_redacted =
                        item.kind == ItemKind::Text && self.redacted_items.contains(&item.id);
                    let is_overridden = item.kind == ItemKind::Text
                        && self.plain_text_override_items.contains(&item.id);
                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                        if item.pinned {
                            ui.icon(IconName::Star)
                                .size(12)
                                .text_color(pal.pill_warn_fg);
                        }
                        if is_blocked {
                            let (_, b_resp) = ui
                                .row()
                                .px(4)
                                .py(1)
                                .gap(2)
                                .items_center()
                                .rounded_sm()
                                .bg(pal.pill_danger_bg)
                                .border(1, pal.pill_danger_border)
                                .children_with_response(|ui| {
                                    ui.icon(IconName::Shield)
                                        .size(10)
                                        .text_color(pal.pill_danger_fg);
                                    ui.text("已拦截")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(pal.pill_danger_fg);
                                });
                            ui.tooltip(
                                &b_resp,
                                "检测到敏感密钥并已默认拦截，可一键脱敏或误报放行",
                            );
                        } else if is_redacted {
                            ui.row()
                                .px(4)
                                .py(1)
                                .gap(2)
                                .items_center()
                                .rounded_sm()
                                .bg(pal.pill_ok_bg)
                                .border(1, pal.pill_ok_border)
                                .children(|ui| {
                                    ui.icon(IconName::ShieldCheck)
                                        .size(10)
                                        .text_color(pal.pill_ok_fg);
                                    ui.text("已脱敏")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(pal.pill_ok_fg);
                                });
                        } else if is_overridden {
                            ui.row()
                                .px(4)
                                .py(1)
                                .gap(2)
                                .items_center()
                                .rounded_sm()
                                .bg(pal.pill_warn_bg)
                                .border(1, pal.pill_warn_border)
                                .children(|ui| {
                                    ui.icon(IconName::Unlock)
                                        .size(10)
                                        .text_color(pal.pill_warn_fg);
                                    ui.text("已放行")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(pal.pill_warn_fg);
                                });
                        }
                        ui.text(&item.title)
                            .font_medium()
                            .truncate()
                            .w_fill()
                            .text_color(if is_selected {
                                pal.nav_active_fg
                            } else {
                                ctx.fg_color
                            });
                    });
                    ui.text(format!(
                        "{} · {} · {}",
                        kind_label(item.kind),
                        format_bytes(item.raw_size),
                        format_short_time(item.updated_at)
                    ))
                    .text_sm()
                    .muted()
                    .truncate();
                });
            });
        if resp.clicked() {
            actions.clicked_id = Some(item.id.clone());
        }
    }
}
