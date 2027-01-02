use crate::filter::FilterKind;
use crate::theme::SemanticPalette;
use crate::worker::spawn_copy_part;
use crate::ClipRelayApp;
use cpui::{Align, IconName, Style, Ui};
use relay_core::protocol::{format_bytes, format_tokens};
use relay_ui_common::{format_short_time, kind_icon, kind_label, PendingToast};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl ClipRelayApp {
    /// 左侧中转队列栏（搜索 + 6 项带计数快捷筛选 + 多选横幅 + 卡片式队列 + 底脚自动捕获/清未置顶）
    pub(crate) fn render_sidebar(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        self.ensure_filtered_cache();
        let counts = self.cached_filter_counts;
        let filtered_len = self.cached_filtered_indices.len();

        ui.column()
            .fill()
            .bg(sem.sidebar_bg)
            .children(|ui| {
                // Top search + 6-way segmented filter grid + combo banner
                ui.column().w_fill().p(10).gap(8).children(|ui| {
                    let search_resp = ui
                        .text_input(&mut self.search_query)
                        .placeholder("搜索队列条目或归档路径… (Ctrl+F)")
                        .icon(IconName::Search)
                        .clearable()
                        .small()
                        .w_fill()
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

                    // 6-item quick filter bar with live counts (same-hue alpha prevents dark flash on hover!)
                    let mut picked_filter: Option<FilterKind> = None;
                    ui.grid_cols(3)
                        .w_fill()
                        .p(3)
                        .gap(3)
                        .bg(t.muted)
                        .rounded_md()
                        .children(|ui| {
                            for (i, fk) in FilterKind::ALL.iter().copied().enumerate() {
                                let active = self.filter_kind == fk;
                                let cnt = counts[i];
                                let bg = if active {
                                    t.background
                                } else {
                                    t.background.alpha(0.0)
                                };
                                let border = if active {
                                    t.border
                                } else {
                                    t.border.alpha(0.0)
                                };
                                let fg = if active {
                                    t.foreground
                                } else {
                                    t.muted_foreground
                                };
                                let (_, resp) = ui
                                    .row()
                                    .w_fill()
                                    .h(28)
                                    .px(6)
                                    .gap(4)
                                    .center()
                                    .bg(bg)
                                    .border(1, border)
                                    .rounded_sm()
                                    .hover(|s| {
                                        if active {
                                            s
                                        } else {
                                            s.bg(t.background.alpha(0.65))
                                        }
                                    })
                                    .children_with_response(|ui| {
                                        ui.text(fk.label())
                                            .text_sm()
                                            .font_medium()
                                            .text_color(fg);
                                        ui.text(format!("{cnt}"))
                                            .text_sm()
                                            .text_color(t.muted_foreground)
                                            .tabular_nums(true);
                                    });
                                if resp.clicked() && !active {
                                    picked_filter = Some(fk);
                                }
                            }
                        });
                    if let Some(fk) = picked_filter {
                        self.filter_kind = fk;
                        self.save_settings_async(false);
                    }

                    // Tag filter chips below the six-way FilterKind bar
                    if !self.cached_tag_counts.is_empty() {
                        let tag_counts = self.cached_tag_counts.clone();
                        let active_tag = self.selected_tag.clone();
                        let mut next_tag_action: Option<Option<String>> = None;
                        ui.row()
                            .flex_wrap()
                            .w_fill()
                            .gap(4)
                            .items_center()
                            .children(|ui| {
                                for (tag, cnt) in &tag_counts {
                                    let is_active = active_tag.as_deref() == Some(tag.as_str());
                                    let bg = if is_active { t.accent } else { t.surface };
                                    let border = if is_active { t.accent } else { t.border };
                                    let fg = if is_active {
                                        t.accent_foreground
                                    } else {
                                        t.foreground
                                    };
                                    let cnt_fg = if is_active {
                                        t.accent_foreground
                                    } else {
                                        t.muted_foreground
                                    };
                                    let (_, chip_resp) = ui
                                        .row()
                                        .px(7)
                                        .py(3)
                                        .gap(4)
                                        .items_center()
                                        .bg(bg)
                                        .border(1, border)
                                        .rounded_sm()
                                        .hover(|s| {
                                            if is_active {
                                                s.bg(t.accent_hover).border(1, t.accent_hover)
                                            } else {
                                                s.bg(sem.btn_hover_bg)
                                                    .border(1, sem.btn_hover_border)
                                            }
                                        })
                                        .children_with_response(|ui| {
                                            ui.text(format!("#{tag}"))
                                                .text_sm()
                                                .font_medium()
                                                .text_color(fg);
                                            ui.text(format!("{cnt}"))
                                                .text_sm()
                                                .text_color(cnt_fg)
                                                .tabular_nums(true);
                                        });
                                    if chip_resp.clicked() {
                                        if is_active {
                                            next_tag_action = Some(None);
                                        } else {
                                            next_tag_action = Some(Some(tag.clone()));
                                        }
                                    }
                                }
                            });
                        if let Some(next_tag) = next_tag_action {
                            self.selected_tag = next_tag;
                        }
                    }

                    // High-contrast multi-select combo banner
                    if !self.checked_ids.is_empty() {
                        let count = self.checked_ids.len();
                        let mut clear_checked = false;
                        ui.row()
                            .w_fill()
                            .px(10)
                            .py(6)
                            .gap(6)
                            .items_center()
                            .justify_between()
                            .bg(t.accent)
                            .rounded_md()
                            .children(|ui| {
                                ui.text(format!("已勾选 {count} 项组合打包"))
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.accent_foreground);
                                let (_, clear_resp) = ui
                                    .row()
                                    .px(8)
                                    .py(3)
                                    .bg(t.accent)
                                    .rounded_sm()
                                    .hover(|s| s.bg(t.accent_hover))
                                    .children_with_response(|ui| {
                                        ui.text("取消多选")
                                            .text_sm()
                                            .text_color(t.accent_foreground);
                                    });
                                if clear_resp.clicked() {
                                    clear_checked = true;
                                }
                            });
                        if clear_checked {
                            self.checked_ids.clear();
                        }
                    }
                });
                ui.separator();

                // Virtualized queue list
                if filtered_len == 0 {
                    ui.column().fill().center().p(20).gap(10).children(|ui| {
                        ui.row()
                            .size(44, 44)
                            .center()
                            .bg(t.muted)
                            .border(1, t.border)
                            .rounded_lg()
                            .children(|ui| {
                                ui.icon(if self.items.is_empty() {
                                    IconName::Upload
                                } else {
                                    IconName::Search
                                })
                                .size(20)
                                .text_color(t.foreground);
                            });
                        ui.text(if self.items.is_empty() {
                            "中转队列为空"
                        } else {
                            "无匹配条目"
                        })
                        .font_semibold();
                        ui.text(if self.items.is_empty() {
                            "按 Ctrl+V 粘贴剪贴板，或直接拖入项目文件夹 / 图片 / PDF"
                        } else {
                            "试试切换上方筛选分类或清空搜索词"
                        })
                        .text_sm()
                        .muted();
                    });
                } else {
                    let mut action_select: Option<String> = None;
                    let mut action_export: Option<String> = None;
                    let mut action_toggle_check: Option<String> = None;
                    let mut action_pin: Option<String> = None;
                    let mut action_delete: Option<String> = None;

                    let list_resp = ui
                        .list(filtered_len)
                        .row_height(74.0)
                        .fill()
                        .show(|ui, row_idx| {
                            let item_idx = self.cached_filtered_indices[row_idx];
                            let item = &self.items[item_idx];
                            let is_selected =
                                self.selected_id.as_deref() == Some(item.id.as_str());
                            let is_checked = self.checked_ids.contains(&item.id);
                            let card_bg = if is_selected { t.muted } else { sem.card_bg };
                            let card_border = if is_selected { t.border_strong } else { t.border };
                            let indicator_color = if is_selected {
                                t.accent
                            } else {
                                t.accent.alpha(0.0)
                            };
                            let token_part = if item.estimated_tokens > 0 {
                                format!(" · {}", format_tokens(item.estimated_tokens))
                            } else {
                                String::new()
                            };
                            let tag_suffix = if item.tags.is_empty() {
                                String::new()
                            } else {
                                let shown: Vec<String> = item
                                    .tags
                                    .iter()
                                    .take(2)
                                    .map(|tag| format!("#{tag}"))
                                    .collect();
                                format!(" · {}", shown.join(" "))
                            };
                            let sub_meta = if item.file_count > 1 {
                                format!(
                                    "{} 文件 · {}{} · {}{}",
                                    item.file_count,
                                    format_bytes(item.raw_size),
                                    token_part,
                                    format_short_time(item.updated_at),
                                    tag_suffix
                                )
                            } else {
                                format!(
                                    "{} · {}{} · {}{}",
                                    kind_label(item.kind),
                                    format_bytes(item.raw_size),
                                    token_part,
                                    format_short_time(item.updated_at),
                                    tag_suffix
                                )
                            };

                            ui.key(&item.id, |ui| {
                                ui.column().w_fill().px(10).py(3).children(|ui| {
                                    let (_, card_resp) = ui
                                        .row()
                                        .w_fill()
                                        .h(68)
                                        .pl(6)
                                        .pr(10)
                                        .py(8)
                                        .gap(8)
                                        .items_center()
                                        .bg(card_bg)
                                        .border(1.0, card_border)
                                        .rounded_md()
                                        .hover(|s| s.bg(t.muted))
                                        .children_with_response(|ui| {
                                            // Prominent left selection indicator bar
                                            ui.container(
                                                Style::column()
                                                    .size(3, 36)
                                                    .rounded(2)
                                                    .bg(indicator_color),
                                            );

                                            let mut chk = is_checked;
                                            if ui.checkbox(&mut chk, "").changed() {
                                                action_toggle_check = Some(item.id.clone());
                                            }

                                            // Fixed type icon box (fast, consistent, no thumbnail decoding overhead)
                                            ui.row()
                                                .size(36, 36)
                                                .center()
                                                .bg(t.muted)
                                                .border(1, t.border)
                                                .rounded_sm()
                                                .children(|ui| {
                                                    ui.icon(kind_icon(item.kind))
                                                        .size(16)
                                                        .text_color(t.foreground);
                                                });

                                            // Title & subtitle
                                            ui.column().w_fill().gap(3).children(|ui| {
                                                ui.text(&item.title)
                                                    .font_semibold()
                                                    .truncate_middle()
                                                    .w_fill();
                                                ui.text(sub_meta)
                                                    .text_sm()
                                                    .muted()
                                                    .tabular_nums(true)
                                                    .truncate()
                                                    .w_fill();
                                            });

                                            // 3 prominent high-frequency action buttons (Export / Pin / Delete)
                                            ui.row().gap(4).items_center().children(|ui| {
                                                let (_, exp_resp) = ui
                                                    .row()
                                                    .size(28, 28)
                                                    .center()
                                                    .bg(t.background)
                                                    .border(1, t.border)
                                                    .rounded_sm()
                                                    .hover(|s| {
                                                        s.bg(sem.btn_hover_bg)
                                                            .border(1, sem.btn_hover_border)
                                                    })
                                                    .children_with_response(|ui| {
                                                        ui.icon(IconName::Zap)
                                                            .size(14)
                                                            .text_color(t.foreground);
                                                    });
                                                ui.tooltip_with(&exp_resp, "一键复制此项送入 AI")
                                                    .align(Align::Center);
                                                if exp_resp.clicked() {
                                                    action_export = Some(item.id.clone());
                                                }

                                                let pin_bg = if item.pinned {
                                                    sem.amber_bg
                                                } else {
                                                    t.background
                                                };
                                                let pin_border = if item.pinned {
                                                    sem.amber_border
                                                } else {
                                                    t.border
                                                };
                                                let pin_hover_bg = if item.pinned {
                                                    sem.amber_hover
                                                } else {
                                                    sem.btn_hover_bg
                                                };
                                                let pin_hover_border = if item.pinned {
                                                    sem.amber_hover_border
                                                } else {
                                                    sem.btn_hover_border
                                                };
                                                let (_, pin_resp) = ui
                                                    .row()
                                                    .size(28, 28)
                                                    .center()
                                                    .bg(pin_bg)
                                                    .border(1, pin_border)
                                                    .rounded_sm()
                                                    .hover(|s| {
                                                        s.bg(pin_hover_bg)
                                                            .border(1, pin_hover_border)
                                                    })
                                                    .children_with_response(|ui| {
                                                        ui.icon(IconName::Star)
                                                            .size(14)
                                                            .text_color(if item.pinned {
                                                                sem.amber_fg
                                                            } else {
                                                                t.foreground
                                                            });
                                                    });
                                                ui.tooltip_with(
                                                    &pin_resp,
                                                    if item.pinned {
                                                        "取消置顶"
                                                    } else {
                                                        "置顶（永不自动淘汰）"
                                                    },
                                                )
                                                .align(Align::Center);
                                                if pin_resp.clicked() {
                                                    action_pin = Some(item.id.clone());
                                                }

                                                if item.pinned {
                                                    let (_, del_resp) = ui
                                                        .row()
                                                        .size(28, 28)
                                                        .center()
                                                        .bg(t.muted)
                                                        .border(1, t.border.alpha(0.5))
                                                        .rounded_sm()
                                                        .children_with_response(|ui| {
                                                            ui.icon(IconName::Trash)
                                                                .size(14)
                                                                .text_color(
                                                                    t.muted_foreground.alpha(0.45),
                                                                );
                                                        });
                                                    ui.tooltip_with(
                                                        &del_resp,
                                                        "已置顶，请先取消置顶后再删除",
                                                    )
                                                    .align(Align::Center);
                                                } else {
                                                    let (_, del_resp) = ui
                                                        .row()
                                                        .size(28, 28)
                                                        .center()
                                                        .bg(t.background)
                                                        .border(1, t.border)
                                                        .rounded_sm()
                                                        .hover(|s| {
                                                            s.bg(sem.red_bg)
                                                                .border(1, sem.red_border)
                                                        })
                                                        .children_with_response(|ui| {
                                                            ui.icon(IconName::Trash)
                                                                .size(14)
                                                                .text_color(t.muted_foreground);
                                                        });
                                                    ui.tooltip_with(&del_resp, "删除此项")
                                                        .align(Align::Center);
                                                    if del_resp.clicked() {
                                                        action_delete = Some(item.id.clone());
                                                    }
                                                }
                                            });
                                        });

                                    if card_resp.double_clicked() {
                                        action_export = Some(item.id.clone());
                                    } else if card_resp.clicked() {
                                        action_select = Some(item.id.clone());
                                    }
                                });
                            });
                        });

                    if self.scroll_to_selected {
                        self.scroll_to_selected = false;
                        if let Some(sel) = self.selected_id.as_deref() {
                            if let Some(row_idx) = self
                                .cached_filtered_indices
                                .iter()
                                .position(|&item_idx| self.items[item_idx].id == sel)
                            {
                                ui.scroll_to_row(&list_resp, row_idx);
                            }
                        }
                    }

                    if let Some(id) = action_toggle_check {
                        if !self.checked_ids.remove(&id) {
                            self.checked_ids.insert(id);
                        }
                    } else if let Some(id) = action_pin {
                        self.toggle_pin(&id);
                    } else if let Some(id) = action_delete {
                        self.schedule_delete(id);
                    } else if let Some(id) = action_export {
                        self.select_item(id.clone());
                        self.trigger_export_ai(Some(vec![id]));
                    } else if let Some(id) = action_select {
                        self.select_item(id);
                    }
                }

                // Sidebar footer: Auto-capture pill toggle + Clear unpinned
                ui.separator();
                let auto_on = self.settings.auto_capture;
                let mut toggle_auto = false;
                ui.row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .gap(8)
                    .items_center()
                    .justify_between()
                    .children(|ui| {
                        let pill_bg = if auto_on {
                            sem.emerald_bg
                        } else {
                            t.background
                        };
                        let pill_border = if auto_on {
                            sem.emerald_border
                        } else {
                            t.border
                        };
                        let pill_fg = if auto_on {
                            sem.emerald_fg
                        } else {
                            t.muted_foreground
                        };
                        let (_, pill_resp) = ui
                            .row()
                            .h(26)
                            .px(10)
                            .gap(6)
                            .items_center()
                            .bg(pill_bg)
                            .border(1, pill_border)
                            .rounded_full()
                            .hover(|s| {
                                if auto_on {
                                    s
                                } else {
                                    s.bg(t.muted)
                                }
                            })
                            .children_with_response(|ui| {
                                ui.container(
                                    Style::row().size(6, 6).rounded(3).bg(pill_fg),
                                );
                                ui.text(if auto_on {
                                    "自动捕获: 开"
                                } else {
                                    "自动捕获: 关"
                                })
                                .text_sm()
                                .font_medium()
                                .text_color(pill_fg);
                            });
                        ui.tooltip(
                            &pill_resp,
                            "开启后自动捕获系统剪贴板的新复制内容与截图（默认关闭）",
                        );
                        if pill_resp.clicked() {
                            toggle_auto = true;
                        }

                        let clear_btn = ui
                            .button("清未置顶")
                            .icon(IconName::Trash)
                            .ghost()
                            .small()
                            .response();
                        ui.tooltip_with(
                            &clear_btn,
                            "清空所有未置顶记录（保留置顶项并立即缩容数据库）",
                        )
                        .align(Align::Center);
                        if clear_btn.clicked() {
                            if self.visible_unpinned_count() == 0 {
                                let msg = "没有可清空的未置顶记录".to_string();
                                self.status_text = msg.clone();
                                self.status_is_error = false;
                                self.pending_toasts.push(PendingToast {
                                    text: msg,
                                    is_error: false,
                                });
                            } else {
                                self.open_confirm_clear_requested = true;
                            }
                        }
                    });
                if toggle_auto {
                    self.settings.auto_capture = !self.settings.auto_capture;
                    self.core
                        .auto_capture
                        .store(self.settings.auto_capture, Ordering::SeqCst);
                    self.tray_menu_dirty = true;
                    self.save_settings_async(false);
                }
            });
    }

    /// 右侧顶部多分片传输条（带进度计数 + 逐片按钮 + 「复制下一片」主按钮）
    pub(crate) fn render_multipart_panel(&mut self, ui: &mut Ui<'_>) {
        let Some(mp) = &self.multipart else {
            return;
        };
        let t = ui.theme();
        let total = mp.parts.len();
        let archive_name = mp.archive_name.clone();
        let last_idx = mp.last_copied_idx;
        let next_idx = (last_idx + 1) % total;
        let copied_snapshot = mp.copied_parts.clone();
        let mut copy_idx: Option<usize> = None;
        let mut dismiss = false;

        ui.column().w_fill().px(18).pt(12).children(|ui| {
            ui.row()
                .w_fill()
                .px(12)
                .py(8)
                .gap(8)
                .items_center()
                .bg(t.muted)
                .border(1, t.border)
                .rounded_lg()
                .children(|ui| {
                    ui.icon(IconName::Layers).size(14).text_color(t.foreground);
                    ui.text(format!(
                        "分片传输（{archive_name} · {}/{total} 已复制）",
                        copied_snapshot.len()
                    ))
                    .text_sm()
                    .font_semibold();

                    ui.flow().w_fill().gap(4).children(|ui| {
                        for idx in 0..total {
                            let done = copied_snapshot.contains(&idx);
                            let active = idx == last_idx;
                            let label = if done {
                                format!("✓ 片 {}", idx + 1)
                            } else {
                                format!("片 {}", idx + 1)
                            };
                            let btn = if active {
                                ui.button(label).primary().small()
                            } else {
                                ui.button(label).outline().small()
                            };
                            if btn.clicked() {
                                copy_idx = Some(idx);
                            }
                        }
                    });

                    if ui
                        .button(format!("复制下一片 ({}/{total})", next_idx + 1))
                        .primary()
                        .small()
                        .clicked()
                    {
                        copy_idx = Some(next_idx);
                    }

                    if ui
                        .button("关闭")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("关闭分片引导")
                        .clicked()
                    {
                        dismiss = true;
                    }
                });
        });

        if let Some(idx) = copy_idx {
            if let Some(mp_mut) = &mut self.multipart {
                if let Some(part_text) = mp_mut.parts.get(idx).cloned() {
                    mp_mut.copied_parts.insert(idx);
                    mp_mut.last_copied_idx = idx;
                    self.busy_count += 1;
                    spawn_copy_part(
                        Arc::clone(&self.core),
                        idx,
                        total,
                        part_text,
                        self.tx.clone(),
                        self.waker.clone(),
                    );
                }
            }
        }
        if dismiss {
            self.multipart = None;
        }
    }
}
