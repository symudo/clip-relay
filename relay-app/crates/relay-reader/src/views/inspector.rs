use crate::state::ClipRelayReaderApp;
use crate::theme::MacPalette;
use crate::widgets::{kind_tile_colors, tinted_tile};
use cpui::{Align, FileDialog, IconName, Ui};
use relay_core::protocol::{
    format_bytes, is_image_path, sanitize_suggested_filename, ArchiveEntryMeta,
};
use relay_core::storage::{ItemKind, RelayItemSummary};
use relay_ui_common::tree::{
    build_flat_tree_rows, toggle_dir_unchecked, CheckState, FlatTreeRow, FlatTreeRowKind,
};
use relay_ui_common::{format_short_time, kind_icon, kind_label};
use std::collections::HashSet;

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

        let mut do_copy_native = false;
        let mut do_save_dialog = false;
        let mut preview_entry_req: Option<String> = None;
        let mut next_unchecked: Option<Vec<String>> = None;
        let mut toggle_redact_to: Option<bool> = None;
        let mut toggle_override_to: Option<bool> = None;
        let mut toggle_collapse_dir: Option<String> = None;
        let mut toggle_wrap = false;

        ui.column()
            .fill()
            .rounded_lg()
            .bg(pal.card_bg)
            .border(1, pal.card_border)
            .children(|ui| {
                Self::render_inspector_header(
                    ui,
                    &pal,
                    t.font_size_heading,
                    &item,
                    &mut do_copy_native,
                    &mut do_save_dialog,
                );
                ui.separator();

                if item.kind == ItemKind::Text {
                    self.render_inspector_plain_text_banner(
                        ui,
                        &pal,
                        &item,
                        &mut toggle_redact_to,
                        &mut toggle_override_to,
                    );
                }

                if matches!(item.kind, ItemKind::Archive | ItemKind::Code) {
                    self.render_inspector_archive_tree(
                        ui,
                        &pal,
                        &t,
                        &item,
                        any_input_focused,
                        &mut next_unchecked,
                        &mut toggle_redact_to,
                        &mut toggle_collapse_dir,
                        &mut preview_entry_req,
                    );
                }

                self.render_inspector_preview_pane(ui, &pal, &item.id, &mut toggle_wrap);
            });

        if toggle_wrap {
            self.preview_word_wrap = !self.preview_word_wrap;
            self.save_config();
        }
        if let Some(dir) = toggle_collapse_dir {
            if !self.collapsed_dirs.remove(&dir) {
                self.collapsed_dirs.insert(dir);
            }
            self.tree_version = self.tree_version.wrapping_add(1);
        }
        if let Some(nu) = next_unchecked {
            self.apply_temp_unchecked_override(&item.id, nu);
        }
        if let Some(enable_redact) = toggle_redact_to {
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
        if let Some(allow_original) = toggle_override_to {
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
        if let Some(ep) = preview_entry_req {
            self.load_preview_async(item.id.clone(), ep);
        }
        if do_copy_native {
            self.trigger_copy_native(item.id.clone());
        }
        if do_save_dialog {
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
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        heading_size: f32,
        item: &RelayItemSummary,
        do_copy_native: &mut bool,
        do_save_dialog: &mut bool,
    ) {
        ui.row()
            .w_fill()
            .px(16)
            .py(12)
            .gap(10)
            .items_center()
            .children(|ui| {
                let (tbg, tfg) = kind_tile_colors(item.kind, pal);
                tinted_tile(ui, kind_icon(item.kind), tbg, tfg);
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(&item.title)
                        .text_size(heading_size)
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
                    *do_copy_native = true;
                }
                if ui.button("另存为").icon(IconName::Save).outline().small().clicked() {
                    *do_save_dialog = true;
                }
            });
    }

    fn render_inspector_plain_text_banner(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        item: &RelayItemSummary,
        toggle_redact_to: &mut Option<bool>,
        toggle_override_to: &mut Option<bool>,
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
                        *toggle_redact_to = Some(false);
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
                        *toggle_redact_to = Some(true);
                    }
                    if ui.button("恢复拦截").outline().small().clicked() {
                        *toggle_override_to = Some(false);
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
                        *toggle_redact_to = Some(true);
                    }
                    if item.plain_text_secret_excluded {
                        let allow_btn = ui.button("允许原样导出").ghost().small().response();
                        ui.tooltip_with(
                            &allow_btn,
                            "误报放行：仅本次会话允许原样发送/复制/另存为，不修改本地数据库",
                        )
                        .align(Align::End);
                        if allow_btn.clicked() {
                            *toggle_override_to = Some(true);
                        }
                    }
                });
            ui.separator();
        }
    }
}

impl ClipRelayReaderApp {
    #[allow(clippy::too_many_arguments)]
    fn render_inspector_archive_tree(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        t: &cpui::Theme,
        item: &RelayItemSummary,
        any_input_focused: &mut bool,
        next_unchecked: &mut Option<Vec<String>>,
        toggle_redact_to: &mut Option<bool>,
        toggle_collapse_dir: &mut Option<String>,
        preview_entry_req: &mut Option<String>,
    ) {
        let Some(detail) = self.detail_cache.get(&item.id).cloned() else {
            return;
        };
        let is_redacted = self.redacted_items.contains(&item.id);
        let secret_match_total: usize = detail.manifest.iter().map(|m| m.secret_match_count).sum();
        let cur_unchecked = self.effective_unchecked_for(&item.id);
        let sig = (item.id.clone(), self.tree_filter.clone(), self.tree_version);
        if self.tree_cache_sig != sig {
            self.cached_tree_rows = build_flat_tree_rows(
                &detail.manifest,
                &cur_unchecked,
                &self.collapsed_dirs,
                &self.tree_filter,
            );
            self.tree_cache_sig = sig;
        }

        let checked_total = detail.manifest.len().saturating_sub(cur_unchecked.len());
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
                    ui.text(format!("{checked_total}/{}", detail.manifest.len()))
                        .text_sm()
                        .muted()
                        .tabular_nums(true);
                    if ui.button("全选").ghost().small().clicked() {
                        *next_unchecked = Some(Vec::new());
                    }
                    if is_redacted {
                        if ui.button("已脱敏 · 撤销").outline().small().clicked() {
                            *toggle_redact_to = Some(false);
                        }
                    } else if secret_match_total > 0
                        && ui
                            .button(format!("一键脱敏 ({secret_match_total})"))
                            .outline()
                            .small()
                            .clicked()
                    {
                        *toggle_redact_to = Some(true);
                    }
                    if ui.button("排除敏感").ghost().small().clicked() {
                        let mut set: HashSet<String> = cur_unchecked.iter().cloned().collect();
                        for m in &detail.manifest {
                            if m.is_sensitive {
                                set.insert(m.path.clone());
                            }
                        }
                        let mut v: Vec<String> = set.into_iter().collect();
                        v.sort();
                        *next_unchecked = Some(v);
                    }
                });
            ui.separator();

            let rows = &self.cached_tree_rows;
            if rows.is_empty() {
                ui.column().fill().center().children(|ui| {
                    ui.text("无匹配文件").text_sm().muted();
                });
            } else {
                let active_entry = self
                    .active_preview
                    .as_ref()
                    .filter(|p| p.item_id == item.id)
                    .map(|p| p.entry_path.as_str());
                ui.list(rows.len())
                    .row_height(26.0)
                    .fill()
                    .show(|ui, idx| {
                        Self::render_inspector_tree_row(
                            ui,
                            pal,
                            t,
                            &rows[idx],
                            &detail.manifest,
                            &cur_unchecked,
                            &self.tree_filter,
                            active_entry,
                            next_unchecked,
                            toggle_collapse_dir,
                            preview_entry_req,
                        );
                    });
            }
        });
        ui.separator();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inspector_tree_row(
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        t: &cpui::Theme,
        row: &FlatTreeRow,
        manifest: &[ArchiveEntryMeta],
        cur_unchecked: &[String],
        tree_filter: &str,
        active_entry: Option<&str>,
        next_unchecked: &mut Option<Vec<String>>,
        toggle_collapse_dir: &mut Option<String>,
        preview_entry_req: &mut Option<String>,
    ) {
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
                            *next_unchecked = Some(toggle_dir_unchecked(
                                manifest,
                                cur_unchecked,
                                full_path,
                                chk,
                                tree_filter,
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
                    *toggle_collapse_dir = Some(full_path.clone());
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
                let active_file = active_entry == Some(full_path.as_str());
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
                            let mut set: HashSet<String> = cur_unchecked.iter().cloned().collect();
                            if chk {
                                set.remove(full_path);
                            } else {
                                set.insert(full_path.clone());
                            }
                            let mut v: Vec<String> = set.into_iter().collect();
                            v.sort();
                            *next_unchecked = Some(v);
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
                    *preview_entry_req = Some(full_path.clone());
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
