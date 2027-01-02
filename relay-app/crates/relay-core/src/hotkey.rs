//! Global hotkey parsing, validation, canonical formatting, and Windows `RegisterHotKey` manager.
//!
//! Shortcut parsing and formatting are pure Rust and cross-platform so they can be unit-tested
//! on any OS. On Windows, [`GlobalHotkeyManager`] runs `RegisterHotKey` / `UnregisterHotKey`
//! with `MOD_NOREPEAT` on a dedicated Win32 message-loop thread (`GetMessageW` / `PostThreadMessageW`)
//! with RAII teardown on `Drop`. On non-Windows targets, a no-op stub keeps builds compiling cleanly.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// Default global summon hotkey for `clip-relay` (avoids Windows `Win+V`, browser `Alt+Shift+V/Z`,
/// and VS Code `Alt+Shift+B/A/R/S/X`).
pub const DEFAULT_RELAY_HOTKEY: &str = "Ctrl+Alt+V";

/// Default global summon hotkey for `clip-relay-reader` (distinct from `clip-relay`).
pub const DEFAULT_READER_HOTKEY: &str = "Ctrl+Alt+R";

/// Win32 modifier bitmask values (mirrored as plain constants for cross-platform validation).
pub const WIN32_MOD_ALT: u32 = 0x0001;
pub const WIN32_MOD_CONTROL: u32 = 0x0002;
pub const WIN32_MOD_SHIFT: u32 = 0x0004;
pub const WIN32_MOD_WIN: u32 = 0x0008;
pub const WIN32_MOD_NOREPEAT: u32 = 0x4000;

/// Modifier keys for a global hotkey. At least one modifier is required.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl HotkeyModifiers {
    pub const fn is_empty(self) -> bool {
        !self.ctrl && !self.alt && !self.shift && !self.win
    }

    /// Convert to Win32 `HOT_KEY_MODIFIERS` bitmask including `MOD_NOREPEAT`.
    pub const fn to_win32_flags(self) -> u32 {
        let mut flags = WIN32_MOD_NOREPEAT;
        if self.ctrl {
            flags |= WIN32_MOD_CONTROL;
        }
        if self.alt {
            flags |= WIN32_MOD_ALT;
        }
        if self.shift {
            flags |= WIN32_MOD_SHIFT;
        }
        if self.win {
            flags |= WIN32_MOD_WIN;
        }
        flags
    }
}

/// Supported primary virtual keys for global hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyKey {
    /// ASCII uppercase letter `A`..=`Z` (`0x41`..=`0x5A`).
    Letter(char),
    /// ASCII digit `0`..=`9` (`0x30`..=`0x39`).
    Digit(char),
    /// Function key `F1`..=`F12` (`0x70`..=`0x7B`).
    Function(u8),
    Space,
    Tab,
    Enter,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Backquote,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
}

impl HotkeyKey {
    /// Win32 virtual key code (`VK_*`).
    pub const fn vk_code(self) -> u32 {
        match self {
            Self::Letter(c) => c as u32,
            Self::Digit(c) => c as u32,
            Self::Function(n) => 0x70 + (n as u32 - 1),
            Self::Space => 0x20,
            Self::Tab => 0x09,
            Self::Enter => 0x0D,
            Self::Backspace => 0x08,
            Self::Delete => 0x2E,
            Self::Insert => 0x2D,
            Self::Home => 0x24,
            Self::End => 0x23,
            Self::PageUp => 0x21,
            Self::PageDown => 0x22,
            Self::Up => 0x26,
            Self::Down => 0x28,
            Self::Left => 0x25,
            Self::Right => 0x27,
            Self::Backquote => 0xC0,    // VK_OEM_3 (` ~)
            Self::Minus => 0xBD,        // VK_OEM_MINUS (- _)
            Self::Equal => 0xBB,        // VK_OEM_PLUS (= +)
            Self::BracketLeft => 0xDB,  // VK_OEM_4 ([ {)
            Self::BracketRight => 0xDD, // VK_OEM_6 (] })
            Self::Backslash => 0xDC,    // VK_OEM_5 (\ |)
            Self::Semicolon => 0xBA,    // VK_OEM_1 (; :)
            Self::Quote => 0xDE,        // VK_OEM_7 (' ")
            Self::Comma => 0xBC,        // VK_OEM_COMMA (, <)
            Self::Period => 0xBE,       // VK_OEM_PERIOD (. >)
            Self::Slash => 0xBF,        // VK_OEM_2 (/ ?)
        }
    }

    /// Canonical display token for the key.
    pub fn canonical_name(self) -> String {
        match self {
            Self::Letter(c) | Self::Digit(c) => c.to_string(),
            Self::Function(n) => format!("F{n}"),
            Self::Space => "Space".to_string(),
            Self::Tab => "Tab".to_string(),
            Self::Enter => "Enter".to_string(),
            Self::Backspace => "Backspace".to_string(),
            Self::Delete => "Delete".to_string(),
            Self::Insert => "Insert".to_string(),
            Self::Home => "Home".to_string(),
            Self::End => "End".to_string(),
            Self::PageUp => "PageUp".to_string(),
            Self::PageDown => "PageDown".to_string(),
            Self::Up => "Up".to_string(),
            Self::Down => "Down".to_string(),
            Self::Left => "Left".to_string(),
            Self::Right => "Right".to_string(),
            Self::Backquote => "`".to_string(),
            Self::Minus => "-".to_string(),
            Self::Equal => "=".to_string(),
            Self::BracketLeft => "[".to_string(),
            Self::BracketRight => "]".to_string(),
            Self::Backslash => "\\".to_string(),
            Self::Semicolon => ";".to_string(),
            Self::Quote => "'".to_string(),
            Self::Comma => ",".to_string(),
            Self::Period => ".".to_string(),
            Self::Slash => "/".to_string(),
        }
    }

    /// Parse a single non-modifier token into a [`HotkeyKey`].
    pub fn parse_token(token: &str) -> Option<Self> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() == 1 {
            let c = chars[0];
            if c.is_ascii_alphabetic() {
                return Some(Self::Letter(c.to_ascii_uppercase()));
            }
            if c.is_ascii_digit() {
                return Some(Self::Digit(c));
            }
            return match c {
                '`' | '~' => Some(Self::Backquote),
                '-' => Some(Self::Minus),
                '=' => Some(Self::Equal),
                '[' => Some(Self::BracketLeft),
                ']' => Some(Self::BracketRight),
                '\\' => Some(Self::Backslash),
                ';' => Some(Self::Semicolon),
                '\'' => Some(Self::Quote),
                ',' => Some(Self::Comma),
                '.' => Some(Self::Period),
                '/' => Some(Self::Slash),
                _ => None,
            };
        }

        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('f') {
            if let Ok(n) = rest.parse::<u8>() {
                if (1..=12).contains(&n) {
                    return Some(Self::Function(n));
                }
            }
        }

        match lower.as_str() {
            "space" | "spacebar" => Some(Self::Space),
            "tab" => Some(Self::Tab),
            "enter" | "return" => Some(Self::Enter),
            "backspace" | "bksp" => Some(Self::Backspace),
            "delete" | "del" => Some(Self::Delete),
            "insert" | "ins" => Some(Self::Insert),
            "home" => Some(Self::Home),
            "end" => Some(Self::End),
            "pageup" | "pgup" => Some(Self::PageUp),
            "pagedown" | "pgdn" | "pgdown" => Some(Self::PageDown),
            "up" | "arrowup" => Some(Self::Up),
            "down" | "arrowdown" => Some(Self::Down),
            "left" | "arrowleft" => Some(Self::Left),
            "right" | "arrowright" => Some(Self::Right),
            "backquote" | "grave" | "tilde" => Some(Self::Backquote),
            "minus" => Some(Self::Minus),
            "equal" | "equals" => Some(Self::Equal),
            "bracketleft" | "lbracket" => Some(Self::BracketLeft),
            "bracketright" | "rbracket" => Some(Self::BracketRight),
            "backslash" => Some(Self::Backslash),
            "semicolon" => Some(Self::Semicolon),
            "quote" | "apostrophe" => Some(Self::Quote),
            "comma" => Some(Self::Comma),
            "period" | "dot" => Some(Self::Period),
            "slash" => Some(Self::Slash),
            _ => None,
        }
    }
}

/// Errors produced when parsing a global hotkey string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyParseError {
    Empty,
    EmptyToken,
    MissingModifier,
    MissingKey,
    MultipleKeys,
    SystemReserved(String),
    UnknownToken(String),
}

impl fmt::Display for HotkeyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "快捷键不能为空"),
            Self::EmptyToken => write!(f, "快捷键格式无效（包含多余的 + 号）"),
            Self::MissingModifier => {
                write!(f, "必须至少包含一个修饰键（Ctrl / Alt / Shift / Win）")
            }
            Self::MissingKey => write!(f, "请补充一个主键（如 V、R、F9、Space）"),
            Self::MultipleKeys => write!(f, "只能包含一个主键，不能同时绑定多个普通键"),
            Self::SystemReserved(combo) => {
                write!(f, "快捷键 {combo} 为 Windows 系统保留组合，请更换其他组合")
            }
            Self::UnknownToken(tok) => write!(f, "不支持的按键名称：{tok}"),
        }
    }
}

impl std::error::Error for HotkeyParseError {}

/// A validated, canonical global hotkey specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeySpec {
    pub modifiers: HotkeyModifiers,
    pub key: HotkeyKey,
}

impl HotkeySpec {
    /// Returns true if the combination is a well-known Windows system-reserved shortcut
    /// that must not be bound as an application global hotkey.
    pub const fn is_system_reserved(modifiers: HotkeyModifiers, key: HotkeyKey) -> bool {
        // Ctrl+Alt+Delete (Secure Attention Sequence)
        if modifiers.ctrl
            && modifiers.alt
            && !modifiers.shift
            && !modifiers.win
            && matches!(key, HotkeyKey::Delete)
        {
            return true;
        }
        // Alt+F4 (Close active window)
        if !modifiers.ctrl
            && modifiers.alt
            && !modifiers.shift
            && !modifiers.win
            && matches!(key, HotkeyKey::Function(4))
        {
            return true;
        }
        // Win+L (Lock workstation)
        if !modifiers.ctrl
            && !modifiers.alt
            && !modifiers.shift
            && modifiers.win
            && matches!(key, HotkeyKey::Letter('L'))
        {
            return true;
        }
        // Alt+Tab / Alt+Shift+Tab (Task switcher)
        if !modifiers.ctrl && modifiers.alt && !modifiers.win && matches!(key, HotkeyKey::Tab) {
            return true;
        }
        false
    }

    /// Construct a validated [`HotkeySpec`], rejecting missing modifiers and system-reserved combos.
    pub fn new(modifiers: HotkeyModifiers, key: HotkeyKey) -> Result<Self, HotkeyParseError> {
        if modifiers.is_empty() {
            return Err(HotkeyParseError::MissingModifier);
        }
        let spec = Self { modifiers, key };
        if Self::is_system_reserved(modifiers, key) {
            return Err(HotkeyParseError::SystemReserved(spec.canonical()));
        }
        Ok(spec)
    }

    /// Parse a shortcut string such as `"Ctrl+Alt+V"`, `"alt + ctrl + r"`, or `"Ctrl+Shift+F9"`.
    pub fn parse(input: &str) -> Result<Self, HotkeyParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(HotkeyParseError::Empty);
        }

        let mut modifiers = HotkeyModifiers::default();
        let mut key: Option<HotkeyKey> = None;
        let mut saw_escape = false;

        for raw_token in trimmed.split('+') {
            let token = raw_token.trim();
            if token.is_empty() {
                return Err(HotkeyParseError::EmptyToken);
            }
            let lower = token.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" | "option" | "opt" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "win" | "windows" | "super" | "meta" | "cmd" | "command" => modifiers.win = true,
                "esc" | "escape" => {
                    if key.is_some() || saw_escape {
                        return Err(HotkeyParseError::MultipleKeys);
                    }
                    saw_escape = true;
                }
                _ => {
                    let parsed_key = HotkeyKey::parse_token(token)
                        .ok_or_else(|| HotkeyParseError::UnknownToken(token.to_string()))?;
                    if key.is_some() || saw_escape {
                        return Err(HotkeyParseError::MultipleKeys);
                    }
                    key = Some(parsed_key);
                }
            }
        }

        if saw_escape {
            if modifiers.ctrl && modifiers.shift && !modifiers.alt && !modifiers.win {
                return Err(HotkeyParseError::SystemReserved(
                    "Ctrl+Shift+Escape".to_string(),
                ));
            }
            return Err(HotkeyParseError::UnknownToken("Escape".to_string()));
        }

        let primary = key.ok_or(HotkeyParseError::MissingKey)?;
        Self::new(modifiers, primary)
    }

    /// Format in canonical order: `Ctrl+Alt+Shift+Win+<Key>`.
    pub fn canonical(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if self.modifiers.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.alt {
            parts.push("Alt".to_string());
        }
        if self.modifiers.shift {
            parts.push("Shift".to_string());
        }
        if self.modifiers.win {
            parts.push("Win".to_string());
        }
        parts.push(self.key.canonical_name());
        parts.join("+")
    }

    /// Win32 modifier flags (always includes `MOD_NOREPEAT`).
    pub const fn win32_modifiers(&self) -> u32 {
        self.modifiers.to_win32_flags()
    }

    /// Win32 virtual key code.
    pub const fn win32_vk(&self) -> u32 {
        self.key.vk_code()
    }
}

impl fmt::Display for HotkeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// Parse an optional config value where `None` or an empty/whitespace string means disabled.
pub fn normalize_optional_hotkey(
    raw: Option<&str>,
) -> Result<Option<HotkeySpec>, HotkeyParseError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    HotkeySpec::parse(trimmed).map(Some)
}

/// Live registration state of a global hotkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyStatus {
    /// Global hotkey is disabled (`None` or empty in config).
    Disabled,
    /// Global hotkey is actively registered with the OS.
    Active(String),
    /// Registration failed (usually because another application already owns the combination).
    Conflict { shortcut: String, reason: String },
    /// Running on a non-Windows platform where Win32 `RegisterHotKey` is unavailable.
    UnsupportedPlatform { configured: Option<String> },
}

impl HotkeyStatus {
    /// Returns the actively registered canonical shortcut string, if any.
    pub fn active_shortcut(&self) -> Option<&str> {
        match self {
            Self::Active(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict { .. })
    }
}

/// Cross-platform shutdown/startup coordination shared between [`GlobalHotkeyManager`]
/// and its Win32 message-loop worker thread so timeout-then-Drop can never deadlock.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Default)]
struct ThreadCoordination {
    thread_id: Arc<AtomicU32>,
    stop_requested: Arc<AtomicBool>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ThreadCoordination {
    fn new() -> Self {
        Self {
            thread_id: Arc::new(AtomicU32::new(0)),
            stop_requested: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Publish the worker thread id immediately after `PeekMessageW` initializes the queue.
    /// Returns `false` if shutdown was already requested before entering the loop.
    fn publish_ready_thread_id(&self, tid: u32) -> bool {
        self.thread_id.store(tid, Ordering::SeqCst);
        !self.stop_requested.load(Ordering::SeqCst)
    }

    fn thread_id(&self) -> u32 {
        self.thread_id.load(Ordering::SeqCst)
    }

    fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    /// Signal stop and return the published thread id if the queue was ready before drop.
    fn request_stop(&self) -> Option<u32> {
        self.stop_requested.store(true, Ordering::SeqCst);
        let tid = self.thread_id.load(Ordering::SeqCst);
        if tid != 0 {
            Some(tid)
        } else {
            None
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{HotkeySpec, HotkeyStatus, ThreadCoordination};
    use crate::direct_paste::{capture_external_foreground_window, TargetWindow};
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY,
        WM_QUIT,
    };

    const HOTKEY_ID: i32 = 1;
    const WM_REBIND_HOTKEY: u32 = WM_APP + 1;
    const WIN32_ERROR_HOTKEY_ALREADY_REGISTERED: u32 = 1409;

    struct RebindRequest {
        next: Option<HotkeySpec>,
        reply: mpsc::Sender<HotkeyStatus>,
    }

    fn apply_registration(
        next: Option<HotkeySpec>,
        currently_registered: &mut bool,
    ) -> HotkeyStatus {
        if *currently_registered {
            unsafe {
                UnregisterHotKey(null_mut(), HOTKEY_ID);
            }
            *currently_registered = false;
        }

        let Some(spec) = next else {
            return HotkeyStatus::Disabled;
        };

        let canonical = spec.canonical();
        let ok = unsafe {
            RegisterHotKey(
                null_mut(),
                HOTKEY_ID,
                spec.win32_modifiers(),
                spec.win32_vk(),
            )
        };
        if ok != 0 {
            *currently_registered = true;
            HotkeyStatus::Active(canonical)
        } else {
            let err = unsafe { GetLastError() };
            let reason = if err == WIN32_ERROR_HOTKEY_ALREADY_REGISTERED {
                format!("快捷键 {canonical} 已被其他程序占用，请更换其他组合")
            } else {
                format!("系统注册快捷键 {canonical} 失败（Win32 错误码 {err}）")
            };
            HotkeyStatus::Conflict {
                shortcut: canonical,
                reason,
            }
        }
    }

    pub struct GlobalHotkeyManager {
        coord: ThreadCoordination,
        pending_rebind: Arc<Mutex<Option<RebindRequest>>>,
        last_foreground_hwnd: Arc<AtomicUsize>,
        thread: Option<JoinHandle<()>>,
        configured: Option<HotkeySpec>,
        suspended: bool,
        status: HotkeyStatus,
    }

    impl GlobalHotkeyManager {
        pub fn start<F>(initial: Option<HotkeySpec>, on_trigger: F) -> (Self, HotkeyStatus)
        where
            F: Fn() + Send + Sync + 'static,
        {
            let coord = ThreadCoordination::new();
            let coord_bg = coord.clone();
            let pending_rebind: Arc<Mutex<Option<RebindRequest>>> = Arc::new(Mutex::new(None));
            let pending_bg = Arc::clone(&pending_rebind);
            let last_foreground_hwnd = Arc::new(AtomicUsize::new(0));
            let last_fg_bg = Arc::clone(&last_foreground_hwnd);
            let (ready_tx, ready_rx) = mpsc::channel::<HotkeyStatus>();

            let thread = std::thread::Builder::new()
                .name("clip-relay-hotkey".to_string())
                .spawn(move || {
                    let tid = unsafe { GetCurrentThreadId() };
                    // Force Win32 to create a message queue for this thread before publishing `tid`,
                    // ensuring subsequent PostThreadMessageW calls never fail with ERROR_INVALID_THREAD_ID.
                    let mut msg: MSG = unsafe { std::mem::zeroed() };
                    unsafe {
                        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                    }

                    if !coord_bg.publish_ready_thread_id(tid) {
                        return;
                    }

                    let mut registered = false;
                    let initial_status = apply_registration(initial, &mut registered);
                    let _ = ready_tx.send(initial_status);

                    while !coord_bg.stop_requested() {
                        let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                        if res <= 0 {
                            // 0 = WM_QUIT, -1 = error
                            break;
                        }
                        if msg.message == WM_HOTKEY && msg.wParam == HOTKEY_ID as usize {
                            if !coord_bg.stop_requested() {
                                let captured = capture_external_foreground_window()
                                    .map(TargetWindow::raw)
                                    .unwrap_or(0);
                                last_fg_bg.store(captured, Ordering::SeqCst);
                                on_trigger();
                            }
                        } else if msg.message == WM_REBIND_HOTKEY {
                            let req = pending_bg.lock().ok().and_then(|mut slot| slot.take());
                            if let Some(req) = req {
                                let status = apply_registration(req.next, &mut registered);
                                let _ = req.reply.send(status);
                            }
                        }
                    }

                    if registered {
                        unsafe {
                            UnregisterHotKey(null_mut(), HOTKEY_ID);
                        }
                    }
                });

            match thread {
                Ok(handle) => match ready_rx.recv_timeout(Duration::from_secs(3)) {
                    Ok(status) => {
                        let mgr = Self {
                            coord,
                            pending_rebind,
                            last_foreground_hwnd,
                            thread: Some(handle),
                            configured: initial,
                            suspended: false,
                            status: status.clone(),
                        };
                        (mgr, status)
                    }
                    Err(_) => {
                        let status = match initial {
                            Some(spec) => HotkeyStatus::Conflict {
                                shortcut: spec.canonical(),
                                reason: "全局快捷键监听线程初始化超时".to_string(),
                            },
                            None => HotkeyStatus::Disabled,
                        };
                        let mgr = Self {
                            coord,
                            pending_rebind,
                            last_foreground_hwnd,
                            thread: Some(handle),
                            configured: initial,
                            suspended: false,
                            status: status.clone(),
                        };
                        (mgr, status)
                    }
                },
                Err(err) => {
                    let status = match initial {
                        Some(spec) => HotkeyStatus::Conflict {
                            shortcut: spec.canonical(),
                            reason: format!("无法启动全局快捷键线程：{err}"),
                        },
                        None => HotkeyStatus::Disabled,
                    };
                    let mgr = Self {
                        coord,
                        pending_rebind,
                        last_foreground_hwnd,
                        thread: None,
                        configured: initial,
                        suspended: false,
                        status: status.clone(),
                    };
                    (mgr, status)
                }
            }
        }

        fn send_rebind(&self, next: Option<HotkeySpec>) -> HotkeyStatus {
            let tid = self.coord.thread_id();
            if tid == 0 {
                return match next {
                    Some(spec) => HotkeyStatus::Conflict {
                        shortcut: spec.canonical(),
                        reason: "全局快捷键监听线程未就绪".to_string(),
                    },
                    None => HotkeyStatus::Disabled,
                };
            }

            let (reply_tx, reply_rx) = mpsc::channel();
            if let Ok(mut slot) = self.pending_rebind.lock() {
                *slot = Some(RebindRequest {
                    next,
                    reply: reply_tx,
                });
            }

            let posted = unsafe { PostThreadMessageW(tid, WM_REBIND_HOTKEY, 0, 0) };
            if posted != 0 {
                reply_rx
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap_or_else(|_| match next {
                        Some(spec) => HotkeyStatus::Conflict {
                            shortcut: spec.canonical(),
                            reason: "更新全局快捷键超时".to_string(),
                        },
                        None => HotkeyStatus::Disabled,
                    })
            } else {
                match next {
                    Some(spec) => HotkeyStatus::Conflict {
                        shortcut: spec.canonical(),
                        reason: "无法向全局快捷键线程发送更新消息".to_string(),
                    },
                    None => HotkeyStatus::Disabled,
                }
            }
        }

        pub fn update(&mut self, next: Option<HotkeySpec>) -> HotkeyStatus {
            self.configured = next;
            self.suspended = false;
            let status = self.send_rebind(next);
            self.status = status.clone();
            status
        }

        /// Temporarily unregister (`suspended = true`) or restore (`suspended = false`) the
        /// currently configured hotkey without discarding the configured binding. Used while
        /// recording a new shortcut so pressing the active hotkey is delivered to the UI instead
        /// of triggering `WM_HOTKEY`.
        pub fn set_suspended(&mut self, suspended: bool) -> HotkeyStatus {
            if self.suspended == suspended {
                return self.status.clone();
            }
            self.suspended = suspended;
            if suspended {
                let _ = self.send_rebind(None);
                self.status.clone()
            } else {
                let status = self.send_rebind(self.configured);
                self.status = status.clone();
                status
            }
        }

        pub fn is_suspended(&self) -> bool {
            self.suspended
        }

        pub fn status(&self) -> &HotkeyStatus {
            &self.status
        }

        /// Take the external foreground window handle captured when `WM_HOTKEY` last fired.
        pub fn take_captured_foreground_window(&self) -> Option<TargetWindow> {
            TargetWindow::from_raw(self.last_foreground_hwnd.swap(0, Ordering::SeqCst))
        }
    }

    impl Drop for GlobalHotkeyManager {
        fn drop(&mut self) {
            if let Some(tid) = self.coord.request_stop() {
                unsafe {
                    PostThreadMessageW(tid, WM_QUIT, 0, 0);
                }
                if let Some(handle) = self.thread.take() {
                    if handle.thread().id() != std::thread::current().id() {
                        let _ = handle.join();
                    }
                }
            } else {
                // Worker timed out before creating its message queue; `stop_requested = true`
                // guarantees it exits immediately if scheduled later, so detach instead of
                // blocking indefinitely in `join()`.
                let _ = self.thread.take();
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{HotkeySpec, HotkeyStatus};
    use crate::direct_paste::TargetWindow;

    /// Non-Windows no-op stub that preserves API parity and tracks configured shortcut status.
    pub struct GlobalHotkeyManager {
        configured: Option<HotkeySpec>,
        suspended: bool,
        status: HotkeyStatus,
    }

    impl GlobalHotkeyManager {
        pub fn start<F>(initial: Option<HotkeySpec>, _on_trigger: F) -> (Self, HotkeyStatus)
        where
            F: Fn() + Send + Sync + 'static,
        {
            let status = match initial {
                Some(spec) => HotkeyStatus::UnsupportedPlatform {
                    configured: Some(spec.canonical()),
                },
                None => HotkeyStatus::Disabled,
            };
            (
                Self {
                    configured: initial,
                    suspended: false,
                    status: status.clone(),
                },
                status,
            )
        }

        pub fn update(&mut self, next: Option<HotkeySpec>) -> HotkeyStatus {
            self.configured = next;
            self.suspended = false;
            self.status = match next {
                Some(spec) => HotkeyStatus::UnsupportedPlatform {
                    configured: Some(spec.canonical()),
                },
                None => HotkeyStatus::Disabled,
            };
            self.status.clone()
        }

        pub fn set_suspended(&mut self, suspended: bool) -> HotkeyStatus {
            if self.suspended == suspended {
                return self.status.clone();
            }
            self.suspended = suspended;
            if !suspended {
                self.status = match self.configured {
                    Some(spec) => HotkeyStatus::UnsupportedPlatform {
                        configured: Some(spec.canonical()),
                    },
                    None => HotkeyStatus::Disabled,
                };
            }
            self.status.clone()
        }

        pub fn is_suspended(&self) -> bool {
            self.suspended
        }

        pub fn status(&self) -> &HotkeyStatus {
            &self.status
        }

        pub fn take_captured_foreground_window(&self) -> Option<TargetWindow> {
            None
        }
    }
}

pub use platform::GlobalHotkeyManager;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_default_and_aliased_hotkeys() {
        let relay = HotkeySpec::parse(DEFAULT_RELAY_HOTKEY).expect("default relay hotkey");
        assert_eq!(relay.canonical(), "Ctrl+Alt+V");
        assert_eq!(
            relay.win32_modifiers(),
            WIN32_MOD_CONTROL | WIN32_MOD_ALT | WIN32_MOD_NOREPEAT
        );
        assert_eq!(relay.win32_vk(), b'V' as u32);

        let reader = HotkeySpec::parse(DEFAULT_READER_HOTKEY).expect("default reader hotkey");
        assert_eq!(reader.canonical(), "Ctrl+Alt+R");
        assert_eq!(reader.win32_vk(), b'R' as u32);
        assert_ne!(relay, reader);

        let aliased = HotkeySpec::parse("  shift + option + control + f9 ").expect("aliased");
        assert_eq!(aliased.canonical(), "Ctrl+Alt+Shift+F9");
        assert_eq!(aliased.win32_vk(), 0x78);

        let win_backquote = HotkeySpec::parse("super + grave").expect("win+`");
        assert_eq!(win_backquote.canonical(), "Win+`");
        assert_eq!(win_backquote.win32_vk(), 0xC0);

        let space = HotkeySpec::parse("ctrl+alt+spacebar").expect("space");
        assert_eq!(space.canonical(), "Ctrl+Alt+Space");
        assert_eq!(space.win32_vk(), 0x20);
    }

    #[test]
    fn rejects_bare_keys_modifier_only_and_invalid_tokens() {
        assert_eq!(HotkeySpec::parse(""), Err(HotkeyParseError::Empty));
        assert_eq!(HotkeySpec::parse("   "), Err(HotkeyParseError::Empty));
        assert_eq!(
            HotkeySpec::parse("Ctrl++V"),
            Err(HotkeyParseError::EmptyToken)
        );
        assert_eq!(HotkeySpec::parse("Ctrl+"), Err(HotkeyParseError::EmptyToken));
        assert_eq!(
            HotkeySpec::parse("V"),
            Err(HotkeyParseError::MissingModifier)
        );
        assert_eq!(
            HotkeySpec::parse("F12"),
            Err(HotkeyParseError::MissingModifier)
        );
        assert_eq!(
            HotkeySpec::parse("Space"),
            Err(HotkeyParseError::MissingModifier)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+Alt"),
            Err(HotkeyParseError::MissingKey)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+A+B"),
            Err(HotkeyParseError::MultipleKeys)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+NotAKey"),
            Err(HotkeyParseError::UnknownToken("NotAKey".to_string()))
        );
    }

    #[test]
    fn normalizes_optional_hotkey_values() {
        assert_eq!(normalize_optional_hotkey(None), Ok(None));
        assert_eq!(normalize_optional_hotkey(Some("")), Ok(None));
        assert_eq!(normalize_optional_hotkey(Some("   ")), Ok(None));
        assert_eq!(
            normalize_optional_hotkey(Some("alt+ctrl+v"))
                .unwrap()
                .map(|s| s.canonical()),
            Some("Ctrl+Alt+V".to_string())
        );
        assert!(normalize_optional_hotkey(Some("V")).is_err());
    }

    #[test]
    fn manager_lifecycle_starts_updates_and_drops_cleanly() {
        let initial = HotkeySpec::parse("Ctrl+Alt+F11").expect("valid");
        let (mut mgr, status) = GlobalHotkeyManager::start(Some(initial), || {});
        assert_eq!(mgr.take_captured_foreground_window(), None);
        #[cfg(not(windows))]
        assert_eq!(
            status,
            HotkeyStatus::UnsupportedPlatform {
                configured: Some("Ctrl+Alt+F11".to_string())
            }
        );
        #[cfg(windows)]
        assert!(matches!(
            status,
            HotkeyStatus::Active(_) | HotkeyStatus::Conflict { .. }
        ));

        let disabled = mgr.update(None);
        assert_eq!(disabled, HotkeyStatus::Disabled);
        assert_eq!(mgr.status(), &HotkeyStatus::Disabled);

        // Suspend and resume preserve configured status and update suspended state
        let _ = mgr.update(Some(initial));
        assert!(!mgr.is_suspended());
        let _ = mgr.set_suspended(true);
        assert!(mgr.is_suspended());
        let _ = mgr.set_suspended(false);
        assert!(!mgr.is_suspended());
        drop(mgr);
    }

    #[test]
    fn rejects_windows_system_reserved_combinations() {
        assert_eq!(
            HotkeySpec::parse("Ctrl+Alt+Delete"),
            Err(HotkeyParseError::SystemReserved(
                "Ctrl+Alt+Delete".to_string()
            ))
        );
        assert_eq!(
            HotkeySpec::parse("Alt+F4"),
            Err(HotkeyParseError::SystemReserved("Alt+F4".to_string()))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+Shift+Escape"),
            Err(HotkeyParseError::SystemReserved(
                "Ctrl+Shift+Escape".to_string()
            ))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+Shift+Esc"),
            Err(HotkeyParseError::SystemReserved(
                "Ctrl+Shift+Escape".to_string()
            ))
        );
        assert_eq!(
            HotkeySpec::parse("Win+L"),
            Err(HotkeyParseError::SystemReserved("Win+L".to_string()))
        );
        assert_eq!(
            HotkeySpec::parse("Alt+Tab"),
            Err(HotkeyParseError::SystemReserved("Alt+Tab".to_string()))
        );

        // Non-reserved variants remain valid
        assert!(HotkeySpec::parse("Ctrl+Alt+Shift+F4").is_ok());
        assert!(HotkeySpec::parse("Ctrl+Alt+L").is_ok());
    }

    #[test]
    fn thread_coordination_avoids_deadlock_on_init_timeout_and_late_ready() {
        // Case 1: Caller times out and drops before worker publishes tid -> request_stop returns None
        // (so Drop does not block in join()), and late worker sees publish_ready_thread_id == false.
        let coord = ThreadCoordination::new();
        assert_eq!(coord.request_stop(), None);
        assert!(coord.stop_requested());
        assert!(
            !coord.publish_ready_thread_id(1234),
            "late worker must exit immediately when stop was already requested"
        );

        // Case 2: Worker finishes init after timeout (before Drop) -> request_stop returns Some(tid)
        // so Drop posts WM_QUIT and joins cleanly without deadlocking.
        let coord2 = ThreadCoordination::new();
        assert!(coord2.publish_ready_thread_id(5678));
        assert_eq!(coord2.request_stop(), Some(5678));
        assert!(coord2.stop_requested());
    }
}
