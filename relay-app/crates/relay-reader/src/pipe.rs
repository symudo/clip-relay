use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\ClipRelay_Reader_v1";

#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_valid_windows_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-") else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('-') || rest.ends_with('-') {
        return false;
    }
    let mut prev_dash = false;
    for b in rest.bytes() {
        if b == b'-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else if b.is_ascii_digit() {
            prev_dash = false;
        } else {
            return false;
        }
    }
    true
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn format_pipe_name_for_sid(sid: &str) -> Result<String, String> {
    if !is_valid_windows_sid(sid) {
        return Err(format!("无效的 Windows 用户 SID: {sid}"));
    }
    Ok(format!("{PIPE_NAME_PREFIX}_{sid}"))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn build_pipe_sddl(user_sid: &str) -> Result<String, String> {
    if !is_valid_windows_sid(user_sid) {
        return Err(format!("无效的 Windows 用户 SID: {user_sid}"));
    }
    Ok(format!("D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)"))
}

pub fn pipe_name() -> String {
    #[cfg(windows)]
    {
        win_security::current_user_pipe_name().unwrap_or_else(|_| PIPE_NAME_PREFIX.to_string())
    }
    #[cfg(not(windows))]
    {
        PIPE_NAME_PREFIX.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuiToHostMessage {
    DbChanged {
        db_path: String,
        revision: u64,
    },
    PushToBrowser {
        transfer_id: String,
        db_path: String,
        item_ids: Vec<String>,
        unchecked_overrides: HashMap<String, Vec<String>>,
        restore_mode: Option<String>,
        #[serde(default)]
        redacted_item_ids: Vec<String>,
    },
    Pong,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToGuiMessage {
    Hello {
        client: String,
    },
    Ping,
    PushAck {
        transfer_id: String,
        ok: bool,
        summary: String,
    },
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone)]
pub enum PipeServerEvent {
    ClientsChanged(usize),
    PushAck {
        transfer_id: String,
        ok: bool,
        summary: String,
    },
}

struct ClientSlot {
    #[cfg_attr(not(windows), allow(dead_code))]
    id: u64,
    tx: Sender<String>,
}

pub struct PipeServer {
    clients: Arc<Mutex<Vec<ClientSlot>>>,
    connected_count: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    #[cfg(windows)]
    shutdown_event: Option<Arc<win_overlapped::WinEvent>>,
    #[cfg(windows)]
    server_thread: Option<std::thread::JoinHandle<()>>,
}

impl PipeServer {
    pub fn start<F>(on_event: F) -> Self
    where
        F: Fn(PipeServerEvent) + Send + Sync + 'static,
    {
        Self::start_with_pipe_name(None, on_event)
    }

    fn start_with_pipe_name<F>(pipe_name_override: Option<String>, on_event: F) -> Self
    where
        F: Fn(PipeServerEvent) + Send + Sync + 'static,
    {
        let clients: Arc<Mutex<Vec<ClientSlot>>> = Arc::new(Mutex::new(Vec::new()));
        let connected_count = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let callback = Arc::new(on_event);

        #[cfg(windows)]
        let (shutdown_event, server_thread) = {
            if let Ok(ev) = win_overlapped::WinEvent::new_manual_reset() {
                let shutdown_ev = Arc::new(ev);
                let clients_bg = Arc::clone(&clients);
                let count_bg = Arc::clone(&connected_count);
                let stop_bg = Arc::clone(&shutdown);
                let stop_ev_bg = Arc::clone(&shutdown_ev);
                let cb_bg = Arc::clone(&callback);
                let handle = std::thread::Builder::new()
                    .name("clip-relay-reader-pipe-server".to_string())
                    .spawn(move || {
                        win_server::run_server_loop(
                            pipe_name_override,
                            clients_bg,
                            count_bg,
                            stop_bg,
                            stop_ev_bg,
                            cb_bg,
                        );
                    })
                    .ok();
                (Some(shutdown_ev), handle)
            } else {
                (None, None)
            }
        };

        #[cfg(not(windows))]
        {
            let _ = (&pipe_name_override, &callback);
        }

        Self {
            clients,
            connected_count,
            shutdown,
            #[cfg(windows)]
            shutdown_event,
            #[cfg(windows)]
            server_thread,
        }
    }

    pub fn connected_count(&self) -> usize {
        self.connected_count.load(Ordering::Relaxed)
    }

    pub fn broadcast(&self, msg: &GuiToHostMessage) -> usize {
        let Ok(mut line) = serde_json::to_string(msg) else {
            return 0;
        };
        line.push('\n');
        let mut sent = 0usize;
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain(|slot| {
                if slot.tx.send(line.clone()).is_ok() {
                    sent += 1;
                    true
                } else {
                    false
                }
            });
        }
        sent
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        {
            if let Some(ev) = &self.shutdown_event {
                ev.signal();
            }
            if let Ok(mut guard) = self.clients.lock() {
                guard.clear();
            }
            if let Some(handle) = self.server_thread.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(windows)]
mod win_security {
    use super::{build_pipe_sddl, format_pipe_name_for_sid};
    use std::ffi::{c_void, OsStr};
    #[cfg(test)]
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    #[cfg(test)]
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_INSUFFICIENT_BUFFER, HANDLE, HLOCAL,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    pub struct OwnedHandle(pub HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub struct OwnedSecurityDescriptor {
        ptr: PSECURITY_DESCRIPTOR,
    }

    impl OwnedSecurityDescriptor {
        pub fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
            self.ptr
        }

        pub fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.as_ptr(),
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe {
                    LocalFree(self.ptr as HLOCAL);
                }
            }
        }
    }

    struct OwnedLocalWideStr(*mut u16);

    impl Drop for OwnedLocalWideStr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0 as HLOCAL);
                }
            }
        }
    }

    pub fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn token_user_sid(token: HANDLE) -> Result<String, String> {
        let mut needed: u32 = 0;
        let ok = unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed) };
        if ok != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err(format!(
                "查询进程令牌用户信息长度失败 (code={})",
                unsafe { GetLastError() }
            ));
        }

        let word_len = (needed as usize + std::mem::size_of::<usize>() - 1)
            / std::mem::size_of::<usize>();
        let mut buf = vec![0usize; word_len.max(1)];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(format!(
                "获取进程令牌用户信息失败 (code={})",
                unsafe { GetLastError() }
            ));
        }

        let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut sid_ptr: *mut u16 = null_mut();
        let conv_ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_ptr) };
        if conv_ok == 0 || sid_ptr.is_null() {
            return Err(format!(
                "转换用户 SID 为字符串失败 (code={})",
                unsafe { GetLastError() }
            ));
        }
        let _sid_guard = OwnedLocalWideStr(sid_ptr);

        let mut len = 0usize;
        unsafe {
            while *sid_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_ptr, len);
            Ok(String::from_utf16_lossy(slice))
        }
    }

    pub fn current_process_user_sid() -> Result<String, String> {
        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 || token.is_null() {
            return Err(format!(
                "打开当前进程令牌失败 (code={})",
                unsafe { GetLastError() }
            ));
        }
        let token = OwnedHandle(token);
        token_user_sid(token.0)
    }

    pub fn current_user_pipe_name() -> Result<String, String> {
        let sid = current_process_user_sid()?;
        format_pipe_name_for_sid(&sid)
    }

    pub fn create_pipe_security_descriptor(
        user_sid: &str,
    ) -> Result<OwnedSecurityDescriptor, String> {
        let sddl = build_pipe_sddl(user_sid)?;
        let sddl_w = wide_null(&sddl);
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(format!(
                "构建命名管道安全描述符失败 (code={})",
                unsafe { GetLastError() }
            ));
        }
        Ok(OwnedSecurityDescriptor { ptr: sd })
    }

    pub fn verify_pipe_server_owner_handle(
        handle: HANDLE,
        expected_sid: &str,
    ) -> Result<(), String> {
        let mut server_pid: u32 = 0;
        let ok = unsafe { GetNamedPipeServerProcessId(handle, &mut server_pid) };
        if ok == 0 || server_pid == 0 {
            return Err(format!(
                "获取命名管道服务端 PID 失败 (code={})",
                unsafe { GetLastError() }
            ));
        }

        let proc_handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server_pid) };
        if proc_handle.is_null() {
            return Err(format!(
                "打开命名管道服务端进程失败 pid={server_pid} (code={})",
                unsafe { GetLastError() }
            ));
        }
        let proc_handle = OwnedHandle(proc_handle);

        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(proc_handle.0, TOKEN_QUERY, &mut token) };
        if ok == 0 || token.is_null() {
            return Err(format!(
                "打开命名管道服务端进程令牌失败 pid={server_pid} (code={})",
                unsafe { GetLastError() }
            ));
        }
        let token = OwnedHandle(token);

        let server_sid = token_user_sid(token.0)?;
        if !server_sid.eq_ignore_ascii_case(expected_sid) {
            return Err(format!(
                "命名管道服务端所有者 SID 不匹配: expected={expected_sid}, actual={server_sid}"
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn verify_pipe_server_owner(file: &File, expected_sid: &str) -> Result<(), String> {
        verify_pipe_server_owner_handle(file.as_raw_handle() as HANDLE, expected_sid)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
const PIPE_READ_CHUNK_SIZE: usize = 4096;
#[cfg_attr(not(windows), allow(dead_code))]
const PIPE_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[cfg_attr(not(windows), allow(dead_code))]
fn take_buffered_line(buf: &mut Vec<u8>, scan_from: &mut usize) -> Option<String> {
    let start = (*scan_from).min(buf.len());
    if let Some(rel_pos) = buf[start..].iter().position(|&b| b == b'\n') {
        let pos = start + rel_pos;
        let line_bytes: Vec<u8> = buf.drain(..=pos).collect();
        *scan_from = 0;
        let line = String::from_utf8(line_bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        return Some(line);
    }
    *scan_from = buf.len();
    None
}

#[cfg_attr(not(windows), allow(dead_code))]
fn append_pipe_line_chunk(
    buf: &mut Vec<u8>,
    chunk: &[u8],
    max_bytes: usize,
) -> std::io::Result<()> {
    if buf.len().saturating_add(chunk.len()) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "pipe NDJSON line exceeds maximum size",
        ));
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn finish_pipe_line_eof(buf: &mut Vec<u8>, scan_from: &mut usize) -> Option<String> {
    *scan_from = 0;
    if buf.is_empty() {
        return None;
    }
    let line_bytes = std::mem::take(buf);
    let line = String::from_utf8(line_bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    Some(line)
}

#[cfg(windows)]
mod win_overlapped {
    use super::win_security;
    use std::io;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    };

    /// Manual-reset Win32 event wrapper safe to share across threads.
    pub struct WinEvent(HANDLE);

    unsafe impl Send for WinEvent {}
    unsafe impl Sync for WinEvent {}

    impl WinEvent {
        pub fn new_manual_reset() -> io::Result<Self> {
            let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }

        pub fn handle(&self) -> HANDLE {
            self.0
        }

        pub fn signal(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        pub fn reset(&self) {
            unsafe {
                let _ = ResetEvent(self.0);
            }
        }

        /// Wait up to `timeout_ms` for this event to be signaled. Returns `true` if signaled.
        pub fn wait_timeout(&self, timeout_ms: u32) -> bool {
            unsafe { WaitForSingleObject(self.0, timeout_ms) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for WinEvent {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    /// Overlapped Win32 named pipe handle safe to share across concurrent reader and writer
    /// threads via `Arc<OwnedPipeHandle>`.
    pub struct OwnedPipeHandle {
        handle: HANDLE,
        is_server: bool,
        connected: AtomicBool,
    }

    unsafe impl Send for OwnedPipeHandle {}
    unsafe impl Sync for OwnedPipeHandle {}

    impl OwnedPipeHandle {
        pub fn new_server(handle: HANDLE) -> Self {
            Self {
                handle,
                is_server: true,
                connected: AtomicBool::new(false),
            }
        }

        pub fn new_client(handle: HANDLE) -> Self {
            Self {
                handle,
                is_server: false,
                connected: AtomicBool::new(true),
            }
        }

        pub fn mark_connected(&self) {
            self.connected.store(true, Ordering::SeqCst);
        }

        pub fn handle(&self) -> HANDLE {
            self.handle
        }
    }

    impl Drop for OwnedPipeHandle {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    if self.is_server && self.connected.load(Ordering::SeqCst) {
                        let _ = DisconnectNamedPipe(self.handle);
                    }
                    CloseHandle(self.handle);
                }
            }
        }
    }

    pub fn open_client_pipe_overlapped(pipe_name: &str) -> Result<OwnedPipeHandle, u32> {
        let name_w = win_security::wide_null(pipe_name);
        let handle = unsafe {
            CreateFileW(
                name_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(unsafe { GetLastError() });
        }
        Ok(OwnedPipeHandle::new_client(handle))
    }

    /// Cancels a specific pending overlapped operation and waits for the kernel to complete
    /// cancellation before the caller releases `overlapped` or any associated I/O buffer.
    unsafe fn cancel_and_drain(handle: HANDLE, overlapped: &OVERLAPPED) {
        let _ = CancelIoEx(handle, overlapped);
        let mut transferred: u32 = 0;
        let _ = GetOverlappedResult(handle, overlapped, &mut transferred, 1);
    }

    /// Overlapped `ConnectNamedPipe` that can be interrupted cleanly by `shutdown_event`.
    /// Returns `Ok(true)` if a client connected, `Ok(false)` if shutdown was signaled.
    pub fn connect_named_pipe_overlapped(
        handle: HANDLE,
        connect_event: &WinEvent,
        shutdown_event: &WinEvent,
    ) -> Result<bool, u32> {
        connect_event.reset();
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = connect_event.handle();

        let ok = unsafe { ConnectNamedPipe(handle, &mut overlapped) };
        if ok != 0 {
            return Ok(true);
        }

        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_CONNECTED {
            return Ok(true);
        }
        if err != ERROR_IO_PENDING {
            return Err(err);
        }

        let wait_handles = [shutdown_event.handle(), connect_event.handle()];
        let wait = unsafe {
            WaitForMultipleObjects(wait_handles.len() as u32, wait_handles.as_ptr(), 0, INFINITE)
        };
        if wait == WAIT_OBJECT_0 {
            unsafe {
                cancel_and_drain(handle, &overlapped);
            }
            return Ok(false);
        }
        if wait == WAIT_OBJECT_0 + 1 {
            let mut transferred: u32 = 0;
            let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
            if res != 0 {
                return Ok(true);
            }
            return Err(unsafe { GetLastError() });
        }

        unsafe {
            cancel_and_drain(handle, &overlapped);
        }
        Err(unsafe { GetLastError() })
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ReadOutcome {
        Bytes(usize),
        Eof,
        Cancelled,
    }

    fn is_pipe_eof_error(err: u32) -> bool {
        err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED || err == ERROR_NO_DATA
    }

    pub fn read_overlapped(
        handle: HANDLE,
        buf: &mut [u8],
        read_event: &WinEvent,
        stop_events: &[HANDLE],
    ) -> io::Result<ReadOutcome> {
        debug_assert!(stop_events.len() <= 2);
        read_event.reset();
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = read_event.handle();

        let len = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe { ReadFile(handle, buf.as_mut_ptr(), len, null_mut(), &mut overlapped) };
        if ok != 0 {
            let mut transferred: u32 = 0;
            let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
            if res != 0 {
                return if transferred == 0 {
                    Ok(ReadOutcome::Eof)
                } else {
                    Ok(ReadOutcome::Bytes(transferred as usize))
                };
            }
            let gerr = unsafe { GetLastError() };
            if is_pipe_eof_error(gerr) {
                return Ok(ReadOutcome::Eof);
            }
            return Err(io::Error::from_raw_os_error(gerr as i32));
        }

        let err = unsafe { GetLastError() };
        if is_pipe_eof_error(err) {
            return Ok(ReadOutcome::Eof);
        }
        if err != ERROR_IO_PENDING {
            return Err(io::Error::from_raw_os_error(err as i32));
        }

        let mut wait_handles = [null_mut(); 3];
        let stop_count = stop_events.len();
        for (idx, &ev) in stop_events.iter().enumerate() {
            wait_handles[idx] = ev;
        }
        wait_handles[stop_count] = read_event.handle();
        let total = (stop_count + 1) as u32;

        let wait = unsafe { WaitForMultipleObjects(total, wait_handles.as_ptr(), 0, INFINITE) };
        if wait == WAIT_OBJECT_0 + (stop_count as u32) {
            let mut transferred: u32 = 0;
            let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
            if res != 0 {
                return if transferred == 0 {
                    Ok(ReadOutcome::Eof)
                } else {
                    Ok(ReadOutcome::Bytes(transferred as usize))
                };
            }
            let gerr = unsafe { GetLastError() };
            if is_pipe_eof_error(gerr) {
                return Ok(ReadOutcome::Eof);
            }
            return Err(io::Error::from_raw_os_error(gerr as i32));
        }

        unsafe {
            cancel_and_drain(handle, &overlapped);
        }
        Ok(ReadOutcome::Cancelled)
    }

    pub fn write_all_overlapped(
        handle: HANDLE,
        mut data: &[u8],
        write_event: &WinEvent,
        stop_events: &[HANDLE],
    ) -> io::Result<()> {
        debug_assert!(stop_events.len() <= 2);
        let mut wait_handles = [null_mut(); 3];
        let stop_count = stop_events.len();
        for (idx, &ev) in stop_events.iter().enumerate() {
            wait_handles[idx] = ev;
        }
        wait_handles[stop_count] = write_event.handle();
        let total = (stop_count + 1) as u32;

        while !data.is_empty() {
            write_event.reset();
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = write_event.handle();

            let chunk_len = data.len().min(u32::MAX as usize) as u32;
            let ok = unsafe {
                WriteFile(
                    handle,
                    data.as_ptr(),
                    chunk_len,
                    null_mut(),
                    &mut overlapped,
                )
            };
            if ok != 0 {
                let mut transferred: u32 = 0;
                let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
                if res == 0 {
                    return Err(io::Error::from_raw_os_error(
                        unsafe { GetLastError() } as i32,
                    ));
                }
                if transferred == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "overlapped pipe write returned 0 bytes",
                    ));
                }
                data = &data[transferred as usize..];
                continue;
            }

            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }

            let wait = unsafe { WaitForMultipleObjects(total, wait_handles.as_ptr(), 0, INFINITE) };
            if wait == WAIT_OBJECT_0 + (stop_count as u32) {
                let mut transferred: u32 = 0;
                let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
                if res == 0 {
                    return Err(io::Error::from_raw_os_error(
                        unsafe { GetLastError() } as i32,
                    ));
                }
                if transferred == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "overlapped pipe write transferred 0 bytes",
                    ));
                }
                data = &data[transferred as usize..];
            } else {
                unsafe {
                    cancel_and_drain(handle, &overlapped);
                }
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "overlapped pipe write cancelled",
                ));
            }
        }
        Ok(())
    }

    pub struct OverlappedLineReader {
        buf: Vec<u8>,
        scan_from: usize,
        chunk: Vec<u8>,
        read_event: WinEvent,
    }

    impl OverlappedLineReader {
        pub fn new() -> io::Result<Self> {
            Ok(Self {
                buf: Vec::with_capacity(super::PIPE_READ_CHUNK_SIZE),
                scan_from: 0,
                chunk: vec![0u8; super::PIPE_READ_CHUNK_SIZE],
                read_event: WinEvent::new_manual_reset()?,
            })
        }

        pub fn read_line(
            &mut self,
            handle: HANDLE,
            stop_events: &[HANDLE],
        ) -> io::Result<Option<String>> {
            loop {
                if let Some(line) = super::take_buffered_line(&mut self.buf, &mut self.scan_from) {
                    return Ok(Some(line));
                }

                match read_overlapped(handle, &mut self.chunk, &self.read_event, stop_events)? {
                    ReadOutcome::Bytes(n) => {
                        super::append_pipe_line_chunk(
                            &mut self.buf,
                            &self.chunk[..n],
                            super::PIPE_MAX_LINE_BYTES,
                        )?;
                    }
                    ReadOutcome::Eof => {
                        return Ok(super::finish_pipe_line_eof(
                            &mut self.buf,
                            &mut self.scan_from,
                        ));
                    }
                    ReadOutcome::Cancelled => {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
mod win_server {
    use super::*;
    use crate::pipe::win_overlapped::{
        connect_named_pipe_overlapped, write_all_overlapped, OverlappedLineReader, OwnedPipeHandle,
        WinEvent,
    };
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    pub fn run_server_loop<F>(
        pipe_name_override: Option<String>,
        clients: Arc<Mutex<Vec<ClientSlot>>>,
        connected_count: Arc<AtomicUsize>,
        shutdown: Arc<AtomicBool>,
        shutdown_event: Arc<WinEvent>,
        on_event: Arc<F>,
    ) where
        F: Fn(PipeServerEvent) + Send + Sync + 'static,
    {
        let Ok(user_sid) = win_security::current_process_user_sid() else {
            return;
        };
        let scoped_name = match pipe_name_override {
            Some(custom) => custom,
            None => match format_pipe_name_for_sid(&user_sid) {
                Ok(name) => name,
                Err(_) => return,
            },
        };
        let Ok(sd) = win_security::create_pipe_security_descriptor(&user_sid) else {
            return;
        };
        let Ok(connect_event) = WinEvent::new_manual_reset() else {
            return;
        };
        let name_w = win_security::wide_null(&scoped_name);
        let sa = sd.security_attributes();
        let mut next_id = 1u64;
        let mut is_first_instance = true;
        let mut client_threads: Vec<std::thread::JoinHandle<()>> = Vec::new();

        while !shutdown.load(Ordering::SeqCst) {
            client_threads.retain(|h| !h.is_finished());

            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if is_first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let handle = unsafe {
                CreateNamedPipeW(
                    name_w.as_ptr(),
                    open_mode,
                    PIPE_TYPE_BYTE
                        | PIPE_READMODE_BYTE
                        | PIPE_WAIT
                        | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    65536,
                    65536,
                    0,
                    &sa,
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                if is_first_instance {
                    // Fail closed if another process already squatted the pipe name or ACL setup failed
                    break;
                }
                if shutdown_event.wait_timeout(500) {
                    break;
                }
                continue;
            }
            is_first_instance = false;

            let pipe = Arc::new(OwnedPipeHandle::new_server(handle));
            match connect_named_pipe_overlapped(pipe.handle(), &connect_event, &shutdown_event) {
                Ok(true) => {
                    pipe.mark_connected();
                }
                Ok(false) => {
                    // Shutdown signaled while waiting for a client
                    break;
                }
                Err(_) => {
                    continue;
                }
            }

            if shutdown.load(Ordering::SeqCst) {
                break;
            }

            let Ok(conn_stop_event) = WinEvent::new_manual_reset() else {
                continue;
            };
            let conn_stop_event = Arc::new(conn_stop_event);

            let client_id = next_id;
            next_id = next_id.wrapping_add(1);

            let (tx, rx) = mpsc::channel::<String>();
            if let Ok(mut guard) = clients.lock() {
                guard.push(ClientSlot {
                    id: client_id,
                    tx: tx.clone(),
                });
                let cnt = guard.len();
                connected_count.store(cnt, Ordering::Relaxed);
                on_event(PipeServerEvent::ClientsChanged(cnt));
            }

            // Writer thread for this client
            let pipe_w = Arc::clone(&pipe);
            let shutdown_w = Arc::clone(&shutdown);
            let shutdown_ev_w = Arc::clone(&shutdown_event);
            let conn_stop_w = Arc::clone(&conn_stop_event);
            if let Ok(writer_handle) = std::thread::Builder::new()
                .name(format!("pipe-writer-{client_id}"))
                .spawn(move || {
                    let Ok(write_event) = WinEvent::new_manual_reset() else {
                        conn_stop_w.signal();
                        return;
                    };
                    let stop_handles = [shutdown_ev_w.handle(), conn_stop_w.handle()];
                    while let Ok(line) = rx.recv() {
                        if shutdown_w.load(Ordering::SeqCst) {
                            break;
                        }
                        if write_all_overlapped(
                            pipe_w.handle(),
                            line.as_bytes(),
                            &write_event,
                            &stop_handles,
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                    conn_stop_w.signal();
                })
            {
                client_threads.push(writer_handle);
            }

            // Reader thread for this client
            let pipe_r = pipe;
            let clients_c = Arc::clone(&clients);
            let count_c = Arc::clone(&connected_count);
            let cb_c = Arc::clone(&on_event);
            let shutdown_r = Arc::clone(&shutdown);
            let shutdown_ev_r = Arc::clone(&shutdown_event);
            let conn_stop_r = conn_stop_event;
            let tx_c = tx;
            if let Ok(reader_handle) = std::thread::Builder::new()
                .name(format!("pipe-reader-{client_id}"))
                .spawn(move || {
                    if let Ok(mut reader) = OverlappedLineReader::new() {
                        let stop_handles = [shutdown_ev_r.handle(), conn_stop_r.handle()];
                        while !shutdown_r.load(Ordering::SeqCst) {
                            match reader.read_line(pipe_r.handle(), &stop_handles) {
                                Ok(Some(line)) => {
                                    let trimmed = line.trim();
                                    if trimmed.is_empty() {
                                        continue;
                                    }
                                    if let Ok(msg) =
                                        serde_json::from_str::<HostToGuiMessage>(trimmed)
                                    {
                                        match msg {
                                            HostToGuiMessage::Hello { .. } => {}
                                            HostToGuiMessage::Ping => {
                                                if let Ok(mut pong) =
                                                    serde_json::to_string(&GuiToHostMessage::Pong)
                                                {
                                                    pong.push('\n');
                                                    let _ = tx_c.send(pong);
                                                }
                                            }
                                            HostToGuiMessage::PushAck {
                                                transfer_id,
                                                ok,
                                                summary,
                                            } => {
                                                cb_c(PipeServerEvent::PushAck {
                                                    transfer_id,
                                                    ok,
                                                    summary,
                                                });
                                            }
                                        }
                                    }
                                }
                                Ok(None) | Err(_) => break,
                            }
                        }
                    }
                    conn_stop_r.signal();
                    drop(tx_c);
                    if let Ok(mut guard) = clients_c.lock() {
                        guard.retain(|s| s.id != client_id);
                        let cnt = guard.len();
                        count_c.store(cnt, Ordering::Relaxed);
                        if !shutdown_r.load(Ordering::SeqCst) {
                            cb_c(PipeServerEvent::ClientsChanged(cnt));
                        }
                    }
                })
            {
                client_threads.push(reader_handle);
            }
        }

        if let Ok(mut guard) = clients.lock() {
            guard.clear();
        }
        connected_count.store(0, Ordering::Relaxed);
        for handle in client_threads {
            let _ = handle.join();
        }
    }
}

/// Native Host 侧使用的命名管道客户端（断线自动静默重连，不影响无头直读 relay.db）
pub struct PipeClientHandle {
    out_tx: Option<Sender<String>>,
    shutdown: Arc<AtomicBool>,
    #[cfg(windows)]
    shutdown_event: Option<Arc<win_overlapped::WinEvent>>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
}

impl PipeClientHandle {
    pub fn spawn<F>(on_message: F) -> Self
    where
        F: Fn(GuiToHostMessage) + Send + Sync + 'static,
    {
        Self::spawn_with_pipe_name(None, on_message)
    }

    fn spawn_with_pipe_name<F>(pipe_name_override: Option<String>, on_message: F) -> Self
    where
        F: Fn(GuiToHostMessage) + Send + Sync + 'static,
    {
        let (out_tx, out_rx) = mpsc::channel::<String>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&shutdown);
        let cb = Arc::new(on_message);

        #[cfg(windows)]
        let (shutdown_event, worker_thread) = {
            if let Ok(ev) = win_overlapped::WinEvent::new_manual_reset() {
                let shutdown_ev = Arc::new(ev);
                let stop_ev_bg = Arc::clone(&shutdown_ev);
                let handle = std::thread::Builder::new()
                    .name("clip-relay-reader-pipe-client".to_string())
                    .spawn(move || {
                        run_client_loop(pipe_name_override, out_rx, stop_bg, stop_ev_bg, cb);
                    })
                    .ok();
                (Some(shutdown_ev), handle)
            } else {
                (None, None)
            }
        };

        #[cfg(not(windows))]
        let worker_thread = std::thread::Builder::new()
            .name("clip-relay-reader-pipe-client".to_string())
            .spawn(move || {
                run_client_loop(pipe_name_override, out_rx, stop_bg, cb);
            })
            .ok();

        Self {
            out_tx: Some(out_tx),
            shutdown,
            #[cfg(windows)]
            shutdown_event,
            worker_thread,
        }
    }

    pub fn send(&self, msg: &HostToGuiMessage) {
        if let Some(tx) = &self.out_tx {
            if let Ok(mut line) = serde_json::to_string(msg) {
                line.push('\n');
                let _ = tx.send(line);
            }
        }
    }
}

impl Drop for PipeClientHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        if let Some(ev) = &self.shutdown_event {
            ev.signal();
        }
        // Drop sender first so out_rx wakes up immediately if waiting in the client worker loop.
        self.out_tx.take();
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(windows)]
fn run_client_loop<F>(
    pipe_name_override: Option<String>,
    out_rx: mpsc::Receiver<String>,
    shutdown: Arc<AtomicBool>,
    shutdown_event: Arc<win_overlapped::WinEvent>,
    on_message: Arc<F>,
) where
    F: Fn(GuiToHostMessage) + Send + Sync + 'static,
{
    use crate::pipe::win_overlapped::{
        open_client_pipe_overlapped, write_all_overlapped, OverlappedLineReader, WinEvent,
    };
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    let Ok(expected_sid) = win_security::current_process_user_sid() else {
        return;
    };
    let target_pipe = match pipe_name_override {
        Some(custom) => custom,
        None => match format_pipe_name_for_sid(&expected_sid) {
            Ok(name) => name,
            Err(_) => return,
        },
    };

    while !shutdown.load(Ordering::SeqCst) {
        let pipe = match open_client_pipe_overlapped(&target_pipe) {
            Ok(pipe) => Arc::new(pipe),
            Err(err) => {
                // Drain any stale outbound messages while disconnected
                while out_rx.try_recv().is_ok() {}
                let delay_ms = if err == ERROR_PIPE_BUSY { 50 } else { 1500 };
                if shutdown_event.wait_timeout(delay_ms) {
                    break;
                }
                continue;
            }
        };

        if win_security::verify_pipe_server_owner_handle(pipe.handle(), &expected_sid).is_err() {
            drop(pipe);
            while out_rx.try_recv().is_ok() {}
            if shutdown_event.wait_timeout(1500) {
                break;
            }
            continue;
        }

        let Ok(conn_stop_event) = WinEvent::new_manual_reset() else {
            drop(pipe);
            if shutdown_event.wait_timeout(1500) {
                break;
            }
            continue;
        };
        let conn_stop_event = Arc::new(conn_stop_event);

        let Ok(write_event) = WinEvent::new_manual_reset() else {
            drop(pipe);
            if shutdown_event.wait_timeout(1500) {
                break;
            }
            continue;
        };

        let stop_handles = [shutdown_event.handle(), conn_stop_event.handle()];
        if let Ok(mut hello) = serde_json::to_string(&HostToGuiMessage::Hello {
            client: format!("native-host-{}", std::process::id()),
        }) {
            hello.push('\n');
            if write_all_overlapped(pipe.handle(), hello.as_bytes(), &write_event, &stop_handles)
                .is_err()
            {
                drop(pipe);
                if shutdown.load(Ordering::SeqCst) || shutdown_event.wait_timeout(1500) {
                    break;
                }
                continue;
            }
        }

        let disconnected = Arc::new(AtomicBool::new(false));
        let disc_r = Arc::clone(&disconnected);
        let cb_r = Arc::clone(&on_message);
        let pipe_r = Arc::clone(&pipe);
        let shutdown_r = Arc::clone(&shutdown);
        let shutdown_ev_r = Arc::clone(&shutdown_event);
        let conn_stop_r = Arc::clone(&conn_stop_event);
        let reader_thread = std::thread::spawn(move || {
            if let Ok(mut reader) = OverlappedLineReader::new() {
                let stop_handles = [shutdown_ev_r.handle(), conn_stop_r.handle()];
                while !shutdown_r.load(Ordering::SeqCst) {
                    match reader.read_line(pipe_r.handle(), &stop_handles) {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(msg) = serde_json::from_str::<GuiToHostMessage>(trimmed) {
                                cb_r(msg);
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            disc_r.store(true, Ordering::SeqCst);
            conn_stop_r.signal();
        });

        while !shutdown.load(Ordering::SeqCst) && !disconnected.load(Ordering::SeqCst) {
            match out_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(line) => {
                    if write_all_overlapped(
                        pipe.handle(),
                        line.as_bytes(),
                        &write_event,
                        &stop_handles,
                    )
                    .is_err()
                    {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    shutdown.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }

        conn_stop_event.signal();
        let _ = reader_thread.join();
        drop(pipe);
    }
}

#[cfg(not(windows))]
fn run_client_loop<F>(
    _pipe_name_override: Option<String>,
    _out_rx: mpsc::Receiver<String>,
    _shutdown: Arc<AtomicBool>,
    _on_message: Arc<F>,
) where
    F: Fn(GuiToHostMessage) + Send + Sync + 'static,
{
    // Windows named pipes are not used on non-Windows targets.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sid_scoped_pipe_name_and_protected_sddl() {
        let sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        let name = format_pipe_name_for_sid(sid).expect("valid sid");
        assert_eq!(
            name,
            r"\\.\pipe\ClipRelay_Reader_v1_S-1-5-21-3623811015-3361044348-30300820-1013"
        );
        let sddl = build_pipe_sddl(sid).expect("valid sddl");
        assert_eq!(
            sddl,
            "D:P(A;;GA;;;S-1-5-21-3623811015-3361044348-30300820-1013)(A;;GA;;;SY)"
        );
    }

    #[test]
    fn rejects_invalid_or_injected_sids() {
        for bad in [
            "",
            "S-",
            "S--1-5-18",
            "S-1-5-18-",
            "WD",
            "S-1-5-18)(A;;GA;;;WD",
            "S-1-5-21-abc",
        ] {
            assert!(
                format_pipe_name_for_sid(bad).is_err(),
                "expected invalid SID to be rejected for pipe name: {bad:?}"
            );
            assert!(
                build_pipe_sddl(bad).is_err(),
                "expected invalid SID to be rejected for SDDL: {bad:?}"
            );
        }
    }

    #[test]
    fn pipe_line_framing_handles_chunks_multiline_crlf_eof_utf8_and_limits() {
        // Multi-chunk single line
        let mut buf = Vec::new();
        let mut scan_from = 0usize;
        assert_eq!(take_buffered_line(&mut buf, &mut scan_from), None);
        assert_eq!(scan_from, 0);
        append_pipe_line_chunk(&mut buf, b"{\"type\":", 1024).unwrap();
        assert_eq!(take_buffered_line(&mut buf, &mut scan_from), None);
        assert_eq!(scan_from, 8);
        append_pipe_line_chunk(&mut buf, b"\"pong\"}\n", 1024).unwrap();
        assert_eq!(
            take_buffered_line(&mut buf, &mut scan_from),
            Some("{\"type\":\"pong\"}\n".to_string())
        );
        assert_eq!(scan_from, 0);
        assert!(buf.is_empty());

        // Multi-line carryover in a single chunk resets scan_from to 0 after each drain
        append_pipe_line_chunk(&mut buf, b"one\ntwo\r\nthree", 1024).unwrap();
        assert_eq!(
            take_buffered_line(&mut buf, &mut scan_from),
            Some("one\n".to_string())
        );
        assert_eq!(scan_from, 0);
        let second = take_buffered_line(&mut buf, &mut scan_from).expect("second line");
        assert_eq!(second, "two\r\n");
        assert_eq!(second.trim(), "two");
        assert_eq!(scan_from, 0);
        assert_eq!(take_buffered_line(&mut buf, &mut scan_from), None);
        assert_eq!(scan_from, 5);

        // EOF without newline returns leftover bytes and resets scan_from to 0
        assert_eq!(
            finish_pipe_line_eof(&mut buf, &mut scan_from),
            Some("three".to_string())
        );
        assert_eq!(scan_from, 0);
        assert!(buf.is_empty());
        assert_eq!(finish_pipe_line_eof(&mut buf, &mut scan_from), None);
        assert_eq!(scan_from, 0);

        // Invalid UTF-8 is decoded lossily (both newline-terminated and EOF)
        append_pipe_line_chunk(&mut buf, &[b'x', 0xff, b'\n', b'y', 0xfe], 1024).unwrap();
        assert_eq!(
            take_buffered_line(&mut buf, &mut scan_from),
            Some("x\u{FFFD}\n".to_string())
        );
        assert_eq!(take_buffered_line(&mut buf, &mut scan_from), None);
        assert_eq!(scan_from, 2);
        assert_eq!(
            finish_pipe_line_eof(&mut buf, &mut scan_from),
            Some("y\u{FFFD}".to_string())
        );
        assert_eq!(scan_from, 0);

        // Size limit: exact cap succeeds; cap + 1 returns InvalidData
        append_pipe_line_chunk(&mut buf, b"1234", 8).unwrap();
        assert_eq!(take_buffered_line(&mut buf, &mut scan_from), None);
        assert_eq!(scan_from, 4);
        let err = append_pipe_line_chunk(&mut buf, b"56789", 8).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(err.to_string(), "pipe NDJSON line exceeds maximum size");
        // Buffer and scan_from remain intact after rejected append
        assert_eq!(buf, b"1234");
        assert_eq!(scan_from, 4);
        append_pipe_line_chunk(&mut buf, b"567\n", 8).unwrap();
        assert_eq!(
            take_buffered_line(&mut buf, &mut scan_from),
            Some("1234567\n".to_string())
        );
        assert_eq!(scan_from, 0);
    }

    #[test]
    fn pipe_line_framing_advances_scan_cursor_linearly_on_multi_megabyte_payload() {
        let payload_len = 4 * 1024 * 1024;
        let mut payload = vec![b'a'; payload_len];
        payload.push(b'\n');

        let mut buf = Vec::with_capacity(PIPE_READ_CHUNK_SIZE);
        let mut scan_from = 0usize;
        let mut result = None;

        for chunk in payload.chunks(PIPE_READ_CHUNK_SIZE) {
            append_pipe_line_chunk(&mut buf, chunk, PIPE_MAX_LINE_BYTES)
                .expect("chunk within 16 MiB limit");
            if let Some(line) = take_buffered_line(&mut buf, &mut scan_from) {
                result = Some(line);
                break;
            }
            // Cursor must advance to the end of the buffer so prior bytes are never rescanned.
            assert_eq!(scan_from, buf.len());
        }

        let line = result.expect("expected completed multi-megabyte line");
        assert_eq!(scan_from, 0);
        assert!(buf.is_empty());
        assert_eq!(line.len(), payload_len + 1);
        assert_eq!(line.as_bytes()[payload_len], b'\n');
        assert!(line.as_bytes()[..payload_len].iter().all(|&b| b == b'a'));
    }

    #[cfg(windows)]
    #[test]
    fn windows_pipe_dacl_first_instance_and_owner_sid_verification() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
        };
        use windows_sys::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        };

        let sid = win_security::current_process_user_sid().expect("current user SID");
        assert!(is_valid_windows_sid(&sid));
        let sd = win_security::create_pipe_security_descriptor(&sid).expect("create DACL");
        let sa = sd.security_attributes();

        let unique_pipe = format!(
            r"\\.\pipe\ClipRelay_Reader_Test_{}_{}",
            std::process::id(),
            sid
        );
        let name_w = win_security::wide_null(&unique_pipe);

        let handle1 = unsafe {
            CreateNamedPipeW(
                name_w.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                &sa,
            )
        };
        assert_ne!(handle1, INVALID_HANDLE_VALUE);
        assert!(!handle1.is_null());

        // Attempting to create a second first-instance pipe with the same name must fail closed.
        let handle_dup = unsafe {
            CreateNamedPipeW(
                name_w.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                &sa,
            )
        };
        assert!(handle_dup == INVALID_HANDLE_VALUE || handle_dup.is_null());

        // Connect as same-user client and verify owner SID check succeeds for current user and rejects mismatch.
        let server_handle_raw = handle1 as usize;
        let server_thread = std::thread::spawn(move || {
            let h = server_handle_raw as windows_sys::Win32::Foundation::HANDLE;
            unsafe {
                let _ = ConnectNamedPipe(h, std::ptr::null_mut());
            }
        });

        let client_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&unique_pipe)
            .expect("same-user client should open DACL-protected pipe");

        win_security::verify_pipe_server_owner(&client_file, &sid)
            .expect("server owner SID should match current user SID");
        assert!(
            win_security::verify_pipe_server_owner(&client_file, "S-1-5-18").is_err(),
            "mismatched expected SID must be rejected"
        );

        drop(client_file);
        let _ = server_thread.join();
        unsafe {
            CloseHandle(handle1);
        }
    }

    #[cfg(windows)]
    fn unique_test_pipe_name(label: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let sid = win_security::current_process_user_sid().expect("current user SID");
        format!(
            r"\\.\pipe\ClipRelay_Reader_OverlappedTest_{}_{}_{}_{}",
            label,
            std::process::id(),
            seq,
            sid
        )
    }

    #[cfg(windows)]
    fn wait_for_client_count(server: &PipeServer, expected: usize, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if server.connected_count() == expected {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!(
            "timed out waiting for server.connected_count() == {expected} (actual={})",
            server.connected_count()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_full_duplex_concurrent_messaging() {
        use std::time::{Duration, Instant};

        let test_pipe = unique_test_pipe_name("duplex");
        let (server_ev_tx, server_ev_rx) = mpsc::channel::<PipeServerEvent>();
        let server = PipeServer::start_with_pipe_name(Some(test_pipe.clone()), move |ev| {
            let _ = server_ev_tx.send(ev);
        });
        // Give the server thread a brief moment to create the first pipe instance.
        std::thread::sleep(Duration::from_millis(30));

        let (client_msg_tx, client_msg_rx) = mpsc::channel::<GuiToHostMessage>();
        let client = PipeClientHandle::spawn_with_pipe_name(Some(test_pipe), move |msg| {
            let _ = client_msg_tx.send(msg);
        });

        wait_for_client_count(&server, 1, Duration::from_secs(2));

        let start = Instant::now();
        // Send messages concurrently in both directions while both sides hold active readers.
        let mut overrides = HashMap::new();
        overrides.insert("item-1".to_string(), vec!["secret.env".to_string()]);
        assert_eq!(
            server.broadcast(&GuiToHostMessage::DbChanged {
                db_path: r"C:\relay\relay.db".to_string(),
                revision: 42,
            }),
            1
        );
        client.send(&HostToGuiMessage::Ping);
        assert_eq!(
            server.broadcast(&GuiToHostMessage::PushToBrowser {
                transfer_id: "tx-duplex-1".to_string(),
                db_path: r"C:\relay\relay.db".to_string(),
                item_ids: vec!["item-1".to_string(), "item-2".to_string()],
                unchecked_overrides: overrides,
                restore_mode: Some("bundle".to_string()),
                redacted_item_ids: Vec::new(),
            }),
            1
        );
        client.send(&HostToGuiMessage::PushAck {
            transfer_id: "tx-duplex-1".to_string(),
            ok: true,
            summary: "delivered".to_string(),
        });

        let deadline = start + Duration::from_secs(2);
        let mut got_db_changed = false;
        let mut got_push_to_browser = false;
        let mut got_pong = false;
        while !(got_db_changed && got_push_to_browser && got_pong) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for GuiToHostMessage: db_changed={got_db_changed}, push={got_push_to_browser}, pong={got_pong}"
            );
            match client_msg_rx.recv_timeout(remaining) {
                Ok(GuiToHostMessage::DbChanged { db_path, revision }) => {
                    assert_eq!(db_path, r"C:\relay\relay.db");
                    assert_eq!(revision, 42);
                    got_db_changed = true;
                }
                Ok(GuiToHostMessage::PushToBrowser {
                    transfer_id,
                    item_ids,
                    restore_mode,
                    ..
                }) => {
                    assert_eq!(transfer_id, "tx-duplex-1");
                    assert_eq!(item_ids, vec!["item-1", "item-2"]);
                    assert_eq!(restore_mode.as_deref(), Some("bundle"));
                    got_push_to_browser = true;
                }
                Ok(GuiToHostMessage::Pong) => {
                    got_pong = true;
                }
                Err(err) => panic!("error receiving GuiToHostMessage: {err}"),
            }
        }

        let mut got_push_ack = false;
        while !got_push_ack {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for PushAck on PipeServer"
            );
            match server_ev_rx.recv_timeout(remaining) {
                Ok(PipeServerEvent::PushAck {
                    transfer_id,
                    ok,
                    summary,
                }) => {
                    assert_eq!(transfer_id, "tx-duplex-1");
                    assert!(ok);
                    assert_eq!(summary, "delivered");
                    got_push_ack = true;
                }
                Ok(PipeServerEvent::ClientsChanged(_)) => {}
                Err(err) => panic!("error receiving PipeServerEvent: {err}"),
            }
        }

        assert!(
            start.elapsed() < Duration::from_secs(2),
            "full-duplex exchange exceeded 2s budget: {:?}",
            start.elapsed()
        );

        drop(client);
        drop(server);
    }

    #[cfg(windows)]
    #[test]
    fn windows_client_shutdown_while_server_idle() {
        use std::time::{Duration, Instant};

        let test_pipe = unique_test_pipe_name("client_shutdown");
        let server = PipeServer::start_with_pipe_name(Some(test_pipe.clone()), |_| {});
        std::thread::sleep(Duration::from_millis(30));

        let client = PipeClientHandle::spawn_with_pipe_name(Some(test_pipe), |_| {});
        wait_for_client_count(&server, 1, Duration::from_secs(2));
        // Allow client reader_thread to enter overlapped ReadFile while server remains idle.
        std::thread::sleep(Duration::from_millis(20));

        // Server stays open and idle; dropping PipeClientHandle must cancel the pending
        // overlapped ReadFile and join both reader and worker threads within 250 ms.
        let t0 = Instant::now();
        drop(client);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(250),
            "PipeClientHandle::drop took too long while server idle: {elapsed:?}"
        );

        wait_for_client_count(&server, 0, Duration::from_secs(1));
        drop(server);
    }

    #[cfg(windows)]
    #[test]
    fn windows_server_shutdown_with_connected_client_and_pending_accept() {
        use std::time::{Duration, Instant};

        let test_pipe = unique_test_pipe_name("server_shutdown");
        let server = PipeServer::start_with_pipe_name(Some(test_pipe.clone()), |_| {});
        std::thread::sleep(Duration::from_millis(30));

        let client = PipeClientHandle::spawn_with_pipe_name(Some(test_pipe), |_| {});
        wait_for_client_count(&server, 1, Duration::from_secs(2));
        // Allow server accept loop to enter overlapped ConnectNamedPipe for the next instance.
        std::thread::sleep(Duration::from_millis(30));

        let t0 = Instant::now();
        drop(server);
        let server_elapsed = t0.elapsed();
        assert!(
            server_elapsed < Duration::from_millis(250),
            "PipeServer::drop took too long with connected client + pending accept: {server_elapsed:?}"
        );

        let t1 = Instant::now();
        drop(client);
        let client_elapsed = t1.elapsed();
        assert!(
            client_elapsed < Duration::from_millis(250),
            "PipeClientHandle::drop took too long after server shutdown: {client_elapsed:?}"
        );
    }
}
