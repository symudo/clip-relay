use cpui::{Appearance, Color, Theme};
pub use relay_ui_common::FontScalePreset;

/// shadcn/ui Zinc 亮色主题（针对 Windows 低中 DPI 屏幕清晰度调校）
pub fn zinc_light_for(preset: FontScalePreset) -> Theme {
    let base = Theme::light();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) =
        preset.metrics_with_row_heights(27.0, 28.0, 30.0);
    Theme {
        background: Color::hex(0xffffff),
        foreground: Color::hex(0x09090b),
        surface: Color::hex(0xfafafa),
        muted: Color::hex(0xf4f4f5),
        muted_foreground: Color::hex(0x52525b),
        border: Color::hex(0xe4e4e7),
        border_strong: Color::hex(0x71717a),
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
        ring: Color::hex(0x52525b),
        selection: Color::hex(0x18181b).alpha(0.16),
        font_size: fs,
        font_size_sm: fs_sm,
        font_size_heading: fs_h,
        font_size_title: fs_t,
        radius_sm: 6.0,
        radius: 8.0,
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

/// shadcn/ui Zinc 暗色主题（严格对齐 ui.nite07.com/cases/shadcn 暗色 Zinc 令牌：画布 #09090b / 侧栏 #18181b / 静音面 #27272a）
pub fn zinc_dark_for(preset: FontScalePreset) -> Theme {
    let base = Theme::dark();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) =
        preset.metrics_with_row_heights(27.0, 28.0, 30.0);
    Theme {
        background: Color::hex(0x09090b),
        foreground: Color::hex(0xfafafa),
        surface: Color::hex(0x18181b),
        muted: Color::hex(0x27272a),
        muted_foreground: Color::hex(0xb4b4bd),
        border: Color::hex(0x27272a),
        border_strong: Color::hex(0x7e7e87),
        accent: Color::hex(0xfafafa),
        accent_hover: Color::hex(0xe4e4e7),
        accent_active: Color::hex(0xd4d4d8),
        accent_foreground: Color::hex(0x18181b),
        secondary: Color::hex(0x27272a),
        secondary_foreground: Color::hex(0xfafafa),
        danger: Color::hex(0xf87171),
        danger_hover: Color::hex(0xef4444),
        danger_active: Color::hex(0xe83e3e),
        danger_foreground: Color::hex(0x09090b),
        success: Color::hex(0x34d399),
        success_foreground: Color::hex(0x052e16),
        warning: Color::hex(0xfbbf24),
        warning_foreground: Color::hex(0x18181b),
        ring: Color::hex(0xa1a1aa),
        selection: Color::hex(0xfafafa).alpha(0.22),
        font_size: fs,
        font_size_sm: fs_sm,
        font_size_heading: fs_h,
        font_size_title: fs_t,
        radius_sm: 6.0,
        radius: 8.0,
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

/// 语义柔色调色板（暗色下全部使用预混合不透明实色，彻底杜绝 Color::mix 跨 alpha 悬停闪烁）
#[derive(Debug, Clone, Copy)]
pub struct SemanticPalette {
    pub emerald_bg: Color,
    pub emerald_hover: Color,
    pub emerald_border: Color,
    pub emerald_hover_border: Color,
    pub emerald_fg: Color,
    pub amber_bg: Color,
    pub amber_hover: Color,
    pub amber_border: Color,
    pub amber_hover_border: Color,
    pub amber_fg: Color,
    pub btn_hover_bg: Color,
    pub btn_hover_border: Color,
    pub red_bg: Color,
    pub red_hover: Color,
    pub red_border: Color,
    pub red_fg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
}

impl SemanticPalette {
    const LIGHT: Self = Self {
        emerald_bg: Color::hex(0xecfdf5),
        emerald_hover: Color::hex(0xd1fae5),
        emerald_border: Color::hex(0xa7f3d0),
        emerald_hover_border: Color::hex(0x34d399),
        emerald_fg: Color::hex(0x047857),
        amber_bg: Color::hex(0xfffbeb),
        amber_hover: Color::hex(0xfef3c7),
        amber_border: Color::hex(0xfde68a),
        amber_hover_border: Color::hex(0xf59e0b),
        amber_fg: Color::hex(0xb45309),
        btn_hover_bg: Color::hex(0xe4e4e7),
        btn_hover_border: Color::hex(0xa1a1aa),
        red_bg: Color::hex(0xfef2f2),
        red_hover: Color::hex(0xfee2e2),
        red_border: Color::hex(0xfecaca),
        red_fg: Color::hex(0xb91c1c),
        sidebar_bg: Color::hex(0xfafafa),
        card_bg: Color::hex(0xffffff),
    };

    const DARK: Self = Self {
        emerald_bg: Color::hex(0x0d2620),
        emerald_hover: Color::hex(0x164035),
        emerald_border: Color::hex(0x164e3e),
        emerald_hover_border: Color::hex(0x2f856a),
        emerald_fg: Color::hex(0x34d399),
        amber_bg: Color::hex(0x282112),
        amber_hover: Color::hex(0x3f3116),
        amber_border: Color::hex(0x5c4617),
        amber_hover_border: Color::hex(0x9a7322),
        amber_fg: Color::hex(0xfbbf24),
        btn_hover_bg: Color::hex(0x323238),
        btn_hover_border: Color::hex(0x52525b),
        red_bg: Color::hex(0x2a1215),
        red_hover: Color::hex(0x3c181d),
        red_border: Color::hex(0x5b1f24),
        red_fg: Color::hex(0xf87171),
        sidebar_bg: Color::hex(0x18181b),
        card_bg: Color::hex(0x09090b),
    };

    /// Follow CPUI's built-in `theme_fade` continuously so semantic buttons, sidebar, and cards
    /// crossfade in lockstep with `Theme` instead of hard-snapping at the midpoint luminance.
    pub fn for_theme(theme: &Theme) -> Self {
        const LIGHT_BG_LUM: f32 = 1.0; // #ffffff
        const DARK_BG_LUM: f32 = 0.0359; // #09090b
        let bg_lum = 0.2126 * theme.background.r
            + 0.7152 * theme.background.g
            + 0.0722 * theme.background.b;
        let t = ((LIGHT_BG_LUM - bg_lum) / (LIGHT_BG_LUM - DARK_BG_LUM)).clamp(0.0, 1.0);
        if t <= 0.001 {
            return Self {
                sidebar_bg: theme.surface,
                card_bg: theme.background,
                ..Self::LIGHT
            };
        }
        if t >= 0.999 {
            return Self {
                sidebar_bg: theme.surface,
                card_bg: theme.background,
                ..Self::DARK
            };
        }
        Self {
            emerald_bg: Self::LIGHT.emerald_bg.mix(Self::DARK.emerald_bg, t),
            emerald_hover: Self::LIGHT.emerald_hover.mix(Self::DARK.emerald_hover, t),
            emerald_border: Self::LIGHT.emerald_border.mix(Self::DARK.emerald_border, t),
            emerald_hover_border: Self::LIGHT
                .emerald_hover_border
                .mix(Self::DARK.emerald_hover_border, t),
            emerald_fg: Self::LIGHT.emerald_fg.mix(Self::DARK.emerald_fg, t),
            amber_bg: Self::LIGHT.amber_bg.mix(Self::DARK.amber_bg, t),
            amber_hover: Self::LIGHT.amber_hover.mix(Self::DARK.amber_hover, t),
            amber_border: Self::LIGHT.amber_border.mix(Self::DARK.amber_border, t),
            amber_hover_border: Self::LIGHT
                .amber_hover_border
                .mix(Self::DARK.amber_hover_border, t),
            amber_fg: Self::LIGHT.amber_fg.mix(Self::DARK.amber_fg, t),
            btn_hover_bg: Self::LIGHT.btn_hover_bg.mix(Self::DARK.btn_hover_bg, t),
            btn_hover_border: Self::LIGHT
                .btn_hover_border
                .mix(Self::DARK.btn_hover_border, t),
            red_bg: Self::LIGHT.red_bg.mix(Self::DARK.red_bg, t),
            red_hover: Self::LIGHT.red_hover.mix(Self::DARK.red_hover, t),
            red_border: Self::LIGHT.red_border.mix(Self::DARK.red_border, t),
            red_fg: Self::LIGHT.red_fg.mix(Self::DARK.red_fg, t),
            sidebar_bg: theme.surface,
            card_bg: theme.background,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linearize_channel(c: f32) -> f64 {
        let s = f64::from(c.clamp(0.0, 1.0));
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }

    fn composite_over(fg: Color, bg: Color) -> Color {
        let a = fg.a.clamp(0.0, 1.0);
        Color {
            r: fg.r * a + bg.r * (1.0 - a),
            g: fg.g * a + bg.g * (1.0 - a),
            b: fg.b * a + bg.b * (1.0 - a),
            a: 1.0,
        }
    }

    fn relative_luminance(c: Color) -> f64 {
        0.2126 * linearize_channel(c.r)
            + 0.7152 * linearize_channel(c.g)
            + 0.0722 * linearize_channel(c.b)
    }

    fn contrast_ratio(fg: Color, bg: Color) -> f64 {
        let eff_fg = composite_over(fg, bg);
        let l1 = relative_luminance(eff_fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn assert_theme_wcag_aa(name: &str, t: &Theme, sem: &SemanticPalette) {
        let text_pairs: &[(&str, Color, Color)] = &[
            ("foreground on background", t.foreground, t.background),
            ("foreground on surface", t.foreground, t.surface),
            ("foreground on muted", t.foreground, t.muted),
            ("muted_foreground on background", t.muted_foreground, t.background),
            ("muted_foreground on surface", t.muted_foreground, t.surface),
            ("muted_foreground on muted", t.muted_foreground, t.muted),
            ("accent_foreground on accent", t.accent_foreground, t.accent),
            ("accent_foreground on accent_hover", t.accent_foreground, t.accent_hover),
            ("accent_foreground on accent_active", t.accent_foreground, t.accent_active),
            ("secondary_foreground on secondary", t.secondary_foreground, t.secondary),
            ("danger_foreground on danger", t.danger_foreground, t.danger),
            ("danger_foreground on danger_hover", t.danger_foreground, t.danger_hover),
            ("danger_foreground on danger_active", t.danger_foreground, t.danger_active),
            ("success_foreground on success", t.success_foreground, t.success),
            ("warning_foreground on warning", t.warning_foreground, t.warning),
            ("semantic emerald_fg on emerald_bg", sem.emerald_fg, sem.emerald_bg),
            ("semantic amber_fg on amber_bg", sem.amber_fg, sem.amber_bg),
            ("semantic red_fg on red_bg", sem.red_fg, sem.red_bg),
        ];
        for &(label, fg, bg) in text_pairs {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{name}: {label} contrast {ratio:.2}:1 < 4.5:1 (WCAG 2.2 SC 1.4.3)"
            );
        }

        assert!(
            (t.ring.a - 1.0).abs() < f32::EPSILON,
            "{name}: ring must be opaque (got alpha={})",
            t.ring.a
        );
        assert!(
            (t.border_strong.a - 1.0).abs() < f32::EPSILON,
            "{name}: border_strong must be opaque (got alpha={})",
            t.border_strong.a
        );

        let non_text_pairs: &[(&str, Color, Color)] = &[
            ("ring on background", t.ring, t.background),
            ("ring on surface", t.ring, t.surface),
            ("border_strong on background", t.border_strong, t.background),
            ("border_strong on surface", t.border_strong, t.surface),
        ];
        for &(label, fg, bg) in non_text_pairs {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 3.0,
                "{name}: {label} contrast {ratio:.2}:1 < 3.0:1 (WCAG 2.2 SC 1.4.11)"
            );
        }
    }

    #[test]
    fn zinc_light_and_dark_themes_meet_wcag_aa_contrast() {
        let light = zinc_light();
        let light_sem = SemanticPalette::for_theme(&light);
        assert_theme_wcag_aa("zinc_light", &light, &light_sem);

        let dark = zinc_dark();
        let dark_sem = SemanticPalette::for_theme(&dark);
        assert_theme_wcag_aa("zinc_dark", &dark, &dark_sem);
    }
}
