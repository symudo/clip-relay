use crate::theme::SemanticPalette;
use crate::ClipRelayApp;
use cpui::{FileDialog, IconName, Ui};
use relay_core::protocol::format_bytes;
use relay_ui_common::{render_window_controls, ThemeChoice, WindowControlAction};

impl ClipRelayApp {
    /// 顶部栏（无边框自定义标题栏：品牌 + 并排快进快出双主按钮 + 右侧高频工具键 + 自绘窗口三键）
    pub(crate) fn render_title_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let bar_height = 50.0;
        let export_label = if self.checked_ids.len() > 1 {
            format!("合并 {} 项送入 AI  Enter", self.checked_ids.len())
        } else {
            "复制送入 AI  Enter".to_string()
        };
        let can_export = !self.items.is_empty();
        let pin_on = self.settings.always_on_top;
        let is_dark = t.is_dark();
        let maximized = ui.window_maximized();
        let mut window_action = WindowControlAction::None;

        ui.row()
            .w_fill()
            .h(bar_height)
            .pl(14.0)
            .pr(8.0)
            .gap(8)
            .items_center()
            .bg(t.background)
            .drag_window()
            .children(|ui| {
                // Brand
                ui.row().gap(8).items_center().children(|ui| {
                    if let Some(logo) = &self.app_logo {
                        ui.image(logo).size(22, 22);
                    }
                    ui.text("ClipRelay").text_size(t.font_size_heading).font_semibold();
                });

                ui.vertical_separator();

                // Side-by-side quick relay actions ("快进快出")
                if ui
                    .button("粘贴入站  Ctrl+V")
                    .icon(IconName::Download)
                    .outline()
                    .tooltip("从系统剪贴板读取文件夹/文件/截图/代码/文本并作为独立项入库 (Ctrl+V)")
                    .clicked()
                {
                    self.trigger_paste_ingest();
                }

                if ui
                    .button(export_label)
                    .icon(IconName::Upload)
                    .primary()
                    .disabled(!can_export)
                    .tooltip("将当前选中项（或勾选的多项组合）无损打包复制到剪贴板送入 AI (Enter)")
                    .clicked()
                {
                    self.trigger_export_ai(None);
                }

                ui.spacer();

                // Right utility controls (no overlapping tooltip on dropdown trigger so menu never clips white edge)
                let add_btn = ui
                    .button("添加")
                    .icon(IconName::Plus)
                    .icon_end(IconName::ChevronDown)
                    .outline()
                    .response();
                ui.dropdown_menu(&add_btn).children(|ui| {
                    if ui
                        .menu_item("选择项目文件夹")
                        .icon(IconName::FolderPlus)
                        .description("自动遵循 .gitignore 保留完整目录层级")
                        .clicked()
                    {
                        ui.show_file_dialog(
                            "pick-folder",
                            FileDialog::open_folder().title("选择要打包入库的文件夹"),
                        );
                    }
                    if ui
                        .menu_item("选择任意文件")
                        .icon(IconName::FilePlus)
                        .description("支持图片、PDF、Office 及任意二进制")
                        .clicked()
                    {
                        ui.show_file_dialog(
                            "pick-files",
                            FileDialog::open_files().title("选择要入库的文件"),
                        );
                    }
                });

                let pin_btn = if pin_on {
                    ui.button("窗口总在最前")
                        .icon(IconName::Pin)
                        .icon_only()
                        .primary()
                        .tooltip("取消窗口总在最前")
                } else {
                    ui.button("窗口总在最前")
                        .icon(IconName::Pin)
                        .icon_only()
                        .outline()
                        .tooltip("窗口总在最前")
                };
                if pin_btn.clicked() {
                    self.settings.always_on_top = !self.settings.always_on_top;
                    self.pending_always_on_top = Some(self.settings.always_on_top);
                    self.tray_menu_dirty = true;
                    self.save_settings_async(false);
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
                    .tooltip("切换深色 / 浅色主题（设置中可恢复跟随系统）")
                    .clicked()
                {
                    self.theme_choice = if is_dark {
                        ThemeChoice::Light
                    } else {
                        ThemeChoice::Dark
                    };
                    self.pending_appearance = Some(self.theme_choice.to_appearance());
                    self.save_settings_async(false);
                }

                if ui
                    .button("设置")
                    .icon(IconName::Settings)
                    .icon_only()
                    .outline()
                    .tooltip("管理本地资料库、浏览器连接与外观主题")
                    .clicked()
                {
                    self.refresh_browser_bridge_state(true);
                    ui.open_dialog("settings");
                }

                ui.vertical_separator();

                // Custom shadcn window controls (Minimize / Maximize-Restore / Close)
                let sem = SemanticPalette::for_theme(&t);
                let close_tooltip = if self.settings.minimize_to_tray && self.tray.is_some() {
                    "最小化到系统托盘（托盘右键可彻底退出）"
                } else {
                    "关闭（彻底退出）"
                };
                window_action = render_window_controls(
                    ui,
                    maximized,
                    sem.red_bg,
                    sem.red_fg,
                    close_tooltip,
                );
            });
        ui.separator();

        match window_action {
            WindowControlAction::Minimize => self.minimize_main_window(ui),
            WindowControlAction::ToggleMaximize => {
                ui.set_window_maximized(!maximized);
            }
            WindowControlAction::Close => self.close_or_hide_main_window(ui),
            WindowControlAction::None => {}
        }
    }

    pub(crate) fn render_status_bar(&self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        ui.separator();
        ui.row()
            .w_fill()
            .h(28)
            .px(14)
            .gap(8)
            .items_center()
            .bg(t.surface)
            .children(|ui| {
                if self.busy_count > 0 {
                    ui.spinner().size(12);
                }
                let status_color = if self.status_is_error {
                    t.danger
                } else {
                    t.muted_foreground
                };
                ui.text(&self.status_text)
                    .text_sm()
                    .text_color(status_color)
                    .truncate()
                    .w_fill();
                let visible_total = self
                    .stats
                    .total_items
                    .saturating_sub(usize::from(self.pending_delete.is_some()));
                ui.text(format!(
                    "{} 条 ({} 置顶) · 占用 {} / 原始 {}",
                    visible_total,
                    self.stats.pinned_items,
                    format_bytes(self.stats.total_stored_bytes),
                    format_bytes(self.stats.total_raw_bytes),
                ))
                .text_sm()
                .muted()
                .tabular_nums(true);
            });
    }
}
