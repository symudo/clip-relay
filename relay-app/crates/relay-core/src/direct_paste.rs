//! Shared Windows focus-restore and `SendInput` direct-paste helpers.
//!
//! On Windows, ClipRelay captures the previously focused external window (`HWND`)
//! when the global summon hotkey fires, hands off foreground activation permission
//! while still the foreground process before hiding/minimizing its own window,
//! waits on a short-lived worker thread for ClipRelay to leave foreground and for
//! all physical modifier keys to release, strictly verifies `GetForegroundWindow()`
//! both after polling and again after the focus settle delay, and synthesizes
//! `Ctrl+V` via Win32 `SendInput`.
//!
//! Note on Windows UIPI: Per Microsoft Learn `SendInput` documentation, input
//! injected into a higher-integrity (elevated/Administrator) process is silently
//! blocked by UIPI without indicating failure via the return value or
//! `GetLastError`. ClipRelay therefore always preserves the copied content on the
//! clipboard so the user can press `Ctrl+V` manually if targeting an elevated app.
//!
//! On non-Windows targets, all OS calls compile to clean no-op stubs so
//! cross-platform builds and unit tests remain green.

#[cfg(any(windows, test))]
use crate::clipboard::is_excluded_app;
use std::time::{Duration, Instant};

/// Default interaction TTL for a captured external paste target window.
/// If the user does not trigger direct paste within this window after summoning
/// via global hotkey (or if ClipRelay loses window focus), the captured target is
/// invalidated to prevent pasting into a stale window.
pub const DEFAULT_PASTE_TARGET_TTL: Duration = Duration::from_secs(30);

/// Known Windows desktop/shell window class names that must never receive
/// focus-restore or synthetic `Ctrl+V` direct paste.
const SHELL_WINDOW_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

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

/// A captured external target window paired with its capture timestamp so stale
/// handles expire after [`DEFAULT_PASTE_TARGET_TTL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturedPasteTarget {
    pub window: TargetWindow,
    pub captured_at: Instant,
}

impl CapturedPasteTarget {
    pub fn new(window: TargetWindow) -> Self {
        Self {
            window,
            captured_at: Instant::now(),
        }
    }

    pub fn with_captured_at(window: TargetWindow, captured_at: Instant) -> Self {
        Self {
            window,
            captured_at,
        }
    }

    pub fn is_expired(&self, now: Instant, ttl: Duration) -> bool {
        now.saturating_duration_since(self.captured_at) > ttl
    }
}

/// Outcome of attempting to restore focus to a previously captured window and
/// synthesize `Ctrl+V`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectPasteOutcome {
    /// Focus was strictly verified on the target window immediately before
    /// `SendInput`, and all 4 `Ctrl+V` keyboard input events were inserted into
    /// the input stream.
    Pasted,
    /// The captured window handle is no longer valid (e.g. closed before Enter)
    /// or belongs to the current process.
    TargetUnavailable,
    /// The target window belongs to a privacy-excluded application (e.g. a
    /// password manager in `excluded_apps`) or a Windows desktop/shell window
    /// (`Progman`, `WorkerW`, `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`).
    TargetExcluded,
    /// Physical modifier keys (`Shift`/`Ctrl`/`Alt`/`Win`) remained pressed
    /// past the wait timeout, so `SendInput` was aborted to avoid injecting
    /// unintended shortcuts (such as `Ctrl+Shift+V` or `Ctrl+Alt+V`).
    ModifiersNotReleased,
    /// Foreground focus could not be strictly confirmed on the target window
    /// (`GetForegroundWindow() != target`), so `SendInput` was aborted to avoid
    /// pasting into the wrong window.
    FocusRestoreFailed,
    /// `SendInput` inserted fewer than 4 events because another thread blocked
    /// the input stream. (Note: Windows UIPI blocking on elevated windows does
    /// not cause `SendInput` to return a short count.)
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
            Self::TargetExcluded => {
                Some("目标窗口属于隐私排除应用或系统桌面，已拒绝自动粘贴，内容已保留在剪贴板，请手动 Ctrl+V 粘贴")
            }
            Self::ModifiersNotReleased => {
                Some("检测到修饰键尚未松开，已取消自动粘贴，内容已保留在剪贴板，请手动 Ctrl+V 粘贴")
            }
            Self::FocusRestoreFailed => {
                Some("无法确认切回上一个目标窗口，已取消自动粘贴，内容已保留在剪贴板，请手动 Ctrl+V 粘贴")
            }
            Self::InputBlocked => {
                Some("系统输入流被阻塞，未能完成自动粘贴，内容已保留在剪贴板，请手动 Ctrl+V 粘贴")
            }
        }
    }
}

/// Pure helper checking whether a window's owning PID represents an external process.
pub fn is_external_window_pid(window_pid: u32, current_pid: u32) -> bool {
    window_pid != 0 && window_pid != current_pid
}

/// Returns `true` if `class_name` is a Windows desktop/shell window class that
/// must never receive focus-restore or synthetic `Ctrl+V` input.
pub fn is_system_shell_window_class(class_name: &str) -> bool {
    let trimmed = class_name.trim();
    SHELL_WINDOW_CLASSES
        .iter()
        .any(|shell| trimmed.eq_ignore_ascii_case(shell))
}

/// Capture the current foreground window handle if it belongs to an external
/// non-shell process. Returns `None` if there is no foreground window, if the
/// foreground window belongs to the current ClipRelay process, if it is a
/// Windows shell/desktop window, or on non-Windows platforms.
#[cfg(windows)]
pub fn capture_external_foreground_window() -> Option<TargetWindow> {
    platform::capture_external_foreground_window()
}

/// Non-Windows stub: returns `None`.
#[cfg(not(windows))]
pub fn capture_external_foreground_window() -> Option<TargetWindow> {
    None
}

/// Prepare foreground handoff on the UI thread **before** ClipRelay hides or
/// minimizes its own window, while ClipRelay still holds Win32 foreground
/// activation privilege.
///
/// Validates that `target` is a live external window and not a system shell
/// window or in `excluded_apps`. If valid, calls `AllowSetForegroundWindow`
/// (and `ShowWindowAsync(SW_RESTORE)` if minimized + `SetForegroundWindow`)
/// so Windows Foreground Lock does not block focus restoration after ClipRelay
/// hides its window.
///
/// Non-blocking: safe to call on the UI thread.
#[cfg(windows)]
pub fn prepare_foreground_handoff(target: TargetWindow, excluded_apps: &[String]) {
    platform::prepare_foreground_handoff(target, excluded_apps);
}

/// Non-Windows stub: no-op.
#[cfg(not(windows))]
pub fn prepare_foreground_handoff(_target: TargetWindow, _excluded_apps: &[String]) {}

/// Validate `target`, wait for ClipRelay to leave foreground and for modifier
/// keys to release, strictly confirm `GetForegroundWindow() == target` both
/// after polling and again after the settle delay, and send `Ctrl+V` via Win32
/// `SendInput`.
///
/// This function performs bounded sleeps and MUST be called from a short-lived
/// background worker thread — never on the UI thread.
#[cfg(windows)]
pub fn restore_focus_and_paste(
    target: TargetWindow,
    excluded_apps: &[String],
) -> DirectPasteOutcome {
    platform::restore_focus_and_paste(target, excluded_apps)
}

/// Non-Windows stub: returns `DirectPasteOutcome::UnsupportedPlatform`.
#[cfg(not(windows))]
pub fn restore_focus_and_paste(
    _target: TargetWindow,
    _excluded_apps: &[String],
) -> DirectPasteOutcome {
    DirectPasteOutcome::UnsupportedPlatform
}

/// Timing parameters for [`restore_focus_and_paste_with`].
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct PasteTimings {
    hide_wait_timeout: Duration,
    modifier_wait_timeout: Duration,
    focus_wait_timeout: Duration,
    poll_interval: Duration,
    focus_settle_delay: Duration,
}

#[cfg(windows)]
const WIN32_TIMINGS: PasteTimings = PasteTimings {
    hide_wait_timeout: Duration::from_millis(150),
    modifier_wait_timeout: Duration::from_millis(400),
    focus_wait_timeout: Duration::from_millis(200),
    poll_interval: Duration::from_millis(15),
    focus_settle_delay: Duration::from_millis(30),
};

/// Minimal Win32 abstraction enabling deterministic unit tests of every safety
/// invariant on Linux without touching the OS window manager or input stream.
#[cfg(any(windows, test))]
trait DirectPasteBackend {
    fn is_valid_external_window(&mut self, target: TargetWindow) -> bool;
    fn window_class_name(&mut self, target: TargetWindow) -> Option<String>;
    fn window_executable_name(&mut self, target: TargetWindow) -> Option<String>;
    fn is_current_process_foreground(&mut self) -> bool;
    fn any_modifier_pressed(&mut self) -> bool;
    fn is_iconic(&mut self, target: TargetWindow) -> bool;
    fn restore_iconic_async(&mut self, target: TargetWindow);
    fn set_foreground(&mut self, target: TargetWindow) -> bool;
    fn is_foreground(&mut self, target: TargetWindow) -> bool;
    fn send_ctrl_v(&mut self) -> bool;
    fn sleep(&mut self, dur: Duration);
}

#[cfg(any(windows, test))]
fn validate_target<B: DirectPasteBackend>(
    backend: &mut B,
    target: TargetWindow,
    excluded_apps: &[String],
) -> Result<(), DirectPasteOutcome> {
    if !backend.is_valid_external_window(target) {
        return Err(DirectPasteOutcome::TargetUnavailable);
    }
    if let Some(class_name) = backend.window_class_name(target) {
        if is_system_shell_window_class(&class_name) {
            return Err(DirectPasteOutcome::TargetExcluded);
        }
    }
    if !excluded_apps.is_empty() {
        if let Some(exe) = backend.window_executable_name(target) {
            if is_excluded_app(&exe, excluded_apps) {
                return Err(DirectPasteOutcome::TargetExcluded);
            }
        }
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn restore_focus_and_paste_with<B: DirectPasteBackend>(
    target: TargetWindow,
    excluded_apps: &[String],
    timings: PasteTimings,
    backend: &mut B,
) -> DirectPasteOutcome {
    if let Err(outcome) = validate_target(backend, target, excluded_apps) {
        return outcome;
    }

    // 1. Wait boundedly for ClipRelay's own window to finish hiding/minimizing
    //    (cpui applies ui.hide_window()/minimize_window() after ui() returns).
    let hide_deadline = Instant::now() + timings.hide_wait_timeout;
    while backend.is_current_process_foreground() && Instant::now() < hide_deadline {
        backend.sleep(timings.poll_interval);
    }

    // 2. Wait boundedly for physical modifier keys (Shift/Ctrl/Alt/Win) to release.
    //    If any modifier is still held after timeout, abort instead of injecting
    //    Ctrl+Shift+V / Ctrl+Alt+V.
    let mod_deadline = Instant::now() + timings.modifier_wait_timeout;
    while backend.any_modifier_pressed() {
        if Instant::now() >= mod_deadline {
            return DirectPasteOutcome::ModifiersNotReleased;
        }
        backend.sleep(timings.poll_interval);
    }

    if let Err(outcome) = validate_target(backend, target, excluded_apps) {
        return outcome;
    }

    // 3. Restore minimized target window asynchronously and bring it to foreground
    //    if not already foreground (e.g. from prepare_foreground_handoff).
    if backend.is_iconic(target) {
        backend.restore_iconic_async(target);
    }

    let mut focused = backend.is_foreground(target);
    if !focused {
        let _ = backend.set_foreground(target);
        let focus_deadline = Instant::now() + timings.focus_wait_timeout;
        focused = backend.is_foreground(target);
        while !focused && Instant::now() < focus_deadline {
            backend.sleep(timings.poll_interval);
            if let Err(outcome) = validate_target(backend, target, excluded_apps) {
                return outcome;
            }
            focused = backend.is_foreground(target);
        }
    }

    // Strictly require GetForegroundWindow() == target. Even if SetForegroundWindow
    // returned non-zero, never inject Ctrl+V unless the target is confirmed foreground.
    if !focused {
        return DirectPasteOutcome::FocusRestoreFailed;
    }

    // 4. Allow the target window's message queue to finish activating its focused control.
    backend.sleep(timings.focus_settle_delay);

    // 5. Final pre-SendInput safety gate: re-verify validity, exclusion, foreground
    //    handle, and modifier release right before injecting Ctrl+V.
    if let Err(outcome) = validate_target(backend, target, excluded_apps) {
        return outcome;
    }
    if !backend.is_foreground(target) {
        return DirectPasteOutcome::FocusRestoreFailed;
    }
    if backend.any_modifier_pressed() {
        return DirectPasteOutcome::ModifiersNotReleased;
    }

    if backend.send_ctrl_v() {
        DirectPasteOutcome::Pasted
    } else {
        DirectPasteOutcome::InputBlocked
    }
}

#[cfg(windows)]
mod platform {
    use super::{
        is_external_window_pid, is_system_shell_window_class, restore_focus_and_paste_with,
        validate_target, DirectPasteBackend, DirectPasteOutcome, TargetWindow, WIN32_TIMINGS,
    };
    use crate::clipboard::executable_name_for_hwnd;
    use std::ffi::OsString;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStringExt;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
        IsIconic, IsWindow, SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
    };

    fn hwnd_from_target(target: TargetWindow) -> HWND {
        target.raw() as HWND
    }

    fn window_pid(hwnd: HWND) -> u32 {
        if hwnd.is_null() {
            return 0;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        pid
    }

    fn window_class_name_for_hwnd(hwnd: HWND) -> Option<String> {
        if hwnd.is_null() {
            return None;
        }
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return None;
        }
        let valid_len = (len as usize).min(buf.len());
        Some(
            OsString::from_wide(&buf[..valid_len])
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub(super) fn is_valid_external_window(target: TargetWindow) -> bool {
        let hwnd = hwnd_from_target(target);
        if hwnd.is_null() {
            return false;
        }
        if unsafe { IsWindow(hwnd) } == 0 {
            return false;
        }
        let pid = window_pid(hwnd);
        is_external_window_pid(pid, std::process::id())
    }

    pub(super) fn capture_external_foreground_window() -> Option<TargetWindow> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let pid = window_pid(hwnd);
        if !is_external_window_pid(pid, std::process::id()) {
            return None;
        }
        if let Some(class_name) = window_class_name_for_hwnd(hwnd) {
            if is_system_shell_window_class(&class_name) {
                return None;
            }
        }
        TargetWindow::from_raw(hwnd as usize)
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

    struct Win32Backend;

    impl DirectPasteBackend for Win32Backend {
        fn is_valid_external_window(&mut self, target: TargetWindow) -> bool {
            is_valid_external_window(target)
        }

        fn window_class_name(&mut self, target: TargetWindow) -> Option<String> {
            window_class_name_for_hwnd(hwnd_from_target(target))
        }

        fn window_executable_name(&mut self, target: TargetWindow) -> Option<String> {
            executable_name_for_hwnd(hwnd_from_target(target))
        }

        fn is_current_process_foreground(&mut self) -> bool {
            let fg = unsafe { GetForegroundWindow() };
            if fg.is_null() {
                return false;
            }
            window_pid(fg) == std::process::id()
        }

        fn any_modifier_pressed(&mut self) -> bool {
            const MODIFIERS: [VIRTUAL_KEY; 5] = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN];
            MODIFIERS
                .iter()
                .any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0)
        }

        fn is_iconic(&mut self, target: TargetWindow) -> bool {
            unsafe { IsIconic(hwnd_from_target(target)) != 0 }
        }

        fn restore_iconic_async(&mut self, target: TargetWindow) {
            unsafe {
                ShowWindowAsync(hwnd_from_target(target), SW_RESTORE);
            }
        }

        fn set_foreground(&mut self, target: TargetWindow) -> bool {
            unsafe { SetForegroundWindow(hwnd_from_target(target)) != 0 }
        }

        fn is_foreground(&mut self, target: TargetWindow) -> bool {
            unsafe { GetForegroundWindow() == hwnd_from_target(target) }
        }

        fn send_ctrl_v(&mut self) -> bool {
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
            sent as usize == inputs.len()
        }

        fn sleep(&mut self, dur: Duration) {
            std::thread::sleep(dur);
        }
    }

    pub(super) fn prepare_foreground_handoff(target: TargetWindow, excluded_apps: &[String]) {
        let mut backend = Win32Backend;
        if validate_target(&mut backend, target, excluded_apps).is_err() {
            return;
        }
        let hwnd = hwnd_from_target(target);
        let pid = window_pid(hwnd);
        if pid != 0 {
            unsafe {
                AllowSetForegroundWindow(pid);
            }
        }
        if unsafe { IsIconic(hwnd) } != 0 {
            unsafe {
                ShowWindowAsync(hwnd, SW_RESTORE);
            }
        }
        unsafe {
            SetForegroundWindow(hwnd);
        }
    }

    pub(super) fn restore_focus_and_paste(
        target: TargetWindow,
        excluded_apps: &[String],
    ) -> DirectPasteOutcome {
        let mut backend = Win32Backend;
        restore_focus_and_paste_with(target, excluded_apps, WIN32_TIMINGS, &mut backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct MockBackend {
        valid: bool,
        class_name: Option<String>,
        exe_name: Option<String>,
        self_fg_polls: VecDeque<bool>,
        modifier_polls: VecDeque<bool>,
        iconic: bool,
        set_fg_result: bool,
        fg_polls: VecDeque<bool>,
        send_ok: bool,
        set_fg_calls: usize,
        restore_iconic_calls: usize,
        send_ctrl_v_calls: usize,
        sleeps: usize,
    }

    impl Default for MockBackend {
        fn default() -> Self {
            Self {
                valid: true,
                class_name: Some("Notepad".to_string()),
                exe_name: Some("notepad.exe".to_string()),
                self_fg_polls: VecDeque::new(),
                modifier_polls: VecDeque::new(),
                iconic: false,
                set_fg_result: true,
                fg_polls: VecDeque::new(),
                send_ok: true,
                set_fg_calls: 0,
                restore_iconic_calls: 0,
                send_ctrl_v_calls: 0,
                sleeps: 0,
            }
        }
    }

    impl DirectPasteBackend for MockBackend {
        fn is_valid_external_window(&mut self, _target: TargetWindow) -> bool {
            self.valid
        }

        fn window_class_name(&mut self, _target: TargetWindow) -> Option<String> {
            self.class_name.clone()
        }

        fn window_executable_name(&mut self, _target: TargetWindow) -> Option<String> {
            self.exe_name.clone()
        }

        fn is_current_process_foreground(&mut self) -> bool {
            self.self_fg_polls.pop_front().unwrap_or(false)
        }

        fn any_modifier_pressed(&mut self) -> bool {
            self.modifier_polls.pop_front().unwrap_or(false)
        }

        fn is_iconic(&mut self, _target: TargetWindow) -> bool {
            self.iconic
        }

        fn restore_iconic_async(&mut self, _target: TargetWindow) {
            self.restore_iconic_calls += 1;
        }

        fn set_foreground(&mut self, _target: TargetWindow) -> bool {
            self.set_fg_calls += 1;
            self.set_fg_result
        }

        fn is_foreground(&mut self, _target: TargetWindow) -> bool {
            self.fg_polls.pop_front().unwrap_or(false)
        }

        fn send_ctrl_v(&mut self) -> bool {
            self.send_ctrl_v_calls += 1;
            self.send_ok
        }

        fn sleep(&mut self, _dur: Duration) {
            self.sleeps += 1;
        }
    }

    fn fast_timings() -> PasteTimings {
        PasteTimings {
            hide_wait_timeout: Duration::from_millis(5),
            modifier_wait_timeout: Duration::from_millis(5),
            focus_wait_timeout: Duration::from_millis(5),
            poll_interval: Duration::from_millis(1),
            focus_settle_delay: Duration::from_millis(1),
        }
    }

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
    fn system_shell_window_classes_are_rejected_case_insensitively() {
        for cls in [
            "Progman",
            "progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "  WorkerW  ",
        ] {
            assert!(
                is_system_shell_window_class(cls),
                "shell window class {cls} must be rejected"
            );
        }
        assert!(!is_system_shell_window_class("Notepad"));
        assert!(!is_system_shell_window_class("Chrome_WidgetWin_1"));
    }

    #[test]
    fn captured_paste_target_ttl_expires_after_timeout() {
        let target = TargetWindow::from_raw(0xBEEF).unwrap();
        let t0 = Instant::now();
        let captured = CapturedPasteTarget::with_captured_at(target, t0);
        assert!(!captured.is_expired(t0, DEFAULT_PASTE_TARGET_TTL));
        assert!(!captured.is_expired(t0 + Duration::from_secs(30), DEFAULT_PASTE_TARGET_TTL));
        assert!(captured.is_expired(t0 + Duration::from_secs(31), DEFAULT_PASTE_TARGET_TTL));
    }

    #[test]
    fn failure_status_messages_report_clipboard_preservation_without_false_uipi_claims() {
        assert_eq!(DirectPasteOutcome::Pasted.failure_status_message(), None);
        assert_eq!(
            DirectPasteOutcome::UnsupportedPlatform.failure_status_message(),
            None
        );
        for outcome in [
            DirectPasteOutcome::TargetUnavailable,
            DirectPasteOutcome::TargetExcluded,
            DirectPasteOutcome::ModifiersNotReleased,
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
        let blocked_msg = DirectPasteOutcome::InputBlocked
            .failure_status_message()
            .unwrap();
        assert!(
            !blocked_msg.contains("管理员"),
            "InputBlocked message must not falsely claim SendInput detects elevated/UIPI windows"
        );
    }

    #[test]
    fn aborts_send_input_when_set_foreground_succeeds_but_foreground_never_confirmed() {
        let target = TargetWindow::from_raw(0x1001).unwrap();
        let mut backend = MockBackend {
            set_fg_result: true,
            // GetForegroundWindow() never matches target
            fg_polls: VecDeque::from([false, false, false, false]),
            ..Default::default()
        };
        let outcome = restore_focus_and_paste_with(target, &[], fast_timings(), &mut backend);
        assert_eq!(outcome, DirectPasteOutcome::FocusRestoreFailed);
        assert_eq!(
            backend.send_ctrl_v_calls, 0,
            "SendInput must never be called when GetForegroundWindow() != target"
        );
    }

    #[test]
    fn aborts_send_input_when_foreground_changes_during_settle_delay() {
        let target = TargetWindow::from_raw(0x1002).unwrap();
        let mut backend = MockBackend {
            set_fg_result: true,
            // Confirmed foreground after SetForegroundWindow, then lost before SendInput
            fg_polls: VecDeque::from([false, true, false]),
            ..Default::default()
        };
        let outcome = restore_focus_and_paste_with(target, &[], fast_timings(), &mut backend);
        assert_eq!(outcome, DirectPasteOutcome::FocusRestoreFailed);
        assert_eq!(
            backend.send_ctrl_v_calls, 0,
            "SendInput must abort if foreground changed during settle delay"
        );
    }

    #[test]
    fn aborts_send_input_when_modifiers_remain_pressed_past_timeout() {
        let target = TargetWindow::from_raw(0x1003).unwrap();
        struct StuckModifierBackend(MockBackend);
        impl DirectPasteBackend for StuckModifierBackend {
            fn is_valid_external_window(&mut self, t: TargetWindow) -> bool {
                self.0.is_valid_external_window(t)
            }
            fn window_class_name(&mut self, t: TargetWindow) -> Option<String> {
                self.0.window_class_name(t)
            }
            fn window_executable_name(&mut self, t: TargetWindow) -> Option<String> {
                self.0.window_executable_name(t)
            }
            fn is_current_process_foreground(&mut self) -> bool {
                false
            }
            fn any_modifier_pressed(&mut self) -> bool {
                true
            }
            fn is_iconic(&mut self, t: TargetWindow) -> bool {
                self.0.is_iconic(t)
            }
            fn restore_iconic_async(&mut self, t: TargetWindow) {
                self.0.restore_iconic_async(t)
            }
            fn set_foreground(&mut self, t: TargetWindow) -> bool {
                self.0.set_foreground(t)
            }
            fn is_foreground(&mut self, t: TargetWindow) -> bool {
                self.0.is_foreground(t)
            }
            fn send_ctrl_v(&mut self) -> bool {
                self.0.send_ctrl_v()
            }
            fn sleep(&mut self, dur: Duration) {
                std::thread::sleep(dur);
                self.0.sleeps += 1;
            }
        }
        let mut backend = StuckModifierBackend(MockBackend::default());
        let outcome = restore_focus_and_paste_with(target, &[], fast_timings(), &mut backend);
        assert_eq!(outcome, DirectPasteOutcome::ModifiersNotReleased);
        assert_eq!(backend.0.set_fg_calls, 0);
        assert_eq!(backend.0.send_ctrl_v_calls, 0);
    }

    #[test]
    fn rejects_excluded_apps_and_system_shell_windows_before_focus_or_paste() {
        let target = TargetWindow::from_raw(0x1004).unwrap();
        let excluded = vec!["keepass.exe".to_string(), "1password.exe".to_string()];

        let mut backend = MockBackend {
            exe_name: Some("KeePass.exe".to_string()),
            fg_polls: VecDeque::from([true, true]),
            ..Default::default()
        };
        assert_eq!(
            restore_focus_and_paste_with(target, &excluded, fast_timings(), &mut backend),
            DirectPasteOutcome::TargetExcluded
        );
        assert_eq!(backend.set_fg_calls, 0);
        assert_eq!(backend.send_ctrl_v_calls, 0);

        for shell_cls in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            let mut shell_backend = MockBackend {
                class_name: Some(shell_cls.to_string()),
                exe_name: Some("explorer.exe".to_string()),
                fg_polls: VecDeque::from([true, true]),
                ..Default::default()
            };
            assert_eq!(
                restore_focus_and_paste_with(target, &excluded, fast_timings(), &mut shell_backend),
                DirectPasteOutcome::TargetExcluded,
                "shell window class {shell_cls} must be rejected"
            );
            assert_eq!(shell_backend.set_fg_calls, 0);
            assert_eq!(shell_backend.send_ctrl_v_calls, 0);
        }
    }

    #[test]
    fn happy_path_waits_for_hide_and_modifiers_confirms_focus_twice_and_pastes() {
        let target = TargetWindow::from_raw(0x1005).unwrap();
        let mut backend = MockBackend {
            self_fg_polls: VecDeque::from([true, false]),
            modifier_polls: VecDeque::from([true, false, false]),
            iconic: true,
            set_fg_result: true,
            fg_polls: VecDeque::from([false, true, true]),
            ..Default::default()
        };
        let outcome = restore_focus_and_paste_with(
            target,
            &["keepass.exe".to_string()],
            fast_timings(),
            &mut backend,
        );
        assert_eq!(outcome, DirectPasteOutcome::Pasted);
        assert_eq!(backend.restore_iconic_calls, 1);
        assert_eq!(backend.set_fg_calls, 1);
        assert_eq!(backend.send_ctrl_v_calls, 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_stubs_are_clean_noops() {
        assert_eq!(capture_external_foreground_window(), None);
        let fake = TargetWindow::from_raw(42).unwrap();
        assert!(!fake.is_valid());
        prepare_foreground_handoff(fake, &[]);
        assert_eq!(
            restore_focus_and_paste(fake, &[]),
            DirectPasteOutcome::UnsupportedPlatform
        );
    }
}
