use cpui::{Align, Appearance, Color, IconName, Ui};
use relay_core::storage::{ItemKind, RelaySettings};
use std::collections::HashSet;

/// 界面字号档位（全部采用整数逻辑像素，最大化命中 Windows 100%/125%/150% TrueType Hinting）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontScalePreset {
    /// 紧凑：13 / 12 / 16 / 18（100% 屏全整像素）
    Compact,
    /// 标准（默认，对齐 CPUI Windows 规范）：14 / 12 / 16 / 20（100% / 150% 全整像素）
    Standard,
    /// 清晰（推荐 125% 办公屏）：16 / 12 / 18 / 20（100% / 125% / 150% 正文与小字均整像素）
    Comfort,
}

impl FontScalePreset {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "compact" => Self::Compact,
            "comfort" => Self::Comfort,
            _ => Self::Standard,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Comfort => "comfort",
        }
    }

    /// Shared typography and control height metrics:
    /// `(font_size, font_size_sm, font_size_heading, font_size_title,
    ///   control_height_sm, control_height, control_height_lg)`
    pub fn metrics(self) -> (f32, f32, f32, f32, f32, f32, f32) {
        match self {
            Self::Compact => (13.0, 12.0, 16.0, 18.0, 26.0, 32.0, 36.0),
            Self::Standard => (14.0, 12.0, 16.0, 20.0, 28.0, 34.0, 38.0),
            Self::Comfort => (16.0, 12.0, 18.0, 20.0, 30.0, 36.0, 40.0),
        }
    }

    /// Shared typography and control height metrics combined with per-app `row_height` values.
    pub fn metrics_with_row_heights(
        self,
        compact_row_height: f32,
        standard_row_height: f32,
        comfort_row_height: f32,
    ) -> (f32, f32, f32, f32, f32, f32, f32, f32) {
        let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg) = self.metrics();
        let rh = match self {
            Self::Compact => compact_row_height,
            Self::Standard => standard_row_height,
            Self::Comfort => comfort_row_height,
        };
        (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn from_settings(s: &RelaySettings) -> Self {
        match s.theme_mode.as_deref() {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            Some("system") => Self::System,
            _ => {
                if s.dark_mode {
                    Self::System
                } else {
                    Self::Light
                }
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn to_appearance(self) -> Appearance {
        match self {
            Self::System => Appearance::System,
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MultipartState {
    pub archive_name: String,
    pub parts: Vec<String>,
    pub copied_parts: HashSet<usize>,
    pub last_copied_idx: usize,
}

#[derive(Debug, Clone)]
pub struct PendingToast {
    pub text: String,
    pub is_error: bool,
}

pub fn kind_label(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Archive => "归档",
        ItemKind::Code => "代码",
        ItemKind::Image => "图片",
        ItemKind::Text => "文本",
        ItemKind::File => "文件",
    }
}

pub fn kind_icon(kind: ItemKind) -> IconName {
    match kind {
        ItemKind::Archive => IconName::Archive,
        ItemKind::Code => IconName::Code,
        ItemKind::Image => IconName::Image,
        ItemKind::Text => IconName::FileText,
        ItemKind::File => IconName::File,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowControlAction {
    None,
    Minimize,
    ToggleMaximize,
    Close,
}

/// Renders the shared 34x30 frameless Minimize, Maximize/Restore, and Close title bar controls.
pub fn render_window_controls(
    ui: &mut Ui<'_>,
    maximized: bool,
    close_hover_bg: Color,
    close_fg: Color,
    close_tooltip: &str,
) -> WindowControlAction {
    let t = ui.theme();
    let mut action = WindowControlAction::None;

    ui.row().gap(2).items_center().children(|ui| {
        let (_, min_resp) = ui
            .row()
            .size(34, 30)
            .center()
            .bg(t.muted.alpha(0.0))
            .rounded_sm()
            .hover(|s| s.bg(t.muted))
            .children_with_response(|ui| {
                ui.icon(IconName::Minus)
                    .size(14)
                    .text_color(t.muted_foreground);
            });
        ui.tooltip_with(&min_resp, "最小化").align(Align::Center);
        if min_resp.clicked() {
            action = WindowControlAction::Minimize;
        }

        let (_, max_resp) = ui
            .row()
            .size(34, 30)
            .center()
            .bg(t.muted.alpha(0.0))
            .rounded_sm()
            .hover(|s| s.bg(t.muted))
            .children_with_response(|ui| {
                ui.icon(if maximized {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                })
                .size(13)
                .text_color(t.muted_foreground);
            });
        ui.tooltip_with(&max_resp, if maximized { "向下还原" } else { "最大化" })
            .align(Align::Center);
        if max_resp.clicked() {
            action = WindowControlAction::ToggleMaximize;
        }

        let (_, close_resp) = ui
            .row()
            .size(34, 30)
            .center()
            .bg(close_hover_bg.alpha(0.0))
            .rounded_sm()
            .hover(|s| s.bg(close_hover_bg))
            .children_with_response(|ui| {
                ui.icon(IconName::Close).size(14).text_color(close_fg);
            });
        ui.tooltip_with(&close_resp, close_tooltip)
            .align(Align::End);
        if close_resp.clicked() {
            action = WindowControlAction::Close;
        }
    });

    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_scale_preset_parses_formats_and_computes_metrics() {
        assert_eq!(FontScalePreset::from_str("compact"), FontScalePreset::Compact);
        assert_eq!(FontScalePreset::from_str("standard"), FontScalePreset::Standard);
        assert_eq!(FontScalePreset::from_str("comfort"), FontScalePreset::Comfort);
        assert_eq!(FontScalePreset::from_str("unknown"), FontScalePreset::Standard);

        assert_eq!(FontScalePreset::Compact.as_str(), "compact");
        assert_eq!(FontScalePreset::Standard.as_str(), "standard");
        assert_eq!(FontScalePreset::Comfort.as_str(), "comfort");

        assert_eq!(
            FontScalePreset::Compact.metrics_with_row_heights(27.0, 28.0, 30.0),
            (13.0, 12.0, 16.0, 18.0, 26.0, 32.0, 36.0, 27.0)
        );
        assert_eq!(
            FontScalePreset::Standard.metrics_with_row_heights(27.0, 28.0, 30.0),
            (14.0, 12.0, 16.0, 20.0, 28.0, 34.0, 38.0, 28.0)
        );
        assert_eq!(
            FontScalePreset::Comfort.metrics_with_row_heights(27.0, 28.0, 30.0),
            (16.0, 12.0, 18.0, 20.0, 30.0, 36.0, 40.0, 30.0)
        );

        assert_eq!(
            FontScalePreset::Compact.metrics_with_row_heights(28.0, 30.0, 32.0),
            (13.0, 12.0, 16.0, 18.0, 26.0, 32.0, 36.0, 28.0)
        );
        assert_eq!(
            FontScalePreset::Standard.metrics_with_row_heights(28.0, 30.0, 32.0),
            (14.0, 12.0, 16.0, 20.0, 28.0, 34.0, 38.0, 30.0)
        );
        assert_eq!(
            FontScalePreset::Comfort.metrics_with_row_heights(28.0, 30.0, 32.0),
            (16.0, 12.0, 18.0, 20.0, 30.0, 36.0, 40.0, 32.0)
        );
    }

    #[test]
    fn theme_choice_handles_str_settings_fallback_and_appearance() {
        assert_eq!(ThemeChoice::from_str("light"), ThemeChoice::Light);
        assert_eq!(ThemeChoice::from_str("dark"), ThemeChoice::Dark);
        assert_eq!(ThemeChoice::from_str("system"), ThemeChoice::System);
        assert_eq!(ThemeChoice::from_str("other"), ThemeChoice::System);

        assert_eq!(ThemeChoice::System.as_str(), "system");
        assert_eq!(ThemeChoice::Light.as_str(), "light");
        assert_eq!(ThemeChoice::Dark.as_str(), "dark");

        assert_eq!(ThemeChoice::System.to_appearance(), Appearance::System);
        assert_eq!(ThemeChoice::Light.to_appearance(), Appearance::Light);
        assert_eq!(ThemeChoice::Dark.to_appearance(), Appearance::Dark);

        let mut settings = RelaySettings {
            theme_mode: Some("light".to_string()),
            ..Default::default()
        };
        assert_eq!(ThemeChoice::from_settings(&settings), ThemeChoice::Light);
        settings.theme_mode = Some("dark".to_string());
        assert_eq!(ThemeChoice::from_settings(&settings), ThemeChoice::Dark);
        settings.theme_mode = Some("system".to_string());
        assert_eq!(ThemeChoice::from_settings(&settings), ThemeChoice::System);

        settings.theme_mode = None;
        settings.dark_mode = true;
        assert_eq!(ThemeChoice::from_settings(&settings), ThemeChoice::System);
        settings.dark_mode = false;
        assert_eq!(ThemeChoice::from_settings(&settings), ThemeChoice::Light);
    }

    #[test]
    fn kind_label_and_icon_cover_all_item_kinds() {
        assert_eq!(kind_label(ItemKind::Archive), "归档");
        assert_eq!(kind_label(ItemKind::Code), "代码");
        assert_eq!(kind_label(ItemKind::Image), "图片");
        assert_eq!(kind_label(ItemKind::Text), "文本");
        assert_eq!(kind_label(ItemKind::File), "文件");

        assert_eq!(kind_icon(ItemKind::Archive), IconName::Archive);
        assert_eq!(kind_icon(ItemKind::Code), IconName::Code);
        assert_eq!(kind_icon(ItemKind::Image), IconName::Image);
        assert_eq!(kind_icon(ItemKind::Text), IconName::FileText);
        assert_eq!(kind_icon(ItemKind::File), IconName::File);
    }
}
