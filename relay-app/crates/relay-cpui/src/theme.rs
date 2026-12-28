use cpui::{Appearance, Color, Theme};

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

    fn metrics(self) -> (f32, f32, f32, f32, f32, f32, f32, f32) {
        // (font_size, font_size_sm, font_size_heading, font_size_title,
        //  control_height_sm, control_height, control_height_lg, row_height)
        match self {
            Self::Compact => (13.0, 12.0, 16.0, 18.0, 26.0, 32.0, 36.0, 27.0),
            Self::Standard => (14.0, 12.0, 16.0, 20.0, 28.0, 34.0, 38.0, 28.0),
            Self::Comfort => (16.0, 12.0, 18.0, 20.0, 30.0, 36.0, 40.0, 30.0),
        }
    }
}

/// shadcn/ui Zinc 亮色主题（与 Tauri WebView 版 CSS 变量对齐，针对 Windows 低中 DPI 屏幕清晰度调校）
pub fn zinc_light_for(preset: FontScalePreset) -> Theme {
    let base = Theme::light();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) = preset.metrics();
    Theme {
        background: Color::hex(0xffffff),
        foreground: Color::hex(0x09090b),
        surface: Color::hex(0xfafafa),
        muted: Color::hex(0xf4f4f5),
        muted_foreground: Color::hex(0x52525b),
        border: Color::hex(0xe4e4e7),
        border_strong: Color::hex(0xd4d4d8),
        accent: Color::hex(0x18181b),
        accent_hover: Color::hex(0x27272a),
        accent_active: Color::hex(0x09090b),
        accent_foreground: Color::hex(0xfafafa),
        secondary: Color::hex(0xf4f4f5),
        secondary_foreground: Color::hex(0x18181b),
        danger: Color::hex(0xdc2626),
        danger_hover: Color::hex(0xb91c1c),
        danger_active: Color::hex(0x991b1b),
        danger_foreground: Color::hex(0xffffff),
        success: Color::hex(0x047857),
        success_foreground: Color::hex(0xffffff),
        warning: Color::hex(0xb45309),
        warning_foreground: Color::hex(0xffffff),
        ring: Color::hex(0x18181b).alpha(0.16),
        selection: Color::hex(0x18181b).alpha(0.16),
        font_size: fs,
        font_size_sm: fs_sm,
        font_size_heading: fs_h,
        font_size_title: fs_t,
        radius_sm: 5.0,
        radius: 7.0,
        radius_lg: 10.0,
        control_height_sm: ch_sm,
        control_height: ch,
        control_height_lg: ch_lg,
        row_height: rh,
        spacing: 8.0,
        ..base
    }
}

/// shadcn/ui Zinc 暗色主题（与 Tauri WebView 版 CSS 变量对齐，针对 Windows 低中 DPI 屏幕清晰度调校）
pub fn zinc_dark_for(preset: FontScalePreset) -> Theme {
    let base = Theme::dark();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) = preset.metrics();
    Theme {
        background: Color::hex(0x09090b),
        foreground: Color::hex(0xfafafa),
        surface: Color::hex(0x111113),
        muted: Color::hex(0x18181b),
        muted_foreground: Color::hex(0xb4b4bd),
        border: Color::hex(0x27272a),
        border_strong: Color::hex(0x3f3f46),
        accent: Color::hex(0xfafafa),
        accent_hover: Color::hex(0xe4e4e7),
        accent_active: Color::hex(0xd4d4d8),
        accent_foreground: Color::hex(0x18181b),
        secondary: Color::hex(0x27272a),
        secondary_foreground: Color::hex(0xfafafa),
        danger: Color::hex(0xf87171),
        danger_hover: Color::hex(0xef4444),
        danger_active: Color::hex(0xdc2626),
        danger_foreground: Color::hex(0x09090b),
        success: Color::hex(0x34d399),
        success_foreground: Color::hex(0x052e16),
        warning: Color::hex(0xfbbf24),
        warning_foreground: Color::hex(0x18181b),
        ring: Color::hex(0xd4d4d8).alpha(0.22),
        selection: Color::hex(0xfafafa).alpha(0.22),
        font_size: fs,
        font_size_sm: fs_sm,
        font_size_heading: fs_h,
        font_size_title: fs_t,
        radius_sm: 5.0,
        radius: 7.0,
        radius_lg: 10.0,
        control_height_sm: ch_sm,
        control_height: ch,
        control_height_lg: ch_lg,
        row_height: rh,
        spacing: 8.0,
        ..base
    }
}

#[cfg(test)]
pub fn zinc_light() -> Theme {
    zinc_light_for(FontScalePreset::Standard)
}

#[cfg(test)]
pub fn zinc_dark() -> Theme {
    zinc_dark_for(FontScalePreset::Standard)
}

pub fn appearance_from_mode(mode: Option<&str>, dark_mode_fallback: bool) -> Appearance {
    match mode {
        Some("light") => Appearance::Light,
        Some("dark") => Appearance::Dark,
        Some("system") => Appearance::System,
        _ => {
            if dark_mode_fallback {
                Appearance::System
            } else {
                Appearance::Light
            }
        }
    }
}

/// 语义柔色调色板（对齐 Tauri 版；暗色下全部使用预混合不透明实色，彻底杜绝 Color::mix 跨 alpha 悬停闪烁）
#[derive(Debug, Clone, Copy)]
pub struct SemanticPalette {
    pub emerald_bg: Color,
    pub emerald_border: Color,
    pub emerald_fg: Color,
    pub amber_bg: Color,
    pub amber_border: Color,
    pub amber_fg: Color,
    pub red_bg: Color,
    pub red_hover: Color,
    pub red_border: Color,
    pub red_fg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
}

impl SemanticPalette {
    pub fn for_theme(theme: &Theme) -> Self {
        if theme.is_dark() {
            Self {
                emerald_bg: Color::hex(0x0d2620),
                emerald_border: Color::hex(0x164e3e),
                emerald_fg: Color::hex(0x34d399),
                amber_bg: Color::hex(0x282112),
                amber_border: Color::hex(0x5c4617),
                amber_fg: Color::hex(0xfbbf24),
                red_bg: Color::hex(0x2a1215),
                red_hover: Color::hex(0x3c181d),
                red_border: Color::hex(0x5b1f24),
                red_fg: Color::hex(0xf87171),
                sidebar_bg: Color::hex(0x111113),
                card_bg: Color::hex(0x09090b),
            }
        } else {
            Self {
                emerald_bg: Color::hex(0xecfdf5),
                emerald_border: Color::hex(0xa7f3d0),
                emerald_fg: Color::hex(0x047857),
                amber_bg: Color::hex(0xfffbeb),
                amber_border: Color::hex(0xfde68a),
                amber_fg: Color::hex(0xb45309),
                red_bg: Color::hex(0xfef2f2),
                red_hover: Color::hex(0xfee2e2),
                red_border: Color::hex(0xfecaca),
                red_fg: Color::hex(0xb91c1c),
                sidebar_bg: Color::hex(0xfafafa),
                card_bg: Color::hex(0xffffff),
            }
        }
    }
}
