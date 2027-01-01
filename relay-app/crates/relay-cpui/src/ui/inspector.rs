use crate::theme::SemanticPalette;
use crate::ui::kv_row;
use crate::worker::{
    spawn_batch_set_items_redacted, spawn_copy_native, spawn_set_item_redacted,
    spawn_set_plain_text_override,
};
use crate::ClipRelayApp;
use cpui::{Align, FileDialog, IconName, Ui};
use relay_core::protocol::{
    format_bytes, format_tokens, is_image_path, sanitize_suggested_filename,
};
use relay_core::storage::{ItemKind, RelayItemSummary};
use relay_ui_common::tree::{
    collect_all_dir_paths, toggle_dir_unchecked, CheckState, FlatTreeRowKind,
};
use relay_ui_common::{format_short_time, kind_label};
use std::collections::HashSet;
use std::sync::Arc;

impl ClipRelayApp {
    pub(crate) fn is_plain_text_blocked(&self, item: &RelayItemSummary) -> bool {
        item.kind == ItemKind::Text
            && item.plain_text_secret_excluded
            && !self.core.is_item_redacted(&item.id)
            && !self.core.is_plain_text_overridden(&item.id)
    }

    pub(crate) fn render_inspector(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);

        ui.column().fill().bg(t.background).children(|ui| {
            self.render_multipart_panel(ui);

            // Multi-item combo mode
            if self.checked_ids.len() > 1 {
                let targets: Vec<RelayItemSummary> = self
                    .items
                    .iter()
                    .filter(|it| self.checked_ids.contains(&it.id))
                    .cloned()
                    .collect();
                let blocked_ids: Vec<String> = targets
                    .iter()
                    .filter(|it| self.is_plain_text_blocked(it))
                    .map(|it| it.id.clone())
                    .collect();
                let mut trigger_batch_redact = false;
                ui.column().fill().px(20).py(16).gap(12).children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.badge("组合打包");
                        ui.heading(format!("多条混合封装模式（已选 {} 项）", targets.len()));
                        if !blocked_ids.is_empty() {
                            ui.row()
                                .px(8)
                                .py(3)
                                .gap(4)
                                .items_center()
                                .rounded_md()
                                .bg(sem.red_bg)
                                .border(1, sem.red_border)
                                .children(|ui| {
                                    ui.icon(IconName::Shield)
                                        .size(12)
                                        .text_color(sem.red_fg);
                                    ui.text(format!("{} 项含密钥已拦截", blocked_ids.len()))
                                        .text_sm()
                                        .font_medium()
                                        .text_color(sem.red_fg);
                                });
                        }
                    });
                    ui.text("目录归档保留原始相对层级，截图/单文件自动归入 attachments/，文本笔记归入 notes/，点击顶部「合并送入 AI」一次导出。")
                        .text_sm()
                        .muted();
                    if !blocked_ids.is_empty() {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(8)
                            .gap(8)
                            .items_center()
                            .bg(sem.red_bg)
                            .border(1, sem.red_border)
                            .rounded_lg()
                            .children(|ui| {
                                ui.icon(IconName::Shield)
                                    .size(14)
                                    .text_color(sem.red_fg);
                                ui.text(format!(
                                    "已勾选 {} 条含敏感密钥的纯文本（已默认拦截），合并导出前请先一键批量脱敏；如需原样放行请在单条视图单独确认",
                                    blocked_ids.len()
                                ))
                                .text_sm()
                                .font_medium()
                                .text_color(sem.red_fg)
                                .truncate()
                                .w_fill();
                                if ui
                                    .button(format!("一键批量脱敏 ({})", blocked_ids.len()))
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    trigger_batch_redact = true;
                                }
                            });
                    }
                    ui.separator();
                    ui.scroll().fill().children(|ui| {
                        ui.column().w_fill().gap(8).children(|ui| {
                            for it in &targets {
                                let is_blocked = self.is_plain_text_blocked(it);
                                let is_redacted =
                                    it.kind == ItemKind::Text && self.core.is_item_redacted(&it.id);
                                let is_overridden = it.kind == ItemKind::Text
                                    && self.core.is_plain_text_overridden(&it.id);
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(10)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.card_bg)
                                    .border(1, if is_blocked { sem.red_border } else { t.border })
                                    .rounded_md()
                                    .children(|ui| {
                                        ui.badge(kind_label(it.kind));
                                        if is_blocked {
                                            ui.row()
                                                .px(6)
                                                .py(2)
                                                .gap(4)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(sem.red_bg)
                                                .border(1, sem.red_border)
                                                .children(|ui| {
                                                    ui.icon(IconName::Shield)
                                                        .size(11)
                                                        .text_color(sem.red_fg);
                                                    ui.text("含密钥 · 已拦截")
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(sem.red_fg);
                                                });
                                        } else if is_redacted {
                                            ui.row()
                                                .px(6)
                                                .py(2)
                                                .gap(4)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(sem.emerald_bg)
                                                .border(1, sem.emerald_border)
                                                .children(|ui| {
                                                    ui.icon(IconName::ShieldCheck)
                                                        .size(11)
                                                        .text_color(sem.emerald_fg);
                                                    ui.text("已脱敏")
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(sem.emerald_fg);
                                                });
                                        } else if is_overridden {
                                            ui.row()
                                                .px(6)
                                                .py(2)
                                                .gap(4)
                                                .items_center()
                                                .rounded_sm()
                                                .bg(sem.amber_bg)
                                                .border(1, sem.amber_border)
                                                .children(|ui| {
                                                    ui.icon(IconName::Unlock)
                                                        .size(11)
                                                        .text_color(sem.amber_fg);
                                                    ui.text("已放行原样")
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(sem.amber_fg);
                                                });
                                        }
                                        ui.text(&it.title).font_medium().truncate().w_fill();
                                        ui.text(format!(
                                            "{} 文件 · {}",
                                            it.file_count,
                                            format_bytes(it.raw_size)
                                        ))
                                        .text_sm()
                                        .muted()
                                        .tabular_nums(true);
                                    });
                            }
                        });
                    });
                });
                if trigger_batch_redact && !blocked_ids.is_empty() {
                    self.busy_count += 1;
                    spawn_batch_set_items_redacted(
                        Arc::clone(&self.core),
                        blocked_ids,
                        self.tx.clone(),
                        self.waker.clone(),
                    );
                }
                return;
            }

            let Some(item) = self.selected_item().cloned() else {
                ui.column().fill().center().p(24).gap(10).children(|ui| {
                    ui.row()
                        .size(52, 52)
                        .center()
                        .bg(t.muted)
                        .border(1, t.border)
                        .rounded_lg()
                        .children(|ui| {
                            ui.icon(IconName::Upload)
                                .size(22)
                                .text_color(t.foreground);
                        });
                    ui.text("准备就绪 · 快进快出")
                        .text_size(t.font_size_heading)
                        .font_semibold();
                    ui.text("点击顶部「粘贴入站」(Ctrl+V) 或直接拖入文件夹/图片，然后点「复制送入 AI」(Enter) 即可一气呵成")
                        .text_sm()
                        .muted();
                });
                return;
            };

            let media_note = if item.media_count > 0 {
                format!("（含 {} 媒体/非文本）", item.media_count)
            } else {
                String::new()
            };

            ui.column().fill().px(20).pt(14).pb(12).gap(12).children(|ui| {
                // Item header
                ui.row()
                    .w_fill()
                    .gap(12)
                    .items_center()
                    .children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                ui.badge(kind_label(item.kind));
                                ui.heading(&item.title).truncate().w_fill();
                            });
                            ui.text(format!(
                                "{} · {} 文件{} · 更新于 {}",
                                format_bytes(item.raw_size),
                                item.file_count,
                                media_note,
                                format_short_time(item.updated_at)
                            ))
                            .text_sm()
                            .muted()
                            .tabular_nums(true);
                        });

                        ui.row().gap(8).items_center().children(|ui| {
                            if matches!(item.kind, ItemKind::Image | ItemKind::Text) {
                                let copy_native_btn = ui
                                    .button("原生复制")
                                    .icon(IconName::Copy)
                                    .outline()
                                    .response();
                                ui.tooltip_with(
                                    &copy_native_btn,
                                    "图片按原生位图、文本按纯文本复制给本地其他软件",
                                )
                                .align(Align::Center);
                                if copy_native_btn.clicked() {
                                    self.busy_count += 1;
                                    spawn_copy_native(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            }
                            let save_btn = ui
                                .button("另存为")
                                .icon(IconName::Save)
                                .outline()
                                .response();
                            ui.tooltip_with(&save_btn, "另存原始文件或归档到磁盘")
                                .align(Align::End);
                            if save_btn.clicked() {
                                let suggested = sanitize_suggested_filename(
                                    &item.title,
                                    item.kind == ItemKind::Text,
                                );
                                self.pending_save_item_id = Some(item.id.clone());
                                ui.show_file_dialog(
                                    "save-item",
                                    FileDialog::save_file()
                                        .title("另存为")
                                        .file_name(&suggested),
                                );
                            }
                        });
                    });

                ui.separator();

                // Main inspector body
                match item.kind {
                    ItemKind::Archive | ItemKind::Code => {
                        self.ensure_tree_cache();
                        let mut pane_h = self.tree_pane_height;
                        ui.resizable(&mut pane_h)
                            .vertical()
                            .min(130.0)
                            .max(520.0)
                            .first(|ui| {
                                ui.column().fill().pb(4).children(|ui| {
                                    self.render_archive_tree_card(ui, &item, any_input_focused);
                                });
                            })
                            .second(|ui| {
                                ui.column().fill().pt(4).children(|ui| {
                                    self.render_preview_card(ui, any_input_focused);
                                });
                            });
                        self.tree_pane_height = pane_h;
                    }
                    ItemKind::Image | ItemKind::Text => {
                        if item.kind == ItemKind::Text {
                            let is_redacted = self.core.is_item_redacted(&item.id);
                            let is_overridden = self.core.is_plain_text_overridden(&item.id);
                            let text_secret_info = self.detail_cache.get(&item.id).and_then(|d| {
                                let count: usize = d.manifest.iter().map(|m| m.secret_match_count).sum();
                                if count > 0 {
                                    let mut rules: Vec<String> = Vec::new();
                                    for m in &d.manifest {
                                        for r in &m.secret_rules {
                                            if !rules.contains(r) {
                                                rules.push(r.clone());
                                            }
                                        }
                                    }
                                    Some((count, rules))
                                } else {
                                    None
                                }
                            });
                            if is_redacted {
                                let t = ui.theme();
                                let sem = SemanticPalette::for_theme(&t);
                                let mut undo_redact = false;
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.emerald_bg)
                                    .border(1, sem.emerald_border)
                                    .rounded_lg()
                                    .children(|ui| {
                                        ui.icon(IconName::ShieldCheck)
                                            .size(14)
                                            .text_color(sem.emerald_fg);
                                        ui.text("已开启出站脱敏：预览、复制、送入 AI 与另存为均会自动替换为 [REDACTED:RULE]")
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.emerald_fg)
                                            .truncate()
                                            .w_fill();
                                        if ui.button("撤销脱敏").outline().small().clicked() {
                                            undo_redact = true;
                                        }
                                    });
                                if undo_redact {
                                    self.busy_count += 1;
                                    spawn_set_item_redacted(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        false,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            } else if is_overridden {
                                let t = ui.theme();
                                let sem = SemanticPalette::for_theme(&t);
                                let mut trigger_redact = false;
                                let mut restore_block = false;
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.amber_bg)
                                    .border(1, sem.amber_border)
                                    .rounded_lg()
                                    .children(|ui| {
                                        ui.icon(IconName::Unlock)
                                            .size(14)
                                            .text_color(sem.amber_fg);
                                        ui.text("已临时放行原样导出（仅本次会话生效，重启后自动恢复默认拦截）")
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.amber_fg)
                                            .truncate()
                                            .w_fill();
                                        if ui.button("一键脱敏").outline().small().clicked() {
                                            trigger_redact = true;
                                        }
                                        if ui.button("恢复拦截").outline().small().clicked() {
                                            restore_block = true;
                                        }
                                    });
                                if trigger_redact {
                                    self.busy_count += 1;
                                    spawn_set_item_redacted(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        true,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                } else if restore_block {
                                    self.busy_count += 1;
                                    spawn_set_plain_text_override(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        false,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            } else if text_secret_info.is_some() || item.plain_text_secret_excluded {
                                let t = ui.theme();
                                let sem = SemanticPalette::for_theme(&t);
                                let banner_text = if let Some((secret_count, rules)) = text_secret_info {
                                    let rules_label =
                                        rules.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                                    format!(
                                        "检测到 {secret_count} 处敏感密钥（{rules_label}），发送前建议一键脱敏；如为误报可临时放行"
                                    )
                                } else {
                                    "检测到敏感密钥并已默认拦截，发送前建议一键脱敏；如为误报可临时放行"
                                        .to_string()
                                };
                                let mut trigger_redact = false;
                                let mut trigger_override = false;
                                ui.row()
                                    .w_fill()
                                    .px(12)
                                    .py(8)
                                    .gap(8)
                                    .items_center()
                                    .bg(sem.red_bg)
                                    .border(1, sem.red_border)
                                    .rounded_lg()
                                    .children(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(14)
                                            .text_color(sem.red_fg);
                                        ui.text(banner_text)
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.red_fg)
                                            .truncate()
                                            .w_fill();
                                        if ui.button("一键脱敏").outline().small().clicked() {
                                            trigger_redact = true;
                                        }
                                        if item.plain_text_secret_excluded {
                                            let allow_btn = ui
                                                .button("允许原样导出")
                                                .ghost()
                                                .small()
                                                .response();
                                            ui.tooltip_with(
                                                &allow_btn,
                                                "误报放行：仅本次会话允许原样导出/复制/另存为，不修改本地数据库",
                                            )
                                            .align(Align::End);
                                            if allow_btn.clicked() {
                                                trigger_override = true;
                                            }
                                        }
                                    });
                                if trigger_redact {
                                    self.busy_count += 1;
                                    spawn_set_item_redacted(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        true,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                } else if trigger_override {
                                    self.busy_count += 1;
                                    spawn_set_plain_text_override(
                                        Arc::clone(&self.core),
                                        item.id.clone(),
                                        true,
                                        self.tx.clone(),
                                        self.waker.clone(),
                                    );
                                }
                            }
                        }
                        self.render_preview_card(ui, any_input_focused);
                    }
                    ItemKind::File => {
                        ui.column().fill().children(|ui| {
                            ui.card().w_fill().gap(10).children(|ui| {
                                kv_row(ui, "文件名", &item.title);
                                kv_row(ui, "文件类型", &item.mime);
                                kv_row(ui, "原始体积", &format_bytes(item.raw_size));
                                ui.separator();
                                ui.text("点击顶部「复制送入 AI」(Enter) 即可封装为无损纯文本载荷，在浏览器扩展中还原为原始文件附件。")
                                    .text_sm()
                                    .muted();
                            });
                        });
                    }
                }
            });
        });
    }

    /// 目录树独立圆角卡片（带柔和「排除敏感」按钮）
    pub(crate) fn render_archive_tree_card(
        &mut self,
        ui: &mut Ui<'_>,
        item: &RelayItemSummary,
        any_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let Some(detail) = self.detail_cache.get(&item.id).cloned() else {
            let loading_msg = if self.detail_loading_id.as_deref() == Some(item.id.as_str()) {
                "正在加载目录树…"
            } else {
                "暂无文件列表"
            };
            ui.column()
                .fill()
                .center()
                .p(16)
                .bg(sem.card_bg)
                .border(1, t.border)
                .rounded_lg()
                .children(|ui| {
                    ui.text(loading_msg).text_sm().muted();
                });
            return;
        };

        let total_files = detail.manifest.len();
        let unchecked_set: HashSet<&str> =
            detail.unchecked_paths.iter().map(String::as_str).collect();
        let selected_files = detail
            .manifest
            .iter()
            .filter(|m| !unchecked_set.contains(m.path.as_str()))
            .count();
        let total_tokens: usize = detail
            .manifest
            .iter()
            .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens));
        let selected_tokens: usize = detail
            .manifest
            .iter()
            .filter(|m| !unchecked_set.contains(m.path.as_str()))
            .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens));
        let sensitive_count = detail.manifest.iter().filter(|m| m.is_sensitive).count();
        let secret_match_total: usize = detail
            .manifest
            .iter()
            .map(|m| m.secret_match_count)
            .sum();
        let has_collapsed = !self.collapsed_dirs.is_empty();

        let is_redacted = self.core.is_item_redacted(&item.id);
        let mut next_unchecked: Option<Vec<String>> = None;
        let mut toggle_redact_to: Option<bool> = None;
        let mut toggle_collapse_dir: Option<String> = None;
        let mut preview_file_path: Option<String> = None;

        ui.column()
            .fill()
            .bg(sem.card_bg)
            .border(1, t.border)
            .rounded_lg()
            .children(|ui| {
                // Tree toolbar with graceful wrapping
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .gap(8)
                    .items_center()
                    .bg(t.surface)
                    .children(|ui| {
                        let filter_resp = ui
                            .text_input(&mut self.tree_filter)
                            .placeholder("筛选归档内路径…")
                            .icon(IconName::Filter)
                            .clearable()
                            .small()
                            .w(200)
                            .response();
                        if filter_resp.focused() {
                            *any_input_focused = true;
                        }

                        ui.flow().w_fill().gap(6).children(|ui| {
                            if ui.button("全选").outline().small().clicked() {
                                next_unchecked = Some(Vec::new());
                            }
                            if ui.button("反选").outline().small().clicked() {
                                let cur: HashSet<&str> =
                                    detail.unchecked_paths.iter().map(String::as_str).collect();
                                let inv: Vec<String> = detail
                                    .manifest
                                    .iter()
                                    .filter(|m| !cur.contains(m.path.as_str()))
                                    .map(|m| m.path.clone())
                                    .collect();
                                next_unchecked = Some(inv);
                            }
                            if ui
                                .button(if has_collapsed {
                                    "全部展开"
                                } else {
                                    "全部折叠"
                                })
                                .icon(if has_collapsed {
                                    IconName::ExpandAll
                                } else {
                                    IconName::CollapseAll
                                })
                                .outline()
                                .small()
                                .clicked()
                            {
                                if has_collapsed {
                                    self.collapsed_dirs.clear();
                                } else {
                                    self.collapsed_dirs = collect_all_dir_paths(&detail.manifest);
                                }
                                self.tree_version = self.tree_version.wrapping_add(1);
                            }
                            if is_redacted {
                                let (_, undo_resp) = ui
                                    .row()
                                    .h(26)
                                    .px(9)
                                    .gap(5)
                                    .items_center()
                                    .bg(sem.emerald_bg)
                                    .border(1, sem.emerald_border)
                                    .rounded_sm()
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(12)
                                            .text_color(sem.emerald_fg);
                                        ui.text("已脱敏 · 撤销")
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.emerald_fg);
                                    });
                                if undo_resp.clicked() {
                                    toggle_redact_to = Some(false);
                                }
                            } else if secret_match_total > 0 {
                                let (_, redact_resp) = ui
                                    .row()
                                    .h(26)
                                    .px(9)
                                    .gap(5)
                                    .items_center()
                                    .bg(sem.red_bg)
                                    .border(1, sem.red_border)
                                    .rounded_sm()
                                    .hover(|s| s.bg(sem.red_hover))
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(12)
                                            .text_color(sem.red_fg);
                                        ui.text(format!("一键脱敏 ({secret_match_total})"))
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.red_fg);
                                    });
                                if redact_resp.clicked() {
                                    toggle_redact_to = Some(true);
                                }
                            }
                            if sensitive_count > 0 {
                                let (_, sens_resp) = ui
                                    .row()
                                    .h(26)
                                    .px(9)
                                    .gap(5)
                                    .items_center()
                                    .bg(sem.red_bg)
                                    .border(1, sem.red_border)
                                    .rounded_sm()
                                    .hover(|s| s.bg(sem.red_hover))
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Shield)
                                            .size(12)
                                            .text_color(sem.red_fg);
                                        ui.text(format!("排除敏感 ({sensitive_count})"))
                                            .text_sm()
                                            .font_medium()
                                            .text_color(sem.red_fg);
                                    });
                                if sens_resp.clicked() {
                                    let mut set: HashSet<String> =
                                        detail.unchecked_paths.iter().cloned().collect();
                                    for m in &detail.manifest {
                                        if m.is_sensitive {
                                            set.insert(m.path.clone());
                                        }
                                    }
                                    next_unchecked = Some(set.into_iter().collect());
                                }
                            }
                        });

                        let header_summary = if total_tokens > 0 {
                            format!(
                                "已选 {selected_files}/{total_files} 文件 · {}",
                                format_tokens(selected_tokens)
                            )
                        } else {
                            format!("已选 {selected_files}/{total_files} 文件")
                        };
                        ui.text(header_summary)
                            .text_sm()
                            .muted()
                            .tabular_nums(true);
                    });
                ui.separator();

                // Virtualized directory tree rows (scroll state natively preserved by CPUI)
                let active_preview_path = self
                    .active_preview
                    .as_ref()
                    .filter(|p| p.item_id == item.id)
                    .map(|p| p.entry_path.as_str())
                    .unwrap_or("");
                let rows = &self.cached_tree_rows;

                if rows.is_empty() {
                    ui.column().fill().center().p(12).children(|ui| {
                        ui.text("没有匹配的归档路径").text_sm().muted();
                    });
                } else {
                    ui.list(rows.len())
                        .row_height(27.0)
                        .fill()
                        .show(|ui, idx| {
                            let row = &rows[idx];
                            let indent = 10.0 + (row.depth as f32) * 16.0;
                            match &row.kind {
                                FlatTreeRowKind::Dir {
                                    full_path,
                                    collapsed,
                                    checked_count,
                                    total_count,
                                    checked_tokens,
                                    total_tokens: dir_total_tokens,
                                    check_state,
                                } => {
                                    let mut box_changed = false;
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(27)
                                        .pl(indent)
                                        .pr(12)
                                        .gap(6)
                                        .items_center()
                                        .bg(t.muted.alpha(0.0))
                                        .hover(|s| s.bg(t.muted))
                                        .children_with_response(|ui| {
                                            ui.icon(if *collapsed {
                                                IconName::ChevronRight
                                            } else {
                                                IconName::ChevronDown
                                            })
                                            .size(12)
                                            .text_color(t.muted_foreground);

                                            let mut chk = *check_state == CheckState::All;
                                            let mixed = *check_state == CheckState::Mixed;
                                            if ui
                                                .checkbox(&mut chk, "")
                                                .indeterminate(mixed)
                                                .changed()
                                            {
                                                box_changed = true;
                                                next_unchecked = Some(toggle_dir_unchecked(
                                                    &detail.manifest,
                                                    &detail.unchecked_paths,
                                                    full_path,
                                                    chk,
                                                    &self.tree_filter,
                                                ));
                                            }

                                            ui.icon(if *collapsed {
                                                IconName::Folder
                                            } else {
                                                IconName::FolderOpen
                                            })
                                            .size(14)
                                            .text_color(t.muted_foreground);

                                            ui.text(&row.name)
                                                .font_medium()
                                                .truncate()
                                                .w_fill();
                                            let dir_meta = if *dir_total_tokens > 0 {
                                                format!(
                                                    "{checked_count}/{total_count} · {}",
                                                    format_tokens(*checked_tokens)
                                                )
                                            } else {
                                                format!("{checked_count}/{total_count}")
                                            };
                                            ui.text(dir_meta)
                                                .text_sm()
                                                .muted()
                                                .tabular_nums(true);
                                        });
                                    if !box_changed && resp.clicked() {
                                        toggle_collapse_dir = Some(full_path.clone());
                                    }
                                }
                                FlatTreeRowKind::File {
                                    full_path,
                                    size,
                                    estimated_tokens,
                                    checked,
                                    is_binary,
                                    is_media,
                                    is_sensitive,
                                    secret_match_count,
                                    secret_rules,
                                } => {
                                    let is_active = active_preview_path == full_path;
                                    let row_bg = if is_active {
                                        t.muted
                                    } else {
                                        t.muted.alpha(0.0)
                                    };
                                    let mut box_changed = false;
                                    let (_, resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(27)
                                        .pl(indent + 18.0)
                                        .pr(12)
                                        .gap(6)
                                        .items_center()
                                        .bg(row_bg)
                                        .hover(|s| s.bg(t.muted))
                                        .children_with_response(|ui| {
                                            let mut chk = *checked;
                                            if ui.checkbox(&mut chk, "").changed() {
                                                box_changed = true;
                                                let mut set: HashSet<String> = detail
                                                    .unchecked_paths
                                                    .iter()
                                                    .cloned()
                                                    .collect();
                                                if chk {
                                                    set.remove(full_path);
                                                } else {
                                                    set.insert(full_path.clone());
                                                }
                                                next_unchecked = Some(set.into_iter().collect());
                                            }

                                            let icon_name = if is_image_path(full_path) {
                                                IconName::FileImage
                                            } else if full_path.to_lowercase().ends_with(".pdf") {
                                                IconName::FileText
                                            } else if *is_binary || *is_media {
                                                IconName::FileBinary
                                            } else {
                                                IconName::FileCode
                                            };
                                            ui.icon(icon_name)
                                                .size(14)
                                                .text_color(t.muted_foreground);

                                            ui.text(&row.name).truncate().w_fill();
                                            if *is_sensitive {
                                                let badge_label = if *secret_match_count > 0 {
                                                    let rule = secret_rules
                                                        .first()
                                                        .map(String::as_str)
                                                        .unwrap_or("SECRET");
                                                    format!("密钥 {secret_match_count} · {rule}")
                                                } else {
                                                    "敏感".to_string()
                                                };
                                                ui.row()
                                                    .px(6)
                                                    .py(1)
                                                    .bg(sem.red_bg)
                                                    .border(1, sem.red_border)
                                                    .rounded_sm()
                                                    .children(|ui| {
                                                        ui.text(badge_label)
                                                            .text_sm()
                                                            .font_medium()
                                                            .text_color(sem.red_fg);
                                                    });
                                            }
                                            if *estimated_tokens > 0 {
                                                ui.text(format_tokens(*estimated_tokens))
                                                    .text_sm()
                                                    .muted()
                                                    .tabular_nums(true);
                                            }
                                            ui.text(format_bytes(*size))
                                                .text_sm()
                                                .muted()
                                                .tabular_nums(true);
                                        });
                                    if !box_changed && resp.clicked() {
                                        preview_file_path = Some(full_path.clone());
                                    }
                                }
                            }
                        });
                }
            });

        if let Some(enable_redact) = toggle_redact_to {
            self.busy_count += 1;
            spawn_set_item_redacted(
                Arc::clone(&self.core),
                item.id.clone(),
                enable_redact,
                self.tx.clone(),
                self.waker.clone(),
            );
        }
        if let Some(next) = next_unchecked {
            self.update_unchecked(&item.id, next);
        }
        if let Some(dir) = toggle_collapse_dir {
            if !self.collapsed_dirs.remove(&dir) {
                self.collapsed_dirs.insert(dir);
            }
            self.tree_version = self.tree_version.wrapping_add(1);
        }
        if let Some(path) = preview_file_path {
            self.request_preview(item.id.clone(), path);
        }
    }

    /// 预览区独立圆角卡片（原生只读多行编辑框：支持跨任意多行自由选择、Ctrl+A/C、自动换行与横向滚动一键切换 / 图片缩放）
    pub(crate) fn render_preview_card(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let mut toggle_wrap = false;

        ui.column()
            .fill()
            .bg(sem.card_bg)
            .border(1, t.border)
            .rounded_lg()
            .children(|ui| {
                let Some(p) = self.active_preview.as_ref() else {
                    ui.column().fill().center().p(16).children(|ui| {
                        ui.text("点击上方目录树中的任意文件即可实时预览代码或图片")
                            .text_sm()
                            .muted();
                    });
                    return;
                };

                let is_image = p.is_image;
                let entry_path = p.entry_path.clone();
                let lang = p.lang.clone();
                let truncated = p.truncated;
                let dims = p.image_dims;
                let line_count = p.line_count;

                // Preview card header
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(7)
                    .gap(8)
                    .items_center()
                    .bg(t.surface)
                    .children(|ui| {
                        ui.icon(if is_image {
                            IconName::Image
                        } else {
                            IconName::FileCode
                        })
                        .size(13)
                        .text_color(t.muted_foreground);
                        ui.text(&entry_path)
                            .text_sm()
                            .font_medium()
                            .truncate()
                            .w_fill();

                        if is_image {
                            if let Some((w, h)) = dims {
                                ui.text(format!("{w} × {h}"))
                                    .text_sm()
                                    .muted()
                                    .tabular_nums(true);
                            }
                            if ui
                                .button(if self.image_actual_size {
                                    "适应窗口"
                                } else {
                                    "100% 原图"
                                })
                                .icon(if self.image_actual_size {
                                    IconName::ZoomOut
                                } else {
                                    IconName::ZoomIn
                                })
                                .outline()
                                .small()
                                .clicked()
                            {
                                self.image_actual_size = !self.image_actual_size;
                            }
                        } else {
                            if !lang.is_empty() {
                                ui.badge(&lang);
                            }
                            ui.text(format!("{line_count} 行"))
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                            let wrap_btn = if self.preview_word_wrap {
                                ui.button("自动换行").primary().small().response()
                            } else {
                                ui.button("自动换行").outline().small().response()
                            };
                            ui.tooltip_with(
                                &wrap_btn,
                                "切换自动换行 / 横向滚动（支持跨行拖选与 Ctrl+A 全选复制）",
                            )
                            .align(Align::End);
                            if wrap_btn.clicked() {
                                toggle_wrap = true;
                            }
                        }
                    });
                ui.separator();

                // Preview body
                if is_image {
                    let bmp_opt = self.active_preview.as_ref().and_then(|x| x.bitmap.as_ref());
                    if let Some(bmp) = bmp_opt {
                        let (bw, bh) = bmp.size();
                        let actual = self.image_actual_size;
                        let mut toggle_zoom = false;
                        ui.scroll().both_axes().fill().p(14).children(|ui| {
                            let resp = if actual {
                                ui.image(bmp).size(bw as f32, bh as f32).response()
                            } else {
                                let max_w = (ui.available_width() - 28.0).clamp(160.0, 920.0);
                                let scale = (max_w / (bw.max(1) as f32)).min(1.0);
                                ui.image(bmp)
                                    .size((bw as f32) * scale, (bh as f32) * scale)
                                    .response()
                            };
                            if resp.clicked() {
                                toggle_zoom = true;
                            }
                        });
                        if toggle_zoom {
                            self.image_actual_size = !self.image_actual_size;
                        }
                    } else {
                        ui.column().fill().center().p(16).children(|ui| {
                            ui.text("图片解码失败，原图字节仍无损保留在归档中")
                                .text_sm()
                                .muted();
                        });
                    }
                } else {
                    if truncated {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(5)
                            .bg(t.muted)
                            .children(|ui| {
                                ui.text("预览已截断前 80 KB，完整原始文件无损保留在归档中")
                                    .text_sm()
                                    .muted();
                            });
                        ui.separator();
                    }

                    let word_wrap = self.preview_word_wrap;
                    if let Some(preview_mut) = self.active_preview.as_mut() {
                        ui.column().fill().p(6).children(|ui| {
                            let mut area = ui
                                .textarea(&mut preview_mut.text)
                                .read_only()
                                .mono()
                                .unframed()
                                .w_fill()
                                .h_fill();
                            if !word_wrap {
                                area = area.no_wrap();
                            }
                            let resp = area.response();
                            if resp.focused() {
                                *any_input_focused = true;
                            }
                        });
                    }
                }
            });

        if toggle_wrap {
            self.preview_word_wrap = !self.preview_word_wrap;
            self.save_settings_async(false);
        }
    }
}
