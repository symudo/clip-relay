use cpui::{Appearance, Color, Theme};
pub use relay_ui_common::FontScalePreset;

/// macOS System Settings 亮色主题（严格对齐 ui.nite07.com/cases/macos-light：
/// #F5F5F7 画布、#FFFFFF 分组白卡、1px hairline 细边、#1D1D1F 主字、#007AFF 克制单蓝）
pub fn macos_light_for(preset: FontScalePreset) -> Theme {
    let base = Theme::light();
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) =
        preset.metrics_with_row_heights(28.0, 30.0, 32.0);
    Theme {
        background: Color::hex(0xf5f5f7),
        foreground: Color::hex(0x1d1d1f),
        surface: Color::hex(0xffffff),
        muted: Color::hex(0xebebf0),
        muted_foreground: Color::hex(0x59595e),
        border: Color::hex(0xe5e5ea),
        border_strong: Color::hex(0x76767a),
        accent: Color::hex(0x005fcc),
        accent_hover: Color::hex(0x004ea8),
        accent_active: Color::hex(0x00418c),
        accent_foreground: Color::hex(0xffffff),
        secondary: Color::hex(0xffffff),
        secondary_foreground: Color::hex(0x1d1d1f),
        danger: Color::hex(0xc9251b),
        danger_hover: Color::hex(0xb01e15),
        danger_active: Color::hex(0x991911),
        danger_foreground: Color::hex(0xffffff),
        success: Color::hex(0x147a36),
        success_foreground: Color::hex(0xffffff),
        warning: Color::hex(0x8f4f00),
        warning_foreground: Color::hex(0xffffff),
        ring: Color::hex(0x005fcc),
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
    let (fs, fs_sm, fs_h, fs_t, ch_sm, ch, ch_lg, rh) =
        preset.metrics_with_row_heights(28.0, 30.0, 32.0);
    Theme {
        background: Color::hex(0x1c1c1e),
        foreground: Color::hex(0xf5f5f7),
        surface: Color::hex(0x2c2c2e),
        muted: Color::hex(0x3a3a3c),
        muted_foreground: Color::hex(0xb8b8be),
        border: Color::hex(0x38383a),
        border_strong: Color::hex(0x8e8e93),
        accent: Color::hex(0x70baff),
        accent_hover: Color::hex(0x8cc8ff),
        accent_active: Color::hex(0x52a8ff),
        accent_foreground: Color::hex(0x0b1623),
        secondary: Color::hex(0x3a3a3c),
        secondary_foreground: Color::hex(0xf5f5f7),
        danger: Color::hex(0xff857d),
        danger_hover: Color::hex(0xff9e97),
        danger_active: Color::hex(0xff6e65),
        danger_foreground: Color::hex(0x1c1c1e),
        success: Color::hex(0x30d158),
        success_foreground: Color::hex(0x091f11),
        warning: Color::hex(0xffb340),
        warning_foreground: Color::hex(0x1c1c1e),
        ring: Color::hex(0x70baff),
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
        nav_active_fg: Color::hex(0x005fcc),
        pill_ok_bg: Color::hex(0xeaf9ee),
        pill_ok_border: Color::hex(0xbce8c8),
        pill_ok_fg: Color::hex(0x147a36),
        pill_ok_dot: Color::hex(0x34c759),
        pill_idle_bg: Color::hex(0xefeff2),
        pill_idle_border: Color::hex(0xdedee4),
        pill_idle_fg: Color::hex(0x59595e),
        pill_warn_bg: Color::hex(0xfff5e6),
        pill_warn_border: Color::hex(0xfad9a7),
        pill_warn_fg: Color::hex(0x8f4f00),
        pill_danger_bg: Color::hex(0xffefee),
        pill_danger_border: Color::hex(0xffc9c5),
        pill_danger_fg: Color::hex(0xc9251b),
        tile_blue_bg: Color::hex(0xe6f2ff),
        tile_blue_fg: Color::hex(0x005fcc),
        tile_teal_bg: Color::hex(0xe4f7fb),
        tile_teal_fg: Color::hex(0x006f60),
        tile_amber_bg: Color::hex(0xfff4e0),
        tile_amber_fg: Color::hex(0x8f4f00),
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
        nav_active_fg: Color::hex(0x70baff),
        pill_ok_bg: Color::hex(0x173121),
        pill_ok_border: Color::hex(0x245536),
        pill_ok_fg: Color::hex(0x30d158),
        pill_ok_dot: Color::hex(0x30d158),
        pill_idle_bg: Color::hex(0x333336),
        pill_idle_border: Color::hex(0x444448),
        pill_idle_fg: Color::hex(0xb8b8be),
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

    fn assert_theme_wcag_aa(name: &str, t: &Theme, pal: &MacPalette) {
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
            ("palette nav_active_fg on nav_active_bg", pal.nav_active_fg, pal.nav_active_bg),
            ("palette pill_ok_fg on pill_ok_bg", pal.pill_ok_fg, pal.pill_ok_bg),
            ("palette pill_idle_fg on pill_idle_bg", pal.pill_idle_fg, pal.pill_idle_bg),
            ("palette pill_warn_fg on pill_warn_bg", pal.pill_warn_fg, pal.pill_warn_bg),
            ("palette pill_danger_fg on pill_danger_bg", pal.pill_danger_fg, pal.pill_danger_bg),
            ("palette tile_blue_fg on tile_blue_bg", pal.tile_blue_fg, pal.tile_blue_bg),
            ("palette tile_teal_fg on tile_teal_bg", pal.tile_teal_fg, pal.tile_teal_bg),
            ("palette tile_amber_fg on tile_amber_bg", pal.tile_amber_fg, pal.tile_amber_bg),
            ("palette tile_gray_fg on tile_gray_bg", pal.tile_gray_fg, pal.tile_gray_bg),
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
    fn macos_light_and_dark_themes_meet_wcag_aa_contrast() {
        let light = macos_light();
        let light_pal = MacPalette::for_theme(&light);
        assert_theme_wcag_aa("macos_light", &light, &light_pal);

        let dark = macos_dark();
        let dark_pal = MacPalette::for_theme(&dark);
        assert_theme_wcag_aa("macos_dark", &dark, &dark_pal);
    }
}
