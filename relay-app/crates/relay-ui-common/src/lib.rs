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
use cpui::{Bitmap, Locale};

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
}
