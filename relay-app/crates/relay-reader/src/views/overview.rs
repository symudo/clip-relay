use crate::state::{ClipRelayReaderApp, NavSection};
use crate::theme::MacPalette;
use crate::widgets::{kind_tile_colors, metric_card, section_label, tinted_tile};
use cpui::{FileDialog, IconName, Ui};
use relay_core::protocol::format_bytes;
use relay_core::storage::{default_db_path, ItemKind};
use relay_ui_common::{format_short_time, kind_icon, kind_label};

impl ClipRelayReaderApp {
    pub(crate) fn render_overview_view(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let db_str = self.db_path.to_string_lossy().into_owned();
        let default_path = default_db_path();
        let is_default = self.db_path == default_path;
        let archive_cnt = self.count_for_nav(NavSection::Archives);
        let media_cnt = self.count_for_nav(NavSection::MediaFiles);
        let recent_ids: Vec<(String, String, ItemKind, usize, i64)> = self
            .items
            .iter()
            .take(6)
            .map(|it| (it.id.clone(), it.title.clone(), it.kind, it.raw_size, it.updated_at))
            .collect();
        let mut jump_to_item: Option<String> = None;
        let mut open_picker = false;
        let mut reset_default = false;
        let mut do_refresh = false;
        let mut goto_bridge = false;
        let mut goto_all = false;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(22).gap(18).children(|ui| {
                // Header
                ui.row().w_fill().items_center().justify_between().children(|ui| {
                    ui.column().gap(2).children(|ui| {
                        ui.text("资料库概览")
                            .text_size(t.font_size_title)
                            .font_semibold();
                        ui.text("以只读方式浏览本地资料库，随时筛选并直接发送到浏览器 AI 对话")
                            .text_sm()
                            .muted();
                    });
                    ui.row().gap(8).children(|ui| {
                        if ui.button("打开外部 .db").icon(IconName::FolderOpen).outline().clicked() {
                            open_picker = true;
                        }
                        if ui.button("立即刷新").icon(IconName::Zap).primary().clicked() {
                            do_refresh = true;
                        }
                    });
                });

                self.render_overview_db_card(ui, &pal, &db_str, is_default, &mut reset_default);

                // Card 2: 4-metric storage grid
                ui.grid_cols(4).w_fill().gap(12).children(|ui| {
                    metric_card(
                        ui,
                        "总条目",
                        &self.stats.total_items.to_string(),
                        &format!("置顶 {} 条", self.stats.pinned_items),
                        &pal,
                    );
                    metric_card(
                        ui,
                        "归档与代码",
                        &archive_cnt.to_string(),
                        "保留完整目录树",
                        &pal,
                    );
                    metric_card(
                        ui,
                        "图片与文件",
                        &media_cnt.to_string(),
                        "无损二进制存储",
                        &pal,
                    );
                    metric_card(
                        ui,
                        "存储占用",
                        &format_bytes(self.stats.total_stored_bytes),
                        &format!("原始 {}", format_bytes(self.stats.total_raw_bytes)),
                        &pal,
                    );
                });

                self.render_overview_bridge_card(ui, &pal, &mut goto_bridge);
                Self::render_overview_recent_card(
                    ui,
                    &pal,
                    t.muted_foreground,
                    &recent_ids,
                    &mut goto_all,
                    &mut jump_to_item,
                );
            });
        });

        if open_picker {
            ui.show_file_dialog(
                "open-db",
                FileDialog::open_files().title("选择要只读打开的 ClipRelay 数据库 (.db)"),
            );
        }
        if reset_default {
            self.switch_db_path(default_db_path(), false);
        }
        if do_refresh {
            self.trigger_refresh(false);
        }
        if goto_bridge {
            self.nav = NavSection::Bridge;
        }
        if goto_all {
            self.nav = NavSection::AllItems;
        }
        if let Some(id) = jump_to_item {
            self.nav = NavSection::AllItems;
            self.select_item(id);
        }
    }

    fn render_overview_db_card(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        db_str: &str,
        is_default: bool,
        reset_default: &mut bool,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "本地资料库来源");
            ui.column()
                .w_fill()
                .p(16)
                .gap(10)
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.row().w_fill().items_center().justify_between().gap(12).children(|ui| {
                        ui.row().gap(10).items_center().children(|ui| {
                            tinted_tile(ui, IconName::Archive, pal.tile_blue_bg, pal.tile_blue_fg);
                            ui.column().gap(2).children(|ui| {
                                ui.text(if is_default {
                                    "默认 ClipRelay 本地资料库"
                                } else {
                                    "外部只读资料库文件"
                                })
                                .font_semibold();
                                ui.text(db_str).mono().text_sm().muted().selectable();
                            });
                        });
                        if !is_default && ui.button("切回默认库").outline().small().clicked() {
                            *reset_default = true;
                        }
                    });

                    if let Some(err) = &self.db_error {
                        ui.row()
                            .w_fill()
                            .p(10)
                            .gap(8)
                            .rounded_md()
                            .bg(pal.pill_danger_bg)
                            .border(1, pal.pill_danger_border)
                            .children(|ui| {
                                ui.text(err).text_sm().text_color(pal.pill_danger_fg);
                            });
                    } else {
                        ui.text("支持直接将任意资料库备份文件拖入此窗口只读查看，不会影响主程序正常保存。")
                            .text_sm()
                            .muted();
                    }
                });
        });
    }

    fn render_overview_bridge_card(
        &self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        goto_bridge: &mut bool,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "浏览器连接");
            ui.row()
                .w_fill()
                .p(16)
                .items_center()
                .justify_between()
                .gap(12)
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.row().gap(10).items_center().children(|ui| {
                        tinted_tile(ui, IconName::Zap, pal.tile_teal_bg, pal.tile_teal_fg);
                        ui.column().gap(2).children(|ui| {
                            ui.text(if self.bridge_clients > 0 {
                                format!("已连接 {} 个浏览器扩展通道", self.bridge_clients)
                            } else {
                                "桌面连接服务已就绪，等待浏览器扩展接入".to_string()
                            })
                            .font_semibold();
                            ui.text(format!(
                                "Chrome {} · Edge {} · Firefox {}",
                                if self.reg_status.chrome_registered { "已连接" } else { "未连接" },
                                if self.reg_status.edge_registered { "已连接" } else { "未连接" },
                                if self.reg_status.firefox_registered { "已连接" } else { "未连接" },
                            ))
                            .text_sm()
                            .muted();
                        });
                    });
                    if ui.button("管理连接").outline().small().clicked() {
                        *goto_bridge = true;
                    }
                });
        });
    }

    fn render_overview_recent_card(
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        muted_fg: cpui::Color,
        recent_ids: &[(String, String, ItemKind, usize, i64)],
        goto_all: &mut bool,
        jump_to_item: &mut Option<String>,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            ui.row().w_fill().items_center().justify_between().px(4).children(|ui| {
                ui.text("最近记录").text_sm().font_semibold().muted();
                if !recent_ids.is_empty() && ui.button("查看全部").ghost().small().clicked() {
                    *goto_all = true;
                }
            });
            ui.column()
                .w_fill()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    if recent_ids.is_empty() {
                        ui.column().w_fill().p(24).center().gap(6).children(|ui| {
                            ui.text("当前数据库中暂无条目").font_medium().muted();
                            ui.text("使用主程序 clip-relay.exe 捕获或粘贴内容后，此处会自动无感刷新")
                                .text_sm()
                                .muted();
                        });
                    } else {
                        for (idx, (id, title, kind, size, updated)) in recent_ids.iter().enumerate() {
                            if idx > 0 {
                                ui.separator();
                            }
                            let (_, resp) = ui
                                .row()
                                .w_fill()
                                .px(14)
                                .py(10)
                                .gap(10)
                                .items_center()
                                .bg(pal.card_bg)
                                .hover(|s| s.bg(pal.row_hover_bg))
                                .children_with_response(|ui| {
                                    let (tbg, tfg) = kind_tile_colors(*kind, pal);
                                    tinted_tile(ui, kind_icon(*kind), tbg, tfg);
                                    ui.column().w_fill().gap(2).children(|ui| {
                                        ui.text(title).font_medium().truncate();
                                        ui.text(format!(
                                            "{} · {} · {}",
                                            kind_label(*kind),
                                            format_bytes(*size),
                                            format_short_time(*updated)
                                        ))
                                        .text_sm()
                                        .muted();
                                    });
                                    ui.icon(IconName::ChevronRight)
                                        .size(14)
                                        .text_color(muted_fg);
                                });
                            if resp.clicked() {
                                *jump_to_item = Some(id.clone());
                            }
                        }
                    }
                });
        });
    }
}
