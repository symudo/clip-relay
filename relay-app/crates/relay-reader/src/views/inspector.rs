use crate::state::{ArchiveTreeStats, ClipRelayReaderApp};
use crate::theme::MacPalette;
use crate::widgets::{kind_tile_colors, tinted_tile};
use cpui::{Align, FileDialog, IconName, Ui};
use relay_core::protocol::{
    format_bytes, is_image_path, sanitize_suggested_filename, ArchiveEntryMeta,
};
use relay_core::storage::{ItemKind, RelayItemSummary};
use relay_ui_common::tree::{toggle_dir_unchecked, CheckState, FlatTreeRow, FlatTreeRowKind};
use relay_ui_common::{format_short_time, kind_icon, kind_label};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Default)]
struct InspectorActions {
    do_copy_native: bool,
    do_save_dialog: bool,
    preview_entry_req: Option<String>,
    next_unchecked: Option<Vec<String>>,
    toggle_redact_to: Option<bool>,
    toggle_override_to: Option<bool>,
    toggle_collapse_dir: Option<String>,
    toggle_wrap: bool,
    toggle_tag_filter: Option<String>,
}

struct ArchiveTreeRenderContext<'a> {
    pal: &'a MacPalette,
    theme: &'a cpui::Theme,
    item_id: &'a str,
    manifest: &'a [ArchiveEntryMeta],
    tree_filter: &'a str,
    active_entry: Option<&'a str>,
}

impl ClipRelayReaderApp {
    pub(crate) fn render_inspector_card(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);

        let selected_item = self
            .selected_id
            .as_deref()
            .and_then(|id| self.items.iter().find(|it| it.id == id))
            .cloned();

        let Some(item) = selected_item else {
            ui.column()
                .fill()
                .center()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .gap(6)
                .children(|ui| {
                    ui.text("选择左侧条目以只读预览详情").font_medium().muted();
                    ui.text("可查看目录树、预览代码与图片、临时勾滤后直发浏览器 AI 或复制")
                        .text_sm()
                        .muted();
                });
            return;
        };

        if !self.detail_cache.contains_key(&item.id)
            && self.detail_loading_id.as_deref() != Some(item.id.as_str())
        {
            self.load_item_detail_async(item.id.clone());
        }

        let mut actions = InspectorActions::default();

        ui.column()
            .fill()
            .rounded_lg()
            .bg(pal.card_bg)
            .border(1, pal.card_border)
            .children(|ui| {
                self.render_inspector_header(ui, &pal, &item, &mut actions);
                ui.separator();

                if item.kind == ItemKind::Text {
                    self.render_inspector_plain_text_banner(ui, &pal, &item, &mut actions);
                }

                if matches!(item.kind, ItemKind::Archive | ItemKind::Code) {
                    self.render_inspector_archive_tree(
                        ui,
                        &pal,
                        &t,
                        &item,
                        any_input_focused,
                        &mut actions,
                    );
                }

                self.render_inspector_preview_pane(ui, &pal, &item.id, &mut actions.toggle_wrap);
            });

        if actions.toggle_wrap {
            self.preview_word_wrap = !self.preview_word_wrap;
            self.save_config();
        }
        if let Some(tag) = actions.toggle_tag_filter {
            if self.selected_tag.as_deref() == Some(tag.as_str()) {
                self.selected_tag = None;
            } else {
                self.selected_tag = Some(tag);
            }
            if self.nav.is_item_view() {
                let filtered = self.filtered_items();
                if let Some(&first_idx) = filtered.first() {
                    let id = self.items[first_idx].id.clone();
                    if self.selected_id.as_deref() != Some(id.as_str()) {
                        self.select_item(id);
                    }
                }
            }
        }
        if let Some(dir) = actions.toggle_collapse_dir {
            if !self.collapsed_dirs.remove(&dir) {
                self.collapsed_dirs.insert(dir);
            }
            self.tree_version = self.tree_version.wrapping_add(1);
        }
        if let Some(nu) = actions.next_unchecked {
            self.apply_temp_unchecked_override(&item.id, nu);
        }
        if let Some(enable_redact) = actions.toggle_redact_to {
            self.apply_redaction_toggle(&item.id, item.kind, enable_redact);
            if enable_redact {
                self.push_toast(
                    "已开启出站脱敏（仅作用于预览与导出，不修改本地数据库）",
                    false,
                );
            } else {
                self.push_toast("已撤销脱敏，恢复原始内容", false);
            }
            self.load_item_detail_async(item.id.clone());
        }
        if let Some(allow_original) = actions.toggle_override_to {
            self.apply_plain_text_override_toggle(&item.id, allow_original);
            if allow_original {
                self.push_toast(
                    "已临时放行原样导出（仅本次会话生效，重启后恢复默认拦截，不修改数据库）",
                    false,
                );
            } else {
                self.push_toast("已恢复敏感密钥默认拦截", false);
            }
            self.load_item_detail_async(item.id.clone());
        }
        if let Some(ep) = actions.preview_entry_req {
            self.load_preview_async(item.id.clone(), ep);
        }
        if actions.do_copy_native {
            self.trigger_copy_native(item.id.clone());
        }
        if actions.do_save_dialog {
            let suggested = sanitize_suggested_filename(&item.title, item.kind == ItemKind::Text);
            self.pending_save_item_id = Some(item.id.clone());
            ui.show_file_dialog(
                "save-item",
                FileDialog::save_file()
                    .title("另存为本地文件")
                    .file_name(&suggested),
            );
        }
    }

    fn render_inspector_header(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        item: &RelayItemSummary,
        actions: &mut InspectorActions,
    ) {
        let t = ui.theme();
        ui.column().w_fill().px(16).py(12).gap(8).children(|ui| {
            ui.row()
                .w_fill()
                .gap(10)
                .items_center()
                .children(|ui| {
                    let (tbg, tfg) = kind_tile_colors(item.kind, pal);
                    tinted_tile(ui, kind_icon(item.kind), tbg, tfg);
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text(&item.title)
                            .text_size(t.font_size_heading)
                            .font_semibold()
                            .truncate();
                        ui.text(format!(
                            "{} · {} · {} 文件 / {} 媒体 · 更新于 {}",
                            kind_label(item.kind),
                            format_bytes(item.raw_size),
                            item.file_count,
                            item.media_count,
                            format_short_time(item.updated_at)
                        ))
                        .text_sm()
                        .muted();
                    });
                    if matches!(item.kind, ItemKind::Text | ItemKind::Image)
                        && ui.button("原生复制").icon(IconName::Copy).outline().small().clicked()
                    {
                        actions.do_copy_native = true;
                    }
                    if ui.button("另存为").icon(IconName::Save).outline().small().clicked() {
                        actions.do_save_dialog = true;
                    }
                });

            if !item.tags.is_empty() {
                ui.row()
                    .flex_wrap()
                    .w_fill()
                    .gap(6)
                    .items_center()
                    .children(|ui| {
                        ui.icon(IconName::Tag)
                            .size(12)
                            .text_color(t.muted_foreground);
                        for tag in &item.tags {
                            let is_active =
                                self.selected_tag.as_deref() == Some(tag.as_str());
                            let (_, badge_resp) = ui
                                .row()
                                .px(7)
                                .py(2)
                                .rounded_sm()
                                .bg(if is_active { t.accent } else { pal.tile_gray_bg })
                                .border(1, if is_active { t.accent } else { pal.card_border })
                                .hover(|s| {
                                    if is_active {
                                        s.bg(t.accent_hover).border(1, t.accent_hover)
                                    } else {
                                        s.bg(pal.btn_hover_bg)
                                            .border(1, pal.btn_hover_border)
                                    }
                                })
                                .children_with_response(|ui| {
                                    ui.text(format!("#{tag}"))
                                        .text_sm()
                                        .font_medium()
                                        .text_color(if is_active {
                                            t.accent_foreground
                                        } else {
                                            pal.tile_gray_fg
                                        });
                                });
                            ui.tooltip_with(&badge_resp, format!("点击按标签 #{tag} 筛选"))
                                .align(Align::Start);
                            if badge_resp.clicked() {
                                actions.toggle_tag_filter = Some(tag.clone());
                            }
                        }
                    });
            }
        });
    }

    fn render_inspector_plain_text_banner(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        item: &RelayItemSummary,
        actions: &mut InspectorActions,
    ) {
        let is_redacted = self.redacted_items.contains(&item.id);
        let is_overridden = self.plain_text_override_items.contains(&item.id);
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
            ui.row()
                .w_fill()
                .px(12)
                .py(7)
                .gap(8)
                .items_center()
                .bg(pal.pill_ok_bg)
                .children(|ui| {
                    ui.icon(IconName::ShieldCheck)
                        .size(14)
                        .text_color(pal.pill_ok_fg);
                    ui.text("已开启出站脱敏：预览、发送至浏览器、复制与另存为均自动替换为 [REDACTED:RULE]")
                        .text_sm()
                        .font_medium()
                        .text_color(pal.pill_ok_fg)
                        .truncate()
                        .w_fill();
                    if ui.button("撤销脱敏").outline().small().clicked() {
                        actions.toggle_redact_to = Some(false);
                    }
                });
            ui.separator();
        } else if is_overridden {
            ui.row()
                .w_fill()
                .px(12)
                .py(7)
                .gap(8)
                .items_center()
                .bg(pal.pill_warn_bg)
                .children(|ui| {
                    ui.icon(IconName::Unlock)
                        .size(14)
                        .text_color(pal.pill_warn_fg);
                    ui.text("已临时放行原样导出（仅本次会话生效，重启后自动恢复默认拦截）")
                        .text_sm()
                        .font_medium()
                        .text_color(pal.pill_warn_fg)
                        .truncate()
                        .w_fill();
                    if ui.button("一键脱敏").outline().small().clicked() {
                        actions.toggle_redact_to = Some(true);
                    }
                    if ui.button("恢复拦截").outline().small().clicked() {
                        actions.toggle_override_to = Some(false);
                    }
                });
            ui.separator();
        } else if text_secret_info.is_some() || item.plain_text_secret_excluded {
            let banner_text = if let Some((secret_count, rules)) = text_secret_info {
                let rules_label = rules.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                format!(
                    "检测到 {secret_count} 处敏感密钥（{rules_label}），发送前建议一键脱敏；如为误报可临时放行"
                )
            } else {
                "检测到敏感密钥并已默认拦截，发送前建议一键脱敏；如为误报可临时放行".to_string()
            };
            ui.row()
                .w_fill()
                .px(12)
                .py(7)
                .gap(8)
                .items_center()
                .bg(pal.pill_danger_bg)
                .children(|ui| {
                    ui.icon(IconName::Shield)
                        .size(14)
                        .text_color(pal.pill_danger_fg);
                    ui.text(banner_text)
                        .text_sm()
                        .font_medium()
                        .text_color(pal.pill_danger_fg)
                        .truncate()
                        .w_fill();
                    if ui.button("一键脱敏").outline().small().clicked() {
                        actions.toggle_redact_to = Some(true);
                    }
                    if item.plain_text_secret_excluded {
                        let allow_btn = ui.button("允许原样导出").ghost().small().response();
                        ui.tooltip_with(
                            &allow_btn,
                            "误报放行：仅本次会话允许原样发送/复制/另存为，不修改本地数据库",
                        )
                        .align(Align::End);
                        if allow_btn.clicked() {
                            actions.toggle_override_to = Some(true);
                        }
                    }
                });
            ui.separator();
        }
    }
}

impl ClipRelayReaderApp {
    fn render_inspector_archive_tree(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        t: &cpui::Theme,
        item: &RelayItemSummary,
        any_input_focused: &mut bool,
        actions: &mut InspectorActions,
    ) {
        let Some(detail) = self.detail_cache.get(&item.id).map(Arc::clone) else {
            return;
        };
        let is_redacted = self.redacted_items.contains(&item.id);
        self.ensure_tree_cache_for(&item.id, &detail);
        let ArchiveTreeStats {
            total_files,
            checked_total,
            secret_match_total,
        } = self.cached_tree_stats;
        ui.column().w_fill().h(200).children(|ui| {
            ui.row()
                .w_fill()
                .px(12)
                .py(6)
                .gap(8)
                .items_center()
                .bg(pal.canvas_bg)
                .children(|ui| {
                    let tf_resp = ui
                        .text_input(&mut self.tree_filter)
                        .placeholder("筛选归档内路径…（仅临时过滤导出，不修改数据库）")
                        .icon(IconName::Filter)
                        .clearable()
                        .small()
                        .w_fill()
                        .response();
                    if tf_resp.focused() {
                        *any_input_focused = true;
                    }
                    ui.text(format!("{checked_total}/{total_files}"))
                        .text_sm()
                        .muted()
                        .tabular_nums(true);
                    if ui.button("全选").ghost().small().clicked() {
                        actions.next_unchecked = Some(Vec::new());
                    }
                    if is_redacted {
                        if ui.button("已脱敏 · 撤销").outline().small().clicked() {
                            actions.toggle_redact_to = Some(false);
                        }
                    } else if secret_match_total > 0
                        && ui
                            .button(format!("一键脱敏 ({secret_match_total})"))
                            .outline()
                            .small()
                            .clicked()
                    {
                        actions.toggle_redact_to = Some(true);
                    }
                    if ui.button("排除敏感").ghost().small().clicked() {
                        let mut set: HashSet<String> = self
                            .effective_unchecked_for(&item.id)
                            .into_iter()
                            .collect();
                        for m in &detail.manifest {
                            if m.is_sensitive {
                                set.insert(m.path.clone());
                            }
                        }
                        let mut v: Vec<String> = set.into_iter().collect();
                        v.sort();
                        actions.next_unchecked = Some(v);
                    }
                });
            ui.separator();

            if self.cached_tree_rows.is_empty() {
                ui.column().fill().center().children(|ui| {
                    ui.text("无匹配文件").text_sm().muted();
                });
            } else {
                let active_entry = self
                    .active_preview
                    .as_ref()
                    .filter(|p| p.item_id == item.id)
                    .map(|p| p.entry_path.as_str());
                let tree_ctx = ArchiveTreeRenderContext {
                    pal,
                    theme: t,
                    item_id: &item.id,
                    manifest: &detail.manifest,
                    tree_filter: &self.tree_filter,
                    active_entry,
                };
                ui.list(self.cached_tree_rows.len())
                    .row_height(26.0)
                    .fill()
                    .show(|ui, idx| {
                        self.render_inspector_tree_row(
                            ui,
                            &tree_ctx,
                            &self.cached_tree_rows[idx],
                            actions,
                        );
                    });
            }
        });
        ui.separator();
    }

    fn render_inspector_tree_row(
        &self,
        ui: &mut Ui<'_>,
        ctx: &ArchiveTreeRenderContext<'_>,
        row: &FlatTreeRow,
        actions: &mut InspectorActions,
    ) {
        let pal = ctx.pal;
        let t = ctx.theme;
        let indent = 10.0 + (row.depth as f32) * 14.0;
        match &row.kind {
            FlatTreeRowKind::Dir {
                full_path,
                collapsed,
                checked_count,
                total_count,
                check_state,
                ..
            } => {
                let mut chk = *check_state == CheckState::All;
                let (_, resp) = ui
                    .row()
                    .w_fill()
                    .h(26)
                    .pl(indent)
                    .pr(10)
                    .gap(6)
                    .items_center()
                    .bg(pal.card_bg)
                    .hover(|s| s.bg(pal.row_hover_bg))
                    .children_with_response(|ui| {
                        ui.icon(if *collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(12)
                        .text_color(t.muted_foreground);
                        if ui.checkbox(&mut chk, "").changed() {
                            let cur_unchecked = self.effective_unchecked_for(ctx.item_id);
                            actions.next_unchecked = Some(toggle_dir_unchecked(
                                ctx.manifest,
                                &cur_unchecked,
                                full_path,
                                chk,
                                ctx.tree_filter,
                            ));
                        }
                        ui.icon(if *collapsed {
                            IconName::Folder
                        } else {
                            IconName::FolderOpen
                        })
                        .size(13)
                        .text_color(pal.tile_blue_fg);
                        ui.text(&row.name).text_sm().font_medium();
                        ui.spacer();
                        ui.text(format!("{checked_count}/{total_count}"))
                            .text_sm()
                            .muted();
                    });
                if resp.clicked() {
                    actions.toggle_collapse_dir = Some(full_path.clone());
                }
            }
            FlatTreeRowKind::File {
                full_path,
                size,
                checked,
                is_binary,
                is_media,
                is_sensitive,
                secret_match_count,
                secret_rules,
                ..
            } => {
                let mut chk = *checked;
                let active_file = ctx.active_entry == Some(full_path.as_str());
                let (_, resp) = ui
                    .row()
                    .w_fill()
                    .h(26)
                    .pl(indent + 16.0)
                    .pr(10)
                    .gap(6)
                    .items_center()
                    .bg(if active_file {
                        pal.nav_active_bg
                    } else {
                        pal.card_bg
                    })
                    .hover(|s| {
                        if active_file {
                            s.bg(pal.nav_active_bg)
                        } else {
                            s.bg(pal.row_hover_bg)
                        }
                    })
                    .children_with_response(|ui| {
                        if ui.checkbox(&mut chk, "").changed() {
                            let mut set: HashSet<String> = self
                                .effective_unchecked_for(ctx.item_id)
                                .into_iter()
                                .collect();
                            if chk {
                                set.remove(full_path);
                            } else {
                                set.insert(full_path.clone());
                            }
                            let mut v: Vec<String> = set.into_iter().collect();
                            v.sort();
                            actions.next_unchecked = Some(v);
                        }
                        let fic = if *is_media || is_image_path(full_path) {
                            IconName::FileImage
                        } else if *is_binary {
                            IconName::FileBinary
                        } else {
                            IconName::FileCode
                        };
                        ui.icon(fic).size(13).text_color(t.muted_foreground);
                        ui.text(&row.name)
                            .text_sm()
                            .truncate()
                            .text_color(if *is_sensitive {
                                pal.pill_warn_fg
                            } else if active_file {
                                pal.nav_active_fg
                            } else {
                                t.foreground
                            });
                        ui.spacer();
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
                                .px(5)
                                .py(1)
                                .bg(pal.pill_danger_bg)
                                .border(1, pal.pill_danger_border)
                                .rounded_sm()
                                .children(|ui| {
                                    ui.text(&badge_label)
                                        .text_sm()
                                        .text_color(pal.pill_danger_fg);
                                });
                        }
                        ui.text(format_bytes(*size)).text_sm().muted();
                    });
                if resp.clicked() {
                    actions.preview_entry_req = Some(full_path.clone());
                }
            }
        }
    }

    fn render_inspector_preview_pane(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        item_id: &str,
        toggle_wrap: &mut bool,
    ) {
        let Some(prev) = &self.active_preview else {
            ui.column().fill().center().p(20).children(|ui| {
                ui.text("正在只读加载预览…").text_sm().muted();
            });
            return;
        };
        if prev.item_id != item_id {
            return;
        }
        let is_img = prev.is_image;
        let is_bin = prev.is_binary;
        let truncated = prev.truncated;
        let entry_path = prev.entry_path.clone();
        let lang = prev.lang.clone();
        let mime = prev.mime.clone();
        let byte_len = prev.byte_len;
        let text_owned = prev.text.clone();
        let line_count = if text_owned.is_empty() {
            0
        } else {
            text_owned.lines().count()
        };

        ui.row()
            .w_fill()
            .px(14)
            .py(6)
            .gap(8)
            .items_center()
            .bg(pal.canvas_bg)
            .children(|ui| {
                ui.text(&entry_path).text_sm().font_medium().truncate();
                ui.spacer();
                if is_img {
                    if ui
                        .button(if self.image_actual_size {
                            "适应窗口"
                        } else {
                            "1:1 原尺寸"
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
                } else if !is_bin {
                    if !lang.is_empty() {
                        ui.badge(&lang);
                    }
                    ui.text(format!("{line_count} 行")).text_sm().muted();
                    let wb = if self.preview_word_wrap {
                        ui.button("自动换行").primary().small()
                    } else {
                        ui.button("自动换行").outline().small()
                    };
                    if wb.clicked() {
                        *toggle_wrap = true;
                    }
                }
            });
        ui.separator();

        if is_img {
            if let Some(bmp) = &prev.bitmap {
                let (bw, bh) = bmp.size();
                let actual = self.image_actual_size;
                ui.scroll().both_axes().fill().p(14).children(|ui| {
                    if actual {
                        ui.image(bmp).size(bw as f32, bh as f32);
                    } else {
                        let max_w = (ui.available_width() - 28.0).clamp(160.0, 860.0);
                        let scale = (max_w / (bw.max(1) as f32)).min(1.0);
                        ui.image(bmp).size((bw as f32) * scale, (bh as f32) * scale);
                    }
                });
            } else {
                ui.column().fill().center().p(16).children(|ui| {
                    ui.text("图片解码失败，原始字节仍完整保留").text_sm().muted();
                });
            }
        } else if is_bin {
            ui.column().fill().center().p(20).gap(6).children(|ui| {
                ui.text("二进制文件（无损保留）").font_medium();
                ui.text(format!("{mime} · {}", format_bytes(byte_len)))
                    .text_sm()
                    .muted();
            });
        } else {
            if truncated {
                ui.row()
                    .w_fill()
                    .px(14)
                    .py(4)
                    .bg(pal.pill_warn_bg)
                    .border(1, pal.pill_warn_border)
                    .children(|ui| {
                        ui.text("预览已截断前 80 KB；发送或复制时始终导出完整无损内容")
                            .text_sm()
                            .text_color(pal.pill_warn_fg);
                    });
            }
            if self.preview_word_wrap {
                ui.scroll().fill().p(14).children(|ui| {
                    ui.text(&text_owned)
                        .mono()
                        .text_sm()
                        .selectable()
                        .w_fill();
                });
            } else {
                ui.scroll().both_axes().fill().p(14).children(|ui| {
                    ui.text(&text_owned).mono().text_sm().selectable();
                });
            }
        }
    }
}
