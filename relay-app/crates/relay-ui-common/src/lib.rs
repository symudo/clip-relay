pub mod debounce;
pub mod primitives;
pub mod tree;

pub use debounce::{
    SearchDebounceController, SearchDebounceTimer, SearchSyncOutcome, SEARCH_DEBOUNCE_WINDOW,
};
pub use primitives::{
    kind_icon, kind_label, render_window_controls, FontScalePreset, MultipartState, PendingToast,
    ThemeChoice, WindowControlAction,
};

use chrono::{Local, TimeZone};
use cpui::{Bitmap, Key, KeyCode, Locale, Shortcut};
use relay_core::hotkey::{HotkeyKey, HotkeyModifiers, HotkeyParseError, HotkeySpec};

/// Format the tray menu toggle label, appending the active global hotkey when registered.
pub fn format_tray_toggle_label(active_shortcut: Option<&str>) -> String {
    match active_shortcut.map(str::trim).filter(|s| !s.is_empty()) {
        Some(shortcut) => format!("显示 / 隐藏窗口 ({shortcut})"),
        None => "显示 / 隐藏窗口".to_string(),
    }
}

/// Map a character key (including Shift-produced US-QWERTY symbols like `!` -> `1`, `_` -> `-`)
/// to its canonical physical [`HotkeyKey`].
fn char_to_hotkey_key(c: char) -> Option<HotkeyKey> {
    match c {
        '!' => Some(HotkeyKey::Digit('1')),
        '@' => Some(HotkeyKey::Digit('2')),
        '#' => Some(HotkeyKey::Digit('3')),
        '$' => Some(HotkeyKey::Digit('4')),
        '%' => Some(HotkeyKey::Digit('5')),
        '^' => Some(HotkeyKey::Digit('6')),
        '&' => Some(HotkeyKey::Digit('7')),
        '*' => Some(HotkeyKey::Digit('8')),
        '(' => Some(HotkeyKey::Digit('9')),
        ')' => Some(HotkeyKey::Digit('0')),
        '~' => Some(HotkeyKey::Backquote),
        '_' => Some(HotkeyKey::Minus),
        '+' => Some(HotkeyKey::Equal),
        '{' => Some(HotkeyKey::BracketLeft),
        '}' => Some(HotkeyKey::BracketRight),
        '|' => Some(HotkeyKey::Backslash),
        ':' => Some(HotkeyKey::Semicolon),
        '"' => Some(HotkeyKey::Quote),
        '<' => Some(HotkeyKey::Comma),
        '>' => Some(HotkeyKey::Period),
        '?' => Some(HotkeyKey::Slash),
        _ => {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            HotkeyKey::parse_token(s)
        }
    }
}

/// Convert a captured CPUI [`Shortcut`] into a validated [`HotkeySpec`], preserving the specific
/// validation error (e.g. missing modifier vs Windows system-reserved combination).
pub fn cpui_shortcut_to_hotkey_result(shortcut: Shortcut) -> Result<HotkeySpec, HotkeyParseError> {
    let modifiers = HotkeyModifiers {
        ctrl: shortcut.mods.ctrl,
        alt: shortcut.mods.alt,
        shift: shortcut.mods.shift,
        win: shortcut.mods.cmd,
    };

    if shortcut.key == KeyCode::Named(Key::Escape) {
        if modifiers.ctrl && modifiers.shift && !modifiers.alt && !modifiers.win {
            return Err(HotkeyParseError::SystemReserved(
                "Ctrl+Shift+Escape".to_string(),
            ));
        }
        return Err(HotkeyParseError::UnknownToken("Escape".to_string()));
    }

    if modifiers.is_empty() {
        return Err(HotkeyParseError::MissingModifier);
    }

    let key = match shortcut.key {
        KeyCode::Char(c) => {
            char_to_hotkey_key(c).ok_or_else(|| HotkeyParseError::UnknownToken(c.to_string()))?
        }
        KeyCode::Named(named) => match named {
            Key::Space => HotkeyKey::Space,
            Key::Tab => HotkeyKey::Tab,
            Key::Enter => HotkeyKey::Enter,
            Key::Backspace => HotkeyKey::Backspace,
            Key::Delete => HotkeyKey::Delete,
            Key::Insert => HotkeyKey::Insert,
            Key::Home => HotkeyKey::Home,
            Key::End => HotkeyKey::End,
            Key::PageUp => HotkeyKey::PageUp,
            Key::PageDown => HotkeyKey::PageDown,
            Key::Up => HotkeyKey::Up,
            Key::Down => HotkeyKey::Down,
            Key::Left => HotkeyKey::Left,
            Key::Right => HotkeyKey::Right,
            Key::F1 => HotkeyKey::Function(1),
            Key::F2 => HotkeyKey::Function(2),
            Key::F3 => HotkeyKey::Function(3),
            Key::F4 => HotkeyKey::Function(4),
            Key::F5 => HotkeyKey::Function(5),
            Key::F6 => HotkeyKey::Function(6),
            Key::F7 => HotkeyKey::Function(7),
            Key::F8 => HotkeyKey::Function(8),
            Key::F9 => HotkeyKey::Function(9),
            Key::F10 => HotkeyKey::Function(10),
            Key::F11 => HotkeyKey::Function(11),
            Key::F12 => HotkeyKey::Function(12),
            other => return Err(HotkeyParseError::UnknownToken(format!("{other:?}"))),
        },
    };

    HotkeySpec::new(modifiers, key)
}

/// Convert a captured CPUI [`Shortcut`] into a validated [`HotkeySpec`].
/// Returns `None` if no modifier is held, the combination is system-reserved, or the key is unsupported.
pub fn cpui_shortcut_to_hotkey_spec(shortcut: Shortcut) -> Option<HotkeySpec> {
    cpui_shortcut_to_hotkey_result(shortcut).ok()
}

pub fn format_short_time(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%m-%d %H:%M").to_string(),
        None => "--:--".to_string(),
    }
}

pub fn app_locale() -> Locale {
    let mut locale = Locale::zh_cn();
    locale.copy = "复制";
    locale
}

pub fn decode_bitmap_from_bytes(bytes: &[u8]) -> Option<(Bitmap, (u32, u32))> {
    if let Ok(bmp) = Bitmap::from_png(bytes) {
        let sz = bmp.size();
        return Some((bmp, sz));
    }
    if let Ok(bmp) = Bitmap::from_jpeg(bytes) {
        let sz = bmp.size();
        return Some((bmp, sz));
    }
    if let Ok(bmp) = Bitmap::from_webp(bytes) {
        let sz = bmp.size();
        return Some((bmp, sz));
    }
    let decoded = image::load_from_memory(bytes).ok()?;
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    let bmp = Bitmap::from_rgba(w, h, rgba.into_raw())?;
    Some((bmp, (w, h)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_core::ingest::encode_rgba_to_png;

    #[test]
    fn format_short_time_formats_valid_and_falls_back_on_invalid() {
        let formatted = format_short_time(1_700_000_000_000);
        assert_eq!(formatted.len(), 11);
        assert_eq!(&formatted[2..3], "-");
        assert_eq!(&formatted[5..6], " ");
        assert_eq!(&formatted[8..9], ":");

        assert_eq!(format_short_time(i64::MAX), "--:--");
    }

    #[test]
    fn app_locale_sets_zh_cn_and_copy_label() {
        let loc = app_locale();
        assert_eq!(loc.decrease, "减少");
        assert_eq!(loc.increase, "增加");
        assert_eq!(loc.copy, "复制");
    }

    #[test]
    fn decode_bitmap_from_bytes_decodes_png_and_rejects_invalid_bytes() {
        let png = encode_rgba_to_png(2, 3, vec![255u8; 2 * 3 * 4]).expect("encode png");
        let (bmp, dims) = decode_bitmap_from_bytes(&png).expect("decode png");
        assert_eq!(dims, (2, 3));
        assert_eq!(bmp.size(), (2, 3));

        assert!(decode_bitmap_from_bytes(b"not an image").is_none());
    }

    #[test]
    fn formats_tray_toggle_label_and_converts_cpui_shortcuts() {
        assert_eq!(format_tray_toggle_label(None), "显示 / 隐藏窗口");
        assert_eq!(format_tray_toggle_label(Some("  ")), "显示 / 隐藏窗口");
        assert_eq!(
            format_tray_toggle_label(Some("Ctrl+Alt+V")),
            "显示 / 隐藏窗口 (Ctrl+Alt+V)"
        );

        let bare = Shortcut::new('v');
        assert_eq!(cpui_shortcut_to_hotkey_spec(bare), None);

        let esc = Shortcut::new(Key::Escape);
        assert_eq!(cpui_shortcut_to_hotkey_spec(esc), None);

        let combo = Shortcut {
            mods: cpui::Mods {
                ctrl: true,
                alt: true,
                shift: false,
                cmd: false,
            },
            key: KeyCode::Char('r'),
        };
        assert_eq!(
            cpui_shortcut_to_hotkey_spec(combo).map(|s| s.canonical()),
            Some("Ctrl+Alt+R".to_string())
        );

        let fn_combo = Shortcut {
            mods: cpui::Mods {
                ctrl: true,
                alt: false,
                shift: true,
                cmd: false,
            },
            key: KeyCode::Named(Key::F9),
        };
        assert_eq!(
            cpui_shortcut_to_hotkey_spec(fn_combo).map(|s| s.canonical()),
            Some("Ctrl+Shift+F9".to_string())
        );

        // Shift-produced characters map back to their physical base keys
        let shifted_cases = [
            ('!', "Ctrl+Shift+1"),
            ('_', "Ctrl+Shift+-"),
            ('+', "Ctrl+Shift+="),
            ('?', "Ctrl+Shift+/"),
            ('~', "Ctrl+Shift+`"),
        ];
        for (ch, expected) in shifted_cases {
            let sc = Shortcut {
                mods: cpui::Mods {
                    ctrl: true,
                    alt: false,
                    shift: true,
                    cmd: false,
                },
                key: KeyCode::Char(ch),
            };
            assert_eq!(
                cpui_shortcut_to_hotkey_spec(sc).map(|s| s.canonical()),
                Some(expected.to_string()),
                "failed to map shifted char {ch:?}"
            );
        }

        // System-reserved combos return SystemReserved error
        let alt_f4 = Shortcut {
            mods: cpui::Mods {
                ctrl: false,
                alt: true,
                shift: false,
                cmd: false,
            },
            key: KeyCode::Named(Key::F4),
        };
        assert_eq!(
            cpui_shortcut_to_hotkey_result(alt_f4),
            Err(HotkeyParseError::SystemReserved("Alt+F4".to_string()))
        );

        let ctrl_shift_esc = Shortcut {
            mods: cpui::Mods {
                ctrl: true,
                alt: false,
                shift: true,
                cmd: false,
            },
            key: KeyCode::Named(Key::Escape),
        };
        assert_eq!(
            cpui_shortcut_to_hotkey_result(ctrl_shift_esc),
            Err(HotkeyParseError::SystemReserved(
                "Ctrl+Shift+Escape".to_string()
            ))
        );
    }
}
