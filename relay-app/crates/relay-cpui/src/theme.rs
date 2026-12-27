use cpui::{Appearance, Color, Theme};

/// shadcn/ui Zinc 亮色主题（与 Tauri WebView 版视觉 1:1 对齐）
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
        success: Color::hex(0x16a34a),
        success_foreground: Color::hex(0xffffff),
        warning: Color::hex(0xd97706),
        warning_foreground: Color::hex(0xffffff),
        ring: Color::hex(0x18181b),
        selection: Color::hex(0x18181b).alpha(0.18),
        font_size: 13.0,
        font_size_sm: 11.5,
        font_size_heading: 15.0,
        font_size_title: 18.0,
        radius_sm: 4.0,
        radius: 6.0,
        radius_lg: 8.0,
        control_height_sm: 24.0,
        control_height: 28.0,
        control_height_lg: 34.0,
        row_height: 26.0,
        spacing: 8.0,
        ..base
    }
}

/// shadcn/ui Zinc 暗色主题（与 Tauri WebView 版视觉 1:1 对齐）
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
        danger: Color::hex(0xef4444),
        danger_hover: Color::hex(0xdc2626),
        danger_active: Color::hex(0xb91c1c),
        danger_foreground: Color::hex(0xfafafa),
        success: Color::hex(0x22c55e),
        success_foreground: Color::hex(0x052e16),
        warning: Color::hex(0xf59e0b),
        warning_foreground: Color::hex(0x18181b),
        ring: Color::hex(0xd4d4d8),
        selection: Color::hex(0xfafafa).alpha(0.22),
        font_size: 13.0,
        font_size_sm: 11.5,
        font_size_heading: 15.0,
        font_size_title: 18.0,
        radius_sm: 4.0,
        radius: 6.0,
        radius_lg: 8.0,
        control_height_sm: 24.0,
        control_height: 28.0,
        control_height_lg: 34.0,
        row_height: 26.0,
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
                string: Color::hex(0x86efac),
                keyword: Color::hex(0xc4b5fd),
                type_name: Color::hex(0x93c5fd),
                number: Color::hex(0xfcd34d),
                normal: theme.foreground,
            }
        } else {
            Self {
                comment: Color::hex(0x71717a),
                string: Color::hex(0x15803d),
                keyword: Color::hex(0x6d28d9),
                type_name: Color::hex(0x1d4ed8),
                number: Color::hex(0xb45309),
                normal: theme.foreground,
            }
        }
    }
}
