use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

pub const PIPE_NAME: &str = r"\\.\pipe\ClipRelay_Reader_v1";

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
#[cfg_attr(not(windows), allow(dead_code))]
pub enum PipeServerEvent {
    ClientsChanged(usize),
    PushAck {
        transfer_id: String,
        ok: bool,
        summary: String,
    },
}

#[cfg_attr(not(windows), allow(dead_code))]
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
            let _ = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(PIPE_NAME);
        }
    }
}

#[cfg(windows)]
mod win_server {
    use super::*;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    fn wide_pipe_name() -> Vec<u16> {
        OsStr::new(PIPE_NAME)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn run_server_loop<F>(
        clients: Arc<Mutex<Vec<ClientSlot>>>,
        connected_count: Arc<AtomicUsize>,
        shutdown: Arc<AtomicBool>,
        on_event: Arc<F>,
    ) where
        F: Fn(PipeServerEvent) + Send + Sync + 'static,
    {
        let name_w = wide_pipe_name();
        let mut next_id = 1u64;

        while !shutdown.load(Ordering::SeqCst) {
            let handle = unsafe {
                CreateNamedPipeW(
                    name_w.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    65536,
                    65536,
                    0,
                    null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }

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

fn run_client_loop<F>(out_rx: mpsc::Receiver<String>, shutdown: Arc<AtomicBool>, on_message: Arc<F>)
where
    F: Fn(GuiToHostMessage) + Send + Sync + 'static,
{
    use std::io::{BufRead, BufReader, Write};

    while !shutdown.load(Ordering::SeqCst) {
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(PIPE_NAME)
        else {
            // Drain any stale outbound messages while disconnected
            while out_rx.try_recv().is_ok() {}
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };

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
