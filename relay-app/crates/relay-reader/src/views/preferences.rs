use crate::config::ReaderConfig;
use crate::state::ClipRelayReaderApp;
use crate::theme::{FontScalePreset, MacPalette};
use crate::widgets::{reader_hotkey_status_pill, section_label};
use cpui::{IconName, Key, Shortcut, Ui};
use relay_core::hotkey::{HotkeyParseError, HotkeySpec, HotkeyStatus, DEFAULT_READER_HOTKEY};
use relay_ui_common::{cpui_shortcut_to_hotkey_result, ThemeChoice};
use std::sync::atomic::Ordering;

impl ClipRelayReaderApp {
    pub(crate) fn render_preferences_view(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut save_needed = false;
        let mut do_hotkey_toggle: Option<bool> = None;
        let mut do_hotkey_apply = false;
        let mut do_hotkey_reset = false;
        let do_hotkey_captured = self.capture_recorded_hotkey(ui, any_input_focused);
        let cfg_path = ReaderConfig::config_path().to_string_lossy().into_owned();

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(22).gap(18).children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text("偏好设置")
                        .text_size(t.font_size_title)
                        .font_semibold();
                    ui.text("保存阅读器独立偏好设置，不会修改本地资料库内容")
                        .text_sm()
                        .muted();
                });

                self.render_preferences_appearance_group(ui, &pal, &mut save_needed);
                self.render_preferences_hotkey_group(
                    ui,
                    &pal,
                    any_input_focused,
                    &mut do_hotkey_toggle,
                    &mut do_hotkey_apply,
                    &mut do_hotkey_reset,
                );
                self.render_preferences_behavior_group(
                    ui,
                    &pal,
                    any_input_focused,
                    &mut save_needed,
                );

                // Config file location
                ui.column().w_fill().gap(6).children(|ui| {
                    section_label(ui, "独立配置文件");
                    ui.column()
                        .w_fill()
                        .p(14)
                        .gap(4)
                        .rounded_lg()
                        .bg(pal.card_bg)
                        .border(1, pal.card_border)
                        .children(|ui| {
                            ui.text(&cfg_path).mono().text_sm().selectable();
                            ui.text("命令行优雅退出参数：--quit")
                                .text_sm()
                                .muted();
                        });
                });
            });
        });

        if let Some(spec) = do_hotkey_captured {
            self.apply_global_hotkey(Some(spec));
        } else if let Some(enable) = do_hotkey_toggle {
            self.toggle_hotkey_enabled(enable);
        } else if do_hotkey_apply {
            self.apply_hotkey_input_text();
        } else if do_hotkey_reset {
            if let Ok(spec) = HotkeySpec::parse(DEFAULT_READER_HOTKEY) {
                self.apply_global_hotkey(Some(spec));
            }
        }

        if save_needed {
            self.save_config();
        }
    }

    fn capture_recorded_hotkey(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
    ) -> Option<HotkeySpec> {
        if !self.hotkey_recording {
            return None;
        }
        *any_input_focused = true;
        if ui.take_key(Key::Escape) {
            self.hotkey_error = None;
            self.set_hotkey_recording(false);
            return None;
        }
        let captured: Vec<Shortcut> = ui.input().shortcuts.clone();
        // Consume Space/Enter before rendering the focused "录制" button so pressing
        // bare Space/Enter does not accidentally activate the button and exit recording.
        let took_space = ui.take_key(Key::Space);
        let took_enter = ui.take_key(Key::Enter);
        let mut saw_shortcut_error = false;
        let mut do_hotkey_captured = None;
        for sc in captured {
            if sc.key == cpui::KeyCode::Named(Key::Escape)
                && !sc.mods.ctrl
                && !sc.mods.alt
                && !sc.mods.shift
                && !sc.mods.cmd
            {
                continue;
            }
            match cpui_shortcut_to_hotkey_result(sc) {
                Ok(spec) => {
                    do_hotkey_captured = Some(spec);
                    break;
                }
                Err(err) => {
                    self.hotkey_error = Some(err.to_string());
                    saw_shortcut_error = true;
                }
            }
        }
        if do_hotkey_captured.is_none() && (took_space || took_enter) && !saw_shortcut_error {
            self.hotkey_error = Some(HotkeyParseError::MissingModifier.to_string());
        }
        do_hotkey_captured
    }

    fn render_preferences_appearance_group(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        save_needed: &mut bool,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "外观");
            ui.column()
                .w_fill()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.row()
                        .w_fill()
                        .px(16)
                        .py(12)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .children(|ui| {
                            ui.column().gap(2).children(|ui| {
                                ui.text("主题外观").font_medium();
                                ui.text("默认跟随系统浅/深色，可随时手动锁定")
                                    .text_sm()
                                    .muted();
                            });
                            let mut tc = self.theme_choice;
                            ui.column().w(220).children(|ui| {
                                if ui.segmented(&mut tc).small().w_fill().children(|g| {
                                    g.item(ThemeChoice::System, "自动");
                                    g.item(ThemeChoice::Light, "浅色");
                                    g.item(ThemeChoice::Dark, "深色");
                                }) {
                                    self.theme_choice = tc;
                                    self.pending_appearance = Some(tc.to_appearance());
                                    *save_needed = true;
                                }
                            });
                        });

                    ui.separator();

                    ui.row()
                        .w_fill()
                        .px(16)
                        .py(12)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .children(|ui| {
                            ui.column().gap(2).children(|ui| {
                                ui.text("界面字号").font_medium();
                                ui.text("整像素对齐，125% 缩放屏幕推荐「清晰」")
                                    .text_sm()
                                    .muted();
                            });
                            let mut fs = self.font_scale;
                            ui.column().w(220).children(|ui| {
                                if ui.segmented(&mut fs).small().w_fill().children(|g| {
                                    g.item(FontScalePreset::Compact, "紧凑");
                                    g.item(FontScalePreset::Standard, "标准");
                                    g.item(FontScalePreset::Comfort, "清晰");
                                }) {
                                    self.font_scale = fs;
                                    self.pending_font_scale = Some(fs);
                                    *save_needed = true;
                                }
                            });
                        });
                });
        });
    }

    fn render_preferences_hotkey_group(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        any_input_focused: &mut bool,
        do_hotkey_toggle: &mut Option<bool>,
        do_hotkey_apply: &mut bool,
        do_hotkey_reset: &mut bool,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "全局快捷键");
            ui.column()
                .w_fill()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.row()
                        .w_fill()
                        .px(16)
                        .py(12)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .children(|ui| {
                            let mut hk_on = self.hotkey_enabled;
                            if ui
                                .switch(
                                    &mut hk_on,
                                    "启用全局呼出快捷键（任意窗口显示 / 隐藏并聚焦搜索）",
                                )
                                .changed()
                            {
                                *do_hotkey_toggle = Some(hk_on);
                            }
                            reader_hotkey_status_pill(ui, &self.hotkey_status, pal);
                        });

                    if self.hotkey_enabled {
                        ui.separator();
                        ui.row()
                            .w_fill()
                            .px(16)
                            .py(12)
                            .items_center()
                            .gap(8)
                            .children(|ui| {
                                let hk_resp = ui
                                    .text_input(&mut self.hotkey_input)
                                    .placeholder("例如：Ctrl+Alt+R")
                                    .w_fill()
                                    .response();
                                if hk_resp.focused() {
                                    *any_input_focused = true;
                                }
                                if hk_resp.submitted() {
                                    *do_hotkey_apply = true;
                                }
                                let rec_label = if self.hotkey_recording {
                                    "请按键… (Esc)"
                                } else {
                                    "录制"
                                };
                                let rec_clicked = if self.hotkey_recording {
                                    ui.button(rec_label)
                                        .icon(IconName::Keyboard)
                                        .primary()
                                        .small()
                                        .clicked()
                                } else {
                                    ui.button(rec_label)
                                        .icon(IconName::Keyboard)
                                        .outline()
                                        .small()
                                        .clicked()
                                };
                                if rec_clicked {
                                    let next = !self.hotkey_recording;
                                    self.set_hotkey_recording(next);
                                }
                                if ui.button("应用").outline().small().clicked() {
                                    *do_hotkey_apply = true;
                                }
                                if ui
                                    .button("恢复默认")
                                    .icon(IconName::RotateCcw)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    *do_hotkey_reset = true;
                                }
                            });
                    }

                    let conflict_msg =
                        self.hotkey_error.as_deref().or_else(|| match &self.hotkey_status {
                            HotkeyStatus::Conflict { reason, .. } => Some(reason.as_str()),
                            _ => None,
                        });
                    if let Some(msg) = conflict_msg {
                        ui.separator();
                        ui.row()
                            .w_fill()
                            .px(16)
                            .py(10)
                            .gap(8)
                            .items_center()
                            .bg(pal.pill_danger_bg)
                            .children(|ui| {
                                ui.icon(IconName::Alert)
                                    .size(14)
                                    .text_color(pal.pill_danger_fg);
                                ui.text(msg)
                                    .text_sm()
                                    .text_color(pal.pill_danger_fg)
                                    .w_fill();
                            });
                    }
                });
        });
    }

    fn render_preferences_behavior_group(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        any_input_focused: &mut bool,
        save_needed: &mut bool,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "读库刷新与复制导出");
            ui.column()
                .w_fill()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.row().w_fill().px(16).py(12).children(|ui| {
                        let mut auto_ref = self.auto_refresh_flag.load(Ordering::Relaxed);
                        if ui
                            .switch(
                                &mut auto_ref,
                                "自动监听数据库变更（目录事件 250ms 防抖 + 2s 文件元数据兜底）",
                            )
                            .changed()
                        {
                            self.auto_refresh_flag.store(auto_ref, Ordering::Relaxed);
                            *save_needed = true;
                        }
                    });
                    ui.separator();
                    ui.row().w_fill().px(16).py(12).children(|ui| {
                        if ui
                            .switch(
                                &mut self.config.minimize_to_tray,
                                "点击关闭按钮 (×) 时最小化到系统托盘常驻（托盘右键可退出）",
                            )
                            .changed()
                        {
                            *save_needed = true;
                        }
                    });
                    ui.separator();
                    ui.row().w_fill().px(16).py(12).children(|ui| {
                        if ui
                            .switch(
                                &mut self.config.direct_paste_on_enter,
                                "按 Enter / Shift+Enter 后自动隐藏窗口并直接粘贴到上一个应用",
                            )
                            .changed()
                        {
                            *save_needed = true;
                        }
                    });
                    ui.separator();
                    ui.row().w_fill().px(16).py(12).children(|ui| {
                        if ui
                            .switch(&mut self.preview_word_wrap, "代码与文本预览默认开启自动换行")
                            .changed()
                        {
                            *save_needed = true;
                        }
                    });
                    ui.separator();
                    ui.row()
                        .w_fill()
                        .px(16)
                        .py(12)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .children(|ui| {
                            ui.column().gap(2).children(|ui| {
                                ui.text("剪贴板复制自动分片阈值 (MB)").font_medium();
                                ui.text("仅影响「复制送入 AI」；设为 0 不分片直出")
                                    .text_sm()
                                    .muted();
                            });
                            let resp = ui
                                .number_input(&mut self.chunk_size_mb_input, 0..=5000)
                                .step(1)
                                .small()
                                .w(120)
                                .response();
                            if resp.focused() {
                                *any_input_focused = true;
                            }
                            if resp.changed() {
                                *save_needed = true;
                            }
                        });
                });
        });
    }
}
