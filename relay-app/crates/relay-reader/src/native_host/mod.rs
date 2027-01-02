mod export;
mod framing;
mod rpc;
mod worker_pool;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use export::prepare_export_bytes_with_shutdown;
#[cfg(test)]
pub use framing::write_native_message;
#[allow(unused_imports)]
pub use framing::{read_native_message, MAX_OUTBOUND_FRAME_BYTES, NATIVE_CHUNK_RAW_BYTES};

use crate::config::ReaderConfig;
use crate::pipe::{GuiToHostMessage, HostToGuiMessage, PipeClientHandle};
use framing::{
    send_host_response_with_fallback, send_locked, send_push_error_with_fallback,
    send_response_with_fallback,
};
use rpc::{handle_request_encoded, HostRequest};
use serde_json::json;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use worker_pool::{
    ExportPoolSubmitter, ExportWorkerPool, PushJobParams, EXPORT_QUEUE_CAPACITY,
    EXPORT_WORKER_COUNT,
};

fn handle_gui_message<W: Write, FLoadConfig>(
    gui_msg: GuiToHostMessage,
    writer: &Mutex<W>,
    submitter: &ExportPoolSubmitter,
    shutdown: &AtomicBool,
    load_config: FLoadConfig,
) where
    FLoadConfig: FnOnce() -> ReaderConfig,
{
    if shutdown.load(Ordering::Acquire) {
        return;
    }
    match gui_msg {
        GuiToHostMessage::DbChanged { db_path, revision } => {
            if send_locked(
                writer,
                &json!({
                    "type": "event",
                    "event": "dbChanged",
                    "dbPath": db_path,
                    "revision": revision,
                }),
            )
            .is_err()
            {
                shutdown.store(true, Ordering::Release);
            }
        }
        GuiToHostMessage::PushToBrowser {
            transfer_id,
            db_path,
            item_ids,
            unchecked_overrides,
            restore_mode,
            redacted_item_ids,
        } => {
            let cfg = load_config();
            let job = PushJobParams {
                transfer_id: transfer_id.clone(),
                db_path,
                item_ids,
                unchecked_overrides,
                restore_mode,
                redacted_item_ids,
                cfg,
            };
            if let Err(err) = submitter.submit_push(job) {
                if !shutdown.load(Ordering::Acquire)
                    && send_push_error_with_fallback(writer, &transfer_id, &err).is_err()
                {
                    shutdown.store(true, Ordering::Release);
                }
            }
        }
        GuiToHostMessage::Pong => {}
        GuiToHostMessage::Shutdown => {
            shutdown.store(true, Ordering::Release);
            let _ = send_locked(
                writer,
                &json!({
                    "type": "event",
                    "event": "hostShutdown",
                }),
            );
        }
    }
}

/// 启动无头 Native Messaging 宿主主循环（严格零 GUI、零端口、绝不向 stdout 打印任何非协议字符）
pub fn run_native_host() -> i32 {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let shutdown = Arc::new(AtomicBool::new(false));
    let export_pool = ExportWorkerPool::new(
        EXPORT_WORKER_COUNT,
        EXPORT_QUEUE_CAPACITY,
        Arc::clone(&stdout),
        Arc::clone(&shutdown),
    );
    let stdout_pipe = Arc::clone(&stdout);
    let shutdown_pipe = Arc::clone(&shutdown);
    let push_submitter = export_pool.submitter();
    let quit_shutdown = Arc::clone(&shutdown);
    let quit_submitter = export_pool.submitter();

    // 响应 `clip-relay-reader.exe --quit` 全局退出信号，避免浏览器托管的 NativeHost 进程残留
    let _quit_guard =
        relay_core::ipc::spawn_quit_listener_named(crate::READER_QUIT_EVENT_NAME, move || {
            quit_shutdown.store(true, Ordering::Release);
            quit_submitter.close();
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::process::exit(0);
        });

    // 连接 GUI 侧的 Named Pipe（若 GUI 未启动则后台静默重连，完全不影响浏览器直接读 relay.db）
    // PushToBrowser 与 exportItems 共享同一有界工作池及 shutdown 协作取消标志；
    // 当 GUI 托盘退出广播 GuiToHostMessage::Shutdown 时，协同优雅退出避免任务管理器残留同名进程。
    let pipe_client = PipeClientHandle::spawn(move |gui_msg| {
        let is_shutdown = matches!(gui_msg, GuiToHostMessage::Shutdown);
        handle_gui_message(
            gui_msg,
            stdout_pipe.as_ref(),
            &push_submitter,
            shutdown_pipe.as_ref(),
            ReaderConfig::load,
        );
        if is_shutdown {
            push_submitter.close();
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::process::exit(0);
        }
    });

    let stdin = io::stdin();
    let reader = stdin.lock();
    let exit_code = run_native_host_loop_with_pool(
        reader,
        stdout,
        shutdown,
        export_pool,
        ReaderConfig::load,
        |msg| pipe_client.send(&msg),
    );
    drop(pipe_client);
    exit_code
}

#[cfg(test)]
fn run_native_host_loop<R, W, FLoadConfig, FPushAck>(
    reader: R,
    writer: Arc<Mutex<W>>,
    shutdown: Arc<AtomicBool>,
    worker_count: usize,
    queue_capacity: usize,
    load_config: FLoadConfig,
    send_push_ack: FPushAck,
) -> i32
where
    R: Read,
    W: Write + Send + 'static,
    FLoadConfig: FnMut() -> ReaderConfig,
    FPushAck: FnMut(HostToGuiMessage),
{
    let export_pool = ExportWorkerPool::new(
        worker_count,
        queue_capacity,
        Arc::clone(&writer),
        Arc::clone(&shutdown),
    );
    run_native_host_loop_with_pool(
        reader,
        writer,
        shutdown,
        export_pool,
        load_config,
        send_push_ack,
    )
}

fn run_native_host_loop_with_pool<R, W, FLoadConfig, FPushAck>(
    mut reader: R,
    writer: Arc<Mutex<W>>,
    shutdown: Arc<AtomicBool>,
    export_pool: ExportWorkerPool,
    mut load_config: FLoadConfig,
    mut send_push_ack: FPushAck,
) -> i32
where
    R: Read,
    W: Write + Send + 'static,
    FLoadConfig: FnMut() -> ReaderConfig,
    FPushAck: FnMut(HostToGuiMessage),
{
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let msg = match read_native_message(&mut reader) {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(_) => break,
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        let req: HostRequest = match serde_json::from_value(msg) {
            Ok(r) => r,
            Err(err) => {
                let err_resp = json!({
                    "type": "response",
                    "ok": false,
                    "error": format!("无效请求格式: {err}"),
                });
                if send_response_with_fallback(writer.as_ref(), None, &err_resp).is_err() {
                    break;
                }
                continue;
            }
        };

        let req_id = req.id.clone();
        let cfg = load_config();
        if req.method == "exportItems" {
            if let Err(err_resp) = export_pool.submit_export(req, cfg) {
                if send_response_with_fallback(writer.as_ref(), req_id.as_deref(), &err_resp)
                    .is_err()
                {
                    break;
                }
            }
            continue;
        }

        let resp = handle_request_encoded(req, &cfg, writer.as_ref(), &mut send_push_ack);
        if send_host_response_with_fallback(writer.as_ref(), req_id.as_deref(), &resp).is_err() {
            break;
        }
    }

    shutdown.store(true, Ordering::Release);
    export_pool.shutdown_and_join();

    0
}
