use crate::theme::{FontScalePreset, SemanticPalette};
use crate::ui::{
    browser_status_badge, hotkey_status_badge, ide_pipe_status_badge, opaque_muted_card_button,
    setting_number_row,
};
use crate::worker::spawn_copy_text;
use crate::ClipRelayApp;
use cpui::{Align, IconName, Key, Shortcut, Sizing, Theme, Ui};
use relay_core::clipboard::parse_excluded_apps_input;
use relay_core::hotkey::{HotkeyParseError, HotkeySpec, HotkeyStatus, DEFAULT_RELAY_HOTKEY};
use relay_core::ingest_pipe::{EndpointPublishState, IngestPipeState, IngestPipeStatus};
use relay_core::register::{
    expected_reader_exe, parse_chrome_extension_ids, register_native_host, resolve_reader_exe,
    save_chrome_extension_ids, unregister_native_host,
};
use relay_ui_common::{cpui_shortcut_to_hotkey_result, ThemeChoice};
use std::sync::Arc;

#[derive(Default)]
struct SettingsDialogActions {
    save_regular: bool,
    save_with_retention: bool,
    excluded_apps_commit: bool,
    close_now: bool,
    do_browser_connect: bool,
    do_browser_recheck: bool,
    do_browser_disconnect: bool,
    do_copy_ide_pipe: bool,
    do_restart_ide_pipe: bool,
    do_hotkey_toggle: Option<bool>,
    do_hotkey_apply: bool,
    do_hotkey_reset: bool,
    do_hotkey_captured: Option<HotkeySpec>,
}

impl ClipRelayApp {
    /// 设置弹窗（自带右上角关闭 `×` + 严格居中全宽布局 + 统一浏览器连接 + 大号清晰「完成」按钮）
    pub(crate) fn render_settings_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
    ) {
        let t = ui.theme();
        let sem = SemanticPalette::for_theme(&t);
        let ide_pipe_status = self.current_ingest_pipe_status();
        let mut actions = SettingsDialogActions::default();

        self.handle_hotkey_recording_input(ui, any_input_focused, &mut actions);

        ui.dialog("settings")
            .panel(|s| s.h(Sizing::Percent(0.84)).max_h(680).p(0).gap(0))
            .children(|ui| {
                ui.column().w_fill().h_fill().gap(0).children(|ui| {
                    // Fixed dialog header with clear title, description, and top-right close button (×)
                    ui.row()
                        .w_fill()
                        .px(20)
                        .py(14)
                        .items_center()
                        .justify_between()
                        .gap(12)
                        .children(|ui| {
                            ui.column().w_fill().gap(3).children(|ui| {
                                ui.heading("设置");
                                ui.text("管理本地资料库、浏览器连接、传输设置与外观主题")
                                    .text_sm()
                                    .muted();
                            });
                            let (_, x_resp) = ui
                                .row()
                                .size(30, 30)
                                .center()
                                .bg(t.muted.alpha(0.0))
                                .border(1, t.border)
                                .rounded_sm()
                                .hover(|s| s.bg(t.muted))
                                .children_with_response(|ui| {
                                    ui.icon(IconName::Close)
                                        .size(14)
                                        .text_color(t.foreground);
                                });
                            ui.tooltip_with(&x_resp, "关闭设置 (Esc)")
                                .align(Align::End);
                            if x_resp.clicked() {
                                actions.close_now = true;
                            }
                        });

                    ui.separator();

                    ui.scroll().fill().children(|ui| {
                        ui.column().w_fill().px(20).py(16).gap(14).children(|ui| {
                            self.render_settings_hotkey_section(
                                ui,
                                &t,
                                &sem,
                                any_input_focused,
                                &mut actions,
                            );
                            self.render_settings_browser_section(
                                ui,
                                &t,
                                &sem,
                                any_input_focused,
                                &mut actions,
                            );
                            self.render_settings_ide_pipe_section(
                                ui,
                                &t,
                                &sem,
                                &ide_pipe_status,
                                &mut actions,
                            );
                            self.render_settings_appearance_section(ui, &mut actions);
                            self.render_settings_storage_and_privacy_section(
                                ui,
                                any_input_focused,
                                &mut actions,
                            );
                            self.render_settings_advanced_section(
                                ui,
                                &t,
                                &sem,
                                &ide_pipe_status,
                            );
                        });
                    });

                    ui.separator();

                    ui.row()
                        .w_fill()
                        .px(20)
                        .py(12)
                        .justify_end()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("完成").primary().w(104).clicked() {
                                actions.close_now = true;
                            }
                        });
                });
            });

        self.apply_settings_dialog_actions(ui, actions, ide_pipe_status.pipe_name);
    }

    fn handle_hotkey_recording_input(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        actions: &mut SettingsDialogActions,
    ) {
        if !(self.hotkey_recording && ui.is_dialog_open("settings")) {
            return;
        }
        *any_input_focused = true;
        if ui.take_key(Key::Escape) {
            self.hotkey_error = None;
            self.set_hotkey_recording(false);
            return;
        }
        let captured: Vec<Shortcut> = ui.input().shortcuts.clone();
        // Consume Space/Enter before rendering the focused "录制" button so pressing
        // bare Space/Enter does not accidentally activate the button and exit recording.
        let took_space = ui.take_key(Key::Space);
        let took_enter = ui.take_key(Key::Enter);
        let mut saw_shortcut_error = false;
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
                    actions.do_hotkey_captured = Some(spec);
                    break;
                }
                Err(err) => {
                    self.hotkey_error = Some(err.to_string());
                    saw_shortcut_error = true;
                }
            }
        }
        if actions.do_hotkey_captured.is_none() && (took_space || took_enter) && !saw_shortcut_error
        {
            self.hotkey_error = Some(HotkeyParseError::MissingModifier.to_string());
        }
    }

    fn render_settings_hotkey_section(
        &mut self,
        ui: &mut Ui<'_>,
        t: &Theme,
        sem: &SemanticPalette,
        any_input_focused: &mut bool,
        actions: &mut SettingsDialogActions,
    ) {
        // Global summon hotkey card (immediately visible without scrolling)
        ui.column()
            .w_fill()
            .p(12)
            .gap(8)
            .bg(t.muted)
            .border(1, t.border)
            .rounded_md()
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(8)
                    .children(|ui| {
                        let mut hk_on = self.hotkey_enabled;
                        if ui.switch(&mut hk_on, "全局呼出快捷键").changed() {
                            actions.do_hotkey_toggle = Some(hk_on);
                        }
                        hotkey_status_badge(ui, &self.hotkey_status, sem);
                    });

                ui.text("任意窗口按快捷键显示 / 隐藏主窗口并自动聚焦搜索栏")
                    .text_sm()
                    .muted();

                if self.hotkey_enabled {
                    ui.row()
                        .w_fill()
                        .items_center()
                        .gap(6)
                        .children(|ui| {
                            let hk_resp = ui
                                .text_input(&mut self.hotkey_input)
                                .placeholder("例如：Ctrl+Alt+V")
                                .w_fill()
                                .response();
                            if hk_resp.focused() {
                                *any_input_focused = true;
                            }
                            if hk_resp.submitted() {
                                actions.do_hotkey_apply = true;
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
                                opaque_muted_card_button(
                                    ui,
                                    Some(IconName::Keyboard),
                                    rec_label,
                                    false,
                                    t,
                                    sem,
                                )
                            };
                            if rec_clicked {
                                let next = !self.hotkey_recording;
                                self.set_hotkey_recording(next);
                            }
                            if opaque_muted_card_button(ui, None, "应用", false, t, sem) {
                                actions.do_hotkey_apply = true;
                            }
                            if opaque_muted_card_button(
                                ui,
                                Some(IconName::RotateCcw),
                                "重置",
                                false,
                                t,
                                sem,
                            ) {
                                actions.do_hotkey_reset = true;
                            }
                        });
                }

                let conflict_msg = self.hotkey_error.as_deref().or(match &self.hotkey_status {
                    HotkeyStatus::Conflict { reason, .. } => Some(reason.as_str()),
                    _ => None,
                });
                if let Some(msg) = conflict_msg {
                    ui.row()
                        .w_fill()
                        .px(8)
                        .py(6)
                        .gap(6)
                        .items_center()
                        .rounded_sm()
                        .bg(sem.red_bg)
                        .border(1, sem.red_border)
                        .children(|ui| {
                            ui.icon(IconName::Alert).size(13).text_color(sem.red_fg);
                            ui.text(msg).text_sm().text_color(sem.red_fg).w_fill();
                        });
                }
            });
    }

    fn render_settings_browser_section(
        &mut self,
        ui: &mut Ui<'_>,
        t: &Theme,
        sem: &SemanticPalette,
        any_input_focused: &mut bool,
        actions: &mut SettingsDialogActions,
    ) {
        // Browser Connection unified pairing card
        let any_reg = self.browser_reg_status.any_registered();
        let stale_path = any_reg && !self.browser_reg_status.exe_matches;
        ui.column()
            .w_fill()
            .p(12)
            .gap(10)
            .bg(t.muted)
            .border(1, t.border)
            .rounded_md()
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(8)
                    .children(|ui| {
                        ui.column().gap(2).children(|ui| {
                            ui.text("浏览器连接").font_semibold();
                            ui.text("无需开放网络端口，连接后可在浏览器扩展中直接读取本地资料库")
                                .text_sm()
                                .muted();
                        });
                    });

                // Status pills for Chrome, Edge, Firefox
                ui.row().w_fill().gap(8).children(|ui| {
                    browser_status_badge(
                        ui,
                        "Chrome",
                        self.browser_reg_status.chrome_registered,
                        sem,
                    );
                    browser_status_badge(
                        ui,
                        "Edge",
                        self.browser_reg_status.edge_registered,
                        sem,
                    );
                    browser_status_badge(
                        ui,
                        "Firefox",
                        self.browser_reg_status.firefox_registered,
                        sem,
                    );
                });

                if stale_path {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(8)
                        .rounded_sm()
                        .bg(sem.amber_bg)
                        .border(1, sem.amber_border)
                        .children(|ui| {
                            ui.text("检测到应用文件夹位置已变化，请点击下方「一键修复连接」自动更新。")
                                .text_sm()
                                .text_color(sem.amber_fg);
                        });
                } else if self.reader_exe_path.is_none() {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(8)
                        .rounded_sm()
                        .bg(sem.amber_bg)
                        .border(1, sem.amber_border)
                        .children(|ui| {
                            ui.text("当前目录未找到浏览器连接配套组件，请确认程序包文件完整。")
                                .text_sm()
                                .text_color(sem.amber_fg);
                        });
                }

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("Chrome / Edge 扩展 ID（在浏览器扩展「本地库」页点击「复制浏览器 ID」后粘贴）")
                        .text_sm()
                        .font_medium();
                    let id_resp = ui
                        .text_input(&mut self.browser_chrome_ids_input)
                        .placeholder("例如：abcdefghijklmnopabcdefghijklmnop（支持逗号分隔多个）")
                        .w_fill()
                        .response();
                    if id_resp.focused() {
                        *any_input_focused = true;
                    }
                    let parsed_cnt =
                        parse_chrome_extension_ids(&self.browser_chrome_ids_input).len();
                    ui.text(format!(
                        "已识别 {parsed_cnt} 个有效扩展 ID（Firefox 会自动配对，无需手填）"
                    ))
                    .text_sm()
                    .muted();
                });

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    let connect_label = if stale_path {
                        "一键修复连接"
                    } else if any_reg {
                        "更新连接"
                    } else {
                        "连接浏览器"
                    };
                    if ui
                        .button(connect_label)
                        .icon(IconName::Shield)
                        .primary()
                        .small()
                        .clicked()
                    {
                        actions.do_browser_connect = true;
                    }
                    if opaque_muted_card_button(ui, None, "检查状态", false, t, sem) {
                        actions.do_browser_recheck = true;
                    }
                    ui.spacer();
                    if any_reg
                        && opaque_muted_card_button(ui, None, "断开连接", false, t, sem)
                    {
                        actions.do_browser_disconnect = true;
                    }
                });
            });
    }

    fn render_settings_ide_pipe_section(
        &self,
        ui: &mut Ui<'_>,
        t: &Theme,
        sem: &SemanticPalette,
        ide_pipe_status: &IngestPipeStatus,
        actions: &mut SettingsDialogActions,
    ) {
        // IDE Direct Ingest pipe diagnostics card
        ui.column()
            .w_fill()
            .p(12)
            .gap(10)
            .bg(t.muted)
            .border(1, t.border)
            .rounded_md()
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(8)
                    .children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.text("IDE 直推连接").font_semibold();
                            ui.text("供 VS Code / JetBrains 插件通过本地命名管道直推代码与文件，无需开放网络端口")
                                .text_sm()
                                .muted();
                        });
                        ide_pipe_status_badge(ui, ide_pipe_status.state, sem);
                    });

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    let endpoint_hint = match ide_pipe_status.endpoint_state {
                        EndpointPublishState::Published => "端点发现文件已就绪",
                        EndpointPublishState::Failed => "端点发现文件写入失败",
                        EndpointPublishState::Disabled => "已禁用端点发现文件写入",
                        EndpointPublishState::NotPublished => match ide_pipe_status.state {
                            IngestPipeState::Unsupported => {
                                "仅 Windows 平台支持本地命名管道直推"
                            }
                            IngestPipeState::Starting => "正在初始化本地命名管道…",
                            _ => "端点发现文件尚未生成",
                        },
                    };
                    ui.text(endpoint_hint).text_sm().muted();
                });

                if ide_pipe_status.state == IngestPipeState::Degraded {
                    let guidance = ide_pipe_status.last_error.as_deref().unwrap_or(
                        "命名管道已监听，但端点发现文件写入失败，IDE 插件可能无法自动发现当前实例。",
                    );
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(8)
                        .rounded_sm()
                        .bg(sem.amber_bg)
                        .border(1, sem.amber_border)
                        .children(|ui| {
                            ui.text(guidance)
                                .text_sm()
                                .text_color(sem.amber_fg)
                                .w_fill();
                        });
                } else if ide_pipe_status.state == IngestPipeState::Failed {
                    let guidance = ide_pipe_status
                        .last_error
                        .as_deref()
                        .unwrap_or("IDE 命名管道未能正常启动，请点击下方「重启管道」重试。");
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(8)
                        .rounded_sm()
                        .bg(sem.red_bg)
                        .border(1, sem.red_border)
                        .children(|ui| {
                            ui.text(guidance)
                                .text_sm()
                                .text_color(sem.red_fg)
                                .w_fill();
                        });
                }

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if opaque_muted_card_button(
                        ui,
                        Some(IconName::Copy),
                        "复制管道名称",
                        false,
                        t,
                        sem,
                    ) {
                        actions.do_copy_ide_pipe = true;
                    }
                    let restart_label = if self.ingest_pipe_restarting {
                        "重启中…"
                    } else {
                        "重启管道"
                    };
                    let emphasize_restart = !self.ingest_pipe_restarting
                        && matches!(
                            ide_pipe_status.state,
                            IngestPipeState::Failed
                                | IngestPipeState::Degraded
                                | IngestPipeState::Stopped
                        );
                    let restart_clicked = if emphasize_restart {
                        ui.button(restart_label).primary().small().clicked()
                    } else {
                        opaque_muted_card_button(
                            ui,
                            None,
                            restart_label,
                            self.ingest_pipe_restarting,
                            t,
                            sem,
                        )
                    };
                    if restart_clicked {
                        actions.do_restart_ide_pipe = true;
                    }
                });
            });
    }

    fn render_settings_appearance_section(
        &mut self,
        ui: &mut Ui<'_>,
        actions: &mut SettingsDialogActions,
    ) {
        // Appearance setting row
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(12)
            .children(|ui| {
                ui.text("外观主题").font_medium();
                let mut tc = self.theme_choice;
                ui.column().w(240).children(|ui| {
                    if ui.segmented(&mut tc).small().w_fill().children(|g| {
                        g.item(ThemeChoice::System, "跟随系统");
                        g.item(ThemeChoice::Light, "浅色");
                        g.item(ThemeChoice::Dark, "深色");
                    }) {
                        self.theme_choice = tc;
                        self.pending_appearance = Some(tc.to_appearance());
                        actions.save_regular = true;
                    }
                });
            });

        // Font clarity & size preset (integer logical pixels for crisp Windows Hinting)
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(12)
            .children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text("界面字号").font_medium();
                    ui.text("均采用整像素对齐；125% 缩放屏推荐「清晰」")
                        .text_sm()
                        .muted();
                });
                let mut fs = self.font_scale;
                ui.column().w(240).children(|ui| {
                    if ui.segmented(&mut fs).small().w_fill().children(|g| {
                        g.item(FontScalePreset::Compact, "紧凑");
                        g.item(FontScalePreset::Standard, "标准");
                        g.item(FontScalePreset::Comfort, "清晰");
                    }) {
                        self.font_scale = fs;
                        self.pending_font_scale = Some(fs);
                        actions.save_regular = true;
                    }
                });
            });
    }

    fn render_settings_storage_and_privacy_section(
        &mut self,
        ui: &mut Ui<'_>,
        any_input_focused: &mut bool,
        actions: &mut SettingsDialogActions,
    ) {
        // Numeric setting rows (uniform right-aligned inputs)
        if setting_number_row(
            ui,
            "单归档体积上限 (MB)",
            Some("文件夹扫描先遵循 .gitignore，最终按压缩后归档体积校验"),
            &mut self.set_max_archive_mb,
            5..=500,
            5,
            any_input_focused,
        ) {
            actions.save_regular = true;
        }
        if setting_number_row(
            ui,
            "自动分片阈值 (MB)",
            Some("设为 0 不分片直出；默认 6 MB 兼顾浏览器与远程桌面粘贴流畅度"),
            &mut self.set_chunk_size_mb,
            0..=5000,
            1,
            any_input_focused,
        ) {
            actions.save_regular = true;
        }
        if setting_number_row(
            ui,
            "历史最多保留条数",
            None,
            &mut self.set_max_items,
            10..=5000,
            10,
            any_input_focused,
        ) {
            actions.save_with_retention = true;
        }
        if setting_number_row(
            ui,
            "单库最大总容量 (MB)",
            None,
            &mut self.set_max_total_mb,
            50..=20_000,
            50,
            any_input_focused,
        ) {
            actions.save_with_retention = true;
        }

        ui.separator();

        if ui
            .switch(
                &mut self.settings.exclude_sensitive_by_default,
                "入库归档时默认取消勾选敏感文件（.env / 私钥 / 凭证）",
            )
            .changed()
        {
            actions.save_regular = true;
        }

        if ui
            .switch(
                &mut self.settings.minimize_to_tray,
                "点击关闭按钮 (×) 时最小化到系统托盘常驻（托盘右键可退出）",
            )
            .changed()
        {
            actions.save_regular = true;
        }

        if ui
            .switch(
                &mut self.settings.direct_paste_on_enter,
                "按 Enter / Shift+Enter 后自动隐藏窗口并直接粘贴到上一个应用",
            )
            .changed()
        {
            actions.save_regular = true;
        }

        if ui
            .switch(
                &mut self.settings.respect_privacy_formats,
                "自动捕获时跳过 Windows 隐私格式（密码管理器 / 隐藏剪贴板项）",
            )
            .changed()
        {
            actions.save_regular = true;
        }

        ui.column().w_fill().gap(4).children(|ui| {
            ui.text("自动捕获排除应用（可执行文件名，逗号分隔）")
                .text_sm()
                .font_medium();
            let excluded_resp = ui
                .text_input(&mut self.set_excluded_apps_input)
                .placeholder("例如：1password.exe, bitwarden.exe, keepass.exe")
                .w_fill()
                .response();
            if excluded_resp.focused() {
                *any_input_focused = true;
            }
            let parsed_excluded = parse_excluded_apps_input(&self.set_excluded_apps_input);
            if excluded_resp.submitted() || excluded_resp.lost_focus() {
                actions.excluded_apps_commit = true;
            }
            ui.text(format!(
                "已配置 {} 个排除进程（回车、失焦或关闭设置后生效；仅对自动捕获生效）",
                parsed_excluded.len()
            ))
            .text_sm()
            .muted();
        });
    }

    fn render_settings_advanced_section(
        &mut self,
        ui: &mut Ui<'_>,
        t: &Theme,
        sem: &SemanticPalette,
        ide_pipe_status: &IngestPipeStatus,
    ) {
        let db_path_str = self.core.db_path.display().to_string();
        let reader_exe_display = self
            .reader_exe_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| format!("未找到（预期位于 {}）", expected_reader_exe().display()));
        let chrome_manifest_display = self
            .browser_reg_status
            .chrome_manifest_path
            .display()
            .to_string();
        let firefox_manifest_display = self
            .browser_reg_status
            .firefox_manifest_path
            .display()
            .to_string();
        let ide_pipe_name_display = ide_pipe_status.pipe_name.as_str();
        let ide_endpoint_path_display = ide_pipe_status.endpoint_path.display().to_string();

        // Expandable Advanced details (collapsed by default)
        ui.column()
            .w_fill()
            .bg(t.muted)
            .border(1, t.border)
            .rounded_md()
            .children(|ui| {
                let (_, toggle_resp) = ui
                    .row()
                    .w_fill()
                    .px(12)
                    .py(8)
                    .gap(6)
                    .items_center()
                    .hover(|s| s.bg(sem.btn_hover_bg))
                    .children_with_response(|ui| {
                        ui.icon(if self.settings_show_advanced {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(13)
                        .text_color(t.muted_foreground);
                        ui.text("高级详情").text_sm().font_medium();
                        ui.spacer();
                        ui.text(if self.settings_show_advanced {
                            "收起"
                        } else {
                            "查看本地路径与诊断信息"
                        })
                        .text_sm()
                        .muted();
                    });
                if toggle_resp.clicked() {
                    self.settings_show_advanced = !self.settings_show_advanced;
                }
                if self.settings_show_advanced {
                    ui.separator();
                    ui.column().w_fill().px(12).py(10).gap(6).children(|ui| {
                        ui.text("本地资料库位置").text_sm().muted();
                        ui.text(&db_path_str)
                            .mono()
                            .text_sm()
                            .selectable()
                            .w_fill();
                        ui.text("浏览器连接宿主程序").text_sm().muted();
                        ui.text(&reader_exe_display)
                            .mono()
                            .text_sm()
                            .selectable()
                            .w_fill();
                        ui.text("Chrome / Edge 连接清单").text_sm().muted();
                        ui.text(&chrome_manifest_display)
                            .mono()
                            .text_sm()
                            .selectable()
                            .w_fill();
                        ui.text("Firefox 连接清单").text_sm().muted();
                        ui.text(&firefox_manifest_display)
                            .mono()
                            .text_sm()
                            .selectable()
                            .w_fill();
                        ui.text("IDE 直推管道名称").text_sm().muted();
                        ui.text(ide_pipe_name_display)
                            .mono()
                            .text_sm()
                            .selectable()
                            .w_fill();
                        ui.text("IDE 端点发现文件").text_sm().muted();
                        ui.text(&ide_endpoint_path_display)
                            .mono()
                            .text_sm()
                            .selectable()
                            .w_fill();
                    });
                }
            });
    }

    fn apply_settings_dialog_actions(
        &mut self,
        ui: &mut Ui<'_>,
        mut actions: SettingsDialogActions,
        ide_pipe_name_display: String,
    ) {
        if actions.do_browser_connect {
            let ids = parse_chrome_extension_ids(&self.browser_chrome_ids_input);
            if let Err(err) = save_chrome_extension_ids(&ids) {
                self.push_toast(err, true);
            } else if let Some(reader_exe) = resolve_reader_exe() {
                match register_native_host(&reader_exe, &ids) {
                    Ok(msg) => {
                        self.refresh_browser_bridge_state(false);
                        self.push_toast(msg, false);
                    }
                    Err(err) => self.push_toast(err, true),
                }
            } else {
                self.push_toast(
                    "未在当前目录找到浏览器连接配套组件，请确认应用文件完整后再试",
                    true,
                );
            }
        }
        if actions.do_browser_recheck {
            self.refresh_browser_bridge_state(true);
            self.push_toast("已更新浏览器连接状态", false);
        }
        if actions.do_browser_disconnect {
            match unregister_native_host() {
                Ok(msg) => {
                    self.refresh_browser_bridge_state(false);
                    self.push_toast(msg, false);
                }
                Err(err) => self.push_toast(err, true),
            }
        }
        if actions.do_copy_ide_pipe {
            spawn_copy_text(
                Arc::clone(&self.core),
                ide_pipe_name_display,
                "已复制 IDE 直推管道名称".to_string(),
                self.tx.clone(),
                self.waker.clone(),
            );
        }
        if actions.do_restart_ide_pipe {
            self.restart_ingest_pipe();
        }

        if let Some(spec) = actions.do_hotkey_captured {
            self.apply_global_hotkey(Some(spec));
        } else if let Some(enable) = actions.do_hotkey_toggle {
            self.toggle_hotkey_enabled(enable);
        } else if actions.do_hotkey_apply {
            self.apply_hotkey_input_text();
        } else if actions.do_hotkey_reset {
            if let Ok(spec) = HotkeySpec::parse(DEFAULT_RELAY_HOTKEY) {
                self.apply_global_hotkey(Some(spec));
            }
        }

        if actions.close_now {
            ui.close_dialog("settings");
        }
        let dialog_open_now = ui.is_dialog_open("settings");
        let dialog_just_closed = self.settings_dialog_open && !dialog_open_now;
        self.settings_dialog_open = dialog_open_now;
        if !dialog_open_now {
            self.set_hotkey_recording(false);
        }

        if (actions.excluded_apps_commit || actions.close_now || dialog_just_closed)
            && parse_excluded_apps_input(&self.set_excluded_apps_input)
                != self.settings.excluded_apps
        {
            actions.save_regular = true;
        }
        if actions.save_with_retention {
            self.save_settings_async(true);
        } else if actions.save_regular {
            self.save_settings_async(false);
        }
    }
}
