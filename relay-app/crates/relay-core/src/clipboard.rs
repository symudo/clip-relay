use std::path::PathBuf;

use crate::storage::RelaySettings;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardPrivacyFilter {
    pub respect_privacy_formats: bool,
    pub excluded_apps: Vec<String>,
}

impl ClipboardPrivacyFilter {
    pub fn from_settings(settings: &RelaySettings) -> Self {
        Self {
            respect_privacy_formats: settings.respect_privacy_formats,
            excluded_apps: settings.excluded_apps.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivacySkipReason {
    WindowsPrivacyFormat,
    ExcludedApp(String),
}

/// Parse a Windows clipboard DWORD privacy format payload (`CanIncludeInClipboardHistory`,
/// `CanUploadToCloudClipboard`). Returns `true` when the payload explicitly disables
/// history or cloud upload (little-endian DWORD value `0`).
pub fn is_windows_privacy_dword_zero(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == 0
}

/// Decide whether a clipboard carrying DWORD privacy format(s)
/// (`CanIncludeInClipboardHistory` / `CanUploadToCloudClipboard`) must be treated as sensitive.
/// Fails closed (`true`) when the clipboard cannot be opened to inspect the DWORD value.
pub fn is_dword_privacy_format_sensitive(opened: bool, any_dword_zero: bool) -> bool {
    !opened || any_dword_zero
}

/// Normalize a process path or executable name to a lowercase executable basename
/// (for example `C:\Program Files\KeePass\KeePass.exe` -> `keepass.exe`).
pub fn normalize_executable_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let file_name = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    if file_name.is_empty() {
        return None;
    }
    Some(file_name.to_ascii_lowercase())
}

/// Parse a user-entered list of excluded executable names separated by commas,
/// semicolons, or newlines into normalized, deduplicated lowercase names.
pub fn parse_excluded_apps_input(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in raw.split([',', '，', ';', '；', '\n', '\r']) {
        if let Some(norm) = normalize_executable_name(token) {
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

/// Returns `true` if `source_exe` matches any entry in `excluded_apps` after
/// case-insensitive executable basename normalization.
pub fn is_excluded_app(source_exe: &str, excluded_apps: &[String]) -> bool {
    let Some(norm_source) = normalize_executable_name(source_exe) else {
        return false;
    };
    excluded_apps.iter().any(|entry| {
        normalize_executable_name(entry)
            .map(|norm_entry| norm_entry == norm_source)
            .unwrap_or(false)
    })
}

/// Pure decision function for privacy filtering (used by unit tests and auto-capture).
pub fn evaluate_privacy_filter(
    filter: &ClipboardPrivacyFilter,
    has_privacy_format: bool,
    source_exe: Option<&str>,
) -> Option<PrivacySkipReason> {
    if filter.respect_privacy_formats && has_privacy_format {
        return Some(PrivacySkipReason::WindowsPrivacyFormat);
    }
    if let Some(exe) = source_exe {
        if is_excluded_app(exe, &filter.excluded_apps) {
            let norm = normalize_executable_name(exe).unwrap_or_else(|| exe.to_ascii_lowercase());
            return Some(PrivacySkipReason::ExcludedApp(norm));
        }
    }
    None
}

/// Returns `true` if the current system clipboard should be skipped during auto-capture
/// based on Windows privacy formats or excluded source application rules.
pub fn should_skip_auto_capture(filter: &ClipboardPrivacyFilter) -> bool {
    if filter.respect_privacy_formats && has_windows_privacy_format() {
        return true;
    }
    if !filter.excluded_apps.is_empty() {
        if let Some(exe) = current_clipboard_source_executable() {
            if is_excluded_app(&exe, &filter.excluded_apps) {
                return true;
            }
        }
    }
    false
}

#[cfg(windows)]
fn register_clipboard_format_wide(name: &str) -> u32 {
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

#[cfg(windows)]
struct ClipboardGuard;

#[cfg(windows)]
impl ClipboardGuard {
    fn open_with_retry() -> Option<Self> {
        use windows_sys::Win32::System::DataExchange::OpenClipboard;
        for attempt in 0..3 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Self);
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
        None
    }
}

#[cfg(windows)]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::DataExchange::CloseClipboard;
        unsafe {
            CloseClipboard();
        }
    }
}

/// Checks whether the current Windows clipboard carries any standard privacy marker:
/// - `ExcludeClipboardContentFromMonitorProcessing` (presence)
/// - `Clipboard Viewer Ignore` (presence)
/// - `CanIncludeInClipboardHistory` (DWORD == 0)
/// - `CanUploadToCloudClipboard` (DWORD == 0)
///
/// Fails closed (`true`) if a DWORD privacy format is present but the clipboard cannot be opened
/// or its format handle cannot be read (e.g., while a password manager briefly holds the lock).
#[cfg(windows)]
pub fn has_windows_privacy_format() -> bool {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    static FMT_EXCLUDE_MONITOR: OnceLock<u32> = OnceLock::new();
    static FMT_VIEWER_IGNORE: OnceLock<u32> = OnceLock::new();
    static FMT_CAN_INCLUDE_HISTORY: OnceLock<u32> = OnceLock::new();
    static FMT_CAN_UPLOAD_CLOUD: OnceLock<u32> = OnceLock::new();

    let fmt_exclude = *FMT_EXCLUDE_MONITOR
        .get_or_init(|| register_clipboard_format_wide("ExcludeClipboardContentFromMonitorProcessing"));
    let fmt_ignore =
        *FMT_VIEWER_IGNORE.get_or_init(|| register_clipboard_format_wide("Clipboard Viewer Ignore"));
    let fmt_history = *FMT_CAN_INCLUDE_HISTORY
        .get_or_init(|| register_clipboard_format_wide("CanIncludeInClipboardHistory"));
    let fmt_cloud = *FMT_CAN_UPLOAD_CLOUD
        .get_or_init(|| register_clipboard_format_wide("CanUploadToCloudClipboard"));

    unsafe {
        if (fmt_exclude != 0 && IsClipboardFormatAvailable(fmt_exclude) != 0)
            || (fmt_ignore != 0 && IsClipboardFormatAvailable(fmt_ignore) != 0)
        {
            return true;
        }

        let check_history = fmt_history != 0 && IsClipboardFormatAvailable(fmt_history) != 0;
        let check_cloud = fmt_cloud != 0 && IsClipboardFormatAvailable(fmt_cloud) != 0;
        if !check_history && !check_cloud {
            return false;
        }

        let Some(_clipboard) = ClipboardGuard::open_with_retry() else {
            return is_dword_privacy_format_sensitive(false, false);
        };

        let mut any_dword_zero = false;
        for (should_check, fmt) in [(check_history, fmt_history), (check_cloud, fmt_cloud)] {
            if !should_check {
                continue;
            }
            let handle = GetClipboardData(fmt);
            if handle.is_null() {
                // Format was reported available but handle could not be retrieved; fail closed.
                return true;
            }
            let size = GlobalSize(handle);
            if size < 4 {
                // Format was reported available with a truncated/invalid payload; fail closed.
                return true;
            }
            let locked = GlobalLock(handle);
            if locked.is_null() {
                return true;
            }
            let bytes = std::slice::from_raw_parts(locked as *const u8, 4);
            if is_windows_privacy_dword_zero(bytes) {
                any_dword_zero = true;
            }
            GlobalUnlock(handle);
            if any_dword_zero {
                break;
            }
        }

        is_dword_privacy_format_sensitive(true, any_dword_zero)
    }
}

#[cfg(not(windows))]
pub fn has_windows_privacy_format() -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn executable_name_for_hwnd(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INSUFFICIENT_BUFFER, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    struct ProcessHandle(HANDLE);
    impl Drop for ProcessHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    if hwnd.is_null() {
        return None;
    }

    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return None;
    }

    // Degrade safely on elevated or sandboxed windows where OpenProcess returns NULL.
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw_handle.is_null() {
        return None;
    }
    let handle = ProcessHandle(raw_handle);

    let mut capacity: usize = 512;
    loop {
        let mut buf = vec![0u16; capacity];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle.0, 0, buf.as_mut_ptr(), &mut len) };
        if ok != 0 && len > 0 {
            let valid_len = (len as usize).min(buf.len());
            let os = OsString::from_wide(&buf[..valid_len]);
            let lossy = os.to_string_lossy();
            return normalize_executable_name(&lossy);
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_INSUFFICIENT_BUFFER && capacity < 32_768 {
            capacity *= 2;
            continue;
        }
        return None;
    }
}

/// Resolve the lowercase executable name of the process owning the current clipboard,
/// using `GetClipboardOwner` with a fallback to `GetForegroundWindow`.
#[cfg(windows)]
pub fn current_clipboard_source_executable() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::GetClipboardOwner;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let owner = unsafe { GetClipboardOwner() };
    if let Some(exe) = executable_name_for_hwnd(owner) {
        return Some(exe);
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg != owner {
        return executable_name_for_hwnd(fg);
    }
    None
}

#[cfg(not(windows))]
pub fn current_clipboard_source_executable() -> Option<String> {
    None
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
    !trimmed.contains('\n') && !trimmed.contains('\r') && !trimmed.contains('\t') && trimmed.len() <= 2048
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::default_excluded_apps;

    #[test]
    fn parses_windows_privacy_dword_values() {
        assert!(is_windows_privacy_dword_zero(&0u32.to_le_bytes()));
        assert!(is_windows_privacy_dword_zero(&[0, 0, 0, 0, 1, 2]));
        assert!(!is_windows_privacy_dword_zero(&1u32.to_le_bytes()));
        assert!(!is_windows_privacy_dword_zero(&u32::MAX.to_le_bytes()));
        assert!(!is_windows_privacy_dword_zero(&[]));
        assert!(!is_windows_privacy_dword_zero(&[0, 0, 0]));

        // Fail-closed when clipboard cannot be opened while DWORD privacy format is present
        assert!(is_dword_privacy_format_sensitive(false, false));
        assert!(is_dword_privacy_format_sensitive(false, true));
        assert!(is_dword_privacy_format_sensitive(true, true));
        assert!(!is_dword_privacy_format_sensitive(true, false));
    }

    #[test]
    fn normalizes_and_matches_excluded_executables_case_insensitively() {
        assert_eq!(
            normalize_executable_name(r"C:\Program Files\KeePass Password Safe 2\KeePass.exe"),
            Some("keepass.exe".to_string())
        );
        assert_eq!(
            normalize_executable_name("  \"/opt/vault/1Password.EXE\" "),
            Some("1password.exe".to_string())
        );
        assert_eq!(normalize_executable_name("   "), None);
        assert_eq!(normalize_executable_name(r"C:\folder\"), None);

        let defaults = default_excluded_apps();
        assert!(is_excluded_app("KeePass.exe", &defaults));
        assert!(is_excluded_app("1PASSWORD.EXE", &defaults));
        assert!(is_excluded_app(
            r"C:\Users\alice\AppData\Local\Bitwarden\Bitwarden.exe",
            &defaults
        ));
        assert!(is_excluded_app("KeePassXC.exe", &defaults));
        assert!(is_excluded_app("LastPass.exe", &defaults));
        assert!(is_excluded_app("Dashlane.exe", &defaults));
        assert!(is_excluded_app("Enpass.exe", &defaults));
        assert!(!is_excluded_app("notepad.exe", &defaults));
        assert!(!is_excluded_app("code.exe", &defaults));
    }

    #[test]
    fn parses_excluded_apps_input_and_deduplicates() {
        let parsed = parse_excluded_apps_input(
            "KeePass.exe, 1password.exe；Bitwarden.exe\nkeepass.exe， C:\\Tools\\SecretVault.EXE ;  ",
        );
        assert_eq!(
            parsed,
            vec![
                "keepass.exe".to_string(),
                "1password.exe".to_string(),
                "bitwarden.exe".to_string(),
                "secretvault.exe".to_string(),
            ]
        );
        assert!(parse_excluded_apps_input(" , ; \n ").is_empty());
    }

    #[test]
    fn evaluates_privacy_filter_rules_and_respects_toggle() {
        let mut filter = ClipboardPrivacyFilter::from_settings(&RelaySettings::default());

        assert_eq!(
            evaluate_privacy_filter(&filter, true, Some("notepad.exe")),
            Some(PrivacySkipReason::WindowsPrivacyFormat)
        );
        assert_eq!(
            evaluate_privacy_filter(&filter, false, Some("KeePass.exe")),
            Some(PrivacySkipReason::ExcludedApp("keepass.exe".to_string()))
        );
        assert_eq!(
            evaluate_privacy_filter(&filter, false, Some("notepad.exe")),
            None
        );
        assert_eq!(evaluate_privacy_filter(&filter, false, None), None);

        // Disabling respect_privacy_formats allows privacy-format clips unless app is excluded
        filter.respect_privacy_formats = false;
        assert_eq!(
            evaluate_privacy_filter(&filter, true, Some("notepad.exe")),
            None
        );
        assert_eq!(
            evaluate_privacy_filter(&filter, true, Some("1Password.exe")),
            Some(PrivacySkipReason::ExcludedApp("1password.exe".to_string()))
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_stubs_return_no_privacy_match_or_process() {
        assert!(!has_windows_privacy_format());
        assert_eq!(current_clipboard_source_executable(), None);
        let filter = ClipboardPrivacyFilter::from_settings(&RelaySettings::default());
        assert!(!should_skip_auto_capture(&filter));
    }
}
