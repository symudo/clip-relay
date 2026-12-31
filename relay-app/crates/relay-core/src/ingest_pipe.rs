use crate::protocol::{normalize_rel_path, ZipBuildEntry};
use crate::register::config_dir;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const INGEST_PIPE_PREFIX: &str = r"\\.\pipe\ClipRelay_Ingest_v1";
pub const INGEST_PROTOCOL_VERSION: u32 = 1;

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
pub fn format_ingest_pipe_name_for_sid(sid: &str) -> Result<String, String> {
    if !is_valid_windows_sid(sid) {
        return Err(format!("无效的 Windows 用户 SID: {sid}"));
    }
    Ok(format!("{INGEST_PIPE_PREFIX}_{sid}"))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn build_ingest_pipe_sddl(user_sid: &str) -> Result<String, String> {
    if !is_valid_windows_sid(user_sid) {
        return Err(format!("无效的 Windows 用户 SID: {user_sid}"));
    }
    Ok(format!("D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)"))
}

pub fn ingest_pipe_name() -> String {
    #[cfg(windows)]
    {
        win_pipe::current_user_ingest_pipe_name()
            .unwrap_or_else(|_| INGEST_PIPE_PREFIX.to_string())
    }
    #[cfg(not(windows))]
    {
        INGEST_PIPE_PREFIX.to_string()
    }
}

pub fn ingest_endpoint_path() -> PathBuf {
    config_dir().join("ingest-endpoint.json")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IngestEndpointInfo {
    pub protocol_version: u32,
    pub pipe_name: String,
    pub exe_path: String,
    pub pid: u32,
}

impl IngestEndpointInfo {
    pub fn current_process(pipe_name: String) -> Self {
        let exe_path = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        Self {
            protocol_version: INGEST_PROTOCOL_VERSION,
            pipe_name,
            exe_path,
            pid: std::process::id(),
        }
    }

    pub fn write_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建端点配置目录失败 {}: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化端点信息失败: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &json).map_err(|e| format!("写入临时端点文件失败: {e}"))?;
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(path, &json).map_err(|e| format!("写入端点文件失败: {e}"))?;
        }
        Ok(())
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestPipeEntry {
    pub relative_path: String,
    #[serde(default)]
    pub content_utf8: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "camelCase")]
pub enum IngestPipeRequest {
    Ping,
    IngestPaths {
        paths: Vec<String>,
        #[serde(default, rename = "dirtyOverrides")]
        dirty_overrides: HashMap<String, String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        source: Option<String>,
    },
    IngestText {
        text: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        source: Option<String>,
    },
    IngestEntries {
        title: String,
        entries: Vec<IngestPipeEntry>,
        #[serde(default)]
        source: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestPipeResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_tokens: Option<usize>,
}

impl IngestPipeResponse {
    pub fn pong() -> Self {
        Self {
            ok: true,
            error: None,
            protocol_version: Some(INGEST_PROTOCOL_VERSION),
            pid: Some(std::process::id()),
            item_id: None,
            title: None,
            file_count: None,
            total_bytes: None,
            estimated_tokens: None,
        }
    }

    pub fn stored(
        item_id: String,
        title: String,
        file_count: usize,
        total_bytes: usize,
        estimated_tokens: usize,
    ) -> Self {
        Self {
            ok: true,
            error: None,
            protocol_version: Some(INGEST_PROTOCOL_VERSION),
            pid: Some(std::process::id()),
            item_id: Some(item_id),
            title: Some(title),
            file_count: Some(file_count),
            total_bytes: Some(total_bytes),
            estimated_tokens: Some(estimated_tokens),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            protocol_version: Some(INGEST_PROTOCOL_VERSION),
            pid: Some(std::process::id()),
            item_id: None,
            title: None,
            file_count: None,
            total_bytes: None,
            estimated_tokens: None,
        }
    }
}

/// Decode pipe entries (UTF-8 text or Base64 binary) into normalized `ZipBuildEntry` values.
pub fn decode_pipe_entries(entries: Vec<IngestPipeEntry>) -> Result<Vec<ZipBuildEntry>, String> {
    let mut out = Vec::with_capacity(entries.len());
    for ent in entries {
        let clean = normalize_rel_path(&ent.relative_path);
        if clean.is_empty() {
            continue;
        }
        let bytes = if let Some(b64) = ent.content_base64 {
            BASE64
                .decode(b64.as_bytes())
                .map_err(|e| format!("条目 {clean} Base64 解码失败: {e}"))?
        } else if let Some(text) = ent.content_utf8 {
            text.into_bytes()
        } else {
            Vec::new()
        };
        out.push(ZipBuildEntry {
            relative_path: clean,
            bytes,
        });
    }
    if out.is_empty() {
        return Err("直推条目列表为空".to_string());
    }
    Ok(out)
}

/// Normalize a filesystem path key for case-insensitive dirty-buffer override lookups on Windows.
pub fn normalize_fs_lookup_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        raw.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw
    }
}

pub struct IngestPipeServer {
    shutdown: Arc<AtomicBool>,
    #[cfg(windows)]
    shutdown_event: Option<Arc<win_pipe::WinEvent>>,
    #[cfg(windows)]
    server_thread: Option<std::thread::JoinHandle<()>>,
}

impl IngestPipeServer {
    pub fn start<F>(handler: F) -> Self
    where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
    {
        Self::start_with_options(None, true, handler)
    }

    fn start_with_options<F>(
        pipe_name_override: Option<String>,
        publish_endpoint: bool,
        handler: F,
    ) -> Self
    where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
    {
        let shutdown = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);

        #[cfg(windows)]
        let (shutdown_event, server_thread) = {
            if let Ok(ev) = win_pipe::WinEvent::new_manual_reset() {
                let shutdown_ev = Arc::new(ev);
                let stop_bg = Arc::clone(&shutdown);
                let stop_ev_bg = Arc::clone(&shutdown_ev);
                let handle = std::thread::Builder::new()
                    .name("clip-relay-ingest-pipe".to_string())
                    .spawn(move || {
                        win_pipe::run_server_loop(
                            pipe_name_override,
                            publish_endpoint,
                            stop_bg,
                            stop_ev_bg,
                            handler,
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
            let _ = (&pipe_name_override, &publish_endpoint, &handler);
        }

        Self {
            shutdown,
            #[cfg(windows)]
            shutdown_event,
            #[cfg(windows)]
            server_thread,
        }
    }
}

impl Drop for IngestPipeServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        {
            if let Some(ev) = &self.shutdown_event {
                ev.signal();
            }
            if let Some(handle) = self.server_thread.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
const READ_CHUNK_SIZE: usize = 8192;
/// Cap a single IDE direct-push JSON request line to 64 MiB (dirty overrides / stack entries).
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_REQUEST_LINE_BYTES: usize = 64 * 1024 * 1024;

#[cfg_attr(not(windows), allow(dead_code))]
fn append_request_line_chunk(
    buf: &mut Vec<u8>,
    chunk: &[u8],
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    if buf.len().saturating_add(chunk.len()) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "直推请求超过最大体积上限 (64 MiB)",
        ));
    }
    if let Some(rel_pos) = chunk.iter().position(|&b| b == b'\n') {
        buf.extend_from_slice(&chunk[..rel_pos]);
        return Ok(Some(String::from_utf8_lossy(buf).into_owned()));
    }
    buf.extend_from_slice(chunk);
    Ok(None)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn finish_request_line_eof(buf: &[u8]) -> Option<String> {
    if buf.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(buf).into_owned())
    }
}

#[cfg(windows)]
mod win_pipe {
    use super::*;
    use std::ffi::{c_void, OsStr};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_BROKEN_PIPE, ERROR_INSUFFICIENT_BUFFER,
        ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE,
        HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent,
        WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    };

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);
    impl OwnedSecurityDescriptor {
        fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0,
                bInheritHandle: 0,
            }
        }
    }
    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0 as HLOCAL);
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

    pub struct WinEvent(HANDLE);
    unsafe impl Send for WinEvent {}
    unsafe impl Sync for WinEvent {}

    impl WinEvent {
        pub fn new_manual_reset() -> io::Result<Self> {
            let h = unsafe { CreateEventW(null(), 1, 0, null()) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(h))
        }

        fn handle(&self) -> HANDLE {
            self.0
        }

        pub fn signal(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        fn reset(&self) {
            unsafe {
                let _ = ResetEvent(self.0);
            }
        }

        fn wait_timeout(&self, timeout_ms: u32) -> bool {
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

    struct ServerPipeHandle {
        handle: HANDLE,
        connected: bool,
    }
    unsafe impl Send for ServerPipeHandle {}

    impl Drop for ServerPipeHandle {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    if self.connected {
                        let _ = FlushFileBuffers(self.handle);
                        let _ = DisconnectNamedPipe(self.handle);
                    }
                    CloseHandle(self.handle);
                }
            }
        }
    }

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn current_process_user_sid() -> Result<String, String> {
        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if ok == 0 || token.is_null() {
            return Err(format!("OpenProcessToken failed ({})", unsafe {
                GetLastError()
            }));
        }
        let token = OwnedHandle(token);

        let mut needed: u32 = 0;
        let ok = unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed) };
        if ok != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err("GetTokenInformation size query failed".to_string());
        }
        let words = needed as usize / std::mem::size_of::<usize>() + 1;
        let mut buf = vec![0usize; words];
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err("GetTokenInformation failed".to_string());
        }
        let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut sid_ptr: *mut u16 = null_mut();
        let ok = unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_ptr) };
        if ok == 0 || sid_ptr.is_null() {
            return Err("ConvertSidToStringSidW failed".to_string());
        }
        let _guard = OwnedLocalWideStr(sid_ptr);
        let mut len = 0usize;
        unsafe {
            while *sid_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_ptr, len);
            Ok(String::from_utf16_lossy(slice))
        }
    }

    pub fn current_user_ingest_pipe_name() -> Result<String, String> {
        let sid = current_process_user_sid()?;
        format_ingest_pipe_name_for_sid(&sid)
    }

    fn create_pipe_sd(user_sid: &str) -> Result<OwnedSecurityDescriptor, String> {
        let sddl = build_ingest_pipe_sddl(user_sid)?;
        let wide = wide_null(&sddl);
        let mut sd_ptr: PSECURITY_DESCRIPTOR = null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd_ptr,
                null_mut(),
            )
        };
        if ok == 0 || sd_ptr.is_null() {
            return Err("ConvertStringSecurityDescriptorToSecurityDescriptorW failed".to_string());
        }
        Ok(OwnedSecurityDescriptor(sd_ptr))
    }

    unsafe fn cancel_and_drain(handle: HANDLE, overlapped: &OVERLAPPED) {
        let _ = CancelIoEx(handle, overlapped);
        let mut transferred: u32 = 0;
        let _ = GetOverlappedResult(handle, overlapped, &mut transferred, 1);
    }

    fn connect_overlapped(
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

    fn is_eof(err: u32) -> bool {
        err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED || err == ERROR_NO_DATA
    }

    fn read_line_overlapped(
        handle: HANDLE,
        read_event: &WinEvent,
        shutdown_event: &WinEvent,
    ) -> io::Result<Option<String>> {
        let mut buf: Vec<u8> = Vec::with_capacity(READ_CHUNK_SIZE);
        let mut chunk = vec![0u8; READ_CHUNK_SIZE];
        let wait_handles = [shutdown_event.handle(), read_event.handle()];

        loop {
            read_event.reset();
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = read_event.handle();
            let ok = unsafe {
                ReadFile(
                    handle,
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    null_mut(),
                    &mut overlapped,
                )
            };

            let n = if ok != 0 {
                let mut transferred: u32 = 0;
                let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
                if res == 0 {
                    let gerr = unsafe { GetLastError() };
                    if is_eof(gerr) {
                        0
                    } else {
                        return Err(io::Error::from_raw_os_error(gerr as i32));
                    }
                } else {
                    transferred as usize
                }
            } else {
                let err = unsafe { GetLastError() };
                if is_eof(err) {
                    0
                } else if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                } else {
                    let wait = unsafe { WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, INFINITE) };
                    if wait == WAIT_OBJECT_0 + 1 {
                        let mut transferred: u32 = 0;
                        let res =
                            unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) };
                        if res == 0 {
                            let gerr = unsafe { GetLastError() };
                            if is_eof(gerr) {
                                0
                            } else {
                                return Err(io::Error::from_raw_os_error(gerr as i32));
                            }
                        } else {
                            transferred as usize
                        }
                    } else {
                        unsafe {
                            cancel_and_drain(handle, &overlapped);
                        }
                        return Ok(None);
                    }
                }
            };

            if n == 0 {
                return Ok(finish_request_line_eof(&buf));
            }
            if let Some(line) =
                append_request_line_chunk(&mut buf, &chunk[..n], MAX_REQUEST_LINE_BYTES)?
            {
                return Ok(Some(line));
            }
        }
    }

    fn write_all_overlapped(
        handle: HANDLE,
        mut data: &[u8],
        write_event: &WinEvent,
        shutdown_event: &WinEvent,
    ) -> io::Result<()> {
        let wait_handles = [shutdown_event.handle(), write_event.handle()];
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
            let transferred = if ok != 0 {
                let mut tr: u32 = 0;
                let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut tr, 1) };
                if res == 0 {
                    return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
                }
                tr as usize
            } else {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                let wait = unsafe { WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, INFINITE) };
                if wait == WAIT_OBJECT_0 + 1 {
                    let mut tr: u32 = 0;
                    let res = unsafe { GetOverlappedResult(handle, &overlapped, &mut tr, 1) };
                    if res == 0 {
                        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
                    }
                    tr as usize
                } else {
                    unsafe {
                        cancel_and_drain(handle, &overlapped);
                    }
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "write cancelled"));
                }
            };
            if transferred == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "zero write"));
            }
            data = &data[transferred..];
        }
        Ok(())
    }

    pub fn run_server_loop<F>(
        pipe_name_override: Option<String>,
        publish_endpoint: bool,
        shutdown: Arc<AtomicBool>,
        shutdown_event: Arc<WinEvent>,
        handler: Arc<F>,
    ) where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
    {
        let Ok(user_sid) = current_process_user_sid() else {
            return;
        };
        let scoped_name = match pipe_name_override {
            Some(custom) => custom,
            None => match format_ingest_pipe_name_for_sid(&user_sid) {
                Ok(n) => n,
                Err(_) => return,
            },
        };
        let Ok(sd) = create_pipe_sd(&user_sid) else {
            return;
        };
        let Ok(connect_event) = WinEvent::new_manual_reset() else {
            return;
        };
        let name_w = wide_null(&scoped_name);
        let sa = sd.security_attributes();

        let mut is_first_instance = true;
        let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();

        while !shutdown.load(Ordering::SeqCst) {
            workers.retain(|h| !h.is_finished());

            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if is_first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let raw_handle = unsafe {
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
            if raw_handle == INVALID_HANDLE_VALUE || raw_handle.is_null() {
                if is_first_instance {
                    break;
                }
                if shutdown_event.wait_timeout(300) {
                    break;
                }
                continue;
            }
            if is_first_instance {
                is_first_instance = false;
                if publish_endpoint {
                    let info = IngestEndpointInfo::current_process(scoped_name.clone());
                    let _ = info.write_to(&ingest_endpoint_path());
                }
            }

            let mut pipe = ServerPipeHandle {
                handle: raw_handle,
                connected: false,
            };
            match connect_overlapped(pipe.handle, &connect_event, &shutdown_event) {
                Ok(true) => {
                    pipe.connected = true;
                }
                Ok(false) => break,
                Err(_) => continue,
            }

            if shutdown.load(Ordering::SeqCst) {
                break;
            }

            let h_fn = Arc::clone(&handler);
            let stop_ev = Arc::clone(&shutdown_event);
            if let Ok(jh) = std::thread::Builder::new()
                .name("clip-relay-ingest-worker".to_string())
                .spawn(move || {
                    let Ok(read_ev) = WinEvent::new_manual_reset() else {
                        return;
                    };
                    let Ok(write_ev) = WinEvent::new_manual_reset() else {
                        return;
                    };
                    let response = match read_line_overlapped(pipe.handle, &read_ev, &stop_ev) {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                IngestPipeResponse::err("空的直推请求")
                            } else {
                                match serde_json::from_str::<IngestPipeRequest>(trimmed) {
                                    Ok(IngestPipeRequest::Ping) => IngestPipeResponse::pong(),
                                    Ok(req) => h_fn(req),
                                    Err(e) => IngestPipeResponse::err(format!("直推协议解析失败: {e}")),
                                }
                            }
                        }
                        Ok(None) => return,
                        Err(e) => IngestPipeResponse::err(format!("读取直推请求失败: {e}")),
                    };
                    if let Ok(mut out) = serde_json::to_string(&response) {
                        out.push('\n');
                        let _ = write_all_overlapped(pipe.handle, out.as_bytes(), &write_ev, &stop_ev);
                    }
                    drop(pipe);
                })
            {
                workers.push(jh);
            }
        }

        for jh in workers {
            let _ = jh.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sid_pipe_and_sddl_safely() {
        let sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        assert!(is_valid_windows_sid(sid));
        assert_eq!(
            format_ingest_pipe_name_for_sid(sid).unwrap(),
            format!(r"\\.\pipe\ClipRelay_Ingest_v1_{sid}")
        );
        assert_eq!(
            build_ingest_pipe_sddl(sid).unwrap(),
            format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
        );
        assert!(!is_valid_windows_sid("S-1-5)(A;;GA;;;WD"));
        assert!(format_ingest_pipe_name_for_sid("bad").is_err());
    }

    #[test]
    fn roundtrips_endpoint_info_and_requests() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("ingest-endpoint.json");
        let info = IngestEndpointInfo {
            protocol_version: INGEST_PROTOCOL_VERSION,
            pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
            exe_path: r"C:\Apps\clip-relay.exe".to_string(),
            pid: 4242,
        };
        info.write_to(&path).expect("write endpoint");
        let loaded = IngestEndpointInfo::load_from(&path).expect("load endpoint");
        assert_eq!(loaded, info);

        let raw_req = r#"{"method":"ingestText","text":"fn main() {}","title":"main.rs","source":"vscode"}"#;
        let parsed: IngestPipeRequest = serde_json::from_str(raw_req).expect("parse req");
        match parsed {
            IngestPipeRequest::IngestText { text, title, source } => {
                assert_eq!(text, "fn main() {}");
                assert_eq!(title.as_deref(), Some("main.rs"));
                assert_eq!(source.as_deref(), Some("vscode"));
            }
            _ => panic!("expected IngestText"),
        }
    }

    #[test]
    fn request_line_framing_handles_chunks_crlf_eof_utf8_and_limits() {
        // Multi-chunk single line with trailing bytes after newline
        let mut buf = Vec::new();
        assert_eq!(
            append_request_line_chunk(&mut buf, b"{\"method\":", 1024).unwrap(),
            None
        );
        assert_eq!(
            append_request_line_chunk(&mut buf, b"\"ping\"}\nextra", 1024).unwrap(),
            Some(r#"{"method":"ping"}"#.to_string())
        );

        // Multi-line chunk returns only the first line (excluding '\n')
        let mut buf = Vec::new();
        assert_eq!(
            append_request_line_chunk(&mut buf, b"first\nsecond\n", 1024).unwrap(),
            Some("first".to_string())
        );

        // CRLF preserves '\r' (excluding '\n') so caller `.trim()` strips it
        let mut buf = Vec::new();
        let line = append_request_line_chunk(&mut buf, b"hello\r\n", 1024)
            .unwrap()
            .expect("line");
        assert_eq!(line, "hello\r");
        assert_eq!(line.trim(), "hello");

        // EOF without newline returns buffered bytes; empty EOF returns None
        let mut buf = Vec::new();
        assert_eq!(finish_request_line_eof(&buf), None);
        assert_eq!(
            append_request_line_chunk(&mut buf, b"no-newline", 1024).unwrap(),
            None
        );
        assert_eq!(
            finish_request_line_eof(&buf),
            Some("no-newline".to_string())
        );

        // Invalid UTF-8 is decoded lossily
        let mut buf = Vec::new();
        let lossy = append_request_line_chunk(&mut buf, &[b'a', 0xff, b'b', b'\n'], 1024)
            .unwrap()
            .expect("lossy line");
        assert_eq!(lossy, "a\u{FFFD}b");

        // Size limit: exact cap succeeds; cap + 1 fails even when chunk contains '\n'
        let mut buf = Vec::new();
        assert_eq!(
            append_request_line_chunk(&mut buf, b"1234", 8).unwrap(),
            None
        );
        assert_eq!(
            append_request_line_chunk(&mut buf, b"567\n", 8).unwrap(),
            Some("1234567".to_string())
        );

        let mut buf = Vec::new();
        assert_eq!(
            append_request_line_chunk(&mut buf, b"1234", 8).unwrap(),
            None
        );
        let err = append_request_line_chunk(&mut buf, b"\n5678", 8).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(err.to_string(), "直推请求超过最大体积上限 (64 MiB)");
    }

    #[test]
    fn request_line_framing_handles_multi_megabyte_payload_in_8kib_chunks() {
        let payload_len = 4 * 1024 * 1024;
        let mut payload = vec![b'x'; payload_len];
        payload.push(b'\n');

        let mut buf = Vec::with_capacity(READ_CHUNK_SIZE);
        let mut result = None;
        for chunk in payload.chunks(READ_CHUNK_SIZE) {
            if let Some(line) =
                append_request_line_chunk(&mut buf, chunk, MAX_REQUEST_LINE_BYTES)
                    .expect("chunk within 64 MiB limit")
            {
                result = Some(line);
                break;
            }
        }

        let line = result.expect("expected completed multi-megabyte line");
        assert_eq!(line.len(), payload_len);
        assert!(line.as_bytes().iter().all(|&b| b == b'x'));
    }

    #[cfg(windows)]
    #[test]
    fn windows_ingest_pipe_handles_ping_and_text_roundtrip() {
        use std::io::{BufRead, BufReader, Write};
        use std::time::{Duration, Instant};

        let custom_pipe = format!(
            r"\\.\pipe\ClipRelay_Ingest_Test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );

        let server = IngestPipeServer::start_with_options(
            Some(custom_pipe.clone()),
            false,
            |req| match req {
                IngestPipeRequest::IngestText { text, title, .. } => IngestPipeResponse::stored(
                    "item-123".to_string(),
                    title.unwrap_or_else(|| "snippet".to_string()),
                    1,
                    text.len(),
                    42,
                ),
                _ => IngestPipeResponse::err("unexpected"),
            },
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut client = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&custom_pipe)
            {
                Ok(f) => break f,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("failed to connect to test ingest pipe: {e}"),
            }
        };

        writeln!(
            client,
            r#"{{"method":"ingestText","text":"hello direct push","title":"snippet.txt"}}"#
        )
        .expect("write request");
        client.flush().expect("flush");

        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read response");
        let resp: IngestPipeResponse = serde_json::from_str(line.trim()).expect("parse resp");
        assert!(resp.ok);
        assert_eq!(resp.item_id.as_deref(), Some("item-123"));
        assert_eq!(resp.title.as_deref(), Some("snippet.txt"));
        assert_eq!(resp.estimated_tokens, Some(42));

        drop(server);
    }
}
