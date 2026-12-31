use cpui::{Appearance, Color, Theme};

/// 界面字号档位（对齐 Windows 100%/125%/150% 整像素清晰渲染）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontScalePreset {
    Compact,
    Standard,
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
        match self {
            Self::Compact => (13.0, 12.0, 16.0, 18.0, 26.0, 32.0, 36.0, 28.0),
            Self::Standard => (14.0, 12.0, 16.0, 20.0, 28.0, 34.0, 38.0, 30.0),
            Self::Comfort => (16.0, 12.0, 18.0, 20.0, 30.0, 36.0, 40.0, 32.0),
        }
    }
}

/// macOS System Settings 亮色主题（严格对齐 ui.nite07.com/cases/macos-light：
/// #F5F5F7 画布、#FFFFFF 分组白卡、1px hairline 细边、#1D1D1F 主字、#007AFF 克制单蓝）
pub fn macos_light_for(preset: FontScalePreset) -> Theme {
    let base = Theme::light();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) = preset.metrics();
    Theme {
        background: Color::hex(0xf5f5f7),
        foreground: Color::hex(0x1d1d1f),
        surface: Color::hex(0xffffff),
        muted: Color::hex(0xebebf0),
        muted_foreground: Color::hex(0x6e6e73),
        border: Color::hex(0xe5e5ea),
        border_strong: Color::hex(0xd1d1d6),
        accent: Color::hex(0x007aff),
        accent_hover: Color::hex(0x0071e3),
        accent_active: Color::hex(0x005fcc),
        accent_foreground: Color::hex(0xffffff),
        secondary: Color::hex(0xffffff),
        secondary_foreground: Color::hex(0x1d1d1f),
        danger: Color::hex(0xff3b30),
        danger_hover: Color::hex(0xe02e24),
        danger_active: Color::hex(0xc4231a),
        danger_foreground: Color::hex(0xffffff),
        success: Color::hex(0x34c759),
        success_foreground: Color::hex(0xffffff),
        warning: Color::hex(0xff9500),
        warning_foreground: Color::hex(0xffffff),
        ring: Color::hex(0x007aff).alpha(0.24),
        selection: Color::hex(0x007aff).alpha(0.18),
        font_size: fs,
        font_size_sm: fs_sm,
        font_size_heading: fs_h,
        font_size_title: fs_t,
        radius_sm: 8.0,
        radius: 10.0,
        radius_lg: 12.0,
        control_height_sm: ch_sm,
        control_height: ch,
        control_height_lg: ch_lg,
        row_height: rh,
        spacing: 8.0,
        motion: 0.18,
        ..base
    }
}

/// macOS System Settings 暗色主题（严格遵循 Apple HIG Base/Elevated 暗色层次：
/// #1C1C1E 画布、#2C2C2E 抬升分组卡片、#3A3A3C 三级填充、#F5F5F7 主字、#0A84FF 单蓝）
pub fn macos_dark_for(preset: FontScalePreset) -> Theme {
    let base = Theme::dark();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) = preset.metrics();
    Theme {
        background: Color::hex(0x1c1c1e),
        foreground: Color::hex(0xf5f5f7),
        surface: Color::hex(0x2c2c2e),
        muted: Color::hex(0x3a3a3c),
        muted_foreground: Color::hex(0x98989d),
        border: Color::hex(0x38383a),
        border_strong: Color::hex(0x48484a),
        accent: Color::hex(0x0a84ff),
        accent_hover: Color::hex(0x409cff),
        accent_active: Color::hex(0x0071e3),
        accent_foreground: Color::hex(0xffffff),
        secondary: Color::hex(0x3a3a3c),
        secondary_foreground: Color::hex(0xf5f5f7),
        danger: Color::hex(0xff453a),
        danger_hover: Color::hex(0xff6961),
        danger_active: Color::hex(0xe03228),
        danger_foreground: Color::hex(0xffffff),
        success: Color::hex(0x30d158),
        success_foreground: Color::hex(0x091f11),
        warning: Color::hex(0xffb340),
        warning_foreground: Color::hex(0x1c1c1e),
        ring: Color::hex(0x0a84ff).alpha(0.32),
        selection: Color::hex(0x0a84ff).alpha(0.26),
        font_size: fs,
        font_size_sm: fs_sm,
        font_size_heading: fs_h,
        font_size_title: fs_t,
        radius_sm: 8.0,
        radius: 10.0,
        radius_lg: 12.0,
        control_height_sm: ch_sm,
        control_height: ch,
        control_height_lg: ch_lg,
        row_height: rh,
        spacing: 8.0,
        motion: 0.18,
        ..base
    }
}

#[cfg(test)]
pub fn macos_light() -> Theme {
    macos_light_for(FontScalePreset::Standard)
}

#[cfg(test)]
pub fn macos_dark() -> Theme {
    macos_dark_for(FontScalePreset::Standard)
}

pub fn appearance_from_mode(mode: &str) -> Appearance {
    match mode {
        "light" => Appearance::Light,
        "dark" => Appearance::Dark,
        _ => Appearance::System,
    }
}

/// macOS System Settings 语义实色调色板（随 CPUI `theme_fade` 平滑插值，零 alpha 悬停闪屏）
#[derive(Debug, Clone, Copy)]
pub struct MacPalette {
    pub canvas_bg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
    pub card_border: Color,
    pub row_hover_bg: Color,
    pub btn_bg: Color,
    pub btn_border: Color,
    pub btn_hover_bg: Color,
    pub btn_hover_border: Color,
    pub divider: Color,
    pub nav_active_bg: Color,
    pub nav_active_fg: Color,
    pub pill_ok_bg: Color,
    pub pill_ok_border: Color,
    pub pill_ok_fg: Color,
    pub pill_ok_dot: Color,
    pub pill_idle_bg: Color,
    pub pill_idle_border: Color,
    pub pill_idle_fg: Color,
    pub pill_warn_bg: Color,
    pub pill_warn_border: Color,
    pub pill_warn_fg: Color,
    pub pill_danger_bg: Color,
    pub pill_danger_border: Color,
    pub pill_danger_fg: Color,
    pub tile_blue_bg: Color,
    pub tile_blue_fg: Color,
    pub tile_teal_bg: Color,
    pub tile_teal_fg: Color,
    pub tile_amber_bg: Color,
    pub tile_amber_fg: Color,
    pub tile_gray_bg: Color,
    pub tile_gray_fg: Color,
}

impl MacPalette {
    const LIGHT: Self = Self {
        canvas_bg: Color::hex(0xf5f5f7),
        sidebar_bg: Color::hex(0xefeff2),
        card_bg: Color::hex(0xffffff),
        card_border: Color::hex(0xe5e5ea),
        row_hover_bg: Color::hex(0xebebf0),
        btn_bg: Color::hex(0xf5f5f7),
        btn_border: Color::hex(0xd8d8df),
        btn_hover_bg: Color::hex(0xe2e2ea),
        btn_hover_border: Color::hex(0xb8b8c4),
        divider: Color::hex(0xebebf0),
        nav_active_bg: Color::hex(0xe1efff),
        nav_active_fg: Color::hex(0x007aff),
        pill_ok_bg: Color::hex(0xeaf9ee),
        pill_ok_border: Color::hex(0xbce8c8),
        pill_ok_fg: Color::hex(0x1f8b3d),
        pill_ok_dot: Color::hex(0x34c759),
        pill_idle_bg: Color::hex(0xefeff2),
        pill_idle_border: Color::hex(0xdedee4),
        pill_idle_fg: Color::hex(0x6e6e73),
        pill_warn_bg: Color::hex(0xfff5e6),
        pill_warn_border: Color::hex(0xfad9a7),
        pill_warn_fg: Color::hex(0xb25e00),
        pill_danger_bg: Color::hex(0xffefee),
        pill_danger_border: Color::hex(0xffc9c5),
        pill_danger_fg: Color::hex(0xc9251b),
        tile_blue_bg: Color::hex(0xe6f2ff),
        tile_blue_fg: Color::hex(0x007aff),
        tile_teal_bg: Color::hex(0xe4f7fb),
        tile_teal_fg: Color::hex(0x008ba3),
        tile_amber_bg: Color::hex(0xfff4e0),
        tile_amber_fg: Color::hex(0xb86b00),
        tile_gray_bg: Color::hex(0xefeff4),
        tile_gray_fg: Color::hex(0x636366),
    };

    const DARK: Self = Self {
        canvas_bg: Color::hex(0x1c1c1e),
        sidebar_bg: Color::hex(0x232325),
        card_bg: Color::hex(0x2c2c2e),
        card_border: Color::hex(0x3a3a3c),
        row_hover_bg: Color::hex(0x353538),
        btn_bg: Color::hex(0x232326),
        btn_border: Color::hex(0x48484c),
        btn_hover_bg: Color::hex(0x4a4a4f),
        btn_hover_border: Color::hex(0x68686f),
        divider: Color::hex(0x38383a),
        nav_active_bg: Color::hex(0x1b3452),
        nav_active_fg: Color::hex(0x409cff),
        pill_ok_bg: Color::hex(0x173121),
        pill_ok_border: Color::hex(0x245536),
        pill_ok_fg: Color::hex(0x30d158),
        pill_ok_dot: Color::hex(0x30d158),
        pill_idle_bg: Color::hex(0x333336),
        pill_idle_border: Color::hex(0x444448),
        pill_idle_fg: Color::hex(0x98989d),
        pill_warn_bg: Color::hex(0x342815),
        pill_warn_border: Color::hex(0x5e451e),
        pill_warn_fg: Color::hex(0xffb340),
        pill_danger_bg: Color::hex(0x381b1a),
        pill_danger_border: Color::hex(0x632b28),
        pill_danger_fg: Color::hex(0xff6961),
        tile_blue_bg: Color::hex(0x1a324d),
        tile_blue_fg: Color::hex(0x409cff),
        tile_teal_bg: Color::hex(0x16343c),
        tile_teal_fg: Color::hex(0x64d2ff),
        tile_amber_bg: Color::hex(0x382a14),
        tile_amber_fg: Color::hex(0xffb340),
        tile_gray_bg: Color::hex(0x3a3a3c),
        tile_gray_fg: Color::hex(0xaeaeb2),
    };

    pub fn for_theme(theme: &Theme) -> Self {
        const LIGHT_LUM: f32 = 0.961; // #F5F5F7
        const DARK_LUM: f32 = 0.111; // #1C1C1E
        let bg_lum = 0.2126 * theme.background.r
            + 0.7152 * theme.background.g
            + 0.0722 * theme.background.b;
        let t = ((LIGHT_LUM - bg_lum) / (LIGHT_LUM - DARK_LUM)).clamp(0.0, 1.0);
        if t <= 0.001 {
            return Self::LIGHT;
        }
        if t >= 0.999 {
            return Self::DARK;
        }
        Self {
            canvas_bg: Self::LIGHT.canvas_bg.mix(Self::DARK.canvas_bg, t),
            sidebar_bg: Self::LIGHT.sidebar_bg.mix(Self::DARK.sidebar_bg, t),
            card_bg: Self::LIGHT.card_bg.mix(Self::DARK.card_bg, t),
            card_border: Self::LIGHT.card_border.mix(Self::DARK.card_border, t),
            row_hover_bg: Self::LIGHT.row_hover_bg.mix(Self::DARK.row_hover_bg, t),
            btn_bg: Self::LIGHT.btn_bg.mix(Self::DARK.btn_bg, t),
            btn_border: Self::LIGHT.btn_border.mix(Self::DARK.btn_border, t),
            btn_hover_bg: Self::LIGHT.btn_hover_bg.mix(Self::DARK.btn_hover_bg, t),
            btn_hover_border: Self::LIGHT
                .btn_hover_border
                .mix(Self::DARK.btn_hover_border, t),
            divider: Self::LIGHT.divider.mix(Self::DARK.divider, t),
            nav_active_bg: Self::LIGHT.nav_active_bg.mix(Self::DARK.nav_active_bg, t),
            nav_active_fg: Self::LIGHT.nav_active_fg.mix(Self::DARK.nav_active_fg, t),
            pill_ok_bg: Self::LIGHT.pill_ok_bg.mix(Self::DARK.pill_ok_bg, t),
            pill_ok_border: Self::LIGHT.pill_ok_border.mix(Self::DARK.pill_ok_border, t),
            pill_ok_fg: Self::LIGHT.pill_ok_fg.mix(Self::DARK.pill_ok_fg, t),
            pill_ok_dot: Self::LIGHT.pill_ok_dot.mix(Self::DARK.pill_ok_dot, t),
            pill_idle_bg: Self::LIGHT.pill_idle_bg.mix(Self::DARK.pill_idle_bg, t),
            pill_idle_border: Self::LIGHT.pill_idle_border.mix(Self::DARK.pill_idle_border, t),
            pill_idle_fg: Self::LIGHT.pill_idle_fg.mix(Self::DARK.pill_idle_fg, t),
            pill_warn_bg: Self::LIGHT.pill_warn_bg.mix(Self::DARK.pill_warn_bg, t),
            pill_warn_border: Self::LIGHT.pill_warn_border.mix(Self::DARK.pill_warn_border, t),
            pill_warn_fg: Self::LIGHT.pill_warn_fg.mix(Self::DARK.pill_warn_fg, t),
            pill_danger_bg: Self::LIGHT.pill_danger_bg.mix(Self::DARK.pill_danger_bg, t),
            pill_danger_border: Self::LIGHT.pill_danger_border.mix(Self::DARK.pill_danger_border, t),
            pill_danger_fg: Self::LIGHT.pill_danger_fg.mix(Self::DARK.pill_danger_fg, t),
            tile_blue_bg: Self::LIGHT.tile_blue_bg.mix(Self::DARK.tile_blue_bg, t),
            tile_blue_fg: Self::LIGHT.tile_blue_fg.mix(Self::DARK.tile_blue_fg, t),
            tile_teal_bg: Self::LIGHT.tile_teal_bg.mix(Self::DARK.tile_teal_bg, t),
            tile_teal_fg: Self::LIGHT.tile_teal_fg.mix(Self::DARK.tile_teal_fg, t),
            tile_amber_bg: Self::LIGHT.tile_amber_bg.mix(Self::DARK.tile_amber_bg, t),
            tile_amber_fg: Self::LIGHT.tile_amber_fg.mix(Self::DARK.tile_amber_fg, t),
            tile_gray_bg: Self::LIGHT.tile_gray_bg.mix(Self::DARK.tile_gray_bg, t),
            tile_gray_fg: Self::LIGHT.tile_gray_fg.mix(Self::DARK.tile_gray_fg, t),
        }
    }
}
