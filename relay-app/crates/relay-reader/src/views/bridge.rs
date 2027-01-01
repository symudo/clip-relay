use crate::config::{parse_chrome_extension_ids, ReaderConfig};
use crate::pipe::pipe_name;
use crate::register::{
    inspect_registration_status, register_native_host, unregister_native_host,
    FIREFOX_EXTENSION_ID, NATIVE_HOST_NAME,
};
use crate::state::ClipRelayReaderApp;
use crate::theme::MacPalette;
use crate::widgets::{section_label, status_kv_row};
use cpui::{IconName, Ui};

impl ClipRelayReaderApp {
    pub(crate) fn render_bridge_view(&mut self, ui: &mut Ui<'_>, any_input_focused: &mut bool) {
        let t = ui.theme();
        let pal = MacPalette::for_theme(&t);
        let mut do_register = false;
        let mut do_unregister = false;
        let mut do_recheck = false;
        let current_exe_display = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(22).gap(18).children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text("浏览器连接")
                        .text_size(t.font_size_title)
                        .font_semibold();
                    ui.text("无需开放网络端口，安全连接本地资料库与浏览器扩展")
                        .text_sm()
                        .muted();
                });

                self.render_bridge_status_card(ui, &pal);
                self.render_bridge_registration_card(
                    ui,
                    &pal,
                    any_input_focused,
                    &mut do_register,
                    &mut do_recheck,
                    &mut do_unregister,
                );
                self.render_bridge_tech_details_card(ui, &pal, &t, &current_exe_display);
            });
        });

        if do_register {
            let ids = parse_chrome_extension_ids(&self.chrome_ids_input);
            self.config.chrome_extension_ids = ids.clone();
            self.save_config_with_extension_ids();
            let exe = std::env::current_exe().unwrap_or_default();
            match register_native_host(&exe, &ids) {
                Ok(msg) => {
                    self.reg_status = inspect_registration_status(&exe);
                    self.push_toast(msg, false);
                }
                Err(err) => self.push_toast(err, true),
            }
        }
        if do_unregister {
            let exe = std::env::current_exe().unwrap_or_default();
            match unregister_native_host() {
                Ok(msg) => {
                    self.reg_status = inspect_registration_status(&exe);
                    self.push_toast(msg, false);
                }
                Err(err) => self.push_toast(err, true),
            }
        }
        if do_recheck {
            let latest_ids = ReaderConfig::load().chrome_extension_ids;
            self.config.chrome_extension_ids = latest_ids.clone();
            self.chrome_ids_input = latest_ids.join("\n");
            let exe = std::env::current_exe().unwrap_or_default();
            self.reg_status = inspect_registration_status(&exe);
            self.push_toast("已更新浏览器连接状态", false);
        }
    }

    fn render_bridge_status_card(&self, ui: &mut Ui<'_>, pal: &MacPalette) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "连接状态");
            ui.column()
                .w_fill()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    status_kv_row(
                        ui,
                        "实时通道",
                        "用于从桌面直接发送到当前 AI 对话",
                        if self.bridge_clients > 0 {
                            format!("已连接（{} 个浏览器）", self.bridge_clients)
                        } else {
                            "等待浏览器扩展连接".to_string()
                        },
                        self.bridge_clients > 0,
                        pal,
                    );
                    ui.separator();
                    status_kv_row(
                        ui,
                        "Google Chrome",
                        "粘贴浏览器 ID 后即可配对",
                        if self.reg_status.chrome_registered {
                            format!("已连接（{} 个扩展）", self.reg_status.chrome_origins_count)
                        } else {
                            "未连接".to_string()
                        },
                        self.reg_status.chrome_registered,
                        pal,
                    );
                    ui.separator();
                    status_kv_row(
                        ui,
                        "Microsoft Edge",
                        "与 Chrome 共用扩展配对配置",
                        if self.reg_status.edge_registered {
                            "已连接".to_string()
                        } else {
                            "未连接".to_string()
                        },
                        self.reg_status.edge_registered,
                        pal,
                    );
                    ui.separator();
                    status_kv_row(
                        ui,
                        "Mozilla Firefox",
                        "自动配对，无需手动填写浏览器 ID",
                        if self.reg_status.firefox_registered {
                            "已连接".to_string()
                        } else {
                            "未连接".to_string()
                        },
                        self.reg_status.firefox_registered,
                        pal,
                    );
                    let any_reg = self.reg_status.any_registered();
                    if any_reg && !self.reg_status.exe_matches {
                        ui.separator();
                        ui.row()
                            .w_fill()
                            .px(16)
                            .py(10)
                            .bg(pal.pill_warn_bg)
                            .children(|ui| {
                                ui.text("提示：检测到应用所在文件夹已移动，请点击下方「重新连接」以自动更新浏览器连接。")
                                    .text_sm()
                                    .text_color(pal.pill_warn_fg);
                            });
                    }
                });
        });
    }

    fn render_bridge_registration_card(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        any_input_focused: &mut bool,
        do_register: &mut bool,
        do_recheck: &mut bool,
        do_unregister: &mut bool,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            section_label(ui, "连接浏览器扩展");
            ui.column()
                .w_fill()
                .p(16)
                .gap(12)
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text("Chrome / Edge 扩展 ID（在浏览器扩展「本地库」页点击「复制浏览器 ID」后粘贴，支持逗号或空格填多个）")
                            .text_sm()
                            .font_medium();
                        let resp = ui
                            .text_input(&mut self.chrome_ids_input)
                            .placeholder("例如：abcdefghijklmnopabcdefghijklmnop（32 位小写字母）")
                            .w_fill()
                            .response();
                        if resp.focused() {
                            *any_input_focused = true;
                        }
                        let parsed_cnt = parse_chrome_extension_ids(&self.chrome_ids_input).len();
                        ui.text(format!(
                            "当前已识别有效 Chrome / Edge 扩展 ID：{parsed_cnt} 个（Firefox 会自动配对，无需手填）"
                        ))
                        .text_sm()
                        .muted();
                    });

                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let any_reg = self.reg_status.any_registered();
                        let connect_btn_label = if any_reg && !self.reg_status.exe_matches {
                            "重新连接"
                        } else {
                            "连接浏览器"
                        };
                        if ui
                            .button(connect_btn_label)
                            .icon(IconName::Shield)
                            .primary()
                            .clicked()
                        {
                            *do_register = true;
                        }
                        if ui.button("检查状态").outline().clicked() {
                            *do_recheck = true;
                        }
                        ui.spacer();
                        if ui.button("断开连接").outline().clicked() {
                            *do_unregister = true;
                        }
                    });
                });
        });
    }

    fn render_bridge_tech_details_card(
        &mut self,
        ui: &mut Ui<'_>,
        pal: &MacPalette,
        t: &cpui::Theme,
        current_exe_display: &str,
    ) {
        ui.column().w_fill().gap(6).children(|ui| {
            ui.column()
                .w_fill()
                .rounded_lg()
                .bg(pal.card_bg)
                .border(1, pal.card_border)
                .children(|ui| {
                    let (_, toggle_resp) = ui
                        .row()
                        .w_fill()
                        .px(16)
                        .py(11)
                        .gap(8)
                        .items_center()
                        .hover(|s| s.bg(t.muted))
                        .children_with_response(|ui| {
                            ui.icon(if self.show_bridge_tech_details {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(13)
                            .text_color(t.muted_foreground);
                            ui.text("技术详情").text_sm().font_medium();
                            ui.spacer();
                            ui.text(if self.show_bridge_tech_details {
                                "收起"
                            } else {
                                "展开查看通道、清单路径与隔离机制"
                            })
                            .text_sm()
                            .muted();
                        });
                    if toggle_resp.clicked() {
                        self.show_bridge_tech_details = !self.show_bridge_tech_details;
                    }
                    if self.show_bridge_tech_details {
                        ui.separator();
                        ui.column().w_fill().p(16).gap(8).children(|ui| {
                            ui.text(format!("宿主标识：{NATIVE_HOST_NAME}"))
                                .mono()
                                .text_sm()
                                .muted()
                                .selectable();
                            ui.text(format!("本地通道：{}", pipe_name()))
                                .mono()
                                .text_sm()
                                .muted()
                                .selectable();
                            ui.text(format!("当前可执行文件：{current_exe_display}"))
                                .mono()
                                .text_sm()
                                .muted()
                                .selectable();
                            ui.text(format!(
                                "Chrome / Edge 清单：{}",
                                self.reg_status.chrome_manifest_path.display()
                            ))
                            .mono()
                            .text_sm()
                            .muted()
                            .selectable();
                            ui.text(format!(
                                "Firefox 清单：{}",
                                self.reg_status.firefox_manifest_path.display()
                            ))
                            .mono()
                            .text_sm()
                            .muted()
                            .selectable();
                            ui.text(format!("Firefox 扩展 ID：{FIREFOX_EXTENSION_ID}"))
                                .mono()
                                .text_sm()
                                .muted()
                                .selectable();
                            ui.separator();
                            ui.text("• 零本地监听端口：不启动 HTTP/WebSocket，规避防火墙拦截与跨站扫描风险。")
                                .text_sm()
                                .muted();
                            ui.text("• 512 KB 分片校验：大文件按 512 KiB 原始字节分片传输并附 SHA-256 校验，满足浏览器单消息上限。")
                                .text_sm()
                                .muted();
                            ui.text("• 仅当前用户生效（无需管理员权限）：即使未打开阅读器窗口，浏览器扩展也可直接以只读方式检索本地资料库。")
                                .text_sm()
                                .muted();
                        });
                    }
                });
        });
    }
}
