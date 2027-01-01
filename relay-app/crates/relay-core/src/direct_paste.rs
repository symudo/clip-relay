//! Shared Windows focus-restore and `SendInput` direct-paste helpers.
//!
//! On Windows, ClipRelay captures the previously focused external window (`HWND`)
//! when the global summon hotkey fires, hides its own window after an async
//! single-part clipboard write completes, restores foreground focus to the
//! captured window, waits briefly for modifier keys to release and focus to
//! settle, and synthesizes `Ctrl+V` via Win32 `SendInput`.
//!
//! On non-Windows targets, all OS calls compile to clean no-op stubs so
//! cross-platform builds and unit tests remain green.

/// Opaque wrapper around a captured Win32 `HWND` (`isize`/`usize` representation).
/// Guaranteed to be non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetWindow(usize);

impl TargetWindow {
    /// Wrap a raw platform window handle, returning `None` for null (`0`).
    pub fn from_raw(raw: usize) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// Return the underlying non-zero raw handle value.
    pub fn raw(self) -> usize {
        self.0
    }

    /// Returns `true` if the handle still refers to a live window owned by an
    /// external process (never the current ClipRelay process).
    #[cfg(windows)]
    pub fn is_valid(self) -> bool {
        platform::is_valid_external_window(self)
    }

    /// Non-Windows stub: always returns `false`.
    #[cfg(not(windows))]
    pub fn is_valid(self) -> bool {
        false
    }
}

/// Outcome of attempting to restore focus to a previously captured window and
/// synthesize `Ctrl+V`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectPasteOutcome {
    /// Focus was restored and all 4 `Ctrl+V` keyboard input events were accepted.
    Pasted,
    /// The captured window handle is no longer valid (e.g. closed before Enter)
    /// or belongs to the current process.
    TargetUnavailable,
    /// `SetForegroundWindow` could not transfer focus to the target window.
    FocusRestoreFailed,
    /// `SendInput` was blocked or partially dropped (e.g. Windows UIPI when the
    /// target window runs at a higher integrity level).
    InputBlocked,
    /// Direct paste is not supported on non-Windows targets.
    UnsupportedPlatform,
}

impl DirectPasteOutcome {
    /// Returns a user-facing status message when direct paste did not succeed.
    /// Returns `None` for `Pasted` and `UnsupportedPlatform`.
    pub fn failure_status_message(self) -> Option<&'static str> {
        match self {
            Self::Pasted | Self::UnsupportedPlatform => None,
            Self::TargetUnavailable => {
                Some("上一个目标窗口已关闭或不可用，内容已保留在剪贴板，请手动 Ctrl+V 粘贴")
            }
            Self::FocusRestoreFailed => {
                Some("无法切回上一个目标窗口，内容已保留在剪贴板，请手动 Ctrl+V 粘贴")
            }
            Self::InputBlocked => {
                Some("目标窗口拒绝自动粘贴（可能为管理员权限窗口），内容已保留在剪贴板，请手动 Ctrl+V")
            }
        }
    }
}

/// Pure helper checking whether a window's owning PID represents an external process.
pub fn is_external_window_pid(window_pid: u32, current_pid: u32) -> bool {
    window_pid != 0 && window_pid != current_pid
}

/// Capture the current foreground window handle if it belongs to an external process.
/// Returns `None` if there is no foreground window, if the foreground window belongs
/// to the current ClipRelay process, or on non-Windows platforms.
#[cfg(windows)]
pub fn capture_external_foreground_window() -> Option<TargetWindow> {
    platform::capture_external_foreground_window()
}

/// Non-Windows stub: returns `None`.
#[cfg(not(windows))]
pub fn capture_external_foreground_window() -> Option<TargetWindow> {
    None
}

/// Validate `target`, wait briefly for modifier keys to release, restore foreground
/// focus, wait briefly for focus to settle, and send `Ctrl+V` via Win32 `SendInput`.
///
/// This function performs bounded sleeps and MUST be called from a short-lived
/// background worker thread — never on the UI thread.
#[cfg(windows)]
pub fn restore_focus_and_paste(target: TargetWindow) -> DirectPasteOutcome {
    platform::restore_focus_and_paste(target)
}

/// Non-Windows stub: returns `DirectPasteOutcome::UnsupportedPlatform`.
#[cfg(not(windows))]
pub fn restore_focus_and_paste(_target: TargetWindow) -> DirectPasteOutcome {
    DirectPasteOutcome::UnsupportedPlatform
}

#[cfg(windows)]
mod platform {
    use super::{is_external_window_pid, DirectPasteOutcome, TargetWindow};
    use std::mem::size_of;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, SetForegroundWindow,
        ShowWindow, SW_RESTORE,
    };

    const MODIFIER_WAIT_TIMEOUT: Duration = Duration::from_millis(400);
    const FOCUS_WAIT_TIMEOUT: Duration = Duration::from_millis(200);
    const POLL_INTERVAL: Duration = Duration::from_millis(15);
    const FOCUS_SETTLE_DELAY: Duration = Duration::from_millis(30);

    fn hwnd_from_target(target: TargetWindow) -> HWND {
        target.raw() as HWND
    }

    pub(super) fn is_valid_external_window(target: TargetWindow) -> bool {
        let hwnd = hwnd_from_target(target);
        if hwnd.is_null() {
            return false;
        }
        if unsafe { IsWindow(hwnd) } == 0 {
            return false;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        is_external_window_pid(pid, std::process::id())
    }

    pub(super) fn capture_external_foreground_window() -> Option<TargetWindow> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if !is_external_window_pid(pid, std::process::id()) {
            return None;
        }
        TargetWindow::from_raw(hwnd as usize)
    }

    fn any_modifier_pressed() -> bool {
        const MODIFIERS: [VIRTUAL_KEY; 5] = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN];
        MODIFIERS
            .iter()
            .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0)
    }

    fn wait_for_modifiers_release() {
        let deadline = Instant::now() + MODIFIER_WAIT_TIMEOUT;
        while any_modifier_pressed() && Instant::now() < deadline {
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub(super) fn restore_focus_and_paste(target: TargetWindow) -> DirectPasteOutcome {
        if !is_valid_external_window(target) {
            return DirectPasteOutcome::TargetUnavailable;
        }

        // Wait for Shift / Ctrl / Alt / Win keys from Shift+Enter or hotkey summon to release
        // so synthesized Ctrl+V is not mutated into Ctrl+Shift+V or Ctrl+Alt+V.
        wait_for_modifiers_release();

        if !is_valid_external_window(target) {
            return DirectPasteOutcome::TargetUnavailable;
        }

        let hwnd = hwnd_from_target(target);
        if unsafe { IsIconic(hwnd) } != 0 {
            unsafe {
                ShowWindow(hwnd, SW_RESTORE);
            }
        }

        let set_ok = unsafe { SetForegroundWindow(hwnd) } != 0;
        let focus_deadline = Instant::now() + FOCUS_WAIT_TIMEOUT;
        let mut focused = unsafe { GetForegroundWindow() } == hwnd;
        while !focused && Instant::now() < focus_deadline {
            std::thread::sleep(POLL_INTERVAL);
            if !is_valid_external_window(target) {
                return DirectPasteOutcome::TargetUnavailable;
            }
            focused = unsafe { GetForegroundWindow() } == hwnd;
        }

        if !focused && !set_ok {
            return DirectPasteOutcome::FocusRestoreFailed;
        }

        // Allow the target window's message queue to finish activating its focused control.
        std::thread::sleep(FOCUS_SETTLE_DELAY);

        if !is_valid_external_window(target) {
            return DirectPasteOutcome::TargetUnavailable;
        }

        let inputs = [
            key_input(VK_CONTROL, false),
            key_input(VK_V, false),
            key_input(VK_V, true),
            key_input(VK_CONTROL, true),
        ];

        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            DirectPasteOutcome::InputBlocked
        } else {
            DirectPasteOutcome::Pasted
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_window_rejects_null_and_roundtrips_nonzero() {
        assert_eq!(TargetWindow::from_raw(0), None);
        let target = TargetWindow::from_raw(0x1234_ABCD).expect("non-zero handle");
        assert_eq!(target.raw(), 0x1234_ABCD);
    }

    #[test]
    fn external_pid_filter_rejects_zero_and_self_pid() {
        assert!(!is_external_window_pid(0, 4242));
        assert!(!is_external_window_pid(4242, 4242));
        assert!(is_external_window_pid(9001, 4242));
    }

    #[test]
    fn failure_status_messages_report_clipboard_preservation() {
        assert_eq!(DirectPasteOutcome::Pasted.failure_status_message(), None);
        assert_eq!(
            DirectPasteOutcome::UnsupportedPlatform.failure_status_message(),
            None
        );
        for outcome in [
            DirectPasteOutcome::TargetUnavailable,
            DirectPasteOutcome::FocusRestoreFailed,
            DirectPasteOutcome::InputBlocked,
        ] {
            let msg = outcome
                .failure_status_message()
                .expect("failure outcome must provide status message");
            assert!(
                msg.contains("剪贴板"),
                "failure message should confirm clipboard data is preserved: {msg}"
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_stubs_are_clean_noops() {
        assert_eq!(capture_external_foreground_window(), None);
        let fake = TargetWindow::from_raw(42).unwrap();
        assert!(!fake.is_valid());
        assert_eq!(
            restore_focus_and_paste(fake),
            DirectPasteOutcome::UnsupportedPlatform
        );
    }
}
