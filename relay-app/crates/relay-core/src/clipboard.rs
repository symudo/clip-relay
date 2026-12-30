use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Files(Vec<PathBuf>),
    Image {
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    Text(String),
    Empty,
}

#[cfg(windows)]
pub fn clipboard_sequence_number() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
pub fn clipboard_sequence_number() -> u32 {
    0
}

#[cfg(windows)]
fn read_windows_hdrop_files() -> Option<Vec<PathBuf>> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};

    const CF_HDROP: u32 = 15;

    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 {
            return None;
        }
        let mut opened = false;
        for attempt in 0..3 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
        if !opened {
            return None;
        }
        let mut result = Vec::new();
        let handle = GetClipboardData(CF_HDROP);
        if !handle.is_null() {
            let locked = GlobalLock(handle);
            if !locked.is_null() {
                let hdrop = locked as HDROP;
                let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
                for idx in 0..count {
                    let len = DragQueryFileW(hdrop, idx, std::ptr::null_mut(), 0);
                    if len > 0 {
                        let mut buf = vec![0u16; (len as usize) + 1];
                        let copied = DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), len + 1);
                        if copied > 0 {
                            let os = OsString::from_wide(&buf[..copied as usize]);
                            result.push(PathBuf::from(os));
                        }
                    }
                }
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        if result.is_empty() {
            None
        } else {
            Some(result)
        }
    }
}

#[cfg(not(windows))]
fn read_windows_hdrop_files() -> Option<Vec<PathBuf>> {
    None
}

fn should_prefer_image_over_text(text: &str) -> bool {
    // Archive envelopes always take priority as text
    if crate::protocol::probe_archive_envelope(text).is_some() {
        return false;
    }
    // Browsers / chat apps copying an image often place a single-line URL or short alt text
    // alongside CF_DIB, whereas tabular/multiline copies (e.g. Excel / IDE) contain tabs or newlines.
    let trimmed = text.trim();
    !trimmed.contains('\n')
        && !trimmed.contains('\r')
        && !trimmed.contains('\t')
        && trimmed.len() <= 2048
}

pub fn read_system_clipboard() -> Result<ClipboardPayload, String> {
    // 1. Explorer-copied files/folders (CF_HDROP on Windows) take top priority
    if let Some(files) = read_windows_hdrop_files() {
        return Ok(ClipboardPayload::Files(files));
    }

    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Open clipboard failed: {e}"))?;

    let text = cb.get_text().ok().filter(|t| !t.is_empty());

    // Fast path: if text exists and takes priority (e.g. multiline code/Excel or CR-ARCHIVE-V1),
    // skip decoding any attached clipboard bitmap completely!
    if let Some(t) = text {
        if !should_prefer_image_over_text(&t) {
            return Ok(ClipboardPayload::Text(t));
        }
        if let Some(img) = cb
            .get_image()
            .ok()
            .filter(|img| img.width > 0 && img.height > 0 && !img.bytes.is_empty())
        {
            return Ok(ClipboardPayload::Image {
                width: img.width,
                height: img.height,
                rgba: img.bytes.into_owned(),
            });
        }
        return Ok(ClipboardPayload::Text(t));
    }

    if let Some(img) = cb
        .get_image()
        .ok()
        .filter(|img| img.width > 0 && img.height > 0 && !img.bytes.is_empty())
    {
        return Ok(ClipboardPayload::Image {
            width: img.width,
            height: img.height,
            rgba: img.bytes.into_owned(),
        });
    }

    Ok(ClipboardPayload::Empty)
}

pub fn write_clipboard_text(text: &str) -> Result<u32, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Open clipboard failed: {e}"))?;
    cb.set_text(text)
        .map_err(|e| format!("Set clipboard text failed: {e}"))?;
    Ok(clipboard_sequence_number())
}

pub fn write_clipboard_png_as_image(png_bytes: &[u8]) -> Result<u32, String> {
    let decoded = image::load_from_memory(png_bytes)
        .map_err(|e| format!("Decode image for clipboard failed: {e}"))?;
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    let img_data = arboard::ImageData {
        width: w as usize,
        height: h as usize,
        bytes: std::borrow::Cow::Owned(rgba.into_raw()),
    };
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Open clipboard failed: {e}"))?;
    cb.set_image(img_data)
        .map_err(|e| format!("Set clipboard image failed: {e}"))?;
    Ok(clipboard_sequence_number())
}
