use crate::state::{ClipRelayReaderApp, MiniFilter, NavSection};
use crate::theme::MacPalette;
use crate::widgets::{kind_tile_colors, tinted_tile};
use cpui::{Align, IconName, Ui};
use relay_core::protocol::{format_bytes, format_tokens};
use relay_core::storage::{ItemKind, RelayItemSummary};
use relay_ui_common::{format_short_time, kind_icon};

#[derive(Default)]
struct MiniViewActions {
    do_min: bool,
    do_close: bool,
    do_expand: bool,
    do_expand_bridge: bool,
    do_refresh: bool,
    do_toggle_pin: bool,
    do_toggle_theme: bool,
    copy_ai_ids: Option<Vec<String>>,
    copy_native_id: Option<String>,
    send_browser_ids: Option<Vec<String>>,
    toggle_check_id: Option<String>,
    toggle_redact_item: Option<(String, bool)>,
    restore_block_item: Option<String>,
    batch_redact_ids: Option<Vec<String>>,
    select_and_expand_id: Option<String>,
    clear_checked: bool,
}

struct MiniRowActionContext<'a> {
    pal: &'a MacPalette,
    item: &'a RelayItemSummary,
    connected: bool,
    show_secret_controls: bool,
    is_redacted: bool,
    is_overridden: bool,
}

impl ClipRelayReaderApp {
    /// 简约小窗模式：极简顶栏 + 搜索筛选 + 单栏高频列表（每行一键复制 / 注入对话）+ 底部状态条
    pub(crate) fn render_mini_view(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let is_dark = t.is_dark();
        let connected = self.bridge_clients > 0;
        let mut actions = MiniViewActions::default();

        // 1. Compact draggable titlebar (40px)
        self.render_mini_titlebar(ui, &pal, connected, &mut actions);
        ui.separator();

        // 2. Compact search + refresh + category filter pills
        self.render_mini_search_and_filters(
            ui,
            &pal,
            any_input_focused,
            search_input_focused,
            &mut actions,
        );
        ui.separator();

        // 3. Multi-select quick action bar (only shown when >= 1 checked)
        self.render_mini_multiselect_bar(ui, &pal, &mut actions);

        // 3b. Compact multipart continuation bar (shown when multi-part archive copy is active)
        self.render_mini_multipart_bar(ui);

        // 4. Compact single-column high-frequency item list
        let filtered = self.filtered_mini_items();
        self.render_mini_item_list(ui, &pal, &filtered, connected, &mut actions);

        // 5. Minimal footer bar
        self.render_mini_footer(ui, &pal, filtered.len(), is_dark, &mut actions);

        self.apply_mini_view_actions(ui, is_dark, actions);
    }

    fn render_mini_titlebar(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        connected: bool,
        actions: &mut MiniViewActions,
    ) {
        let t = ui.theme();
        let pin_on = self.config.always_on_top;

        ui.row()
            .w_fill()
            .h(40)
            .px(10)
            .gap(6)
            .items_center()
            .bg(pal.canvas_bg)
            .drag_window()
            .children(|ui| {
                ui.row().gap(6).items_center().children(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image(logo).size(18, 18);
                    }
                    ui.text("Reader").font_semibold();
                    let dot_color = if connected {
                        pal.pill_ok_dot
                    } else {
                        t.muted_foreground
                    };
                    let (_, dot_resp) = ui
                        .row()
                        .px(6)
                        .py(2)
                        .gap(4)
                        .items_center()
                        .rounded_lg()
                        .bg(if connected {
                            pal.pill_ok_bg
                        } else {
                            pal.pill_idle_bg
                        })
                        .border(
                            1,
                            if connected {
                                pal.pill_ok_border
                            } else {
                                pal.pill_idle_border
                            },
                        )
                        .children_with_response(|ui| {
                            ui.row()
                                .size(6, 6)
                                .rounded_lg()
                                .bg(dot_color)
                                .children(|_| {});
                            ui.text(if connected { "已连" } else { "未连" })
                                .text_sm()
                                .text_color(if connected {
                                    pal.pill_ok_fg
                                } else {
                                    pal.pill_idle_fg
                                });
                        });
                    ui.tooltip(
                        &dot_resp,
                        if connected {
                            "浏览器扩展已桥接（点击展开查看详情）"
                        } else {
                            "未检测到浏览器扩展（点击展开前往配对）"
                        },
                    );
                    if dot_resp.clicked() {
                        actions.do_expand_bridge = true;
                    }
                });

                ui.spacer();

                let pin_btn = if pin_on {
                    ui.button("取消置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .primary()
                        .small()
                        .tooltip("已始终置顶（点击取消）")
                } else {
                    ui.button("始终置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .outline()
                        .small()
                        .tooltip("窗口始终置顶")
                };
                if pin_btn.clicked() {
                    actions.do_toggle_pin = true;
                }

                if ui
                    .button("展开主窗")
                    .icon(IconName::Expand)
                    .icon_only()
                    .outline()
                    .small()
                    .tooltip("展开完整视图查看文件树与预览 (Ctrl+Shift+M)")
                    .clicked()
                {
                    actions.do_expand = true;
                }

                let (_, min_resp) = ui
                    .row()
                    .size(28, 26)
                    .center()
                    .bg(t.muted.alpha(0.0))
                    .rounded_sm()
                    .hover(|s| s.bg(t.muted))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Minus)
                            .size(13)
                            .text_color(t.muted_foreground);
                    });
                ui.tooltip_with(&min_resp, "最小化").align(Align::Center);
                if min_resp.clicked() {
                    actions.do_min = true;
                }

                let (_, close_resp) = ui
                    .row()
                    .size(28, 26)
                    .center()
                    .bg(pal.pill_danger_bg.alpha(0.0))
                    .rounded_sm()
                    .hover(|s| s.bg(pal.pill_danger_bg))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Close)
                            .size(13)
                            .text_color(pal.pill_danger_fg);
                    });
                ui.tooltip_with(
                    &close_resp,
                    if self.config.minimize_to_tray && self.tray.is_some() {
                        "最小化到托盘"
                    } else {
                        "关闭"
                    },
                )
                .align(Align::End);
                if close_resp.clicked() {
                    actions.do_close = true;
                }
            });
    }

    fn render_mini_search_and_filters(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        any_input_focused: &mut bool,
        search_input_focused: &mut bool,
        actions: &mut MiniViewActions,
    ) {
        let t = ui.theme();
        ui.column()
            .w_fill()
            .px(10)
            .py(8)
            .gap(6)
            .bg(pal.card_bg)
            .children(|ui| {
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    let search_resp = ui
                        .text_input(&mut self.search_query)
                        .placeholder("搜索标题、正文或路径… (Ctrl+F)")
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

                    if ui
                        .button("刷新")
                        .icon(IconName::Zap)
                        .icon_only()
                        .outline()
                        .small()
                        .tooltip("刷新本地资料库 (Ctrl+R)")
                        .clicked()
                    {
                        actions.do_refresh = true;
                    }
                });

                ui.row().w_fill().gap(4).items_center().children(|ui| {
                    for f in [
                        MiniFilter::All,
                        MiniFilter::Pinned,
                        MiniFilter::Code,
                        MiniFilter::Media,
                        MiniFilter::Text,
                    ] {
                        let active = self.mini_filter == f;
                        let (_, pill_r) = ui
                            .row()
                            .px(8)
                            .py(3)
                            .rounded_sm()
                            .bg(if active { t.accent } else { pal.tile_gray_bg })
                            .children_with_response(|ui| {
                                ui.text(f.label()).text_sm().font_medium().text_color(
                                    if active {
                                        t.accent_foreground
                                    } else {
                                        pal.tile_gray_fg
                                    },
                                );
                            });
                        if pill_r.clicked() {
                            self.mini_filter = f;
                        }
                    }
                });

                self.ensure_tag_counts_cache();
                if !self.cached_tag_counts.is_empty() {
                    let mut next_tag_action: Option<Option<String>> = None;
                    ui.row()
                        .flex_wrap()
                        .w_fill()
                        .gap(4)
                        .items_center()
                        .children(|ui| {
                            for (tag, cnt) in &self.cached_tag_counts {
                                let active =
                                    self.selected_tag.as_deref() == Some(tag.as_str());
                                let (_, tag_r) = ui
                                    .row()
                                    .px(7)
                                    .py(2)
                                    .gap(3)
                                    .items_center()
                                    .rounded_sm()
                                    .bg(if active { t.accent } else { pal.tile_gray_bg })
                                    .border(1, if active { t.accent } else { pal.card_border })
                                    .hover(|s| {
                                        if active {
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
                                            .text_color(if active {
                                                t.accent_foreground
                                            } else {
                                                pal.tile_gray_fg
                                            });
                                        ui.text(format!("{cnt}"))
                                            .text_sm()
                                            .text_color(if active {
                                                t.accent_foreground
                                            } else {
                                                t.muted_foreground
                                            })
                                            .tabular_nums(true);
                                    });
                                if tag_r.clicked() {
                                    next_tag_action = if active {
                                        Some(None)
                                    } else {
                                        Some(Some(tag.clone()))
                                    };
                                }
                            }
                        });
                    if let Some(next_tag) = next_tag_action {
                        self.selected_tag = next_tag;
                    }
                }
            });
    }

    fn render_mini_multiselect_bar(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        actions: &mut MiniViewActions,
    ) {
        if self.checked_ids.is_empty() {
            return;
        }
        let cnt = self.checked_ids.len();
        let blocked_checked_ids = self.blocked_checked_plain_text_ids();
        ui.row()
            .w_fill()
            .px(10)
            .py(6)
            .gap(6)
            .items_center()
            .bg(pal.pill_ok_bg)
            .children(|ui| {
                ui.text(format!("已勾选 {cnt} 项"))
                    .text_sm()
                    .font_semibold()
                    .text_color(pal.pill_ok_fg);
                ui.spacer();
                if ui
                    .button("合并复制")
                    .icon(IconName::Copy)
                    .outline()
                    .small()
                    .clicked()
                {
                    actions.copy_ai_ids = Some(self.target_item_ids());
                }
                if ui
                    .button("合并注入")
                    .icon(IconName::Send)
                    .primary()
                    .small()
                    .clicked()
                {
                    actions.send_browser_ids = Some(self.target_item_ids());
                }
                if ui.button("清除").ghost().small().clicked() {
                    actions.clear_checked = true;
                }
            });
        if !blocked_checked_ids.is_empty() {
            ui.row()
                .w_fill()
                .px(10)
                .py(5)
                .gap(6)
                .items_center()
                .bg(pal.pill_danger_bg)
                .children(|ui| {
                    ui.icon(IconName::Shield)
                        .size(12)
                        .text_color(pal.pill_danger_fg);
                    ui.text(format!(
                        "{} 项纯文本含密钥已拦截",
                        blocked_checked_ids.len()
                    ))
                    .text_sm()
                    .font_medium()
                    .text_color(pal.pill_danger_fg)
                    .truncate()
                    .w_fill();
                    if ui
                        .button(format!("批量脱敏 ({})", blocked_checked_ids.len()))
                        .outline()
                        .small()
                        .clicked()
                    {
                        actions.batch_redact_ids = Some(blocked_checked_ids.clone());
                    }
                });
        }
        ui.separator();
    }
}

impl ClipRelayReaderApp {
    fn render_mini_item_list(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        filtered: &[RelayItemSummary],
        connected: bool,
        actions: &mut MiniViewActions,
    ) {
        if let Some(err) = &self.db_error {
            ui.column().fill().center().p(16).gap(6).children(|ui| {
                ui.text("无法读取资料库").font_semibold();
                ui.text(err).text_sm().muted().w_fill();
            });
            return;
        }
        if filtered.is_empty() {
            ui.column().fill().center().p(16).gap(4).children(|ui| {
                ui.text("暂无匹配条目").font_medium().muted();
                ui.text("在主软件复制或从 IDE 直推后会自动同步")
                    .text_sm()
                    .muted();
            });
            return;
        }

        let list_resp = ui
            .list(filtered.len())
            .row_height(60.0)
            .fill()
            .show(|ui, idx| {
                self.render_mini_item_row(ui, pal, &filtered[idx], connected, actions);
            });

        if self.scroll_to_selected {
            self.scroll_to_selected = false;
            if let Some(sel) = self.selected_id.as_deref() {
                if let Some(row_idx) = filtered.iter().position(|it| it.id == sel) {
                    ui.scroll_to_row(&list_resp, row_idx);
                }
            }
        }
    }

    fn render_mini_item_row(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        item: &RelayItemSummary,
        connected: bool,
        actions: &mut MiniViewActions,
    ) {
        let t = ui.theme();
        let is_sel = self.selected_id.as_deref() == Some(item.id.as_str());
        let is_chk = self.checked_ids.contains(&item.id);
        let is_redacted = self.redacted_items.contains(&item.id);
        let is_overridden = self.plain_text_override_items.contains(&item.id);
        let show_secret_controls = item.kind == ItemKind::Text
            && (item.plain_text_secret_excluded || is_redacted || is_overridden);
        let (tbg, tfg) = kind_tile_colors(item.kind, pal);
        let base_meta_str = if item.estimated_tokens > 0 {
            format!(
                "{} · ~{} tok · {}",
                format_bytes(item.raw_size),
                format_tokens(item.estimated_tokens),
                format_short_time(item.updated_at)
            )
        } else {
            format!(
                "{} · {} 文件 · {}",
                format_bytes(item.raw_size),
                item.file_count,
                format_short_time(item.updated_at)
            )
        };
        let meta_str = if show_secret_controls {
            if is_redacted {
                format!("已脱敏 · {base_meta_str}")
            } else if is_overridden {
                format!("已放行 · {base_meta_str}")
            } else {
                format!("含密钥 · {base_meta_str}")
            }
        } else {
            base_meta_str
        };

        ui.key(&item.id, |ui| {
            ui.column().w_fill().px(8).py(3).children(|ui| {
                let (_, row_resp) = ui
                    .row()
                    .w_fill()
                    .h(54)
                    .px(8)
                    .gap(6)
                    .items_center()
                    .rounded_md()
                    .bg(if is_sel {
                        pal.nav_active_bg
                    } else {
                        pal.card_bg
                    })
                    .border(
                        1,
                        if is_sel {
                            t.accent.alpha(0.45)
                        } else {
                            pal.card_border
                        },
                    )
                    .hover(|s| s.bg(pal.row_hover_bg))
                    .children_with_response(|ui| {
                        let mut chk = is_chk;
                        if ui.checkbox(&mut chk, "").changed() {
                            actions.toggle_check_id = Some(item.id.clone());
                        }

                        tinted_tile(ui, kind_icon(item.kind), tbg, tfg);

                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.row().w_fill().gap(4).items_center().children(|ui| {
                                if item.pinned {
                                    ui.icon(IconName::Star)
                                        .size(11)
                                        .text_color(pal.tile_amber_fg);
                                }
                                if show_secret_controls {
                                    let (badge_bg, badge_border, badge_fg, badge_icon, badge_tip) =
                                        if is_redacted {
                                            (
                                                pal.pill_ok_bg,
                                                pal.pill_ok_border,
                                                pal.pill_ok_fg,
                                                IconName::ShieldCheck,
                                                "已开启出站脱敏，复制或发送时自动替换为 [REDACTED:RULE]",
                                            )
                                        } else if is_overridden {
                                            (
                                                pal.pill_warn_bg,
                                                pal.pill_warn_border,
                                                pal.pill_warn_fg,
                                                IconName::Unlock,
                                                "已临时放行原样导出（仅本次会话生效，重启后恢复默认拦截）",
                                            )
                                        } else {
                                            (
                                                pal.pill_danger_bg,
                                                pal.pill_danger_border,
                                                pal.pill_danger_fg,
                                                IconName::Shield,
                                                "检测到敏感密钥并已默认拦截，可点击右侧按钮一键脱敏，或点击条目在详情页确认允许原样导出",
                                            )
                                        };
                                    let (_, badge_resp) = ui
                                        .row()
                                        .size(16, 16)
                                        .center()
                                        .rounded_sm()
                                        .bg(badge_bg)
                                        .border(1, badge_border)
                                        .children_with_response(|ui| {
                                            ui.icon(badge_icon).size(10).text_color(badge_fg);
                                        });
                                    ui.tooltip(&badge_resp, badge_tip);
                                }
                                ui.text(&item.title)
                                    .font_semibold()
                                    .truncate_middle()
                                    .w_fill();
                            });
                            ui.text(meta_str)
                                .text_sm()
                                .text_color(if show_secret_controls {
                                    if is_redacted {
                                        pal.pill_ok_fg
                                    } else if is_overridden {
                                        pal.pill_warn_fg
                                    } else {
                                        pal.pill_danger_fg
                                    }
                                } else {
                                    t.muted_foreground
                                })
                                .tabular_nums(true)
                                .truncate()
                                .w_fill();
                        });

                        // Fast Redact / Restore-Block (if secret plain text), Copy & Inject buttons (max 3 buttons)
                        let action_ctx = MiniRowActionContext {
                            pal,
                            item,
                            connected,
                            show_secret_controls,
                            is_redacted,
                            is_overridden,
                        };
                        Self::render_mini_item_row_actions(ui, &action_ctx, actions);
                    });

                if row_resp.clicked() {
                    actions.select_and_expand_id = Some(item.id.clone());
                }
            });
        });
    }

    fn render_mini_item_row_actions(
        ui: &mut Ui<'_>,
        ctx: &MiniRowActionContext<'_>,
        actions: &mut MiniViewActions,
    ) {
        let MiniRowActionContext {
            pal,
            item,
            connected,
            show_secret_controls,
            is_redacted,
            is_overridden,
        } = *ctx;
        let t = ui.theme();
        ui.row().gap(4).items_center().children(|ui| {
            if show_secret_controls {
                if is_overridden {
                    let (_, ov_resp) = ui
                        .row()
                        .size(28, 28)
                        .center()
                        .rounded_sm()
                        .bg(pal.pill_warn_bg)
                        .border(1, pal.pill_warn_border)
                        .hover(|s| s.bg(pal.pill_warn_border).border(1, pal.pill_warn_fg))
                        .children_with_response(|ui| {
                            ui.icon(IconName::Lock)
                                .size(13)
                                .text_color(pal.pill_warn_fg);
                        });
                    ui.tooltip_with(&ov_resp, "已临时放行原样（点击恢复默认拦截）")
                        .align(Align::End);
                    if ov_resp.clicked() {
                        actions.restore_block_item = Some(item.id.clone());
                    }
                } else {
                    let (_, redact_resp) = ui
                        .row()
                        .size(28, 28)
                        .center()
                        .rounded_sm()
                        .bg(if is_redacted {
                            pal.pill_ok_bg
                        } else {
                            pal.pill_danger_bg
                        })
                        .border(
                            1,
                            if is_redacted {
                                pal.pill_ok_border
                            } else {
                                pal.pill_danger_border
                            },
                        )
                        .hover(|s| {
                            if is_redacted {
                                s.bg(pal.pill_ok_border).border(1, pal.pill_ok_fg)
                            } else {
                                s.bg(pal.pill_danger_border).border(1, pal.pill_danger_fg)
                            }
                        })
                        .children_with_response(|ui| {
                            ui.icon(if is_redacted {
                                IconName::ShieldCheck
                            } else {
                                IconName::Shield
                            })
                            .size(13)
                            .text_color(if is_redacted {
                                pal.pill_ok_fg
                            } else {
                                pal.pill_danger_fg
                            });
                        });
                    ui.tooltip_with(
                        &redact_resp,
                        if is_redacted {
                            "已开启出站脱敏（点击撤销，恢复默认拦截）"
                        } else {
                            "一键脱敏（替换为 [REDACTED:RULE]，不修改数据库）；如需原样放行请点击条目进入详情页确认"
                        },
                    )
                    .align(Align::End);
                    if redact_resp.clicked() {
                        actions.toggle_redact_item = Some((item.id.clone(), !is_redacted));
                    }
                }
            }

            let is_plain_native = matches!(item.kind, ItemKind::Text | ItemKind::Image);
            let (_, cp_resp) = ui
                .row()
                .size(28, 28)
                .center()
                .rounded_sm()
                .bg(pal.btn_bg)
                .border(1, pal.btn_border)
                .hover(|s| s.bg(pal.btn_hover_bg).border(1, pal.btn_hover_border))
                .children_with_response(|ui| {
                    ui.icon(IconName::Copy)
                        .size(13)
                        .text_color(t.foreground);
                });
            ui.tooltip_with(
                &cp_resp,
                if is_plain_native {
                    "一键原生复制"
                } else {
                    "一键复制送入 AI (CR-ARCHIVE)"
                },
            )
            .align(Align::End);
            if cp_resp.clicked() {
                if is_plain_native {
                    actions.copy_native_id = Some(item.id.clone());
                } else {
                    actions.copy_ai_ids = Some(vec![item.id.clone()]);
                }
            }

            let (_, send_resp) = ui
                .row()
                .size(28, 28)
                .center()
                .rounded_sm()
                .bg(if connected { t.accent } else { pal.btn_bg })
                .border(1, if connected { t.accent } else { pal.btn_border })
                .hover(|s| {
                    if connected {
                        s.bg(t.accent_hover).border(1, t.accent_hover)
                    } else {
                        s.bg(pal.btn_hover_bg).border(1, pal.btn_hover_border)
                    }
                })
                .children_with_response(|ui| {
                    ui.icon(IconName::Send).size(13).text_color(if connected {
                        t.accent_foreground
                    } else {
                        pal.tile_gray_fg
                    });
                });
            ui.tooltip_with(
                &send_resp,
                if connected {
                    "一键注入当前浏览器 AI 对话"
                } else {
                    "未检测到浏览器扩展（点击去配对）"
                },
            )
            .align(Align::End);
            if send_resp.clicked() {
                if connected {
                    actions.send_browser_ids = Some(vec![item.id.clone()]);
                } else {
                    actions.do_expand_bridge = true;
                }
            }
        });
    }
}

impl ClipRelayReaderApp {
    fn render_mini_footer(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        filtered_len: usize,
        is_dark: bool,
        actions: &mut MiniViewActions,
    ) {
        let t = ui.theme();
        ui.separator();
        ui.row()
            .w_fill()
            .h(26)
            .px(10)
            .gap(6)
            .items_center()
            .bg(pal.canvas_bg)
            .children(|ui| {
                ui.text(&self.status_text)
                    .text_sm()
                    .truncate()
                    .w_fill()
                    .text_color(if self.status_is_error {
                        pal.pill_danger_fg
                    } else {
                        t.muted_foreground
                    });
                if self.busy_count > 0 {
                    ui.text("处理中…")
                        .text_sm()
                        .font_medium()
                        .text_color(pal.nav_active_fg);
                }
                ui.text(format!("{filtered_len} 条"))
                    .text_sm()
                    .muted()
                    .tabular_nums(true);
                let (_, th_r) = ui
                    .row()
                    .size(22, 20)
                    .center()
                    .rounded_sm()
                    .hover(|s| s.bg(t.muted))
                    .children_with_response(|ui| {
                        ui.icon(if is_dark {
                            IconName::Sun
                        } else {
                            IconName::Moon
                        })
                        .size(12)
                        .text_color(t.muted_foreground);
                    });
                ui.tooltip_with(&th_r, "切换深色 / 浅色外观")
                    .align(Align::End);
                if th_r.clicked() {
                    actions.do_toggle_theme = true;
                }
            });
    }

    fn apply_mini_view_actions(
        &mut self,
        ui: &mut Ui<'_>,
        is_dark: bool,
        actions: MiniViewActions,
    ) {
        let row_action_clicked = actions.toggle_check_id.is_some()
            || actions.toggle_redact_item.is_some()
            || actions.restore_block_item.is_some()
            || actions.batch_redact_ids.is_some()
            || actions.copy_native_id.is_some()
            || actions.copy_ai_ids.is_some()
            || actions.send_browser_ids.is_some()
            || actions.do_expand_bridge;

        if let Some(id) = actions.toggle_check_id {
            if !self.checked_ids.remove(&id) {
                self.checked_ids.insert(id);
            }
        }
        if let Some((id, enable_redact)) = actions.toggle_redact_item {
            self.apply_redaction_toggle(&id, ItemKind::Text, enable_redact);
            self.detail_cache.remove(&id);
            if self.selected_id.as_deref() == Some(id.as_str()) {
                self.active_preview = None;
            }
            if enable_redact {
                self.push_toast(
                    "已开启出站脱敏（仅作用于预览与导出，不修改本地数据库）",
                    false,
                );
            } else {
                self.push_toast("已撤销脱敏，恢复原始内容", false);
            }
        }
        if let Some(id) = actions.restore_block_item {
            self.apply_plain_text_override_toggle(&id, false);
            self.detail_cache.remove(&id);
            if self.selected_id.as_deref() == Some(id.as_str()) {
                self.active_preview = None;
            }
            self.push_toast("已恢复敏感密钥默认拦截", false);
        }
        if let Some(ids) = actions.batch_redact_ids {
            let count = self.batch_redact_plain_text_items(&ids);
            if count > 0 {
                self.push_toast(
                    format!("已批量为 {count} 条含密钥纯文本开启出站脱敏（仅作用于预览与导出，不修改本地数据库）"),
                    false,
                );
            }
        }
        if !row_action_clicked {
            if let Some(id) = actions.select_and_expand_id {
                self.expand_to_item_inspector(id);
            }
        }
        if actions.clear_checked {
            self.checked_ids.clear();
        }
        if let Some(ids) = actions.copy_ai_ids {
            self.trigger_copy_for_ai_ids(ids);
        }
        if let Some(id) = actions.copy_native_id {
            self.trigger_copy_native(id);
        }
        if let Some(ids) = actions.send_browser_ids {
            self.trigger_send_to_browser_ids(ids);
        }
        if actions.do_toggle_pin {
            self.toggle_always_on_top();
        }
        if actions.do_toggle_theme {
            self.toggle_theme_choice(is_dark);
        }
        if actions.do_refresh {
            self.trigger_refresh(false);
        }
        if actions.do_expand {
            self.set_mini_mode(false);
        } else if actions.do_expand_bridge {
            self.set_mini_mode(false);
            self.nav = NavSection::Bridge;
        }
        if actions.do_min {
            self.minimize_main_window(ui);
        } else if actions.do_close {
            self.close_or_hide_main_window(ui);
        }
    }
}
