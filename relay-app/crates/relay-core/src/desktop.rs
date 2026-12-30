//! Shared desktop integration helper for Windows system tray, global invoke hotkey,
//! previous foreground window tracking, and focus-restore + synthetic `Ctrl+V` paste.
//!
//! Built directly on lightweight `windows-sys` Win32 APIs (zero WebView2 / GPU deps)
//! so both `relay-cpui` and `relay-tauri` share identical tray, hotkey, and paste semantics.

pub const HOTKEY_PRESETS: &[&str] = &["Ctrl+`", "Alt+`", "Ctrl+Shift+V", "Alt+V", "Ctrl+Alt+V"];

/// Win32 modifier bitmasks (aligned with `MOD_ALT`, `MOD_CONTROL`, `MOD_SHIFT`, `MOD_WIN`).
pub const MOD_FLAG_ALT: u32 = 0x0001;
pub const MOD_FLAG_CTRL: u32 = 0x0002;
pub const MOD_FLAG_SHIFT: u32 = 0x0004;
pub const MOD_FLAG_WIN: u32 = 0x0008;

/// Parsed and canonicalized global hotkey specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
    pub display: String,
}

/// High-level events emitted by `DesktopHost` to the hosting desktop app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopEvent {
    /// Global invoke hotkey was pressed. `captured_other` is `true` if another application's
    /// foreground window was recorded right before raising ClipRelay.
    HotkeyPressed { captured_other: bool },
    /// User left-clicked or double-clicked the system tray icon.
    TrayToggleShow { captured_other: bool },
    /// User selected "Show" from the tray context menu.
    TrayShow,
    /// User toggled "Auto-Capture Clipboard" from the tray context menu.
    TrayToggleAutoCapture,
    /// User selected "Exit" from the tray context menu.
    TrayExit,
}

/// Outcome of restoring the previously focused window and dispatching `Ctrl+V`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteResult {
    /// Target window was focused and `Ctrl+V` was dispatched cleanly.
    Pasted,
    /// No valid previous foreground window was recorded (or it was already closed).
    SkippedNoTarget,
    /// Windows UIPI / privilege boundary rejected synthetic input; payload stays on clipboard.
    BlockedByUipi,
    /// Target window could not be brought back to the foreground; payload stays on clipboard.
    RestoreFailed,
}

impl PasteResult {
    /// Optional non-blocking user hint when paste did not complete automatically.
    pub fn hint_message(self) -> Option<&'static str> {
        match self {
            PasteResult::Pasted | PasteResult::SkippedNoTarget => None,
            PasteResult::BlockedByUipi => {
                Some("已复制到剪贴板；目标窗口权限较高（UIPI 限制），请手动按 Ctrl+V 粘贴")
            }
            PasteResult::RestoreFailed => {
                Some("已复制到剪贴板；未能自动切回原窗口，请手动按 Ctrl+V 粘贴")
            }
        }
    }
}

/// Parse a user-facing hotkey string such as `"Ctrl+`"`, `"Ctrl+Shift+V"`, or `""` (disabled).
///
/// Returns `Ok(None)` when the string is empty or explicitly disabled (`"none"`, `"off"`, `"disabled"`).
/// Returns `Err(...)` with a user-readable reason if the syntax is invalid or missing a modifier.
pub fn parse_global_hotkey(spec: &str) -> Result<Option<ParsedHotkey>, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("disabled")
        || trimmed == "禁用"
    {
        return Ok(None);
    }

    let mut modifiers: u32 = 0;
    let mut main_key: Option<(u32, String)> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            return Err("快捷键格式无效，请使用如 Ctrl+` 或 Ctrl+Shift+V 的组合".to_string());
        }
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => modifiers |= MOD_FLAG_CTRL,
            "alt" | "option" => modifiers |= MOD_FLAG_ALT,
            "shift" => modifiers |= MOD_FLAG_SHIFT,
            "win" | "super" | "meta" | "cmd" => modifiers |= MOD_FLAG_WIN,
            _ => {
                if main_key.is_some() {
                    return Err(format!("快捷键只能包含一个主键，发现多余按键: {part}"));
                }
                let parsed = parse_virtual_key(&lower, part)?;
                main_key = Some(parsed);
            }
        }
    }

    let (vk, key_label) = main_key
        .ok_or_else(|| "快捷键缺少主键（例如 `、V 或 F2）".to_string())?;

    if modifiers == 0 {
        return Err("全局快捷键必须包含至少一个修饰键（Ctrl / Alt / Shift / Win）".to_string());
    }

    let mut parts = Vec::with_capacity(5);
    if modifiers & MOD_FLAG_CTRL != 0 {
        parts.push("Ctrl");
    }
    if modifiers & MOD_FLAG_ALT != 0 {
        parts.push("Alt");
    }
    if modifiers & MOD_FLAG_SHIFT != 0 {
        parts.push("Shift");
    }
    if modifiers & MOD_FLAG_WIN != 0 {
        parts.push("Win");
    }
    parts.push(&key_label);

    Ok(Some(ParsedHotkey {
        modifiers,
        vk,
        display: parts.join("+"),
    }))
}

fn parse_virtual_key(lower: &str, original: &str) -> Result<(u32, String), String> {
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            let upper = b.to_ascii_uppercase();
            return Ok((upper as u32, (upper as char).to_string()));
        }
        if b.is_ascii_digit() {
            return Ok((b as u32, (b as char).to_string()));
        }
    }

    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Ok((0x70 + (n - 1), format!("F{n}")));
            }
        }
    }

    match lower {
        "`" | "~" | "backquote" | "grave" | "tilde" | "oem_3" => Ok((0xC0, "`".to_string())),
        "-" | "minus" => Ok((0xBD, "-".to_string())),
        "=" | "equal" | "equals" => Ok((0xBB, "=".to_string())),
        "[" | "bracketleft" => Ok((0xDB, "[".to_string())),
        "]" | "bracketright" => Ok((0xDD, "]".to_string())),
        "\\" | "backslash" => Ok((0xDC, "\\".to_string())),
        ";" | "semicolon" => Ok((0xBA, ";".to_string())),
        "'" | "quote" => Ok((0xDE, "'".to_string())),
        "," | "comma" => Ok((0xBC, ",".to_string())),
        "." | "period" => Ok((0xBE, ".".to_string())),
        "/" | "slash" => Ok((0xBF, "/".to_string())),
        "space" => Ok((0x20, "Space".to_string())),
        "tab" => Ok((0x09, "Tab".to_string())),
        "insert" | "ins" => Ok((0x2D, "Insert".to_string())),
        "delete" | "del" => Ok((0x2E, "Delete".to_string())),
        "home" => Ok((0x24, "Home".to_string())),
        "end" => Ok((0x23, "End".to_string())),
        "pageup" | "pgup" => Ok((0x21, "PageUp".to_string())),
        "pagedown" | "pgdn" => Ok((0x22, "PageDown".to_string())),
        _ => Err(format!("不支持的快捷键按键: {original}")),
    }
}

#[cfg(windows)]
mod platform {
    use super::{parse_global_hotkey, DesktopEvent, ParsedHotkey, PasteResult};
    use std::ffi::OsStr;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_ACCESS_DENIED, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, MOD_NOREPEAT, VK_CONTROL,
    };
    use windows_sys::Win32::UI::Shell::{
        ExtractIconExW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
        NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, BringWindowToTop, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetClassNameW, GetCursorPos,
        GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, IsIconic,
        IsWindow, IsWindowVisible, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TrackPopupMenu,
        TranslateMessage, GWLP_USERDATA, HICON, IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR,
        MF_STRING, MF_UNCHECKED, MSG, SW_RESTORE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK,
        WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    };

    const HOTKEY_ID: i32 = 1;
    const TRAY_ICON_UID: u32 = 1;
    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    const WM_HOST_COMMAND: u32 = WM_APP + 2;

    const CMD_TRAY_SHOW: usize = 1001;
    const CMD_TRAY_AUTO_CAPTURE: usize = 1002;
    const CMD_TRAY_EXIT: usize = 1003;

    const VK_V: u16 = 0x56;

    fn encode_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn is_shell_chrome_window(hwnd: HWND) -> bool {
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return false;
        }
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        matches!(
            name.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "Progman"
                | "WorkerW"
                | "TopLevelWindowForOverflowXamlIsland"
        )
    }

    fn capture_external_foreground_hwnd(skip_shell_chrome: bool) -> Option<isize> {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() || IsWindow(fg) == 0 {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(fg, &mut pid);
            if pid == 0 || pid == GetCurrentProcessId() {
                return None;
            }
            if skip_shell_chrome && is_shell_chrome_window(fg) {
                return None;
            }
            Some(fg as isize)
        }
    }

    fn load_tray_icon() -> (HICON, bool) {
        if let Ok(exe) = std::env::current_exe() {
            let wide = encode_wide_null(&exe.to_string_lossy());
            let mut small_icon: HICON = null_mut();
            let extracted =
                unsafe { ExtractIconExW(wide.as_ptr(), 0, null_mut(), &mut small_icon, 1) };
            if extracted > 0 && !small_icon.is_null() {
                return (small_icon, true);
            }
        }
        let fallback = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
        (fallback, false)
    }

    fn build_notify_icon_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = icon;
        let tip = encode_wide_null("ClipRelay — 全媒体高速中转站");
        let max_len = nid.szTip.len().saturating_sub(1);
        for (dst, src) in nid.szTip.iter_mut().take(max_len).zip(tip.iter()) {
            *dst = *src;
        }
        nid
    }

    enum HostCommand {
        SetHotkey {
            parsed: Option<ParsedHotkey>,
            reply: Sender<Result<String, String>>,
        },
    }

    struct HostWindowState {
        callback: Box<dyn Fn(DesktopEvent) + Send + 'static>,
        auto_capture_checked: Arc<AtomicBool>,
        prev_window: Arc<AtomicIsize>,
        cmd_rx: Receiver<HostCommand>,
        taskbar_created_msg: u32,
        tray_icon: HICON,
        tray_icon_owned: bool,
        tray_added: bool,
        active_hotkey: Option<ParsedHotkey>,
    }

    impl HostWindowState {
        fn add_tray_icon(&mut self, hwnd: HWND) {
            let nid = build_notify_icon_data(hwnd, self.tray_icon);
            unsafe {
                if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                    self.tray_added = true;
                }
            }
        }

        fn remove_tray_icon(&mut self, hwnd: HWND) {
            if !self.tray_added {
                return;
            }
            let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_UID;
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.tray_added = false;
        }

        fn apply_hotkey(
            &mut self,
            hwnd: HWND,
            next: Option<ParsedHotkey>,
        ) -> Result<String, String> {
            let prev = self.active_hotkey.clone();
            if prev.is_some() {
                unsafe {
                    UnregisterHotKey(hwnd, HOTKEY_ID);
                }
                self.active_hotkey = None;
            }

            let Some(hk) = next else {
                return Ok(String::new());
            };

            let ok = unsafe { RegisterHotKey(hwnd, HOTKEY_ID, hk.modifiers | MOD_NOREPEAT, hk.vk) };
            if ok != 0 {
                let display = hk.display.clone();
                self.active_hotkey = Some(hk);
                return Ok(display);
            }

            // Roll back to previous valid hotkey so the user never loses a working shortcut
            if let Some(old) = prev {
                let restored = unsafe {
                    RegisterHotKey(hwnd, HOTKEY_ID, old.modifiers | MOD_NOREPEAT, old.vk)
                };
                if restored != 0 {
                    self.active_hotkey = Some(old);
                }
            }

            Err(format!(
                "全局快捷键 {} 注册失败（可能已被其他程序占用），已保留原配置",
                hk.display
            ))
        }

        fn show_tray_menu(&self, hwnd: HWND) {
            unsafe {
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return;
                }
                let show_label = encode_wide_null("显示 ClipRelay");
                let auto_label = encode_wide_null("自动捕获剪贴板");
                let exit_label = encode_wide_null("退出 ClipRelay");

                AppendMenuW(menu, MF_STRING, CMD_TRAY_SHOW, show_label.as_ptr());
                let auto_flags = MF_STRING
                    | if self.auto_capture_checked.load(Ordering::SeqCst) {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                AppendMenuW(menu, auto_flags, CMD_TRAY_AUTO_CAPTURE, auto_label.as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                AppendMenuW(menu, MF_STRING, CMD_TRAY_EXIT, exit_label.as_ptr());

                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                    pt.x,
                    pt.y,
                    0,
                    hwnd,
                    null(),
                );
                PostMessageW(hwnd, WM_NULL, 0, 0);
                DestroyMenu(menu);

                match cmd as usize {
                    CMD_TRAY_SHOW => (self.callback)(DesktopEvent::TrayShow),
                    CMD_TRAY_AUTO_CAPTURE => (self.callback)(DesktopEvent::TrayToggleAutoCapture),
                    CMD_TRAY_EXIT => (self.callback)(DesktopEvent::TrayExit),
                    _ => {}
                }
            }
        }
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostWindowState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &mut *ptr;

        if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
            state.add_tray_icon(hwnd);
            return 0;
        }

        match msg {
            WM_HOTKEY if wparam as i32 == HOTKEY_ID => {
                let captured_other = if let Some(fg) = capture_external_foreground_hwnd(false) {
                    state.prev_window.store(fg, Ordering::SeqCst);
                    true
                } else {
                    false
                };
                (state.callback)(DesktopEvent::HotkeyPressed { captured_other });
                0
            }
            WM_TRAY_CALLBACK => {
                let ev = (lparam as u32) & 0xFFFF;
                match ev {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        let captured_other =
                            if let Some(fg) = capture_external_foreground_hwnd(true) {
                                state.prev_window.store(fg, Ordering::SeqCst);
                                true
                            } else {
                                false
                            };
                        (state.callback)(DesktopEvent::TrayToggleShow { captured_other });
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        state.show_tray_menu(hwnd);
                    }
                    _ => {}
                }
                0
            }
            WM_HOST_COMMAND => {
                while let Ok(cmd) = state.cmd_rx.try_recv() {
                    match cmd {
                        HostCommand::SetHotkey { parsed, reply } => {
                            let res = state.apply_hotkey(hwnd, parsed);
                            let _ = reply.send(res);
                        }
                    }
                }
                0
            }
            WM_CLOSE => {
                if state.active_hotkey.is_some() {
                    UnregisterHotKey(hwnd, HOTKEY_ID);
                    state.active_hotkey = None;
                }
                state.remove_tray_icon(hwnd);
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub struct DesktopHost {
        hwnd: AtomicIsize,
        cmd_tx: Sender<HostCommand>,
        auto_capture_checked: Arc<AtomicBool>,
        prev_window: Arc<AtomicIsize>,
        current_hotkey: Mutex<String>,
        thread: Mutex<Option<JoinHandle<()>>>,
    }

    impl DesktopHost {
        pub fn start<F>(initial_auto_capture: bool, on_event: F) -> Self
        where
            F: Fn(DesktopEvent) + Send + 'static,
        {
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::channel::<isize>();
            let auto_capture_checked = Arc::new(AtomicBool::new(initial_auto_capture));
            let prev_window = Arc::new(AtomicIsize::new(0));

            let thread_auto = Arc::clone(&auto_capture_checked);
            let thread_prev = Arc::clone(&prev_window);

            let handle = std::thread::Builder::new()
                .name("clip-relay-desktop-host".to_string())
                .spawn(move || unsafe {
                    let hinstance = GetModuleHandleW(null());
                    let class_name = encode_wide_null("ClipRelayDesktopHostWindow");
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(host_wnd_proc),
                        hInstance: hinstance,
                        lpszClassName: class_name.as_ptr(),
                        ..zeroed()
                    };
                    RegisterClassW(&wc);

                    let win_name = encode_wide_null("ClipRelayHost");
                    let hwnd = CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        win_name.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        null_mut(),
                        null_mut(),
                        hinstance,
                        null(),
                    );
                    if hwnd.is_null() {
                        let _ = ready_tx.send(0);
                        return;
                    }

                    let taskbar_msg_name = encode_wide_null("TaskbarCreated");
                    let taskbar_created_msg = RegisterWindowMessageW(taskbar_msg_name.as_ptr());
                    let (tray_icon, tray_icon_owned) = load_tray_icon();

                    let mut state = Box::new(HostWindowState {
                        callback: Box::new(on_event),
                        auto_capture_checked: thread_auto,
                        prev_window: thread_prev,
                        cmd_rx,
                        taskbar_created_msg,
                        tray_icon,
                        tray_icon_owned,
                        tray_added: false,
                        active_hotkey: None,
                    });
                    state.add_tray_icon(hwnd);

                    let state_ptr = Box::into_raw(state);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
                    let _ = ready_tx.send(hwnd as isize);

                    let mut msg: MSG = zeroed();
                    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    let mut state = Box::from_raw(state_ptr);
                    state.remove_tray_icon(hwnd);
                    if state.tray_icon_owned && !state.tray_icon.is_null() {
                        DestroyIcon(state.tray_icon);
                    }
                })
                .ok();

            let hwnd = ready_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or(0);

            Self {
                hwnd: AtomicIsize::new(hwnd),
                cmd_tx,
                auto_capture_checked,
                prev_window,
                current_hotkey: Mutex::new(String::new()),
                thread: Mutex::new(handle),
            }
        }

        pub fn set_hotkey(&self, spec: &str) -> Result<String, String> {
            let parsed = parse_global_hotkey(spec)?;
            let hwnd = self.hwnd.load(Ordering::SeqCst);
            if hwnd == 0 {
                return Err("系统快捷键宿主尚未就绪".to_string());
            }
            let (reply_tx, reply_rx) = mpsc::channel();
            self.cmd_tx
                .send(HostCommand::SetHotkey {
                    parsed,
                    reply: reply_tx,
                })
                .map_err(|_| "系统快捷键宿主已退出".to_string())?;
            unsafe {
                PostMessageW(hwnd as HWND, WM_HOST_COMMAND, 0, 0);
            }
            let res = reply_rx
                .recv_timeout(Duration::from_secs(2))
                .map_err(|_| "等待全局快捷键注册超时".to_string())?;
            if let Ok(ref display) = res {
                if let Ok(mut cur) = self.current_hotkey.lock() {
                    *cur = display.clone();
                }
            }
            res
        }

        pub fn current_hotkey(&self) -> String {
            self.current_hotkey
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }

        pub fn set_auto_capture_checked(&self, checked: bool) {
            self.auto_capture_checked.store(checked, Ordering::SeqCst);
        }

        pub fn take_previous_window(&self) -> Option<isize> {
            let raw = self.prev_window.swap(0, Ordering::SeqCst);
            if raw != 0 {
                Some(raw)
            } else {
                None
            }
        }

        pub fn clear_previous_window(&self) {
            self.prev_window.store(0, Ordering::SeqCst);
        }

        pub fn set_previous_window_for_test(&self, hwnd: isize) {
            self.prev_window.store(hwnd, Ordering::SeqCst);
        }

        pub fn shutdown(&self) {
            let hwnd = self.hwnd.swap(0, Ordering::SeqCst);
            if hwnd != 0 {
                unsafe {
                    PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
                }
            }
            if let Ok(mut slot) = self.thread.lock() {
                if let Some(handle) = slot.take() {
                    if handle.thread().id() != std::thread::current().id() {
                        let _ = handle.join();
                    }
                }
            }
        }
    }

    impl Drop for DesktopHost {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    /// Restore focus to a previously captured Win32 window and synthesize `Ctrl+V`.
    /// Call this on a background thread right after hiding the ClipRelay window.
    pub fn restore_and_paste(prev_hwnd: isize) -> PasteResult {
        if prev_hwnd == 0 {
            return PasteResult::SkippedNoTarget;
        }
        let target = prev_hwnd as HWND;

        unsafe {
            if IsWindow(target) == 0 || IsWindowVisible(target) == 0 {
                return PasteResult::SkippedNoTarget;
            }

            // Give the OS a brief moment to finish hiding ClipRelay before activating target
            std::thread::sleep(Duration::from_millis(55));

            if IsIconic(target) != 0 {
                ShowWindow(target, SW_RESTORE);
            }

            let mut focused = SetForegroundWindow(target) != 0;
            if !focused || GetForegroundWindow() != target {
                let mut pid: u32 = 0;
                let target_tid = GetWindowThreadProcessId(target, &mut pid);
                let cur_tid = GetCurrentThreadId();
                if target_tid != 0 && target_tid != cur_tid {
                    let attached = AttachThreadInput(cur_tid, target_tid, 1) != 0;
                    BringWindowToTop(target);
                    focused = SetForegroundWindow(target) != 0;
                    if attached {
                        AttachThreadInput(cur_tid, target_tid, 0);
                    }
                }
            }

            std::thread::sleep(Duration::from_millis(35));

            if !focused && GetForegroundWindow() != target {
                if GetLastError() == ERROR_ACCESS_DENIED {
                    return PasteResult::BlockedByUipi;
                }
                return PasteResult::RestoreFailed;
            }

            let make_key = |vk: u16, flags: u32| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };

            let inputs = [
                make_key(VK_CONTROL, 0),
                make_key(VK_V, 0),
                make_key(VK_V, KEYEVENTF_KEYUP),
                make_key(VK_CONTROL, KEYEVENTF_KEYUP),
            ];

            let sent = SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            );
            if sent == inputs.len() as u32 {
                PasteResult::Pasted
            } else {
                // UIPI silently drops or denies SendInput to elevated windows (ERROR_ACCESS_DENIED / 0 sent)
                let err = GetLastError();
                if sent == 0 || err == ERROR_ACCESS_DENIED {
                    PasteResult::BlockedByUipi
                } else {
                    PasteResult::RestoreFailed
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{parse_global_hotkey, DesktopEvent, PasteResult};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::Mutex;

    pub struct DesktopHost {
        auto_capture_checked: AtomicBool,
        prev_window: AtomicIsize,
        current_hotkey: Mutex<String>,
    }

    impl DesktopHost {
        pub fn start<F>(initial_auto_capture: bool, _on_event: F) -> Self
        where
            F: Fn(DesktopEvent) + Send + 'static,
        {
            Self {
                auto_capture_checked: AtomicBool::new(initial_auto_capture),
                prev_window: AtomicIsize::new(0),
                current_hotkey: Mutex::new(String::new()),
            }
        }

        pub fn set_hotkey(&self, spec: &str) -> Result<String, String> {
            let parsed = parse_global_hotkey(spec)?;
            let display = parsed.map(|p| p.display).unwrap_or_default();
            if let Ok(mut cur) = self.current_hotkey.lock() {
                *cur = display.clone();
            }
            Ok(display)
        }

        pub fn current_hotkey(&self) -> String {
            self.current_hotkey
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }

        pub fn set_auto_capture_checked(&self, checked: bool) {
            self.auto_capture_checked.store(checked, Ordering::SeqCst);
        }

        pub fn take_previous_window(&self) -> Option<isize> {
            let raw = self.prev_window.swap(0, Ordering::SeqCst);
            if raw != 0 {
                Some(raw)
            } else {
                None
            }
        }

        pub fn clear_previous_window(&self) {
            self.prev_window.store(0, Ordering::SeqCst);
        }

        pub fn set_previous_window_for_test(&self, hwnd: isize) {
            self.prev_window.store(hwnd, Ordering::SeqCst);
        }

        pub fn shutdown(&self) {}
    }

    pub fn restore_and_paste(_prev_hwnd: isize) -> PasteResult {
        PasteResult::SkippedNoTarget
    }
}

pub use platform::{restore_and_paste, DesktopHost};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalizes_global_hotkeys() {
        let def = parse_global_hotkey("Ctrl+`").unwrap().expect("default hotkey");
        assert_eq!(def.modifiers, MOD_FLAG_CTRL);
        assert_eq!(def.vk, 0xC0);
        assert_eq!(def.display, "Ctrl+`");

        let combo = parse_global_hotkey(" shift + ctrl + v ")
            .unwrap()
            .expect("combo");
        assert_eq!(combo.modifiers, MOD_FLAG_CTRL | MOD_FLAG_SHIFT);
        assert_eq!(combo.vk, b'V' as u32);
        assert_eq!(combo.display, "Ctrl+Shift+V");

        let fn_key = parse_global_hotkey("Alt+f12").unwrap().expect("fn key");
        assert_eq!(fn_key.modifiers, MOD_FLAG_ALT);
        assert_eq!(fn_key.vk, 0x7B);
        assert_eq!(fn_key.display, "Alt+F12");

        assert_eq!(parse_global_hotkey("").unwrap(), None);
        assert_eq!(parse_global_hotkey("  off  ").unwrap(), None);
        assert_eq!(parse_global_hotkey("disabled").unwrap(), None);
    }

    #[test]
    fn rejects_invalid_or_unmodified_global_hotkeys() {
        assert!(parse_global_hotkey("V").is_err());
        assert!(parse_global_hotkey("Ctrl+").is_err());
        assert!(parse_global_hotkey("Ctrl+Alt").is_err());
        assert!(parse_global_hotkey("Ctrl+A+B").is_err());
        assert!(parse_global_hotkey("Ctrl+UnknownKey").is_err());
    }

    #[test]
    fn desktop_host_tracks_previous_window_and_preserves_valid_hotkey_on_error() {
        let host = DesktopHost::start(false, |_| {});
        assert_eq!(host.set_hotkey("Ctrl+Shift+V").unwrap(), "Ctrl+Shift+V");
        assert_eq!(host.current_hotkey(), "Ctrl+Shift+V");

        // Invalid hotkey must fail and preserve previous valid hotkey
        assert!(host.set_hotkey("NoModifierKey").is_err());
        assert_eq!(host.current_hotkey(), "Ctrl+Shift+V");

        // Disabling clears hotkey
        assert_eq!(host.set_hotkey("").unwrap(), "");
        assert_eq!(host.current_hotkey(), "");

        // Previous window take-once semantics
        assert_eq!(host.take_previous_window(), None);
        host.set_previous_window_for_test(42);
        assert_eq!(host.take_previous_window(), Some(42));
        assert_eq!(host.take_previous_window(), None);

        host.shutdown();
    }

    #[test]
    fn paste_result_provides_non_blocking_uipi_hint() {
        assert!(PasteResult::Pasted.hint_message().is_none());
        assert!(PasteResult::SkippedNoTarget.hint_message().is_none());
        assert!(PasteResult::BlockedByUipi
            .hint_message()
            .unwrap()
            .contains("UIPI"));
        assert!(PasteResult::RestoreFailed.hint_message().is_some());
    }
}
