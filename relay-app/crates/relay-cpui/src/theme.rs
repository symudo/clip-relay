use cpui::{Appearance, Color, Theme};

/// shadcn/ui Zinc 亮色主题（与 Tauri WebView 版 CSS 变量 1:1 对齐）
pub fn zinc_light() -> Theme {
    let base = Theme::light();
    Theme {
        background: Color::hex(0xffffff),
        foreground: Color::hex(0x09090b),
        surface: Color::hex(0xfafafa),
        muted: Color::hex(0xf4f4f5),
        muted_foreground: Color::hex(0x71717a),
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
        danger_foreground: Color::hex(0xfafafa),
        success: Color::hex(0x047857),
        success_foreground: Color::hex(0xffffff),
        warning: Color::hex(0xb45309),
        warning_foreground: Color::hex(0xffffff),
        ring: Color::hex(0x18181b),
        selection: Color::hex(0x18181b).alpha(0.16),
        font_size: 13.0,
        font_size_sm: 11.5,
        font_size_heading: 16.0,
        font_size_title: 18.0,
        radius_sm: 5.0,
        radius: 7.0,
        radius_lg: 10.0,
        control_height_sm: 26.0,
        control_height: 32.0,
        control_height_lg: 36.0,
        row_height: 27.0,
        spacing: 8.0,
        ..base
    }
}

/// shadcn/ui Zinc 暗色主题（与 Tauri WebView 版 CSS 变量 1:1 对齐）
pub fn zinc_dark() -> Theme {
    let base = Theme::dark();
    Theme {
        background: Color::hex(0x09090b),
        foreground: Color::hex(0xfafafa),
        surface: Color::hex(0x111113),
        muted: Color::hex(0x18181b),
        muted_foreground: Color::hex(0xa1a1aa),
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
        ring: Color::hex(0xd4d4d8),
        selection: Color::hex(0xfafafa).alpha(0.22),
        font_size: 13.0,
        font_size_sm: 11.5,
        font_size_heading: 16.0,
        font_size_title: 18.0,
        radius_sm: 5.0,
        radius: 7.0,
        radius_lg: 10.0,
        control_height_sm: 26.0,
        control_height: 32.0,
        control_height_lg: 36.0,
        row_height: 27.0,
        spacing: 8.0,
        ..base
    }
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

/// 语义柔色与高亮调色板（对齐 Tauri 版 `--emerald-*` / `--amber-*` / `--red-*` / `--tok-*`）
#[derive(Debug, Clone, Copy)]
pub struct SemanticPalette {
    pub emerald_bg: Color,
    pub emerald_border: Color,
    pub emerald_fg: Color,
    pub amber_fg: Color,
    pub red_bg: Color,
    pub red_border: Color,
    pub red_fg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
}

impl SemanticPalette {
    pub fn for_theme(theme: &Theme) -> Self {
        if theme.is_dark() {
            Self {
                emerald_bg: Color::hex(0x10b981).alpha(0.14),
                emerald_border: Color::hex(0x10b981).alpha(0.32),
                emerald_fg: Color::hex(0x34d399),
                amber_fg: Color::hex(0xfbbf24),
                red_bg: Color::hex(0xef4444).alpha(0.14),
                red_border: Color::hex(0xef4444).alpha(0.34),
                red_fg: Color::hex(0xf87171),
                sidebar_bg: Color::hex(0x111113),
                card_bg: Color::hex(0x09090b),
            }
        } else {
            Self {
                emerald_bg: Color::hex(0xecfdf5),
                emerald_border: Color::hex(0xa7f3d0),
                emerald_fg: Color::hex(0x047857),
                amber_fg: Color::hex(0xb45309),
                red_bg: Color::hex(0xfef2f2),
                red_border: Color::hex(0xfecaca),
                red_fg: Color::hex(0xb91c1c),
                sidebar_bg: Color::hex(0xfafafa),
                card_bg: Color::hex(0xffffff),
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SyntaxPalette {
    pub comment: Color,
    pub string: Color,
    pub keyword: Color,
    pub type_name: Color,
    pub number: Color,
    pub normal: Color,
}

impl SyntaxPalette {
    pub fn for_theme(theme: &Theme) -> Self {
        if theme.is_dark() {
            Self {
                comment: Color::hex(0x71717a),
                string: Color::hex(0x34d399),
                keyword: Color::hex(0xc084fc),
                type_name: Color::hex(0x38bdf8),
                number: Color::hex(0xfbbf24),
                normal: theme.foreground,
            }
        } else {
            Self {
                comment: Color::hex(0x71717a),
                string: Color::hex(0x047857),
                keyword: Color::hex(0x7c3aed),
                type_name: Color::hex(0x0369a1),
                number: Color::hex(0xb45309),
                normal: theme.foreground,
            }
        }
    }
}
