mod bridge;
mod inspector;
mod items;
mod mini;
mod overview;
mod preferences;

use crate::state::{ClipRelayReaderApp, NavSection};
use crate::theme::MacPalette;
use crate::widgets::nav_row;
use cpui::{Align, IconName, Ui};
use relay_core::protocol::format_bytes;
use relay_ui_common::{render_window_controls, WindowControlAction};

impl ClipRelayReaderApp {
    pub(crate) fn render_title_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let is_dark = t.is_dark();
        let maximized = ui.window_maximized();
        let mut window_action = WindowControlAction::None;

        ui.row()
            .w_fill()
            .h(50)
            .pl(14)
            .pr(8)
            .gap(10)
            .items_center()
            .bg(pal.canvas_bg)
            .drag_window()
            .children(|ui| {
                // Brand
                ui.row().gap(8).items_center().children(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image(logo).size(22, 22);
                    }
                    ui.text("ClipRelay Reader")
                        .text_size(t.font_size_heading)
                        .font_semibold();
                    ui.row()
                        .px(7)
                        .py(2)
                        .rounded_sm()
                        .bg(pal.tile_gray_bg)
                        .children(|ui| {
                            ui.text("只读")
                                .text_sm()
                                .font_medium()
                                .text_color(pal.tile_gray_fg);
                        });
                });

                ui.spacer();

                // Browser bridge live status pill
                let connected = self.bridge_clients > 0;
                let pill_bg = if connected {
                    pal.pill_ok_bg
                } else {
                    pal.pill_idle_bg
                };
                let pill_border = if connected {
                    pal.pill_ok_border
                } else {
                    pal.pill_idle_border
                };
                let pill_fg = if connected {
                    pal.pill_ok_fg
                } else {
                    pal.pill_idle_fg
                };
                let dot_color = if connected {
                    pal.pill_ok_dot
                } else {
                    t.muted_foreground
                };
                let bridge_text = if connected {
                    format!("浏览器已桥接 ({})", self.bridge_clients)
                } else {
                    "浏览器未桥接".to_string()
                };
                let (_, pill_resp) = ui
                    .row()
                    .px(10)
                    .py(4)
                    .gap(6)
                    .items_center()
                    .rounded_lg()
                    .bg(pill_bg)
                    .border(1, pill_border)
                    .children_with_response(|ui| {
                        ui.row().size(7, 7).rounded_lg().bg(dot_color).children(|_| {});
                        ui.text(bridge_text)
                            .text_sm()
                            .font_medium()
                            .text_color(pill_fg);
                    });
                ui.tooltip_with(&pill_resp, "点击查看并管理浏览器连接设置")
                    .align(Align::Center);
                if pill_resp.clicked() {
                    self.nav = NavSection::Bridge;
                }

                let refresh_btn = ui
                    .button("刷新")
                    .icon(IconName::Zap)
                    .outline()
                    .small()
                    .response();
                ui.tooltip_with(&refresh_btn, "重新读取当前本地资料库 (F5 / Ctrl+R)")
                    .align(Align::Center);
                if refresh_btn.clicked() {
                    self.trigger_refresh(false);
                }

                let pin_on = self.config.always_on_top;
                let pin_btn = if pin_on {
                    ui.button("取消置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .primary()
                        .small()
                        .tooltip("已开启窗口始终置顶（点击取消）")
                } else {
                    ui.button("窗口始终置顶")
                        .icon(IconName::Pin)
                        .icon_only()
                        .outline()
                        .small()
                        .tooltip("窗口始终置顶")
                };
                if pin_btn.clicked() {
                    self.toggle_always_on_top();
                }

                if ui
                    .button("小窗模式")
                    .icon(IconName::FloatingWindow)
                    .icon_only()
                    .outline()
                    .small()
                    .tooltip("切换为简约小窗模式，快速复制或直注对话 (Ctrl+Shift+M)")
                    .clicked()
                {
                    self.set_mini_mode(true);
                }

                let theme_icon = if is_dark {
                    IconName::Sun
                } else {
                    IconName::Moon
                };
                if ui
                    .button("切换主题")
                    .icon(theme_icon)
                    .icon_only()
                    .outline()
                    .small()
                    .tooltip("切换浅色 / 深色外观（偏好设置中可恢复跟随系统）")
                    .clicked()
                {
                    self.toggle_theme_choice(is_dark);
                }

                ui.vertical_separator();

                // Window controls
                let close_tooltip = if self.config.minimize_to_tray && self.tray.is_some() {
                    "最小化到系统托盘（托盘右键可退出）"
                } else {
                    "关闭（彻底退出）"
                };
                window_action = render_window_controls(
                    ui,
                    maximized,
                    pal.pill_danger_bg,
                    pal.pill_danger_fg,
                    close_tooltip,
                );
            });
        ui.separator();

        match window_action {
            WindowControlAction::Minimize => self.minimize_main_window(ui),
            WindowControlAction::ToggleMaximize => ui.set_window_maximized(!maximized),
            WindowControlAction::Close => self.close_or_hide_main_window(ui),
            WindowControlAction::None => {}
        }
    }

    pub(crate) fn render_nav_sidebar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut next_nav: Option<NavSection> = None;
        let mut next_tag_toggle: Option<Option<String>> = None;

        ui.column()
            .w(212)
            .h_fill()
            .p(12)
            .gap(14)
            .bg(pal.sidebar_bg)
            .border(1, pal.divider)
            .children(|ui| {
                // Group 1: Library
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().px(8).pb(2).children(|ui| {
                        ui.text("资料库").text_sm().font_semibold().muted();
                    });
                    let lib_items = [
                        (NavSection::Overview, IconName::Layers, None),
                        (
                            NavSection::AllItems,
                            IconName::Archive,
                            Some(self.count_for_nav(NavSection::AllItems)),
                        ),
                        (
                            NavSection::Archives,
                            IconName::Code,
                            Some(self.count_for_nav(NavSection::Archives)),
                        ),
                        (
                            NavSection::MediaFiles,
                            IconName::Image,
                            Some(self.count_for_nav(NavSection::MediaFiles)),
                        ),
                        (
                            NavSection::TextPinned,
                            IconName::FileText,
                            Some(self.count_for_nav(NavSection::TextPinned)),
                        ),
                    ];
                    for (sec, icon, count_opt) in lib_items {
                        if nav_row(ui, sec.title(), icon, count_opt, self.nav == sec, &pal) {
                            next_nav = Some(sec);
                        }
                    }
                });

                // Group 1.5: Read-only Tag Filters
                self.ensure_tag_counts_cache();
                if !self.cached_tag_counts.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().px(8).pb(2).children(|ui| {
                            ui.text("标签筛选").text_sm().font_semibold().muted();
                        });
                        for (tag, cnt) in &self.cached_tag_counts {
                            let is_active =
                                self.selected_tag.as_deref() == Some(tag.as_str());
                            if nav_row(
                                ui,
                                &format!("#{tag}"),
                                IconName::Tag,
                                Some(*cnt),
                                is_active,
                                &pal,
                            ) {
                                next_tag_toggle = if is_active {
                                    Some(None)
                                } else {
                                    Some(Some(tag.clone()))
                                };
                            }
                        }
                    });
                }

                // Group 2: System & Bridge
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().px(8).pb(2).children(|ui| {
                        ui.text("连接与系统").text_sm().font_semibold().muted();
                    });
                    if nav_row(
                        ui,
                        NavSection::Bridge.title(),
                        IconName::Zap,
                        if self.bridge_clients > 0 {
                            Some(self.bridge_clients)
                        } else {
                            None
                        },
                        self.nav == NavSection::Bridge,
                        &pal,
                    ) {
                        next_nav = Some(NavSection::Bridge);
                    }
                    if nav_row(
                        ui,
                        NavSection::Preferences.title(),
                        IconName::Settings,
                        None,
                        self.nav == NavSection::Preferences,
                        &pal,
                    ) {
                        next_nav = Some(NavSection::Preferences);
                    }
                });

                ui.spacer();

                // Bottom database indicator pill
                let db_name = self
                    .db_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("relay.db");
                ui.column()
                    .w_fill()
                    .p(10)
                    .gap(4)
                    .rounded_lg()
                    .bg(pal.card_bg)
                    .border(1, pal.card_border)
                    .children(|ui| {
                        ui.row().w_fill().items_center().justify_between().children(|ui| {
                            ui.text(db_name).text_sm().font_semibold();
                            ui.text(format!("{} 条", self.stats.total_items))
                                .text_sm()
                                .muted()
                                .tabular_nums(true);
                        });
                        let refresh_txt = self
                            .last_refresh_at
                            .as_deref()
                            .map(|s| format!("最近同步 {s}"))
                            .unwrap_or_else(|| "等待读取数据库".to_string());
                        ui.text(refresh_txt).text_sm().muted();
                    });
            });

        if let Some(next_tag) = next_tag_toggle {
            self.selected_tag = next_tag;
            if self.selected_tag.is_some() && !self.nav.is_item_view() {
                self.nav = NavSection::AllItems;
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

        if let Some(sec) = next_nav {
            self.nav = sec;
            if sec.is_item_view() {
                let filtered = self.filtered_items();
                if let Some(&first_idx) = filtered.first() {
                    let id = self.items[first_idx].id.clone();
                    if self.selected_id.is_none()
                        || !filtered
                            .iter()
                            .any(|&idx| self.items[idx].id.as_str() == self.selected_id.as_deref().unwrap_or(""))
                    {
                        self.select_item(id);
                    }
                }
            }
        }
    }

    pub(crate) fn render_status_bar(&self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        ui.separator();
        ui.row()
            .w_fill()
            .h(28)
            .px(14)
            .gap(10)
            .items_center()
            .bg(pal.canvas_bg)
            .children(|ui| {
                ui.text(&self.status_text)
                    .text_sm()
                    .truncate()
                    .text_color(if self.status_is_error {
                        pal.pill_danger_fg
                    } else {
                        t.muted_foreground
                    });
                ui.spacer();
                if self.busy_count > 0 {
                    ui.text("处理中…").text_sm().text_color(pal.nav_active_fg);
                }
                ui.text(format!(
                    "{} 条 · {} · 只读模式",
                    self.stats.total_items,
                    format_bytes(self.stats.total_stored_bytes)
                ))
                .text_sm()
                .muted()
                .tabular_nums(true);
            });
    }
}

impl ClipRelayReaderApp {
    pub(crate) fn render_mini_multipart_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut copy_idx: Option<usize> = None;
        let mut close_bar = false;
        let mut expand_full = false;

        if let Some(mp) = &self.multipart {
            let total = mp.parts.len();
            let last = mp.last_copied_idx;
            let name = mp.archive_name.clone();
            let copied_cnt = mp.copied_parts.len();
            let next_idx = Self::next_multipart_index(mp);

            const PARTS_PER_ROW: usize = 5;
            const MAX_VISIBLE_PARTS: usize = 10;
            const PART_BTN_W: f32 = 56.0;
            const PART_BTN_H: f32 = 24.0;
            let win = Self::mini_multipart_window(total, next_idx, MAX_VISIBLE_PARTS);

            ui.column()
                .w_fill()
                .px(10)
                .py(6)
                .gap(5)
                .bg(pal.nav_active_bg)
                .children(|ui| {
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.text(format!("分片 {copied_cnt}/{total} · {name}"))
                            .text_sm()
                            .font_semibold()
                            .text_color(pal.nav_active_fg)
                            .truncate()
                            .w_fill();
                        let (_, next_btn) = ui
                            .row()
                            .h(24)
                            .px(8)
                            .center()
                            .rounded_sm()
                            .bg(t.accent)
                            .border(1, t.accent)
                            .hover(|s| s.bg(t.accent_hover).border(1, t.accent_hover))
                            .children_with_response(|ui| {
                                ui.text(format!("复制第 {} 片", next_idx + 1))
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.accent_foreground);
                            });
                        ui.tooltip_with(
                            &next_btn,
                            format!("复制第 {}/{total} 片到剪贴板", next_idx + 1),
                        )
                        .align(Align::End);
                        if next_btn.clicked() {
                            copy_idx = Some(next_idx);
                        }
                        let (_, close_btn) = ui
                            .row()
                            .size(24, 24)
                            .center()
                            .rounded_sm()
                            .bg(pal.card_bg)
                            .border(1, pal.btn_border)
                            .hover(|s| {
                                s.bg(pal.btn_hover_bg)
                                    .border(1, pal.btn_hover_border)
                            })
                            .children_with_response(|ui| {
                                ui.icon(IconName::Close)
                                    .size(12)
                                    .text_color(t.foreground);
                            });
                        ui.tooltip_with(&close_btn, "收起分片条").align(Align::End);
                        if close_btn.clicked() {
                            close_bar = true;
                        }
                    });

                    for row_start in (win.start..win.end).step_by(PARTS_PER_ROW) {
                        let row_end = (row_start + PARTS_PER_ROW).min(win.end);
                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                            for idx in row_start..row_end {
                                let is_cur = idx == last;
                                let is_copied = mp.copied_parts.contains(&idx);
                                let label = if is_copied && !is_cur {
                                    format!("✓{}", idx + 1)
                                } else {
                                    format!("{}", idx + 1)
                                };
                                let (bg, border, hover_bg, hover_border, fg) = if is_cur {
                                    (
                                        t.accent,
                                        t.accent,
                                        t.accent_hover,
                                        t.accent_hover,
                                        t.accent_foreground,
                                    )
                                } else if is_copied {
                                    (
                                        pal.pill_ok_bg,
                                        pal.pill_ok_border,
                                        pal.pill_ok_border,
                                        pal.pill_ok_fg,
                                        pal.pill_ok_fg,
                                    )
                                } else {
                                    (
                                        pal.card_bg,
                                        pal.btn_border,
                                        pal.btn_hover_bg,
                                        pal.btn_hover_border,
                                        t.foreground,
                                    )
                                };
                                let (_, btn) = ui
                                    .row()
                                    .size(PART_BTN_W, PART_BTN_H)
                                    .center()
                                    .rounded_sm()
                                    .bg(bg)
                                    .border(1, border)
                                    .hover(|s| s.bg(hover_bg).border(1, hover_border))
                                    .children_with_response(|ui| {
                                        ui.text(label)
                                            .text_sm()
                                            .font_medium()
                                            .tabular_nums(true)
                                            .text_color(fg);
                                    });
                                ui.tooltip(
                                    &btn,
                                    if is_cur {
                                        format!("当前已复制第 {}/{total} 片（点击重新复制）", idx + 1)
                                    } else if is_copied {
                                        format!("已复制第 {}/{total} 片（点击重新复制）", idx + 1)
                                    } else {
                                        format!("复制第 {}/{total} 片", idx + 1)
                                    },
                                );
                                if btn.clicked() {
                                    copy_idx = Some(idx);
                                }
                            }
                        });
                    }

                    if total > MAX_VISIBLE_PARTS {
                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                            ui.text(format!(
                                "显示第 {}–{} 片（共 {total} 片）",
                                win.start + 1,
                                win.end
                            ))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w_fill();
                            let (_, expand_btn) = ui
                                .row()
                                .h(22)
                                .px(7)
                                .center()
                                .rounded_sm()
                                .bg(pal.card_bg)
                                .border(1, pal.btn_border)
                                .hover(|s| {
                                    s.bg(pal.btn_hover_bg)
                                        .border(1, pal.btn_hover_border)
                                })
                                .children_with_response(|ui| {
                                    ui.text("展开大窗")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(pal.nav_active_fg);
                                });
                            ui.tooltip_with(&expand_btn, "切换为完整窗口查看全部分片进度")
                                .align(Align::End);
                            if expand_btn.clicked() {
                                expand_full = true;
                            }
                        });
                    }
                });
            ui.separator();
        }

        if let Some(idx) = copy_idx {
            self.copy_multipart_index(idx);
        }
        if close_bar {
            self.multipart = None;
        }
        if expand_full {
            self.set_mini_mode(false);
        }
    }

    pub(crate) fn render_multipart_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut copy_idx: Option<usize> = None;
        let mut close_bar = false;

        if let Some(mp) = &self.multipart {
            let total = mp.parts.len();
            let last = mp.last_copied_idx;
            let name = mp.archive_name.clone();
            let copied_cnt = mp.copied_parts.len();
            ui.row()
                .w_fill()
                .px(16)
                .py(8)
                .gap(8)
                .items_center()
                .bg(pal.nav_active_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.text(format!(
                        "多分片导出「{name}」：已复制 {copied_cnt}/{total} 片（当前第 {} 片）",
                        last + 1
                    ))
                    .text_sm()
                    .font_medium()
                    .text_color(pal.nav_active_fg);
                    ui.spacer();
                    for idx in 0..total.min(8) {
                        let is_cur = idx == last;
                        let btn = if is_cur {
                            ui.button(format!("片 {}", idx + 1)).primary().small()
                        } else {
                            ui.button(format!("片 {}", idx + 1)).outline().small()
                        };
                        if btn.clicked() {
                            copy_idx = Some(idx);
                        }
                    }
                    if ui.button("收起").ghost().small().clicked() {
                        close_bar = true;
                    }
                });
        }

        if let Some(idx) = copy_idx {
            self.copy_multipart_index(idx);
        }
        if close_bar {
            self.multipart = None;
        }
    }
}
