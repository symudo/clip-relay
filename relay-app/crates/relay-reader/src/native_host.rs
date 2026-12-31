use crate::config::{validate_local_db_path, ReaderConfig};
use crate::pipe::{GuiToHostMessage, HostToGuiMessage, PipeClientHandle};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use relay_core::ingest::{build_raw_export_from_loaded, LoadedRelayItem, RawExportPayload};
use relay_core::protocol::sha256_hex;
use relay_core::storage::{ItemKind, RelayDb};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// 512 KiB 原始二进制分片 -> Base64 编码后约 699 KB，加上 JSON 帧头严格低于 Chrome 1 MiB 单消息硬上限
pub const NATIVE_CHUNK_RAW_BYTES: usize = 512 * 1024;
/// 防御异常超大入站帧（Chrome 入站消息上限远高于 1 MiB，此处限制 16 MiB 防内存滥用）
const MAX_INBOUND_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// 有界导出线程池并发度（避免多份 500 MiB 归档同时驻留内存导致 OOM）
const EXPORT_WORKER_COUNT: usize = 2;
/// 有界导出等待队列容量（超出后立即返回 ok:false，绝不阻塞 stdin 调度线程）
const EXPORT_QUEUE_CAPACITY: usize = 4;

static FALLBACK_TRANSFER_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostRequest {
    #[serde(default)]
    id: Option<String>,
    method: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    item_ids: Option<Vec<String>>,
    #[serde(default)]
    unchecked_overrides: Option<HashMap<String, Vec<String>>>,
    #[serde(default)]
    restore_mode: Option<String>,
    #[serde(default)]
    transfer_id: Option<String>,
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default)]
    summary: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportHeaderInfo<'a> {
    transfer_id: &'a str,
    archive_name: &'a str,
    is_plain_text: bool,
    total_bytes: usize,
    total_chunks: usize,
    sha256: &'a str,
    file_count: usize,
    media_count: usize,
    restore_mode: Option<&'a str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChunkStartFrame<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(rename = "type")]
    frame_type: &'static str,
    event: String,
    header: ExportHeaderInfo<'a>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChunkDataFrame<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(rename = "type")]
    frame_type: &'static str,
    event: &'a str,
    transfer_id: &'a str,
    chunk_index: usize,
    total_chunks: usize,
    data_base64: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChunkEndFrame<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(rename = "type")]
    frame_type: &'static str,
    event: String,
    transfer_id: &'a str,
    ok: bool,
}

pub fn read_native_message<R: Read>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Ok(None);
    }
    if len > MAX_INBOUND_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Native Messaging 帧过大: {len} bytes"),
        ));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    let val: Value = serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 解析失败: {e}")))?;
    Ok(Some(val))
}

pub fn write_native_message<W: Write, T: Serialize + ?Sized>(
    writer: &mut W,
    msg: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 序列化失败: {e}")))?;
    write_native_payload(writer, &bytes)
}

fn write_native_payload<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    let len = u32::try_from(bytes.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Native Messaging 响应长度超出 u32",
        )
    })?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()
}

fn serialize_frame_into<T: Serialize + ?Sized>(
    msg: &T,
    wire_buf: &mut Vec<u8>,
) -> io::Result<()> {
    wire_buf.clear();
    serde_json::to_writer(wire_buf, msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 序列化失败: {e}")))
}

fn send_payload_locked<W: Write>(writer: &Mutex<W>, payload: &[u8]) -> io::Result<()> {
    let mut out = writer
        .lock()
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "stdout lock poisoned"))?;
    write_native_payload(&mut *out, payload)
}

fn send_locked<W: Write, T: Serialize + ?Sized>(writer: &Mutex<W>, msg: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 序列化失败: {e}")))?;
    send_payload_locked(writer, &bytes)
}

fn resolve_push_db_path(pipe_db_path: &str, cfg: &ReaderConfig) -> Result<PathBuf, String> {
    let configured = cfg.validated_db_path()?;
    let requested = validate_local_db_path(Path::new(pipe_db_path.trim()))?;
    let canon_configured = std::fs::canonicalize(&configured)
        .map_err(|e| format!("无法解析已配置数据库路径 {}: {e}", configured.display()))?;
    let canon_requested = std::fs::canonicalize(&requested)
        .map_err(|e| format!("无法解析推送请求数据库路径 {}: {e}", requested.display()))?;
    if canon_requested != canon_configured {
        return Err("拒绝推送非当前配置的数据库路径".to_string());
    }
    Ok(configured)
}

fn prepare_export_bytes(
    db_path: &Path,
    item_ids: &[String],
    unchecked_overrides: &HashMap<String, Vec<String>>,
    max_archive_mb: usize,
) -> Result<RawExportPayload, String> {
    if item_ids.is_empty() {
        return Err("请至少选择 1 条记录".to_string());
    }
    let loaded: Vec<LoadedRelayItem> = RelayDb::with_read_only_retry(db_path, |db| {
        let mut out = Vec::with_capacity(item_ids.len());
        for id in item_ids {
            let mut meta = db
                .get_item_meta(id)?
                .ok_or_else(|| format!("记录不存在或已被清理: {id}"))?;
            if let Some(override_unchecked) = unchecked_overrides.get(id) {
                meta.unchecked_paths = override_unchecked.clone();
            }
            let raw_bytes = db.get_item_bytes(id)?;
            out.push(LoadedRelayItem { meta, raw_bytes });
        }
        Ok(out)
    })?;

    build_raw_export_from_loaded(loaded, max_archive_mb)
}

fn is_shutdown(shutdown: Option<&AtomicBool>) -> bool {
    shutdown.is_some_and(|flag| flag.load(Ordering::Acquire))
}

#[allow(clippy::too_many_arguments)]
fn stream_chunk_frames<W: Write>(
    writer: &Mutex<W>,
    kind_prefix: &str,
    req_id: Option<&str>,
    transfer_id: &str,
    bytes: &[u8],
    archive_name: &str,
    is_plain_text: bool,
    file_count: usize,
    media_count: usize,
    restore_mode: Option<&str>,
) -> io::Result<usize> {
    stream_chunk_frames_with_shutdown(
        writer,
        kind_prefix,
        req_id,
        transfer_id,
        bytes,
        archive_name,
        is_plain_text,
        file_count,
        media_count,
        restore_mode,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn stream_chunk_frames_with_shutdown<W: Write>(
    writer: &Mutex<W>,
    kind_prefix: &str,
    req_id: Option<&str>,
    transfer_id: &str,
    bytes: &[u8],
    archive_name: &str,
    is_plain_text: bool,
    file_count: usize,
    media_count: usize,
    restore_mode: Option<&str>,
    shutdown: Option<&AtomicBool>,
) -> io::Result<usize> {
    if is_shutdown(shutdown) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "native host shutting down",
        ));
    }

    let sha = sha256_hex(bytes);
    let total_chunks = if bytes.is_empty() {
        1
    } else {
        bytes.len().div_ceil(NATIVE_CHUNK_RAW_BYTES)
    };
    let max_b64_len = bytes.len().min(NATIVE_CHUNK_RAW_BYTES).div_ceil(3) * 4;
    let mut b64_buf = String::with_capacity(max_b64_len);
    let mut wire_buf = Vec::with_capacity(max_b64_len + 512);

    if is_shutdown(shutdown) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "native host shutting down",
        ));
    }

    let start_frame = ChunkStartFrame {
        id: req_id,
        frame_type: "event",
        event: format!("{kind_prefix}Start"),
        header: ExportHeaderInfo {
            transfer_id,
            archive_name,
            is_plain_text,
            total_bytes: bytes.len(),
            total_chunks,
            sha256: &sha,
            file_count,
            media_count,
            restore_mode,
        },
    };
    serialize_frame_into(&start_frame, &mut wire_buf)?;
    send_payload_locked(writer, &wire_buf)?;

    let chunk_event = format!("{kind_prefix}Chunk");
    for chunk_idx in 0..total_chunks {
        if is_shutdown(shutdown) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "native host shutting down",
            ));
        }
        let start = chunk_idx * NATIVE_CHUNK_RAW_BYTES;
        let end = (start + NATIVE_CHUNK_RAW_BYTES).min(bytes.len());
        let slice = if start < bytes.len() {
            &bytes[start..end]
        } else {
            &[]
        };
        b64_buf.clear();
        BASE64.encode_string(slice, &mut b64_buf);
        let chunk_frame = ChunkDataFrame {
            id: req_id,
            frame_type: "event",
            event: &chunk_event,
            transfer_id,
            chunk_index: chunk_idx,
            total_chunks,
            data_base64: &b64_buf,
        };
        serialize_frame_into(&chunk_frame, &mut wire_buf)?;
        send_payload_locked(writer, &wire_buf)?;
    }

    if is_shutdown(shutdown) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "native host shutting down",
        ));
    }

    let end_frame = ChunkEndFrame {
        id: req_id,
        frame_type: "event",
        event: format!("{kind_prefix}End"),
        transfer_id,
        ok: true,
    };
    serialize_frame_into(&end_frame, &mut wire_buf)?;
    send_payload_locked(writer, &wire_buf)?;

    Ok(total_chunks)
}

struct ExportJob {
    req: HostRequest,
    cfg: ReaderConfig,
}

struct ExportWorkerPool {
    tx: Option<SyncSender<ExportJob>>,
    workers: Vec<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
}

impl ExportWorkerPool {
    fn new<W: Write + Send + 'static>(
        worker_count: usize,
        queue_capacity: usize,
        writer: Arc<Mutex<W>>,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        let worker_count = worker_count.max(1);
        let (tx, rx) = mpsc::sync_channel::<ExportJob>(queue_capacity);
        let rx = Arc::new(Mutex::new(rx));
        let mut workers = Vec::with_capacity(worker_count);

        for idx in 0..worker_count {
            let rx_worker = Arc::clone(&rx);
            let writer_worker = Arc::clone(&writer);
            let shutdown_worker = Arc::clone(&shutdown);
            let handle = thread::Builder::new()
                .name(format!("relay-export-worker-{idx}"))
                .spawn(move || {
                    loop {
                        if shutdown_worker.load(Ordering::Acquire) {
                            break;
                        }
                        let job = {
                            let Ok(guard) = rx_worker.lock() else {
                                break;
                            };
                            guard.recv()
                        };
                        let Ok(job) = job else {
                            break;
                        };
                        if shutdown_worker.load(Ordering::Acquire) {
                            break;
                        }
                        let resp = execute_export_request(
                            job.req,
                            &job.cfg,
                            writer_worker.as_ref(),
                            Some(shutdown_worker.as_ref()),
                        );
                        if shutdown_worker.load(Ordering::Acquire) {
                            break;
                        }
                        if send_locked(writer_worker.as_ref(), &resp).is_err() {
                            shutdown_worker.store(true, Ordering::Release);
                            break;
                        }
                    }
                })
                .expect("spawn export worker thread");
            workers.push(handle);
        }

        Self {
            tx: Some(tx),
            workers,
            shutdown,
        }
    }

    fn submit(&self, req: HostRequest, cfg: ReaderConfig) -> Result<(), Value> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(json!({
                "id": req.id,
                "type": "response",
                "ok": false,
                "error": "导出工作池已关闭",
            }));
        };
        match tx.try_send(ExportJob { req, cfg }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(job)) => Err(json!({
                "id": job.req.id,
                "type": "response",
                "ok": false,
                "error": "导出任务队列已满，请等待当前导出完成后重试",
            })),
            Err(TrySendError::Disconnected(job)) => Err(json!({
                "id": job.req.id,
                "type": "response",
                "ok": false,
                "error": "导出工作池不可用",
            })),
        }
    }

    fn shutdown_and_join(mut self) {
        self.shutdown.store(true, Ordering::Release);
        drop(self.tx.take());
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for ExportWorkerPool {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        drop(self.tx.take());
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn execute_export_request<W: Write>(
    req: HostRequest,
    cfg: &ReaderConfig,
    writer: &Mutex<W>,
    shutdown: Option<&AtomicBool>,
) -> Value {
    let req_id = req.id.clone();
    let wrap_err = |err: String| {
        json!({
            "id": req_id,
            "type": "response",
            "ok": false,
            "error": err,
        })
    };

    if is_shutdown(shutdown) {
        return wrap_err("native host shutting down".to_string());
    }

    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return wrap_err(err),
    };
    let item_ids = req
        .item_ids
        .or_else(|| req.item_id.map(|id| vec![id]))
        .unwrap_or_default();
    let overrides = req.unchecked_overrides.unwrap_or_default();
    match prepare_export_bytes(
        &db_path,
        &item_ids,
        &overrides,
        cfg.max_archive_mb.max(500),
    ) {
        Ok(payload) => {
            if is_shutdown(shutdown) {
                return wrap_err("native host shutting down".to_string());
            }
            let transfer_id = req_id.clone().unwrap_or_else(|| {
                let seq = FALLBACK_TRANSFER_SEQ.fetch_add(1, Ordering::Relaxed);
                format!(
                    "exp-{}-{seq}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis()
                )
            });
            let total_chunks = match stream_chunk_frames_with_shutdown(
                writer,
                "export",
                req_id.as_deref(),
                &transfer_id,
                &payload.raw_bytes,
                &payload.archive_name,
                payload.is_plain_text,
                payload.file_count,
                payload.media_count,
                req.restore_mode.as_deref(),
                shutdown,
            ) {
                Ok(n) => n,
                Err(err) => {
                    if let Some(flag) = shutdown {
                        if err.kind() != io::ErrorKind::InvalidData {
                            flag.store(true, Ordering::Release);
                        }
                    }
                    return wrap_err(format!("发送分片失败: {err}"));
                }
            };
            json!({
                "id": req_id,
                "type": "response",
                "ok": true,
                "transferId": transfer_id,
                "archiveName": payload.archive_name,
                "isPlainText": payload.is_plain_text,
                "totalBytes": payload.raw_bytes.len(),
                "totalChunks": total_chunks,
            })
        }
        Err(err) => wrap_err(err),
    }
}

/// 启动无头 Native Messaging 宿主主循环（严格零 GUI、零端口、绝不向 stdout 打印任何非协议字符）
pub fn run_native_host() -> i32 {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let stdout_pipe = Arc::clone(&stdout);

    // 连接 GUI 侧的 Named Pipe（若 GUI 未启动则后台静默重连，完全不影响浏览器直接读 relay.db）
    let pipe_client = PipeClientHandle::spawn(move |gui_msg| match gui_msg {
        GuiToHostMessage::DbChanged { db_path, revision } => {
            let _ = send_locked(
                &stdout_pipe,
                &json!({
                    "type": "event",
                    "event": "dbChanged",
                    "dbPath": db_path,
                    "revision": revision,
                }),
            );
        }
        GuiToHostMessage::PushToBrowser {
            transfer_id,
            db_path,
            item_ids,
            unchecked_overrides,
            restore_mode,
        } => {
            let stdout_bg = Arc::clone(&stdout_pipe);
            std::thread::spawn(move || {
                let cfg = ReaderConfig::load();
                let path = match resolve_push_db_path(&db_path, &cfg) {
                    Ok(p) => p,
                    Err(err) => {
                        let _ = send_locked(
                            &stdout_bg,
                            &json!({
                                "type": "event",
                                "event": "pushError",
                                "transferId": transfer_id,
                                "error": err,
                            }),
                        );
                        return;
                    }
                };
                match prepare_export_bytes(
                    &path,
                    &item_ids,
                    &unchecked_overrides,
                    cfg.max_archive_mb.max(500),
                ) {
                    Ok(payload) => {
                        let _ = stream_chunk_frames(
                            stdout_bg.as_ref(),
                            "push",
                            None,
                            &transfer_id,
                            &payload.raw_bytes,
                            &payload.archive_name,
                            payload.is_plain_text,
                            payload.file_count,
                            payload.media_count,
                            restore_mode.as_deref(),
                        );
                    }
                    Err(err) => {
                        let _ = send_locked(
                            &stdout_bg,
                            &json!({
                                "type": "event",
                                "event": "pushError",
                                "transferId": transfer_id,
                                "error": err,
                            }),
                        );
                    }
                }
            });
        }
        GuiToHostMessage::Pong => {}
    });

    let stdin = io::stdin();
    let reader = stdin.lock();
    let shutdown = Arc::new(AtomicBool::new(false));
    run_native_host_loop(
        reader,
        stdout,
        shutdown,
        EXPORT_WORKER_COUNT,
        EXPORT_QUEUE_CAPACITY,
        ReaderConfig::load,
        |msg| pipe_client.send(&msg),
    )
}

fn run_native_host_loop<R, W, FLoadConfig, FPushAck>(
    mut reader: R,
    writer: Arc<Mutex<W>>,
    shutdown: Arc<AtomicBool>,
    worker_count: usize,
    queue_capacity: usize,
    mut load_config: FLoadConfig,
    mut send_push_ack: FPushAck,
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

    loop {
        let msg = match read_native_message(&mut reader) {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(_) => break,
        };

        let req: HostRequest = match serde_json::from_value(msg) {
            Ok(r) => r,
            Err(err) => {
                if send_locked(
                    writer.as_ref(),
                    &json!({
                        "type": "response",
                        "ok": false,
                        "error": format!("无效请求格式: {err}"),
                    }),
                )
                .is_err()
                {
                    break;
                }
                continue;
            }
        };

        let cfg = load_config();
        if req.method == "exportItems" {
            if let Err(err_resp) = export_pool.submit(req, cfg) {
                if send_locked(writer.as_ref(), &err_resp).is_err() {
                    break;
                }
            }
            continue;
        }

        let resp = handle_request_with_config(req, &cfg, writer.as_ref(), &mut send_push_ack);
        if send_locked(writer.as_ref(), &resp).is_err() {
            break;
        }
    }

    shutdown.store(true, Ordering::Release);
    export_pool.shutdown_and_join();

    0
}

fn handle_request_with_config<W, FPushAck>(
    req: HostRequest,
    cfg: &ReaderConfig,
    writer: &Mutex<W>,
    mut send_push_ack: FPushAck,
) -> Value
where
    W: Write,
    FPushAck: FnMut(HostToGuiMessage),
{
    let req_id = req.id.clone();
    let wrap_err = |err: String| {
        json!({
            "id": req_id,
            "type": "response",
            "ok": false,
            "error": err,
        })
    };

    match req.method.as_str() {
        "ping" => {
            let db_path = match cfg.validated_db_path() {
                Ok(p) => p,
                Err(err) => return wrap_err(err),
            };
            json!({
                "id": req_id,
                "type": "response",
                "ok": true,
                "version": env!("CARGO_PKG_VERSION"),
                "dbPath": db_path.to_string_lossy(),
                "dbExists": db_path.exists(),
            })
        }
        "listItems" => {
            let db_path = match cfg.validated_db_path() {
                Ok(p) => p,
                Err(err) => return wrap_err(err),
            };
            let kind_filter = req.kind.as_deref().unwrap_or("all");
            match RelayDb::with_read_only_retry(&db_path, |db| {
                let mut items = db.list_item_summaries()?;
                let stats = db.stats()?;
                items.retain(|it| matches_kind(it.kind, it.pinned, kind_filter));
                Ok((items, stats))
            }) {
                Ok((items, stats)) => json!({
                    "id": req_id,
                    "type": "response",
                    "ok": true,
                    "dbPath": db_path.to_string_lossy(),
                    "items": items,
                    "stats": stats,
                }),
                Err(err) => wrap_err(err),
            }
        }
        "searchItems" => {
            let db_path = match cfg.validated_db_path() {
                Ok(p) => p,
                Err(err) => return wrap_err(err),
            };
            let query = req.query.as_deref().unwrap_or("");
            let kind_filter = req.kind.as_deref().unwrap_or("all");
            match RelayDb::with_read_only_retry(&db_path, |db| {
                let matched_ids: HashSet<String> =
                    db.search_item_ids(query)?.into_iter().collect();
                let mut items = db.list_item_summaries()?;
                let stats = db.stats()?;
                items.retain(|it| {
                    matched_ids.contains(&it.id) && matches_kind(it.kind, it.pinned, kind_filter)
                });
                Ok((items, stats))
            }) {
                Ok((items, stats)) => json!({
                    "id": req_id,
                    "type": "response",
                    "ok": true,
                    "dbPath": db_path.to_string_lossy(),
                    "items": items,
                    "stats": stats,
                }),
                Err(err) => wrap_err(err),
            }
        }
        "getItemDetail" => {
            let db_path = match cfg.validated_db_path() {
                Ok(p) => p,
                Err(err) => return wrap_err(err),
            };
            let Some(item_id) = req.item_id.as_deref() else {
                return wrap_err("缺少 itemId 参数".to_string());
            };
            match RelayDb::with_read_only_retry(&db_path, |db| db.get_item_meta(item_id)) {
                Ok(Some(meta)) => {
                    let thumb_base64 = meta.thumb_png.as_ref().map(|b| BASE64.encode(b));
                    json!({
                        "id": req_id,
                        "type": "response",
                        "ok": true,
                        "item": {
                            "id": meta.id,
                            "kind": meta.kind,
                            "title": meta.title,
                            "mime": meta.mime,
                            "rawSize": meta.raw_size,
                            "fileCount": meta.file_count,
                            "mediaCount": meta.media_count,
                            "estimatedTokens": meta.estimated_tokens,
                            "pinned": meta.pinned,
                            "createdAt": meta.created_at,
                            "updatedAt": meta.updated_at,
                            "previewText": meta.preview_text,
                            "thumbBase64": thumb_base64,
                            "manifest": meta.manifest,
                            "uncheckedPaths": meta.unchecked_paths,
                        }
                    })
                }
                Ok(None) => wrap_err("记录不存在或已被清理".to_string()),
                Err(err) => wrap_err(err),
            }
        }
        "exportItems" => execute_export_request(req, cfg, writer, None),
        "pushAck" => {
            send_push_ack(HostToGuiMessage::PushAck {
                transfer_id: req.transfer_id.unwrap_or_default(),
                ok: req.ok.unwrap_or(false),
                summary: req.summary.unwrap_or_default(),
            });
            json!({
                "id": req_id,
                "type": "response",
                "ok": true,
            })
        }
        other => wrap_err(format!("未知 Native Messaging 方法: {other}")),
    }
}

fn matches_kind(kind: ItemKind, pinned: bool, filter: &str) -> bool {
    match filter {
        "archive" => matches!(kind, ItemKind::Archive | ItemKind::Code),
        "image" => kind == ItemKind::Image,
        "file" => kind == ItemKind::File,
        "text" => kind == ItemKind::Text,
        "pinned" => pinned,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrips_native_messaging_length_prefixed_frames() {
        let mut buf = Vec::new();
        let payload = json!({ "id": "1", "method": "ping", "中文": "测试" });
        write_native_message(&mut buf, &payload).expect("write frame");

        let frame_len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        assert_eq!(frame_len, buf.len() - 4);

        let mut cursor = Cursor::new(buf);
        let decoded = read_native_message(&mut cursor)
            .expect("read frame")
            .expect("some frame");
        assert_eq!(decoded, payload);
        assert!(read_native_message(&mut cursor)
            .expect("eof returns none")
            .is_none());
    }

    fn decode_all_frames(buf: &[u8]) -> Vec<(usize, Value)> {
        let mut cursor = Cursor::new(buf);
        let mut out = Vec::new();
        while (cursor.position() as usize) < buf.len() {
            let pos = cursor.position() as usize;
            let wire_len = u32::from_le_bytes([
                buf[pos],
                buf[pos + 1],
                buf[pos + 2],
                buf[pos + 3],
            ]) as usize;
            let val = read_native_message(&mut cursor)
                .expect("read frame")
                .expect("some frame");
            out.push((wire_len, val));
        }
        out
    }

    #[test]
    fn chunks_large_payload_strictly_under_chrome_1mib_limit_with_sha256_integrity() {
        // 1.35 MiB deterministic payload -> must split into 3 chunks (512 KiB + 512 KiB + remainder)
        let raw: Vec<u8> = (0..(1_350 * 1024))
            .map(|i| ((i * 31 + 17) % 251) as u8)
            .collect();
        let expected_sha = sha256_hex(&raw);

        let sink = Mutex::new(Vec::<u8>::new());
        let total_chunks = stream_chunk_frames(
            &sink,
            "export",
            Some("req-42"),
            "tx-42",
            &raw,
            "large.zip",
            false,
            12,
            2,
            Some("zip"),
        )
        .expect("stream frames");
        assert_eq!(total_chunks, 3);

        let wire = sink.into_inner().unwrap();
        let frames = decode_all_frames(&wire);
        // 1 start + 3 chunks + 1 end
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[0].1["type"], "event");
        assert_eq!(frames[0].1["event"], "exportStart");
        assert_eq!(frames[0].1["id"], "req-42");
        assert_eq!(frames[0].1["header"]["transferId"], "tx-42");
        assert_eq!(frames[0].1["header"]["archiveName"], "large.zip");
        assert_eq!(frames[0].1["header"]["isPlainText"], false);
        assert_eq!(frames[0].1["header"]["totalBytes"], raw.len());
        assert_eq!(frames[0].1["header"]["totalChunks"], 3);
        assert_eq!(frames[0].1["header"]["sha256"], expected_sha);
        assert_eq!(frames[0].1["header"]["fileCount"], 12);
        assert_eq!(frames[0].1["header"]["mediaCount"], 2);
        assert_eq!(frames[0].1["header"]["restoreMode"], "zip");

        let mut reassembled = Vec::new();
        for (idx, (wire_len, frame)) in frames.iter().enumerate() {
            assert!(
                *wire_len < 1024 * 1024,
                "every Native Messaging frame must stay strictly below Chrome 1 MiB limit, got {wire_len}"
            );
            if idx >= 1 && idx <= 3 {
                assert_eq!(frame["type"], "event");
                assert_eq!(frame["event"], "exportChunk");
                assert_eq!(frame["id"], "req-42");
                assert_eq!(frame["transferId"], "tx-42");
                assert_eq!(frame["chunkIndex"], idx - 1);
                assert_eq!(frame["totalChunks"], 3);
                let b64 = frame["dataBase64"].as_str().unwrap();
                reassembled.extend_from_slice(&BASE64.decode(b64).unwrap());
            }
        }
        assert_eq!(frames[4].1["type"], "event");
        assert_eq!(frames[4].1["event"], "exportEnd");
        assert_eq!(frames[4].1["id"], "req-42");
        assert_eq!(frames[4].1["transferId"], "tx-42");
        assert_eq!(frames[4].1["ok"], true);
        assert_eq!(reassembled, raw);
        assert_eq!(sha256_hex(&reassembled), expected_sha);
    }

    fn create_test_db_with_text(path: &Path, text: &str) -> String {
        let mut db = RelayDb::open_path(path).expect("open test db");
        let mut ra = relay_core::protocol::ArchiveReassembler::default();
        let settings = relay_core::storage::RelaySettings::default();
        let _ = relay_core::ingest::ingest_text(&mut db, &mut ra, text.to_string(), &settings)
            .expect("ingest text");
        let items = db.list_item_summaries().expect("list items");
        let id = items.first().expect("inserted item").id.clone();
        db.prepare_clean_close();
        id
    }

    #[test]
    fn native_host_methods_ignore_caller_supplied_db_path_and_use_configured_db() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let configured_db = tmp.path().join("configured.db");
        let other_db = tmp.path().join("other.db");

        let configured_id = create_test_db_with_text(&configured_db, "configured-secret-alpha");
        let other_id = create_test_db_with_text(&other_db, "other-db-secret-beta");

        let mut cfg = ReaderConfig::default();
        cfg.db_path = Some(configured_db.to_string_lossy().into_owned());

        let hostile_paths = [
            other_db.to_string_lossy().into_owned(),
            format!("{}/../other.db", tmp.path().display()),
            r"\\attacker-host\share\relay.db".to_string(),
            r"\\.\pipe\ClipRelay_Reader_v1".to_string(),
        ];

        for hostile in &hostile_paths {
            let sink = Mutex::new(Vec::<u8>::new());
            // ping must always report configured dbPath
            let req: HostRequest = serde_json::from_value(json!({
                "id": "p1",
                "method": "ping",
                "dbPath": hostile,
            }))
            .expect("parse ping");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["dbPath"], configured_db.to_string_lossy().as_ref());
            assert_eq!(resp["dbExists"], true);

            // listItems must only list items from configured_db
            let req: HostRequest = serde_json::from_value(json!({
                "id": "l1",
                "method": "listItems",
                "dbPath": hostile,
            }))
            .expect("parse listItems");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["dbPath"], configured_db.to_string_lossy().as_ref());
            let items = resp["items"].as_array().expect("items array");
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["id"], configured_id);

            // searchItems must not find text from other_db
            let req: HostRequest = serde_json::from_value(json!({
                "id": "s1",
                "method": "searchItems",
                "query": "other-db-secret-beta",
                "dbPath": hostile,
            }))
            .expect("parse searchItems");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["items"].as_array().expect("items").len(), 0);

            // getItemDetail must not find item from other_db
            let req: HostRequest = serde_json::from_value(json!({
                "id": "g1",
                "method": "getItemDetail",
                "itemId": other_id,
                "dbPath": hostile,
            }))
            .expect("parse getItemDetail");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], false);

            // exportItems must not export item from other_db
            let export_sink = Mutex::new(Vec::<u8>::new());
            let req: HostRequest = serde_json::from_value(json!({
                "id": "e1",
                "method": "exportItems",
                "itemIds": [other_id],
                "dbPath": hostile,
            }))
            .expect("parse exportItems");
            let resp = handle_request_with_config(req, &cfg, &export_sink, |_| {});
            assert_eq!(resp["ok"], false);
            assert!(export_sink.into_inner().unwrap().is_empty());
        }

        // Valid export from configured_db still succeeds even if hostile dbPath is sent
        let export_sink = Mutex::new(Vec::<u8>::new());
        let req: HostRequest = serde_json::from_value(json!({
            "id": "e2",
            "method": "exportItems",
            "itemIds": [configured_id],
            "dbPath": r"\\attacker-host\share\relay.db",
        }))
        .expect("parse exportItems");
        let resp = handle_request_with_config(req, &cfg, &export_sink, |_| {});
        assert_eq!(resp["ok"], true);
        let frames = decode_all_frames(&export_sink.into_inner().unwrap());
        assert!(!frames.is_empty());
    }

    #[test]
    fn ping_handles_missing_local_db_and_rejects_invalid_configured_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing_local = tmp.path().join("does-not-exist.db");
        let mut cfg = ReaderConfig::default();
        cfg.db_path = Some(missing_local.to_string_lossy().into_owned());
        let sink = Mutex::new(Vec::<u8>::new());

        let req: HostRequest = serde_json::from_value(json!({
            "id": "p-missing",
            "method": "ping",
        }))
        .expect("parse ping");
        let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["dbExists"], false);

        for invalid in [
            r"\\evil\share\relay.db",
            r"\\.\pipe\ClipRelay_Reader_v1",
            "relative/relay.db",
            "/tmp/a/../b/relay.db",
        ] {
            cfg.db_path = Some(invalid.to_string());
            let req: HostRequest = serde_json::from_value(json!({
                "id": "p-bad",
                "method": "ping",
            }))
            .expect("parse ping");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(
                resp["ok"], false,
                "invalid configured path must be rejected: {invalid}"
            );
        }
    }

    #[test]
    fn push_to_browser_pins_db_path_to_configured_database_and_rejects_unc_or_mismatch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let configured_db = tmp.path().join("configured.db");
        let other_db = tmp.path().join("other.db");
        let _ = create_test_db_with_text(&configured_db, "alpha");
        let _ = create_test_db_with_text(&other_db, "beta");

        let mut cfg = ReaderConfig::default();
        cfg.db_path = Some(configured_db.to_string_lossy().into_owned());

        let ok_path = resolve_push_db_path(&configured_db.to_string_lossy(), &cfg)
            .expect("matching configured DB path must be accepted");
        assert_eq!(ok_path, configured_db);

        for rejected in [
            other_db.to_string_lossy().into_owned(),
            r"\\attacker\share\relay.db".to_string(),
            "//attacker/share/relay.db".to_string(),
            r"\\.\pipe\ClipRelay_Reader_v1".to_string(),
            r"\\?\C:\relay.db".to_string(),
            "relative.db".to_string(),
            format!("{}/../other.db", tmp.path().display()),
        ] {
            assert!(
                resolve_push_db_path(&rejected, &cfg).is_err(),
                "PushToBrowser must reject untrusted or mismatched db_path: {rejected:?}"
            );
        }
    }

    #[test]
    fn stream_chunk_frames_preserves_push_schema_and_empty_payload_edge_case() {
        let sink = Mutex::new(Vec::<u8>::new());
        let total_chunks = stream_chunk_frames(
            &sink,
            "push",
            None,
            "push-empty-1",
            &[],
            "empty.txt",
            true,
            1,
            0,
            None,
        )
        .expect("stream empty payload");
        assert_eq!(total_chunks, 1);

        let wire = sink.into_inner().unwrap();
        let frames = decode_all_frames(&wire);
        assert_eq!(frames.len(), 3);

        let expected_sha = sha256_hex(&[]);
        assert_eq!(
            frames[0].1,
            json!({
                "type": "event",
                "event": "pushStart",
                "header": {
                    "transferId": "push-empty-1",
                    "archiveName": "empty.txt",
                    "isPlainText": true,
                    "totalBytes": 0,
                    "totalChunks": 1,
                    "sha256": expected_sha,
                    "fileCount": 1,
                    "mediaCount": 0,
                    "restoreMode": Value::Null,
                }
            })
        );
        assert!(frames[0].1.get("id").is_none());

        assert_eq!(
            frames[1].1,
            json!({
                "type": "event",
                "event": "pushChunk",
                "transferId": "push-empty-1",
                "chunkIndex": 0,
                "totalChunks": 1,
                "dataBase64": "",
            })
        );
        assert!(frames[1].1.get("id").is_none());

        assert_eq!(
            frames[2].1,
            json!({
                "type": "event",
                "event": "pushEnd",
                "transferId": "push-empty-1",
                "ok": true,
            })
        );
        assert!(frames[2].1.get("id").is_none());
    }

    #[test]
    fn prepare_export_bytes_skips_encode_archive_parts() {
        use relay_core::ingest::ingest_paths;
        use relay_core::protocol::encode_archive_parts_call_count;
        use relay_core::storage::RelaySettings;

        let tmp = tempfile::tempdir().expect("tempdir");
        let folder = tmp.path().join("demo");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("hello.txt"), b"hello streaming world").unwrap();

        let db_path = tmp.path().join("relay.db");
        let item_id = {
            let mut db = RelayDb::open_path(&db_path).expect("open db");
            let settings = RelaySettings::default();
            let (item, _) = ingest_paths(&mut db, &[folder], &settings).expect("ingest");
            item.id
        };

        let calls_before = encode_archive_parts_call_count();
        let payload = prepare_export_bytes(&db_path, &[item_id], &HashMap::new(), 500)
            .expect("prepare export bytes");
        let calls_after = encode_archive_parts_call_count();

        assert_eq!(
            calls_after, calls_before,
            "prepare_export_bytes must not invoke encode_archive_parts"
        );
        assert!(!payload.is_plain_text);
        assert_eq!(payload.archive_name, "demo.zip");
        assert_eq!(payload.file_count, 1);
        assert!(!payload.raw_bytes.is_empty());
    }

    #[test]
    fn stream_chunk_frames_emits_start_before_later_chunks_and_aborts_on_write_error() {
        struct FailAfterNFrames {
            max_frames: usize,
            flushed_frames: usize,
            buf: Vec<u8>,
        }

        impl Write for FailAfterNFrames {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if self.flushed_frames >= self.max_frames {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "browser closed"));
                }
                self.buf.extend_from_slice(data);
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                self.flushed_frames += 1;
                Ok(())
            }
        }

        // 4 chunks (2 MiB) payload, but sink fails right after Start frame is flushed.
        let raw = vec![0xABu8; 2 * 1024 * 1024];
        let sink = Mutex::new(FailAfterNFrames {
            max_frames: 1,
            flushed_frames: 0,
            buf: Vec::new(),
        });

        let err = stream_chunk_frames(
            &sink,
            "push",
            None,
            "tx-abort",
            &raw,
            "big.zip",
            false,
            1,
            0,
            None,
        )
        .expect_err("should fail when sink disconnects after Start frame");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

        let inner = sink.into_inner().unwrap();
        assert_eq!(inner.flushed_frames, 1);
        let frames = decode_all_frames(&inner.buf);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1["event"], "pushStart");
        assert_eq!(frames[0].1["header"]["totalChunks"], 4);
    }

    #[cfg(target_os = "linux")]
    fn read_vm_hwm_kib() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                return rest.split_whitespace().next()?.parse::<u64>().ok();
            }
        }
        None
    }

    #[cfg(not(target_os = "linux"))]
    fn read_vm_hwm_kib() -> Option<u64> {
        None
    }

    fn make_synthetic_50mb_loaded_item() -> LoadedRelayItem {
        use relay_core::storage::RelayItemMeta;

        let size = 50 * 1024 * 1024;
        let mut raw_bytes = vec![0u8; size];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for chunk in raw_bytes.chunks_exact_mut(8) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            chunk.copy_from_slice(&state.to_le_bytes());
        }
        let meta = RelayItemMeta {
            id: "bench-50mb".to_string(),
            kind: ItemKind::Archive,
            title: "synthetic_50mb.zip".to_string(),
            mime: "application/zip".to_string(),
            raw_size: size,
            file_count: 1,
            media_count: 0,
            pinned: false,
            created_at: 0,
            updated_at: 0,
            blob_sha256: String::new(),
            preview_text: String::new(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
            estimated_tokens: 0,
        };
        LoadedRelayItem { meta, raw_bytes }
    }

    struct TimingSink {
        start: std::time::Instant,
        flushes: usize,
        first_chunk_elapsed_ms: Option<f64>,
        bytes_written: usize,
    }

    impl TimingSink {
        fn new(start: std::time::Instant) -> Self {
            Self {
                start,
                flushes: 0,
                first_chunk_elapsed_ms: None,
                bytes_written: 0,
            }
        }
    }

    impl Write for TimingSink {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.bytes_written += data.len();
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            // Frame 1 is Start, Frame 2 is Chunk 0
            if self.flushes == 2 && self.first_chunk_elapsed_ms.is_none() {
                self.first_chunk_elapsed_ms = Some(self.start.elapsed().as_secs_f64() * 1000.0);
            }
            Ok(())
        }
    }

    #[test]
    #[ignore]
    fn benchmark_50mb_baseline_buffered_export() {
        use relay_core::ingest::build_outbound_payload_from_loaded;

        let loaded = make_synthetic_50mb_loaded_item();
        let t0 = std::time::Instant::now();
        let sink = Mutex::new(TimingSink::new(t0));

        // Baseline path: build_outbound_payload_from_loaded(..., 0, 500) + buffered Vec<Value> frames
        let payload = build_outbound_payload_from_loaded(vec![loaded], 0, 500).expect("baseline");
        let bytes = payload.raw_zip_bytes.expect("raw zip");
        let sha = sha256_hex(&bytes);
        let total_chunks = bytes.len().div_ceil(NATIVE_CHUNK_RAW_BYTES);
        let mut frames = Vec::with_capacity(total_chunks + 2);
        frames.push(json!({
            "type": "event",
            "event": "exportStart",
            "id": "bench-1",
            "header": {
                "transferId": "bench-1",
                "archiveName": payload.archive_name,
                "isPlainText": payload.is_plain_text,
                "totalBytes": bytes.len(),
                "totalChunks": total_chunks,
                "sha256": sha,
                "fileCount": payload.file_count,
                "mediaCount": payload.media_count,
                "restoreMode": "zip",
            }
        }));
        for chunk_idx in 0..total_chunks {
            let start = chunk_idx * NATIVE_CHUNK_RAW_BYTES;
            let end = (start + NATIVE_CHUNK_RAW_BYTES).min(bytes.len());
            frames.push(json!({
                "type": "event",
                "event": "exportChunk",
                "id": "bench-1",
                "transferId": "bench-1",
                "chunkIndex": chunk_idx,
                "totalChunks": total_chunks,
                "dataBase64": BASE64.encode(&bytes[start..end]),
            }));
        }
        frames.push(json!({
            "type": "event",
            "event": "exportEnd",
            "id": "bench-1",
            "transferId": "bench-1",
            "ok": true,
        }));
        for frame in &frames {
            send_locked(&sink, frame).expect("send frame");
        }
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let stats = sink.into_inner().unwrap();
        let peak_mib = read_vm_hwm_kib().map(|k| k as f64 / 1024.0).unwrap_or(0.0);
        println!(
            "[BENCH baseline] total_ms={:.2} first_chunk_ms={:.2} peak_rss_mib={:.2} wire_bytes={}",
            total_ms,
            stats.first_chunk_elapsed_ms.unwrap_or(0.0),
            peak_mib,
            stats.bytes_written
        );
    }

    #[test]
    #[ignore]
    fn benchmark_50mb_streaming_raw_export() {
        let loaded = make_synthetic_50mb_loaded_item();
        let t0 = std::time::Instant::now();
        let sink = Mutex::new(TimingSink::new(t0));

        // Optimized path: build_raw_export_from_loaded + stream_chunk_frames
        let payload = build_raw_export_from_loaded(vec![loaded], 500).expect("raw export");
        let total_chunks = stream_chunk_frames(
            &sink,
            "export",
            Some("bench-1"),
            "bench-1",
            &payload.raw_bytes,
            &payload.archive_name,
            payload.is_plain_text,
            payload.file_count,
            payload.media_count,
            Some("zip"),
        )
        .expect("stream frames");
        assert_eq!(total_chunks, 100);
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let stats = sink.into_inner().unwrap();
        let peak_mib = read_vm_hwm_kib().map(|k| k as f64 / 1024.0).unwrap_or(0.0);
        println!(
            "[BENCH streaming] total_ms={:.2} first_chunk_ms={:.2} peak_rss_mib={:.2} wire_bytes={}",
            total_ms,
            stats.first_chunk_elapsed_ms.unwrap_or(0.0),
            peak_mib,
            stats.bytes_written
        );
    }

    struct MockPipeState {
        buf: std::collections::VecDeque<u8>,
        closed: bool,
    }

    struct MockPipeReader {
        state: Arc<(Mutex<MockPipeState>, std::sync::Condvar)>,
    }

    struct MockPipeWriter {
        state: Arc<(Mutex<MockPipeState>, std::sync::Condvar)>,
    }

    fn mock_pipe() -> (MockPipeWriter, MockPipeReader) {
        let state = Arc::new((
            Mutex::new(MockPipeState {
                buf: std::collections::VecDeque::new(),
                closed: false,
            }),
            std::sync::Condvar::new(),
        ));
        (
            MockPipeWriter {
                state: Arc::clone(&state),
            },
            MockPipeReader { state },
        )
    }

    impl Read for MockPipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap();
            while guard.buf.is_empty() && !guard.closed {
                guard = cv.wait(guard).unwrap();
            }
            if guard.buf.is_empty() && guard.closed {
                return Ok(0);
            }
            let n = out.len().min(guard.buf.len());
            for byte in out.iter_mut().take(n) {
                *byte = guard.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    impl Write for MockPipeWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap();
            if guard.closed {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "mock pipe closed"));
            }
            guard.buf.extend(data);
            cv.notify_all();
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for MockPipeWriter {
        fn drop(&mut self) {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap();
            guard.closed = true;
            cv.notify_all();
        }
    }

    fn create_test_db_with_archive(path: &Path, size_bytes: usize) -> (String, Vec<u8>) {
        use relay_core::storage::NewItemInput;

        let mut raw_bytes = vec![0u8; size_bytes];
        let mut state: u64 = 0x517c_c1b7_2722_0a95;
        for chunk in raw_bytes.chunks_exact_mut(8) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            chunk.copy_from_slice(&state.to_le_bytes());
        }

        let mut db = RelayDb::open_path(path).expect("open test db");
        let meta = db
            .insert_item(NewItemInput {
                kind: ItemKind::Archive,
                title: "large_export.zip".to_string(),
                mime: "application/zip".to_string(),
                raw_bytes: raw_bytes.clone(),
                file_count: 4,
                media_count: 1,
                estimated_tokens: 0,
                preview_text: "large archive".to_string(),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert archive");
        db.prepare_clean_close();
        (meta.id, raw_bytes)
    }

    struct SlowChunkPipeWriter {
        inner: MockPipeWriter,
        pending_frame: Vec<u8>,
        chunk_delay: std::time::Duration,
    }

    impl SlowChunkPipeWriter {
        fn new(inner: MockPipeWriter, chunk_delay: std::time::Duration) -> Self {
            Self {
                inner,
                pending_frame: Vec::new(),
                chunk_delay,
            }
        }
    }

    impl Write for SlowChunkPipeWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.pending_frame.extend_from_slice(data);
            self.inner.write(data)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()?;
            let is_chunk = self
                .pending_frame
                .get(4..)
                .and_then(|body| serde_json::from_slice::<Value>(body).ok())
                .is_some_and(|v| v["event"] == "exportChunk");
            self.pending_frame.clear();
            if is_chunk {
                thread::sleep(self.chunk_delay);
            }
            Ok(())
        }
    }

    #[test]
    fn concurrent_ping_and_list_items_complete_before_large_export_finishes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("concurrent.db");
        let (archive_id, raw_bytes) = create_test_db_with_archive(&db_path, 12 * 1024 * 1024);
        let expected_sha = sha256_hex(&raw_bytes);

        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        };

        let (mut stdin_tx, stdin_rx) = mock_pipe();
        let (stdout_tx, mut stdout_rx) = mock_pipe();
        let stdout_writer = Arc::new(Mutex::new(SlowChunkPipeWriter::new(
            stdout_tx,
            std::time::Duration::from_millis(5),
        )));
        let shutdown = Arc::new(AtomicBool::new(false));
        let cfg_clone = cfg.clone();

        let host_handle = thread::spawn(move || {
            run_native_host_loop(
                stdin_rx,
                stdout_writer,
                shutdown,
                EXPORT_WORKER_COUNT,
                EXPORT_QUEUE_CAPACITY,
                move || cfg_clone.clone(),
                |_| {},
            )
        });

        write_native_message(
            &mut stdin_tx,
            &json!({
                "id": "exp-1",
                "method": "exportItems",
                "itemIds": [archive_id],
                "restoreMode": "zip",
            }),
        )
        .expect("write exportItems");
        write_native_message(&mut stdin_tx, &json!({ "id": "ping-1", "method": "ping" }))
            .expect("write ping");
        write_native_message(
            &mut stdin_tx,
            &json!({ "id": "list-1", "method": "listItems", "kind": "all" }),
        )
        .expect("write listItems");

        let mut ping_seq = None;
        let mut list_seq = None;
        let mut export_start_seq = None;
        let mut export_end_seq = None;
        let mut export_resp_seq = None;
        let mut expected_chunk_idx = 0usize;
        let mut reassembled = Vec::new();
        let mut frame_seq = 0usize;

        while ping_seq.is_none() || list_seq.is_none() || export_resp_seq.is_none() {
            let msg = read_native_message(&mut stdout_rx)
                .expect("read frame")
                .expect("unexpected eof");
            match (msg["type"].as_str(), msg["event"].as_str(), msg["id"].as_str()) {
                (Some("response"), None, Some("ping-1")) => {
                    assert_eq!(msg["ok"], true);
                    ping_seq = Some(frame_seq);
                }
                (Some("response"), None, Some("list-1")) => {
                    assert_eq!(msg["ok"], true);
                    assert_eq!(msg["items"].as_array().unwrap().len(), 1);
                    list_seq = Some(frame_seq);
                }
                (Some("event"), Some("exportStart"), Some("exp-1")) => {
                    assert_eq!(msg["header"]["totalBytes"], raw_bytes.len());
                    assert_eq!(msg["header"]["sha256"], expected_sha);
                    export_start_seq = Some(frame_seq);
                }
                (Some("event"), Some("exportChunk"), Some("exp-1")) => {
                    assert!(export_start_seq.is_some(), "exportChunk before exportStart");
                    assert_eq!(msg["chunkIndex"], expected_chunk_idx);
                    expected_chunk_idx += 1;
                    let b64 = msg["dataBase64"].as_str().unwrap();
                    reassembled.extend_from_slice(&BASE64.decode(b64).unwrap());
                }
                (Some("event"), Some("exportEnd"), Some("exp-1")) => {
                    assert_eq!(msg["ok"], true);
                    export_end_seq = Some(frame_seq);
                }
                (Some("response"), None, Some("exp-1")) => {
                    assert_eq!(msg["ok"], true);
                    assert_eq!(msg["totalBytes"], raw_bytes.len());
                    assert_eq!(msg["totalChunks"], expected_chunk_idx);
                    export_resp_seq = Some(frame_seq);
                }
                other => panic!("unexpected frame: {other:?} -> {msg}"),
            }
            frame_seq += 1;
        }

        drop(stdin_tx);
        assert_eq!(host_handle.join().expect("join host"), 0);

        let end_seq = export_end_seq.expect("exportEnd received");
        let resp_seq = export_resp_seq.expect("export response received");
        assert!(
            ping_seq.unwrap() < end_seq,
            "ping response ({ping_seq:?}) must arrive before exportEnd ({end_seq})"
        );
        assert!(
            list_seq.unwrap() < end_seq,
            "listItems response ({list_seq:?}) must arrive before exportEnd ({end_seq})"
        );
        assert!(
            export_start_seq.unwrap() < end_seq && end_seq < resp_seq,
            "export frame order must be exportStart -> exportChunk* -> exportEnd -> response"
        );
        assert_eq!(reassembled, raw_bytes);
        assert_eq!(sha256_hex(&reassembled), expected_sha);
    }

    #[test]
    fn export_items_does_not_execute_synchronously_on_stdin_thread() {
        struct ThreadTrackingWriter {
            inner: MockPipeWriter,
            pending: Vec<u8>,
            recorded: Arc<Mutex<Vec<(String, thread::ThreadId)>>>,
        }

        impl Write for ThreadTrackingWriter {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.pending.extend_from_slice(data);
                self.inner.write(data)
            }

            fn flush(&mut self) -> io::Result<()> {
                self.inner.flush()?;
                if let Some(body) = self.pending.get(4..) {
                    if let Ok(val) = serde_json::from_slice::<Value>(body) {
                        let label = if let Some(ev) = val["event"].as_str() {
                            ev.to_string()
                        } else {
                            format!("response:{}", val["id"].as_str().unwrap_or(""))
                        };
                        self.recorded
                            .lock()
                            .unwrap()
                            .push((label, thread::current().id()));
                    }
                }
                self.pending.clear();
                Ok(())
            }
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("thread_check.db");
        let (archive_id, _) = create_test_db_with_archive(&db_path, 2 * 1024 * 1024);

        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        };

        let (mut stdin_tx, stdin_rx) = mock_pipe();
        let (stdout_tx, mut stdout_rx) = mock_pipe();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::new(Mutex::new(ThreadTrackingWriter {
            inner: stdout_tx,
            pending: Vec::new(),
            recorded: Arc::clone(&recorded),
        }));
        let shutdown = Arc::new(AtomicBool::new(false));
        let stdin_tid_slot = Arc::new(Mutex::new(None));
        let stdin_tid_writer = Arc::clone(&stdin_tid_slot);

        let host_handle = thread::spawn(move || {
            *stdin_tid_writer.lock().unwrap() = Some(thread::current().id());
            run_native_host_loop(
                stdin_rx,
                writer,
                shutdown,
                EXPORT_WORKER_COUNT,
                EXPORT_QUEUE_CAPACITY,
                move || cfg.clone(),
                |_| {},
            )
        });

        write_native_message(
            &mut stdin_tx,
            &json!({ "id": "exp-tid", "method": "exportItems", "itemIds": [archive_id] }),
        )
        .unwrap();
        write_native_message(&mut stdin_tx, &json!({ "id": "ping-tid", "method": "ping" }))
            .unwrap();

        let mut saw_export_resp = false;
        let mut saw_ping_resp = false;
        while !saw_export_resp || !saw_ping_resp {
            let msg = read_native_message(&mut stdout_rx).unwrap().unwrap();
            if msg["type"] == "response" && msg["id"] == "exp-tid" {
                assert_eq!(msg["ok"], true);
                saw_export_resp = true;
            } else if msg["type"] == "response" && msg["id"] == "ping-tid" {
                assert_eq!(msg["ok"], true);
                saw_ping_resp = true;
            }
        }

        drop(stdin_tx);
        assert_eq!(host_handle.join().unwrap(), 0);

        let stdin_tid = stdin_tid_slot.lock().unwrap().expect("stdin tid captured");
        let events = recorded.lock().unwrap();
        let ping_tid = events
            .iter()
            .find(|(label, _)| label == "response:ping-tid")
            .map(|(_, tid)| *tid)
            .expect("ping recorded");
        assert_eq!(ping_tid, stdin_tid, "ping must execute on stdin thread");

        for (label, tid) in events.iter() {
            if matches!(
                label.as_str(),
                "exportStart" | "exportChunk" | "exportEnd" | "response:exp-tid"
            ) {
                assert_ne!(
                    *tid, stdin_tid,
                    "{label} must run on worker pool thread, not stdin reader thread"
                );
            }
        }
    }

    #[test]
    fn export_queue_saturation_rejects_excess_without_blocking_ping() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("saturation.db");
        let (archive_id, _) = create_test_db_with_archive(&db_path, 4 * 1024 * 1024);

        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        };

        let (mut stdin_tx, stdin_rx) = mock_pipe();
        let (stdout_tx, mut stdout_rx) = mock_pipe();
        let writer = Arc::new(Mutex::new(SlowChunkPipeWriter::new(
            stdout_tx,
            std::time::Duration::from_millis(15),
        )));
        let shutdown = Arc::new(AtomicBool::new(false));

        // 1 worker + 1 queued job => 3rd concurrent export must be rejected immediately.
        let host_handle = thread::spawn(move || {
            run_native_host_loop(
                stdin_rx,
                writer,
                shutdown,
                1,
                1,
                move || cfg.clone(),
                |_| {},
            )
        });

        write_native_message(
            &mut stdin_tx,
            &json!({ "id": "exp-1", "method": "exportItems", "itemIds": [archive_id] }),
        )
        .unwrap();

        // Wait until worker 1 has dequeued exp-1 and emitted exportStart.
        loop {
            let msg = read_native_message(&mut stdout_rx).unwrap().unwrap();
            if msg["event"] == "exportStart" && msg["id"] == "exp-1" {
                break;
            }
        }

        // Fill the 1-slot queue with exp-2, overflow with exp-3, and immediately send ping.
        write_native_message(
            &mut stdin_tx,
            &json!({ "id": "exp-2", "method": "exportItems", "itemIds": [archive_id] }),
        )
        .unwrap();
        write_native_message(
            &mut stdin_tx,
            &json!({ "id": "exp-3", "method": "exportItems", "itemIds": [archive_id] }),
        )
        .unwrap();
        write_native_message(&mut stdin_tx, &json!({ "id": "ping-sat", "method": "ping" }))
            .unwrap();

        let mut exp3_rejected_before_exp1_done = false;
        let mut ping_ok_before_exp1_done = false;
        let mut exp1_done = false;
        let mut exp2_done = false;

        while !exp1_done || !exp2_done || !exp3_rejected_before_exp1_done || !ping_ok_before_exp1_done
        {
            let msg = read_native_message(&mut stdout_rx).unwrap().unwrap();
            if msg["type"] == "response" {
                match msg["id"].as_str() {
                    Some("exp-3") => {
                        assert_eq!(msg["ok"], false);
                        assert!(msg["error"].as_str().is_some_and(|s| !s.is_empty()));
                        assert!(!exp1_done, "queue-full error should arrive before exp-1 ends");
                        exp3_rejected_before_exp1_done = true;
                    }
                    Some("ping-sat") => {
                        assert_eq!(msg["ok"], true);
                        assert!(!exp1_done, "ping must not block behind saturated export queue");
                        ping_ok_before_exp1_done = true;
                    }
                    Some("exp-1") => {
                        assert_eq!(msg["ok"], true);
                        exp1_done = true;
                    }
                    Some("exp-2") => {
                        assert_eq!(msg["ok"], true);
                        exp2_done = true;
                    }
                    _ => {}
                }
            }
        }

        drop(stdin_tx);
        assert_eq!(host_handle.join().unwrap(), 0);
        assert!(exp3_rejected_before_exp1_done);
        assert!(ping_ok_before_exp1_done);
    }

    #[test]
    fn closing_stdin_mid_export_cancels_streaming_and_exits_cleanly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("shutdown.db");
        // 16 MiB => 32 chunks
        let (archive_id, _) = create_test_db_with_archive(&db_path, 16 * 1024 * 1024);

        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        };

        let (mut stdin_tx, stdin_rx) = mock_pipe();
        let (stdout_tx, mut stdout_rx) = mock_pipe();
        let writer = Arc::new(Mutex::new(SlowChunkPipeWriter::new(
            stdout_tx,
            std::time::Duration::from_millis(20),
        )));
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_check = Arc::clone(&shutdown);

        let host_handle = thread::spawn(move || {
            run_native_host_loop(
                stdin_rx,
                writer,
                shutdown,
                EXPORT_WORKER_COUNT,
                EXPORT_QUEUE_CAPACITY,
                move || cfg.clone(),
                |_| {},
            )
        });

        write_native_message(
            &mut stdin_tx,
            &json!({ "id": "exp-cancel", "method": "exportItems", "itemIds": [archive_id] }),
        )
        .unwrap();

        let mut total_chunks = 0usize;
        let mut observed_chunks = 0usize;
        let mut saw_export_end = false;
        let mut saw_ok_response = false;

        // Wait for exportStart + first chunk, then close stdin to trigger shutdown.
        loop {
            let msg = read_native_message(&mut stdout_rx).unwrap().unwrap();
            if msg["event"] == "exportStart" {
                total_chunks = msg["header"]["totalChunks"].as_u64().unwrap() as usize;
            } else if msg["event"] == "exportChunk" {
                observed_chunks += 1;
                if observed_chunks >= 1 {
                    drop(stdin_tx);
                    break;
                }
            }
        }

        // Drain any remaining buffered frames until stdout closes when host exits.
        while let Ok(Some(msg)) = read_native_message(&mut stdout_rx) {
            if msg["event"] == "exportChunk" {
                observed_chunks += 1;
            } else if msg["event"] == "exportEnd" {
                saw_export_end = true;
            } else if msg["type"] == "response" && msg["ok"] == true {
                saw_ok_response = true;
            }
        }

        assert_eq!(host_handle.join().expect("host exits cleanly"), 0);
        assert!(shutdown_check.load(Ordering::Acquire));
        assert_eq!(total_chunks, 32);
        assert!(
            observed_chunks < total_chunks,
            "stream_chunk_frames must stop early on shutdown: observed {observed_chunks}/{total_chunks}"
        );
        assert!(!saw_export_end, "exportEnd should not be sent after cancellation");
        assert!(!saw_ok_response, "ok response should not be sent after cancellation");
    }

    fn p95_ms(samples: &[f64]) -> f64 {
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let idx = ((sorted.len() as f64) * 0.95).ceil() as usize;
        sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
    }

    fn run_100mb_concurrent_rpc_bench(use_worker_pool: bool) -> (f64, f64, f64) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("bench_100mb.db");
        let (archive_id, _) = create_test_db_with_archive(&db_path, 100 * 1024 * 1024);

        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        };

        let iterations = 3usize;
        let mut ping_latencies = Vec::with_capacity(iterations);
        let mut list_latencies = Vec::with_capacity(iterations);
        let mut export_durations = Vec::with_capacity(iterations);

        for iter in 0..iterations {
            let (mut stdin_tx, stdin_rx) = mock_pipe();
            let (stdout_tx, mut stdout_rx) = mock_pipe();
            let writer = Arc::new(Mutex::new(stdout_tx));
            let shutdown = Arc::new(AtomicBool::new(false));
            let cfg_clone = cfg.clone();

            let host_handle = thread::spawn(move || {
                if use_worker_pool {
                    run_native_host_loop(
                        stdin_rx,
                        writer,
                        shutdown,
                        EXPORT_WORKER_COUNT,
                        EXPORT_QUEUE_CAPACITY,
                        move || cfg_clone.clone(),
                        |_| {},
                    )
                } else {
                    let mut reader = stdin_rx;
                    while let Ok(Some(msg)) = read_native_message(&mut reader) {
                        let req: HostRequest = serde_json::from_value(msg).unwrap();
                        let resp =
                            handle_request_with_config(req, &cfg_clone, writer.as_ref(), |_| {});
                        if send_locked(writer.as_ref(), &resp).is_err() {
                            break;
                        }
                    }
                    0
                }
            });

            let exp_id = format!("exp-{iter}");
            let ping_id = format!("ping-{iter}");
            let list_id = format!("list-{iter}");

            let export_start = std::time::Instant::now();
            write_native_message(
                &mut stdin_tx,
                &json!({ "id": exp_id, "method": "exportItems", "itemIds": [archive_id] }),
            )
            .unwrap();

            // Send ping and listItems 50 ms after starting the 100 MiB export.
            let ping_sent_at = Arc::new(Mutex::new(None));
            let list_sent_at = Arc::new(Mutex::new(None));
            let ping_sent_w = Arc::clone(&ping_sent_at);
            let list_sent_w = Arc::clone(&list_sent_at);
            let ping_id_w = ping_id.clone();
            let list_id_w = list_id.clone();

            let sender_handle = thread::spawn(move || {
                thread::sleep(std::time::Duration::from_millis(50));
                *ping_sent_w.lock().unwrap() = Some(std::time::Instant::now());
                write_native_message(&mut stdin_tx, &json!({ "id": ping_id_w, "method": "ping" }))
                    .unwrap();
                *list_sent_w.lock().unwrap() = Some(std::time::Instant::now());
                write_native_message(
                    &mut stdin_tx,
                    &json!({ "id": list_id_w, "method": "listItems", "kind": "all" }),
                )
                .unwrap();
                stdin_tx
            });

            let mut got_ping = false;
            let mut got_list = false;
            let mut got_export = false;
            while !got_ping || !got_list || !got_export {
                let msg = read_native_message(&mut stdout_rx).unwrap().unwrap();
                if msg["type"] == "response" {
                    let id = msg["id"].as_str().unwrap_or("");
                    if id == ping_id {
                        assert_eq!(msg["ok"], true);
                        let t0 = ping_sent_at.lock().unwrap().unwrap();
                        ping_latencies.push(t0.elapsed().as_secs_f64() * 1000.0);
                        got_ping = true;
                    } else if id == list_id {
                        assert_eq!(msg["ok"], true);
                        let t0 = list_sent_at.lock().unwrap().unwrap();
                        list_latencies.push(t0.elapsed().as_secs_f64() * 1000.0);
                        got_list = true;
                    } else if id == exp_id {
                        assert_eq!(msg["ok"], true);
                        export_durations.push(export_start.elapsed().as_secs_f64() * 1000.0);
                        got_export = true;
                    }
                }
            }

            let stdin_tx = sender_handle.join().unwrap();
            drop(stdin_tx);
            assert_eq!(host_handle.join().unwrap(), 0);
        }

        (
            p95_ms(&ping_latencies),
            p95_ms(&list_latencies),
            p95_ms(&export_durations),
        )
    }

    #[test]
    #[ignore]
    fn benchmark_100mb_concurrent_rpc_baseline_sync() {
        let (ping_p95, list_p95, export_p95) = run_100mb_concurrent_rpc_bench(false);
        println!(
            "[BENCH 100MiB baseline_sync] ping_p95_ms={ping_p95:.2} list_p95_ms={list_p95:.2} export_p95_ms={export_p95:.2}"
        );
    }

    #[test]
    #[ignore]
    fn benchmark_100mb_concurrent_rpc_worker_pool() {
        let (ping_p95, list_p95, export_p95) = run_100mb_concurrent_rpc_bench(true);
        println!(
            "[BENCH 100MiB worker_pool] ping_p95_ms={ping_p95:.2} list_p95_ms={list_p95:.2} export_p95_ms={export_p95:.2}"
        );
        assert!(
            ping_p95 < 50.0,
            "concurrent ping p95 latency must stay under 50 ms, got {ping_p95:.2} ms"
        );
    }
}
