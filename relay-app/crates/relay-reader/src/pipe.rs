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
    id: u64,
    tx: Sender<String>,
}

pub struct PipeServer {
    clients: Arc<Mutex<Vec<ClientSlot>>>,
    connected_count: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
}

impl PipeServer {
    pub fn start<F>(on_event: F) -> Self
    where
        F: Fn(PipeServerEvent) + Send + Sync + 'static,
    {
        let clients: Arc<Mutex<Vec<ClientSlot>>> = Arc::new(Mutex::new(Vec::new()));
        let connected_count = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let callback = Arc::new(on_event);

        #[cfg(windows)]
        {
            let clients_bg = Arc::clone(&clients);
            let count_bg = Arc::clone(&connected_count);
            let stop_bg = Arc::clone(&shutdown);
            let cb_bg = Arc::clone(&callback);
            let _ = std::thread::Builder::new()
                .name("clip-relay-reader-pipe-server".to_string())
                .spawn(move || {
                    win_server::run_server_loop(clients_bg, count_bg, stop_bg, cb_bg);
                });
        }

        #[cfg(not(windows))]
        {
            let _ = &callback;
        }

        Self {
            clients,
            connected_count,
            shutdown,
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
        // Unblock waiting ConnectNamedPipe call cleanly on Windows
        #[cfg(windows)]
        {
            if let Ok(name) = win_security::current_user_pipe_name() {
                let _ = std::fs::OpenOptions::new().read(true).write(true).open(&name);
            }
        }
    }
}

#[cfg(windows)]
mod win_security {
    use super::{build_pipe_sddl, format_pipe_name_for_sid};
    use std::ffi::{c_void, OsStr};
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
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

    pub fn verify_pipe_server_owner(file: &File, expected_sid: &str) -> Result<(), String> {
        let mut server_pid: u32 = 0;
        let ok = unsafe {
            GetNamedPipeServerProcessId(file.as_raw_handle() as HANDLE, &mut server_pid)
        };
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
}

#[cfg(windows)]
mod win_server {
    use super::*;
    use std::fs::File;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    pub fn run_server_loop<F>(
        clients: Arc<Mutex<Vec<ClientSlot>>>,
        connected_count: Arc<AtomicUsize>,
        shutdown: Arc<AtomicBool>,
        on_event: Arc<F>,
    ) where
        F: Fn(PipeServerEvent) + Send + Sync + 'static,
    {
        let Ok(user_sid) = win_security::current_process_user_sid() else {
            return;
        };
        let Ok(scoped_name) = format_pipe_name_for_sid(&user_sid) else {
            return;
        };
        let Ok(sd) = win_security::create_pipe_security_descriptor(&user_sid) else {
            return;
        };
        let name_w = win_security::wide_null(&scoped_name);
        let sa = sd.security_attributes();
        let mut next_id = 1u64;
        let mut is_first_instance = true;

        while !shutdown.load(Ordering::SeqCst) {
            let mut open_mode = PIPE_ACCESS_DUPLEX;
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
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
            is_first_instance = false;

            let connected = unsafe { ConnectNamedPipe(handle, null_mut_overlapped()) };
            if connected == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
                unsafe {
                    CloseHandle(handle);
                }
                continue;
            }

            if shutdown.load(Ordering::SeqCst) {
                unsafe {
                    DisconnectNamedPipe(handle);
                    CloseHandle(handle);
                }
                break;
            }

            let client_id = next_id;
            next_id = next_id.wrapping_add(1);
            let file = unsafe { File::from_raw_handle(handle as _) };
            let Ok(writer_file) = file.try_clone() else {
                continue;
            };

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
            let _ = std::thread::Builder::new()
                .name(format!("pipe-writer-{client_id}"))
                .spawn(move || {
                    let mut w = writer_file;
                    while let Ok(line) = rx.recv() {
                        if w.write_all(line.as_bytes()).is_err() || w.flush().is_err() {
                            break;
                        }
                    }
                });

            // Reader thread for this client
            let clients_c = Arc::clone(&clients);
            let count_c = Arc::clone(&connected_count);
            let cb_c = Arc::clone(&on_event);
            let tx_c = tx;
            let _ = std::thread::Builder::new()
                .name(format!("pipe-reader-{client_id}"))
                .spawn(move || {
                    let mut reader = BufReader::new(file);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Ok(msg) = serde_json::from_str::<HostToGuiMessage>(trimmed) {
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
                        }
                    }
                    if let Ok(mut guard) = clients_c.lock() {
                        guard.retain(|s| s.id != client_id);
                        let cnt = guard.len();
                        count_c.store(cnt, Ordering::Relaxed);
                        cb_c(PipeServerEvent::ClientsChanged(cnt));
                    }
                });
        }
    }

    fn null_mut_overlapped() -> *mut windows_sys::Win32::System::IO::OVERLAPPED {
        std::ptr::null_mut()
    }
}

/// Native Host 侧使用的命名管道客户端（断线自动静默重连，不影响无头直读 relay.db）
pub struct PipeClientHandle {
    out_tx: Sender<String>,
    shutdown: Arc<AtomicBool>,
}

impl PipeClientHandle {
    pub fn spawn<F>(on_message: F) -> Self
    where
        F: Fn(GuiToHostMessage) + Send + Sync + 'static,
    {
        let (out_tx, out_rx) = mpsc::channel::<String>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&shutdown);
        let cb = Arc::new(on_message);

        let _ = std::thread::Builder::new()
            .name("clip-relay-reader-pipe-client".to_string())
            .spawn(move || {
                run_client_loop(out_rx, stop_bg, cb);
            });

        Self { out_tx, shutdown }
    }

    pub fn send(&self, msg: &HostToGuiMessage) {
        if let Ok(mut line) = serde_json::to_string(msg) {
            line.push('\n');
            let _ = self.out_tx.send(line);
        }
    }
}

impl Drop for PipeClientHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

#[cfg(windows)]
fn run_client_loop<F>(
    out_rx: mpsc::Receiver<String>,
    shutdown: Arc<AtomicBool>,
    on_message: Arc<F>,
) where
    F: Fn(GuiToHostMessage) + Send + Sync + 'static,
{
    use std::io::{BufRead, BufReader, Write};

    let Ok(expected_sid) = win_security::current_process_user_sid() else {
        return;
    };
    let Ok(target_pipe) = format_pipe_name_for_sid(&expected_sid) else {
        return;
    };

    while !shutdown.load(Ordering::SeqCst) {
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&target_pipe)
        else {
            // Drain any stale outbound messages while disconnected
            while out_rx.try_recv().is_ok() {}
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };

        if win_security::verify_pipe_server_owner(&file, &expected_sid).is_err() {
            drop(file);
            while out_rx.try_recv().is_ok() {}
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        }

        let Ok(mut writer) = file.try_clone() else {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };

        if let Ok(mut hello) = serde_json::to_string(&HostToGuiMessage::Hello {
            client: format!("native-host-{}", std::process::id()),
        }) {
            hello.push('\n');
            let _ = writer.write_all(hello.as_bytes());
            let _ = writer.flush();
        }

        let disconnected = Arc::new(AtomicBool::new(false));
        let disc_r = Arc::clone(&disconnected);
        let cb_r = Arc::clone(&on_message);
        let reader_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(file);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(msg) = serde_json::from_str::<GuiToHostMessage>(trimmed) {
                            cb_r(msg);
                        }
                    }
                }
            }
            disc_r.store(true, Ordering::SeqCst);
        });

        while !shutdown.load(Ordering::SeqCst) && !disconnected.load(Ordering::SeqCst) {
            match out_rx.recv_timeout(std::time::Duration::from_millis(250)) {
                Ok(line) => {
                    if writer.write_all(line.as_bytes()).is_err() || writer.flush().is_err() {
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
        drop(writer);
        let _ = reader_thread.join();
    }
}

#[cfg(not(windows))]
fn run_client_loop<F>(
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
}
