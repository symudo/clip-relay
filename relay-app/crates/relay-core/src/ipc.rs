/// CLI action parsed before initializing any GUI or SQLite handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliAction {
    RunGui,
    QuitRunning,
}

/// Parse command-line arguments to decide whether this invocation should start the GUI
/// or gracefully shut down running ClipRelay desktop instances.
pub fn parse_cli_action_from<I, S>(args: I) -> CliAction
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for arg in args.into_iter().skip(1) {
        let lower = arg.as_ref().trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "--quit" | "-q" | "--exit" | "--stop" | "quit" | "exit" | "stop" | "/quit" | "/exit"
        ) {
            return CliAction::QuitRunning;
        }
    }
    CliAction::RunGui
}

pub fn parse_cli_action() -> CliAction {
    parse_cli_action_from(std::env::args())
}

/// Returns `true` when invoked with `--tray` / `--minimized` / `--hidden` / `--background`
/// (e.g. silent auto-start triggered by IDE direct-push).
pub fn should_start_hidden_from<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().skip(1).any(|arg| {
        matches!(
            arg.as_ref().trim().to_ascii_lowercase().as_str(),
            "--tray" | "--minimized" | "--hidden" | "--background"
        )
    })
}

pub fn should_start_hidden() -> bool {
    should_start_hidden_from(std::env::args())
}

#[cfg(windows)]
mod platform {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, OpenEventW, SetEvent, WaitForMultipleObjects, EVENT_MODIFY_STATE, INFINITE,
    };

    const DEFAULT_QUIT_EVENT_NAME: &str = "Local\\ClipRelay_GracefulQuit_v1";

    fn encode_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub struct QuitSignalGuard {
        quit_handle: HANDLE,
        cancel_handle: HANDLE,
        thread: Option<JoinHandle<()>>,
    }

    unsafe impl Send for QuitSignalGuard {}

    impl Drop for QuitSignalGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.cancel_handle.is_null() {
                    SetEvent(self.cancel_handle);
                }
            }
            if let Some(handle) = self.thread.take() {
                if handle.thread().id() != std::thread::current().id() {
                    let _ = handle.join();
                }
            }
            unsafe {
                if !self.cancel_handle.is_null() {
                    CloseHandle(self.cancel_handle);
                    self.cancel_handle = null_mut();
                }
                if !self.quit_handle.is_null() {
                    CloseHandle(self.quit_handle);
                    self.quit_handle = null_mut();
                }
            }
        }
    }

    pub fn spawn_quit_listener_named<F>(event_name: &str, on_quit: F) -> Option<QuitSignalGuard>
    where
        F: FnOnce() + Send + 'static,
    {
        let wide = encode_wide_null(event_name);
        let quit_handle = unsafe { CreateEventW(null(), 1, 0, wide.as_ptr()) };
        if quit_handle.is_null() {
            return None;
        }
        // Do NOT call ResetEvent here: if another instance is shutting down or `--quit` was
        // signaled during cold start, resetting the manual-reset event would swallow the signal.
        // Once all running instances exit and close their handles, Windows destroys the kernel event.
        let cancel_handle = unsafe { CreateEventW(null(), 1, 0, null()) };
        if cancel_handle.is_null() {
            unsafe {
                CloseHandle(quit_handle);
            }
            return None;
        }

        let wait_quit = quit_handle as usize;
        let wait_cancel = cancel_handle as usize;
        let thread = match std::thread::Builder::new()
            .name("clip-relay-quit-listener".to_string())
            .spawn(move || {
                let handles = [wait_quit as HANDLE, wait_cancel as HANDLE];
                let res = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if res == WAIT_OBJECT_0 {
                    on_quit();
                }
            }) {
            Ok(t) => t,
            Err(_) => {
                unsafe {
                    CloseHandle(cancel_handle);
                    CloseHandle(quit_handle);
                }
                return None;
            }
        };

        Some(QuitSignalGuard {
            quit_handle,
            cancel_handle,
            thread: Some(thread),
        })
    }

    pub fn spawn_quit_listener<F>(on_quit: F) -> Option<QuitSignalGuard>
    where
        F: FnOnce() + Send + 'static,
    {
        spawn_quit_listener_named(DEFAULT_QUIT_EVENT_NAME, on_quit)
    }

    /// Signal all running ClipRelay desktop instances to flush SQLite WAL cleanly and exit,
    /// waiting until every instance has closed its handle (or until `timeout` elapses).
    /// Returns `Ok(true)` if running instance(s) were signaled and exited cleanly,
    /// `Ok(false)` if no running instance was found (idempotent no-op).
    pub fn signal_graceful_quit_named(event_name: &str, timeout: Duration) -> Result<bool, String> {
        let wide = encode_wide_null(event_name);
        let h = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr()) };
        if h.is_null() {
            return Ok(false);
        }
        unsafe {
            SetEvent(h);
            CloseHandle(h);
        }

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            let probe = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr()) };
            if probe.is_null() {
                return Ok(true);
            }
            unsafe {
                CloseHandle(probe);
            }
        }
        Err(format!(
            "Timed out waiting {}ms for running ClipRelay instance(s) to finish graceful exit",
            timeout.as_millis()
        ))
    }

    pub fn signal_graceful_quit_and_wait(timeout: Duration) -> Result<bool, String> {
        signal_graceful_quit_named(DEFAULT_QUIT_EVENT_NAME, timeout)
    }
}

#[cfg(not(windows))]
mod platform {
    use std::time::Duration;

    pub struct QuitSignalGuard;

    pub fn spawn_quit_listener_named<F>(_event_name: &str, _on_quit: F) -> Option<QuitSignalGuard>
    where
        F: FnOnce() + Send + 'static,
    {
        Some(QuitSignalGuard)
    }

    pub fn spawn_quit_listener<F>(_on_quit: F) -> Option<QuitSignalGuard>
    where
        F: FnOnce() + Send + 'static,
    {
        Some(QuitSignalGuard)
    }

    pub fn signal_graceful_quit_named(
        _event_name: &str,
        _timeout: Duration,
    ) -> Result<bool, String> {
        Ok(false)
    }

    pub fn signal_graceful_quit_and_wait(_timeout: Duration) -> Result<bool, String> {
        Ok(false)
    }
}

pub use platform::{
    signal_graceful_quit_and_wait, signal_graceful_quit_named, spawn_quit_listener,
    spawn_quit_listener_named, QuitSignalGuard,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_quit_flags_case_insensitively() {
        assert_eq!(parse_cli_action_from(["clip-relay.exe"]), CliAction::RunGui);
        assert_eq!(
            parse_cli_action_from(["clip-relay.exe", "--quit"]),
            CliAction::QuitRunning
        );
        assert_eq!(
            parse_cli_action_from(["clip-relay.exe", "-q"]),
            CliAction::QuitRunning
        );
        assert_eq!(
            parse_cli_action_from(["clip-relay.exe", "--EXIT"]),
            CliAction::QuitRunning
        );
        assert_eq!(
            parse_cli_action_from(["clip-relay.exe", "stop"]),
            CliAction::QuitRunning
        );
        assert_eq!(
            parse_cli_action_from(["clip-relay.exe", "/quit"]),
            CliAction::QuitRunning
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_named_event_wakes_listener_and_waits_for_guard_release() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let event_name = format!(
            "Local\\ClipRelay_TestQuit_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );

        // No listener running -> idempotent Ok(false)
        assert_eq!(
            platform::signal_graceful_quit_named(&event_name, Duration::from_millis(200)),
            Ok(false)
        );

        let triggered = Arc::new(AtomicBool::new(false));
        let holder: Arc<Mutex<Option<QuitSignalGuard>>> = Arc::new(Mutex::new(None));
        let t_flag = Arc::clone(&triggered);
        let t_holder = Arc::clone(&holder);

        let guard = platform::spawn_quit_listener_named(&event_name, move || {
            t_flag.store(true, Ordering::SeqCst);
            // Simulate app flushing DB then releasing guard on a separate thread
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                if let Ok(mut g) = t_holder.lock() {
                    let _ = g.take();
                }
            });
        })
        .expect("spawn named quit listener");
        *holder.lock().unwrap() = Some(guard);

        let res = platform::signal_graceful_quit_named(&event_name, Duration::from_secs(2));
        assert_eq!(res, Ok(true));
        assert!(triggered.load(Ordering::SeqCst));
    }
}
