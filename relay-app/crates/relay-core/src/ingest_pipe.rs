use crate::protocol::{detect_binary, normalize_rel_path, ZipBuildEntry};
use crate::register::config_dir;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const INGEST_PIPE_PREFIX: &str = r"\\.\pipe\ClipRelay_Ingest_v1";
pub const INGEST_PROTOCOL_VERSION: u32 = 1;

#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_valid_windows_sid(sid: &str) -> bool {
    crate::win32_pipe::is_valid_windows_sid(sid)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn format_ingest_pipe_name_for_sid(sid: &str) -> Result<String, String> {
    crate::win32_pipe::format_pipe_name_for_sid(INGEST_PIPE_PREFIX, sid)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn build_ingest_pipe_sddl(user_sid: &str) -> Result<String, String> {
    crate::win32_pipe::build_pipe_sddl(user_sid)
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

fn is_mergeable_utf8_text(clean_path: &str, bytes: &[u8]) -> bool {
    !detect_binary(clean_path, bytes) && std::str::from_utf8(bytes).is_ok()
}

/// Normalize entry paths and guard against duplicate normalized paths:
/// - Duplicate valid UTF-8 text entries are merged in arrival order separated by `\n\n`.
/// - Duplicate binary or non-UTF-8 entries fail explicitly instead of being silently dropped.
pub fn coalesce_duplicate_entries(entries: Vec<ZipBuildEntry>) -> Result<Vec<ZipBuildEntry>, String> {
    let mut out: Vec<ZipBuildEntry> = Vec::with_capacity(entries.len());
    let mut index_by_path: HashMap<String, usize> = HashMap::with_capacity(entries.len());

    for ent in entries {
        let clean = normalize_rel_path(&ent.relative_path);
        if clean.is_empty() {
            continue;
        }
        if let Some(&idx) = index_by_path.get(&clean) {
            if is_mergeable_utf8_text(&clean, &out[idx].bytes)
                && is_mergeable_utf8_text(&clean, &ent.bytes)
            {
                out[idx].bytes.extend_from_slice(b"\n\n");
                out[idx].bytes.extend_from_slice(&ent.bytes);
            } else {
                return Err(format!(
                    "直推条目包含重复的二进制路径，无法安全合并: {clean}"
                ));
            }
        } else {
            index_by_path.insert(clean.clone(), out.len());
            out.push(ZipBuildEntry {
                relative_path: clean,
                bytes: ent.bytes,
            });
        }
    }

    Ok(out)
}

/// Decode pipe entries (UTF-8 text or Base64 binary) into normalized `ZipBuildEntry` values.
pub fn decode_pipe_entries(entries: Vec<IngestPipeEntry>) -> Result<Vec<ZipBuildEntry>, String> {
    let mut raw = Vec::with_capacity(entries.len());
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
        raw.push(ZipBuildEntry {
            relative_path: clean,
            bytes,
        });
    }
    let out = coalesce_duplicate_entries(raw)?;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestPipeState {
    Starting,
    Listening,
    Degraded,
    Failed,
    Stopped,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointPublishState {
    NotPublished,
    Published,
    Failed,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestPipeStatus {
    pub state: IngestPipeState,
    pub pipe_name: String,
    pub endpoint_path: PathBuf,
    pub endpoint_state: EndpointPublishState,
    pub last_error: Option<String>,
}

impl IngestPipeStatus {
    pub fn starting(pipe_name: String, endpoint_path: PathBuf, publish_endpoint: bool) -> Self {
        Self {
            state: IngestPipeState::Starting,
            pipe_name,
            endpoint_path,
            endpoint_state: if publish_endpoint {
                EndpointPublishState::NotPublished
            } else {
                EndpointPublishState::Disabled
            },
            last_error: None,
        }
    }

    pub fn unsupported(pipe_name: String, endpoint_path: PathBuf) -> Self {
        Self {
            state: IngestPipeState::Unsupported,
            pipe_name,
            endpoint_path,
            endpoint_state: EndpointPublishState::NotPublished,
            last_error: None,
        }
    }

    pub fn mark_listening(
        &mut self,
        pipe_name: String,
        publish_result: Option<Result<(), String>>,
    ) {
        self.pipe_name = pipe_name;
        match publish_result {
            None => {
                self.state = IngestPipeState::Listening;
                self.endpoint_state = EndpointPublishState::Disabled;
                self.last_error = None;
            }
            Some(Ok(())) => {
                self.state = IngestPipeState::Listening;
                self.endpoint_state = EndpointPublishState::Published;
                self.last_error = None;
            }
            Some(Err(err)) => {
                self.state = IngestPipeState::Degraded;
                self.endpoint_state = EndpointPublishState::Failed;
                self.last_error = Some(err);
            }
        }
    }

    pub fn mark_failed(&mut self, err: impl Into<String>) {
        self.state = IngestPipeState::Failed;
        self.last_error = Some(err.into());
    }

    pub fn mark_stopped(&mut self) {
        if !matches!(
            self.state,
            IngestPipeState::Failed | IngestPipeState::Unsupported
        ) {
            self.state = IngestPipeState::Stopped;
        }
    }
}

type StatusChangeCallback = Arc<dyn Fn(&IngestPipeStatus) + Send + Sync>;

struct PipeStatusShared {
    status: Mutex<IngestPipeStatus>,
    cv: Condvar,
    on_change: Option<StatusChangeCallback>,
}

impl PipeStatusShared {
    fn new(initial: IngestPipeStatus, on_change: Option<StatusChangeCallback>) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(initial),
            cv: Condvar::new(),
            on_change,
        })
    }

    fn snapshot(&self) -> IngestPipeStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn update<F>(&self, f: F)
    where
        F: FnOnce(&mut IngestPipeStatus),
    {
        let updated = {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            let prev = guard.clone();
            f(&mut guard);
            let changed = *guard != prev;
            let snap = guard.clone();
            self.cv.notify_all();
            if changed {
                Some(snap)
            } else {
                None
            }
        };
        if let (Some(snap), Some(cb)) = (updated, &self.on_change) {
            cb(&snap);
        }
    }

    fn wait_until_settled(&self, timeout: Duration) -> IngestPipeStatus {
        let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + timeout;
        while guard.state == IngestPipeState::Starting {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            let (next_guard, wait_res) = self
                .cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() {
                break;
            }
        }
        guard.clone()
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn publish_endpoint_info(pipe_name: &str, endpoint_path: &Path) -> Result<(), String> {
    let info = IngestEndpointInfo::current_process(pipe_name.to_string());
    info.write_to(endpoint_path).map_err(|e| {
        format!("管道已监听，但写入发现文件失败，IDE 扩展可能无法自动发现当前实例（{e}）")
    })
}

pub struct IngestPipeServer {
    shutdown: Arc<AtomicBool>,
    status: Arc<PipeStatusShared>,
    #[cfg(windows)]
    shutdown_event: Option<Arc<crate::win32_pipe::WinEvent>>,
    #[cfg(windows)]
    server_thread: Option<std::thread::JoinHandle<()>>,
}

impl IngestPipeServer {
    pub fn start<F>(handler: F) -> Self
    where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
    {
        Self::start_with_options(None, true, None, handler)
    }

    pub fn start_with_status_callback<F, S>(handler: F, on_status_change: S) -> Self
    where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
        S: Fn(&IngestPipeStatus) + Send + Sync + 'static,
    {
        Self::start_with_options(None, true, Some(Arc::new(on_status_change)), handler)
    }

    pub fn start_with_options_and_callback<F, S>(
        pipe_name_override: Option<String>,
        publish_endpoint: bool,
        handler: F,
        on_status_change: S,
    ) -> Self
    where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
        S: Fn(&IngestPipeStatus) + Send + Sync + 'static,
    {
        Self::start_with_options(
            pipe_name_override,
            publish_endpoint,
            Some(Arc::new(on_status_change)),
            handler,
        )
    }

    pub fn status(&self) -> IngestPipeStatus {
        self.status.snapshot()
    }

    /// Blocks until the server leaves `IngestPipeState::Starting` (e.g. reaches `Listening`,
    /// `Degraded`, `Failed`, `Stopped`, or `Unsupported`) or `timeout` elapses.
    pub fn wait_until_settled(&self, timeout: Duration) -> IngestPipeStatus {
        self.status.wait_until_settled(timeout)
    }

    fn start_with_options<F>(
        pipe_name_override: Option<String>,
        publish_endpoint: bool,
        on_status_change: Option<StatusChangeCallback>,
        handler: F,
    ) -> Self
    where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
    {
        let shutdown = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        let endpoint_path = ingest_endpoint_path();
        let initial_pipe_name = pipe_name_override
            .clone()
            .unwrap_or_else(ingest_pipe_name);

        #[cfg(windows)]
        let status = PipeStatusShared::new(
            IngestPipeStatus::starting(initial_pipe_name, endpoint_path.clone(), publish_endpoint),
            on_status_change,
        );

        #[cfg(not(windows))]
        let status = PipeStatusShared::new(
            IngestPipeStatus::unsupported(initial_pipe_name, endpoint_path),
            on_status_change,
        );

        #[cfg(windows)]
        let (shutdown_event, server_thread) = match crate::win32_pipe::WinEvent::new_manual_reset()
        {
            Ok(ev) => {
                let shutdown_ev = Arc::new(ev);
                let stop_bg = Arc::clone(&shutdown);
                let stop_ev_bg = Arc::clone(&shutdown_ev);
                let status_bg = Arc::clone(&status);
                match std::thread::Builder::new()
                    .name("clip-relay-ingest-pipe".to_string())
                    .spawn(move || {
                        win_pipe::run_server_loop(
                            pipe_name_override,
                            publish_endpoint,
                            endpoint_path,
                            stop_bg,
                            stop_ev_bg,
                            status_bg,
                            handler,
                        );
                    }) {
                    Ok(handle) => (Some(shutdown_ev), Some(handle)),
                    Err(e) => {
                        status.update(|s| {
                            s.mark_failed(format!(
                                "无法启动 IDE 直推管道监听线程，请稍后重试（{e}）"
                            ));
                        });
                        (Some(shutdown_ev), None)
                    }
                }
            }
            Err(e) => {
                status.update(|s| {
                    s.mark_failed(format!(
                        "无法初始化 IDE 管道关闭事件，请尝试点击「重启管道」（{e}）"
                    ));
                });
                (None, None)
            }
        };

        #[cfg(not(windows))]
        {
            let _ = (&pipe_name_override, &publish_endpoint, &handler);
        }

        Self {
            shutdown,
            status,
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
        self.status.update(|s| s.mark_stopped());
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
    use crate::win32_pipe::{
        connect_named_pipe_overlapped, create_pipe_security_descriptor, current_process_user_sid,
        read_overlapped, wide_null, write_all_overlapped, ReadOutcome, WinEvent,
    };
    use std::io;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    struct ServerPipeHandle {
        handle: HANDLE,
        connected: bool,
        shutdown: Arc<AtomicBool>,
    }
    unsafe impl Send for ServerPipeHandle {}

    impl Drop for ServerPipeHandle {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe {
                    if self.connected {
                        // Avoid blocking teardown indefinitely if a client stopped reading while
                        // shutdown/restart is in progress.
                        if !self.shutdown.load(Ordering::SeqCst) {
                            let _ = FlushFileBuffers(self.handle);
                        }
                        let _ = DisconnectNamedPipe(self.handle);
                    }
                    CloseHandle(self.handle);
                }
            }
        }
    }

    pub fn current_user_ingest_pipe_name() -> Result<String, String> {
        let sid = current_process_user_sid()?;
        format_ingest_pipe_name_for_sid(&sid)
    }

    fn read_line_overlapped(
        handle: HANDLE,
        read_event: &WinEvent,
        shutdown_event: &WinEvent,
    ) -> io::Result<Option<String>> {
        let mut buf: Vec<u8> = Vec::with_capacity(READ_CHUNK_SIZE);
        let mut chunk = vec![0u8; READ_CHUNK_SIZE];
        let stop_events = [shutdown_event.handle()];

        loop {
            match read_overlapped(handle, &mut chunk, read_event, &stop_events)? {
                ReadOutcome::Bytes(n) => {
                    if let Some(line) =
                        append_request_line_chunk(&mut buf, &chunk[..n], MAX_REQUEST_LINE_BYTES)?
                    {
                        return Ok(Some(line));
                    }
                }
                ReadOutcome::Eof => {
                    return Ok(finish_request_line_eof(&buf));
                }
                ReadOutcome::Cancelled => {
                    return Ok(None);
                }
            }
        }
    }

    pub fn run_server_loop<F>(
        pipe_name_override: Option<String>,
        publish_endpoint: bool,
        endpoint_path: PathBuf,
        shutdown: Arc<AtomicBool>,
        shutdown_event: Arc<WinEvent>,
        status: Arc<PipeStatusShared>,
        handler: Arc<F>,
    ) where
        F: Fn(IngestPipeRequest) -> IngestPipeResponse + Send + Sync + 'static,
    {
        let user_sid = match current_process_user_sid() {
            Ok(sid) => sid,
            Err(e) => {
                status.update(|s| {
                    s.mark_failed(format!(
                        "无法获取当前 Windows 用户身份，IDE 管道未能启动（{e}）"
                    ));
                });
                return;
            }
        };
        let scoped_name = match pipe_name_override {
            Some(custom) => custom,
            None => match format_ingest_pipe_name_for_sid(&user_sid) {
                Ok(n) => n,
                Err(e) => {
                    status.update(|s| {
                        s.mark_failed(format!(
                            "无法生成当前用户专属 IDE 管道名称（{e}）"
                        ));
                    });
                    return;
                }
            },
        };
        status.update(|s| {
            s.pipe_name = scoped_name.clone();
        });
        let sd = match create_pipe_security_descriptor(&user_sid) {
            Ok(sd) => sd,
            Err(e) => {
                status.update(|s| {
                    s.mark_failed(format!(
                        "无法配置 IDE 命名管道访问权限（{e}）"
                    ));
                });
                return;
            }
        };
        let connect_event = match WinEvent::new_manual_reset() {
            Ok(ev) => ev,
            Err(e) => {
                status.update(|s| {
                    s.mark_failed(format!(
                        "无法创建 IDE 命名管道异步等待事件（{e}）"
                    ));
                });
                return;
            }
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
                    let os_err = std::io::Error::last_os_error();
                    let msg = if os_err.raw_os_error() == Some(5) {
                        "命名管道创建被拒绝，可能已有另一个 ClipRelay 实例正在占用该管道，请关闭重复实例后点击「重启管道」".to_string()
                    } else {
                        format!(
                            "无法创建 IDE 命名管道，请尝试点击「重启管道」（系统详情：{os_err}）"
                        )
                    };
                    status.update(|s| s.mark_failed(msg));
                    break;
                }
                if shutdown_event.wait_timeout(300) {
                    break;
                }
                continue;
            }
            if is_first_instance {
                is_first_instance = false;
                let publish_res = if publish_endpoint {
                    Some(publish_endpoint_info(&scoped_name, &endpoint_path))
                } else {
                    None
                };
                status.update(|s| {
                    s.mark_listening(scoped_name.clone(), publish_res);
                });
            }

            let mut pipe = ServerPipeHandle {
                handle: raw_handle,
                connected: false,
                shutdown: Arc::clone(&shutdown),
            };
            match connect_named_pipe_overlapped(pipe.handle, &connect_event, &shutdown_event) {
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
                        let _ = write_all_overlapped(
                            pipe.handle,
                            out.as_bytes(),
                            &write_ev,
                            &[stop_ev.handle()],
                        );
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
            None,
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

        let st = server.status();
        assert_eq!(st.state, IngestPipeState::Listening);
        assert_eq!(st.pipe_name, custom_pipe);
        assert_eq!(st.endpoint_state, EndpointPublishState::Disabled);
        assert!(st.last_error.is_none());

        drop(server);
    }

    #[test]
    fn ingest_pipe_status_tracks_lifecycle_and_endpoint_errors() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let endpoint_path = tmp.path().join("ingest-endpoint.json");
        let pipe = r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string();

        // 1. Starting -> Listening (endpoint published) -> Stopped
        let mut status = IngestPipeStatus::starting(pipe.clone(), endpoint_path.clone(), true);
        assert_eq!(status.state, IngestPipeState::Starting);
        assert_eq!(status.endpoint_state, EndpointPublishState::NotPublished);
        assert!(status.last_error.is_none());

        let pub_ok = publish_endpoint_info(&pipe, &endpoint_path);
        assert!(pub_ok.is_ok());
        status.mark_listening(pipe.clone(), Some(pub_ok));
        assert_eq!(status.state, IngestPipeState::Listening);
        assert_eq!(status.endpoint_state, EndpointPublishState::Published);
        assert!(status.last_error.is_none());

        status.mark_stopped();
        assert_eq!(status.state, IngestPipeState::Stopped);

        // 2. Endpoint write failure degrades status and preserves error text
        let dir_as_file = tmp.path().join("occupied_dir");
        std::fs::create_dir_all(&dir_as_file).expect("create dir");
        let mut degraded = IngestPipeStatus::starting(pipe.clone(), dir_as_file.clone(), true);
        let pub_err = publish_endpoint_info(&pipe, &dir_as_file);
        assert!(pub_err.is_err());
        degraded.mark_listening(pipe.clone(), Some(pub_err));
        assert_eq!(degraded.state, IngestPipeState::Degraded);
        assert_eq!(degraded.endpoint_state, EndpointPublishState::Failed);
        assert!(degraded
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("写入发现文件失败"));

        // 3. Startup failure records Failed and is not overwritten by mark_stopped
        let mut failed = IngestPipeStatus::starting(pipe.clone(), endpoint_path.clone(), true);
        failed.mark_failed("命名管道创建被拒绝");
        assert_eq!(failed.state, IngestPipeState::Failed);
        assert_eq!(failed.last_error.as_deref(), Some("命名管道创建被拒绝"));
        failed.mark_stopped();
        assert_eq!(failed.state, IngestPipeState::Failed);

        // 4. Unsupported status stays Unsupported across mark_stopped
        let mut unsupported = IngestPipeStatus::unsupported(pipe, endpoint_path);
        assert_eq!(unsupported.state, IngestPipeState::Unsupported);
        unsupported.mark_stopped();
        assert_eq!(unsupported.state, IngestPipeState::Unsupported);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_ingest_pipe_server_reports_unsupported_status() {
        let server = IngestPipeServer::start(|_| IngestPipeResponse::pong());
        let st = server.wait_until_settled(Duration::from_secs(1));
        assert_eq!(st.state, IngestPipeState::Unsupported);
        assert_eq!(st.pipe_name, ingest_pipe_name());
        assert_eq!(st.endpoint_path, ingest_endpoint_path());
        assert_eq!(st.endpoint_state, EndpointPublishState::NotPublished);
        assert!(st.last_error.is_none());
    }

    #[test]
    fn pipe_status_shared_notifies_callbacks_and_wait_until_settled() {
        let observed = Arc::new(Mutex::new(Vec::<IngestPipeState>::new()));
        let observed_bg = Arc::clone(&observed);
        let shared = PipeStatusShared::new(
            IngestPipeStatus::starting(
                r"\\.\pipe\ClipRelay_Ingest_v1_test".to_string(),
                PathBuf::from("/tmp/ingest-endpoint.json"),
                true,
            ),
            Some(Arc::new(move |st: &IngestPipeStatus| {
                observed_bg.lock().unwrap().push(st.state);
            })),
        );

        let shared_bg = Arc::clone(&shared);
        let updater = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            shared_bg.update(|s| {
                s.mark_listening(
                    r"\\.\pipe\ClipRelay_Ingest_v1_test".to_string(),
                    Some(Err("写入发现文件失败".to_string())),
                );
            });
        });

        let settled = shared.wait_until_settled(Duration::from_secs(2));
        updater.join().unwrap();

        assert_eq!(settled.state, IngestPipeState::Degraded);
        assert_eq!(settled.endpoint_state, EndpointPublishState::Failed);
        assert_eq!(settled.last_error.as_deref(), Some("写入发现文件失败"));
        assert_eq!(
            *observed.lock().unwrap(),
            vec![IngestPipeState::Degraded],
            "status callback must fire when transitioning out of Starting"
        );
    }

    #[test]
    fn decode_pipe_entries_merges_duplicate_utf8_paths_in_order() {
        let decoded = decode_pipe_entries(vec![
            IngestPipeEntry {
                relative_path: "src/service.ts".to_string(),
                content_utf8: Some("const first = 1;".to_string()),
                content_base64: None,
            },
            IngestPipeEntry {
                relative_path: "README.md".to_string(),
                content_utf8: Some("# Docs".to_string()),
                content_base64: None,
            },
            IngestPipeEntry {
                relative_path: r"src\service.ts".to_string(),
                content_utf8: Some("const second = 2;".to_string()),
                content_base64: None,
            },
            IngestPipeEntry {
                relative_path: "./src/service.ts".to_string(),
                content_utf8: None,
                content_base64: Some(BASE64.encode(b"const third = 3;")),
            },
        ])
        .expect("duplicate UTF-8 paths should merge cleanly");

        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].relative_path, "src/service.ts");
        assert_eq!(
            String::from_utf8(decoded[0].bytes.clone()).unwrap(),
            "const first = 1;\n\nconst second = 2;\n\nconst third = 3;"
        );
        assert_eq!(decoded[1].relative_path, "README.md");
        assert_eq!(
            String::from_utf8(decoded[1].bytes.clone()).unwrap(),
            "# Docs"
        );
    }

    #[test]
    fn decode_pipe_entries_rejects_duplicate_binary_collisions() {
        let png_b64 = BASE64.encode([0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00]);
        let err = decode_pipe_entries(vec![
            IngestPipeEntry {
                relative_path: "assets/logo.png".to_string(),
                content_utf8: None,
                content_base64: Some(png_b64.clone()),
            },
            IngestPipeEntry {
                relative_path: r"assets\logo.png".to_string(),
                content_utf8: None,
                content_base64: Some(png_b64),
            },
        ])
        .expect_err("duplicate binary paths must return an explicit error");
        assert!(err.contains("assets/logo.png"));

        // Mixed UTF-8 and non-UTF-8/binary collision on the same normalized path must also fail
        let err_mixed = decode_pipe_entries(vec![
            IngestPipeEntry {
                relative_path: "data/blob.txt".to_string(),
                content_utf8: Some("plain text".to_string()),
                content_base64: None,
            },
            IngestPipeEntry {
                relative_path: "./data/blob.txt".to_string(),
                content_utf8: None,
                content_base64: Some(BASE64.encode([0xff, 0xfe, 0x00, 0x01])),
            },
        ])
        .expect_err("mixed text and binary collision must return an explicit error");
        assert!(err_mixed.contains("data/blob.txt"));
    }

    #[test]
    fn prepare_entries_ingest_merges_duplicate_utf8_and_rejects_binary_collision() {
        use crate::ingest::prepare_entries_ingest;
        use crate::protocol::extract_zip_entry;
        use crate::storage::RelaySettings;

        let settings = RelaySettings::default();
        let merged = prepare_entries_ingest(
            "clip_stack",
            vec![
                ZipBuildEntry {
                    relative_path: "src/app.ts".to_string(),
                    bytes: b"// Snippet (lines 1-2)\nconst a = 1;".to_vec(),
                },
                ZipBuildEntry {
                    relative_path: r"src\app.ts".to_string(),
                    bytes: b"// Snippet (lines 5-6)\nconst b = 2;".to_vec(),
                },
            ],
            &settings,
        )
        .expect("prepare_entries_ingest should merge duplicate UTF-8 paths");

        assert_eq!(merged.file_count, 1);
        assert_eq!(merged.manifest.len(), 1);
        let extracted = extract_zip_entry(&merged.raw_bytes, "src/app.ts")
            .expect("merged entry should exist in packed ZIP");
        assert_eq!(
            String::from_utf8(extracted).unwrap(),
            "// Snippet (lines 1-2)\nconst a = 1;\n\n// Snippet (lines 5-6)\nconst b = 2;"
        );

        let bin_err = prepare_entries_ingest(
            "clip_stack_bin",
            vec![
                ZipBuildEntry {
                    relative_path: "img/a.png".to_string(),
                    bytes: vec![0x89, b'P', b'N', b'G', 0x00, 0x01],
                },
                ZipBuildEntry {
                    relative_path: "./img/a.png".to_string(),
                    bytes: vec![0x89, b'P', b'N', b'G', 0x00, 0x02],
                },
            ],
            &settings,
        )
        .expect_err("prepare_entries_ingest must reject duplicate binary paths");
        assert!(bin_err.contains("img/a.png"));
    }
}
