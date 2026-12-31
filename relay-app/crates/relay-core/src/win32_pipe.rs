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

pub fn format_pipe_name_for_sid(prefix: &str, sid: &str) -> Result<String, String> {
    if !is_valid_windows_sid(sid) {
        return Err(format!("无效的 Windows 用户 SID: {sid}"));
    }
    Ok(format!("{prefix}_{sid}"))
}

pub fn build_pipe_sddl(user_sid: &str) -> Result<String, String> {
    if !is_valid_windows_sid(user_sid) {
        return Err(format!("无效的 Windows 用户 SID: {user_sid}"));
    }
    Ok(format!("D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)"))
}

#[cfg(windows)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
mod imp {
    use super::build_pipe_sddl;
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
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent,
        WaitForMultipleObjects, WaitForSingleObject, INFINITE,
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

    pub fn token_user_sid(token: HANDLE) -> Result<String, String> {
        let mut needed: u32 = 0;
        let ok = unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed) };
        if ok != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err(format!(
                "查询进程令牌用户信息长度失败 (code={})",
                unsafe { GetLastError() }
            ));
        }

        let word_len = (needed as usize).div_ceil(std::mem::size_of::<usize>());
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

    pub fn is_pipe_eof_error(err: u32) -> bool {
        err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED || err == ERROR_NO_DATA
    }

    fn finish_overlapped_read(handle: HANDLE, overlapped: &OVERLAPPED) -> io::Result<ReadOutcome> {
        let mut transferred: u32 = 0;
        let res = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 1) };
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
        Err(io::Error::from_raw_os_error(gerr as i32))
    }

    pub fn read_overlapped(
        handle: HANDLE,
        buf: &mut [u8],
        read_event: &WinEvent,
        stop_events: &[HANDLE],
    ) -> io::Result<ReadOutcome> {
        assert!(stop_events.len() <= 2);
        read_event.reset();
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = read_event.handle();

        let len = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe { ReadFile(handle, buf.as_mut_ptr(), len, null_mut(), &mut overlapped) };
        if ok != 0 {
            return finish_overlapped_read(handle, &overlapped);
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
        wait_handles[..stop_count].copy_from_slice(stop_events);
        wait_handles[stop_count] = read_event.handle();
        let total = (stop_count + 1) as u32;

        let wait = unsafe { WaitForMultipleObjects(total, wait_handles.as_ptr(), 0, INFINITE) };
        if wait == WAIT_OBJECT_0 + (stop_count as u32) {
            return finish_overlapped_read(handle, &overlapped);
        }

        unsafe {
            cancel_and_drain(handle, &overlapped);
        }
        Ok(ReadOutcome::Cancelled)
    }

    fn finish_overlapped_write(handle: HANDLE, overlapped: &OVERLAPPED) -> io::Result<usize> {
        let mut transferred: u32 = 0;
        let res = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 1) };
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
        Ok(transferred as usize)
    }

    pub fn write_all_overlapped(
        handle: HANDLE,
        mut data: &[u8],
        write_event: &WinEvent,
        stop_events: &[HANDLE],
    ) -> io::Result<()> {
        assert!(stop_events.len() <= 2);
        let mut wait_handles = [null_mut(); 3];
        let stop_count = stop_events.len();
        wait_handles[..stop_count].copy_from_slice(stop_events);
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
                let transferred = finish_overlapped_write(handle, &overlapped)?;
                data = &data[transferred..];
                continue;
            }

            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }

            let wait = unsafe { WaitForMultipleObjects(total, wait_handles.as_ptr(), 0, INFINITE) };
            if wait == WAIT_OBJECT_0 + (stop_count as u32) {
                let transferred = finish_overlapped_write(handle, &overlapped)?;
                data = &data[transferred..];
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
}

#[cfg(windows)]
pub use imp::*;
