use crate::config::{validate_local_db_path, ReaderConfig};
use crate::pipe::{GuiToHostMessage, HostToGuiMessage, PipeClientHandle};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use relay_core::ingest::{build_raw_export_from_loaded, LoadedRelayItem, RawExportPayload};
use relay_core::protocol::sha256_hex;
use relay_core::storage::{RelayDb, RelayItemSummary, StorageStats};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 512 KiB 原始二进制分片 -> Base64 编码后约 699 KB，加上 JSON 帧头严格低于 Chrome 1 MiB 单消息硬上限
pub const NATIVE_CHUNK_RAW_BYTES: usize = 512 * 1024;
/// 浏览器 Native Messaging 宿主到扩展单帧硬上限（1 MiB），所有出站帧必须严格小于该值
pub const MAX_OUTBOUND_FRAME_BYTES: usize = 1024 * 1024;
/// listItems / searchItems 单页序列化字节预算（768 KiB，预留充足余量确保严格低于 1 MiB）
const LIST_PAGE_BUDGET_BYTES: usize = 768 * 1024;
/// getItemDetail 单帧上限（900 KiB，超出时先移除 thumbBase64，仍超出则返回结构化错误）
const GET_ITEM_DETAIL_BUDGET_BYTES: usize = 900 * 1024;
/// 防御异常超大入站帧（Chrome 入站消息上限远高于 1 MiB，此处限制 16 MiB 防内存滥用）
const MAX_INBOUND_FRAME_BYTES: usize = 16 * 1024 * 1024;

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
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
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
    if bytes.len() >= MAX_OUTBOUND_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Native Messaging 响应帧过大: {} bytes (上限 {} bytes)",
                bytes.len(),
                MAX_OUTBOUND_FRAME_BYTES
            ),
        ));
    }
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

fn send_response_with_fallback<W: Write>(
    writer: &Mutex<W>,
    req_id: Option<&str>,
    resp: &Value,
) -> io::Result<()> {
    match send_locked(writer, resp) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let fallback = json!({
                "id": req_id,
                "type": "response",
                "ok": false,
                "error": err.to_string(),
            });
            send_locked(writer, &fallback)
        }
        Err(err) => Err(err),
    }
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
    let sha = sha256_hex(bytes);
    let total_chunks = if bytes.is_empty() {
        1
    } else {
        bytes.len().div_ceil(NATIVE_CHUNK_RAW_BYTES)
    };
    let max_b64_len = bytes.len().min(NATIVE_CHUNK_RAW_BYTES).div_ceil(3) * 4;
    let mut b64_buf = String::with_capacity(max_b64_len);
    let mut wire_buf = Vec::with_capacity(max_b64_len + 512);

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
    let mut reader = stdin.lock();

    loop {
        let msg = match read_native_message(&mut reader) {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(_) => break,
        };

        let req: HostRequest = match serde_json::from_value(msg) {
            Ok(r) => r,
            Err(err) => {
                let _ = send_locked(
                    &stdout,
                    &json!({
                        "type": "response",
                        "ok": false,
                        "error": format!("无效请求格式: {err}"),
                    }),
                );
                continue;
            }
        };

        let req_id = req.id.clone();
        let resp = handle_request(req, &stdout, &pipe_client);
        if send_response_with_fallback(&stdout, req_id.as_deref(), &resp).is_err() {
            break;
        }
    }

    0
}

fn handle_request(
    req: HostRequest,
    stdout: &Arc<Mutex<io::Stdout>>,
    pipe_client: &PipeClientHandle,
) -> Value {
    let cfg = ReaderConfig::load();
    handle_request_with_config(req, &cfg, stdout.as_ref(), |msg| pipe_client.send(&msg))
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
                let items = db.search_item_summaries("", Some(kind_filter))?;
                let stats = db.stats()?;
                Ok((items, stats))
            }) {
                Ok((items, stats)) => build_paginated_items_response(
                    req_id,
                    &db_path,
                    items,
                    &stats,
                    req.offset,
                    req.limit,
                    LIST_PAGE_BUDGET_BYTES,
                ),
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
                let items = db.search_item_summaries(query, Some(kind_filter))?;
                let stats = db.stats()?;
                Ok((items, stats))
            }) {
                Ok((items, stats)) => build_paginated_items_response(
                    req_id,
                    &db_path,
                    items,
                    &stats,
                    req.offset,
                    req.limit,
                    LIST_PAGE_BUDGET_BYTES,
                ),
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
                    let mut resp = json!({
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
                    });
                    match serde_json::to_vec(&resp) {
                        Ok(bytes) if bytes.len() <= GET_ITEM_DETAIL_BUDGET_BYTES => resp,
                        Ok(_) => {
                            if let Some(item_obj) =
                                resp.get_mut("item").and_then(Value::as_object_mut)
                            {
                                item_obj.insert("thumbBase64".to_string(), Value::Null);
                            }
                            match serde_json::to_vec(&resp) {
                                Ok(trimmed_bytes)
                                    if trimmed_bytes.len() <= GET_ITEM_DETAIL_BUDGET_BYTES =>
                                {
                                    resp
                                }
                                Ok(trimmed_bytes) => wrap_err(format!(
                                    "记录详情响应超过单帧大小上限: {} bytes (上限 {} bytes)",
                                    trimmed_bytes.len(),
                                    GET_ITEM_DETAIL_BUDGET_BYTES
                                )),
                                Err(err) => wrap_err(format!("序列化记录详情失败: {err}")),
                            }
                        }
                        Err(err) => wrap_err(format!("序列化记录详情失败: {err}")),
                    }
                }
                Ok(None) => wrap_err("记录不存在或已被清理".to_string()),
                Err(err) => wrap_err(err),
            }
        }
        "exportItems" => {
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
                    let transfer_id = req_id.clone().unwrap_or_else(|| {
                        format!(
                            "exp-{}",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()
                        )
                    });
                    let total_chunks = match stream_chunk_frames(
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
                    ) {
                        Ok(n) => n,
                        Err(err) => return wrap_err(format!("发送分片失败: {err}")),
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

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn fit_oversized_summary(mut item: RelayItemSummary, max_item_bytes: usize) -> RelayItemSummary {
    let fits = |it: &RelayItemSummary| {
        serde_json::to_vec(it)
            .map(|b| b.len() <= max_item_bytes)
            .unwrap_or(false)
    };
    if fits(&item) {
        return item;
    }
    item.preview_text = truncate_utf8_bytes(&item.preview_text, 4096);
    if fits(&item) {
        return item;
    }
    item.title = truncate_utf8_bytes(&item.title, 512);
    if fits(&item) {
        return item;
    }
    item.preview_text.clear();
    item.mime = truncate_utf8_bytes(&item.mime, 256);
    item
}

fn build_paginated_items_response(
    req_id: Option<String>,
    db_path: &Path,
    items: Vec<RelayItemSummary>,
    stats: &StorageStats,
    offset: Option<usize>,
    limit: Option<usize>,
    byte_budget: usize,
) -> Value {
    let total_matched = items.len();
    let start = offset.unwrap_or(0).min(total_matched);
    let max_count = limit.map(|n| n.max(1)).unwrap_or(usize::MAX);
    let db_path_str = db_path.to_string_lossy();

    let envelope_skeleton = json!({
        "id": req_id,
        "type": "response",
        "ok": true,
        "dbPath": db_path_str,
        "items": [],
        "stats": stats,
        "totalMatched": total_matched,
        "hasMore": true,
        "nextOffset": total_matched,
    });
    let base_bytes = serde_json::to_vec(&envelope_skeleton)
        .map(|b| b.len())
        .unwrap_or(1024)
        + 16;
    let effective_budget = byte_budget
        .min(MAX_OUTBOUND_FRAME_BYTES - 1)
        .saturating_sub(base_bytes);

    let mut page_items: Vec<RelayItemSummary> = Vec::new();
    let mut used_bytes: usize = 0;

    for item in items.into_iter().skip(start) {
        if page_items.len() >= max_count {
            break;
        }
        let item_len = serde_json::to_vec(&item)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        let added = if page_items.is_empty() {
            item_len
        } else {
            item_len.saturating_add(1)
        };
        if used_bytes.saturating_add(added) > effective_budget {
            if page_items.is_empty() {
                let fitted = fit_oversized_summary(item, effective_budget);
                page_items.push(fitted);
            }
            break;
        }
        used_bytes = used_bytes.saturating_add(added);
        page_items.push(item);
    }

    let next_offset = start + page_items.len();
    let has_more = next_offset < total_matched;

    json!({
        "id": req_id,
        "type": "response",
        "ok": true,
        "dbPath": db_path_str,
        "items": page_items,
        "stats": stats,
        "totalMatched": total_matched,
        "hasMore": has_more,
        "nextOffset": next_offset,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use relay_core::storage::ItemKind;
    use std::collections::HashSet;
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

    #[test]
    fn write_native_payload_enforces_1mib_guard_and_fallback_keeps_port_open() {
        // Exact 1 MiB payload must be rejected so every frame stays strictly below 1,048,576 bytes
        let oversized = vec![b'a'; MAX_OUTBOUND_FRAME_BYTES];
        let mut buf = Vec::new();
        let err = write_native_payload(&mut buf, &oversized)
            .expect_err("1 MiB payload must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(buf.is_empty(), "oversized payload must not partially write");

        // Just under 1 MiB must succeed
        let ok_payload = vec![b'b'; MAX_OUTBOUND_FRAME_BYTES - 1];
        write_native_payload(&mut buf, &ok_payload).expect("payload < 1 MiB must succeed");
        assert_eq!(buf.len(), 4 + MAX_OUTBOUND_FRAME_BYTES - 1);

        // send_response_with_fallback converts oversized response into compact error frame
        // and leaves the stream intact for subsequent responses
        let sink = Mutex::new(Vec::<u8>::new());
        let huge_resp = json!({
            "id": "req-huge",
            "type": "response",
            "ok": true,
            "blob": "x".repeat(MAX_OUTBOUND_FRAME_BYTES + 128),
        });
        send_response_with_fallback(&sink, Some("req-huge"), &huge_resp)
            .expect("oversized response must degrade to compact error frame");

        let next_resp = json!({
            "id": "req-after",
            "type": "response",
            "ok": true,
            "pong": true,
        });
        send_response_with_fallback(&sink, Some("req-after"), &next_resp)
            .expect("subsequent response must succeed on same stream");

        let frames = decode_all_frames(&sink.into_inner().unwrap());
        assert_eq!(frames.len(), 2);
        assert!(frames[0].0 < MAX_OUTBOUND_FRAME_BYTES);
        assert_eq!(frames[0].1["id"], "req-huge");
        assert_eq!(frames[0].1["type"], "response");
        assert_eq!(frames[0].1["ok"], false);
        assert!(frames[0].1["error"]
            .as_str()
            .unwrap_or("")
            .contains("过大"));
        assert_eq!(frames[1].1["id"], "req-after");
        assert_eq!(frames[1].1["ok"], true);
    }

    #[test]
    fn list_and_search_items_paginate_2600_items_strictly_under_1mib_per_frame() {
        use relay_core::storage::NewItemInput;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("large-library.db");
        let total_items = 2_600usize;
        {
            let mut db = RelayDb::open_path(&db_path).expect("open db");
            let preview_pad = "这是一个用于验证分页字节预算的中文预览文本内容".repeat(4);
            for i in 0..total_items {
                let title = format!("item-{i:04}-中文标题测试样例名称");
                let preview = format!("row-{i:04} {preview_pad}");
                db.insert_item(NewItemInput {
                    kind: ItemKind::Text,
                    title,
                    mime: "text/plain".to_string(),
                    raw_bytes: format!("payload-{i:04}").into_bytes(),
                    file_count: 1,
                    media_count: 0,
                    estimated_tokens: 42,
                    preview_text: preview,
                    thumb_png: None,
                    manifest: Vec::new(),
                    unchecked_paths: Vec::new(),
                })
                .expect("insert item");
            }
            db.prepare_clean_close();
        }

        let mut cfg = ReaderConfig::default();
        cfg.db_path = Some(db_path.to_string_lossy().into_owned());
        let sink = Mutex::new(Vec::<u8>::new());

        // 1. Paginate listItems without explicit limit (pure 768 KiB byte budget)
        let mut offset = 0usize;
        let mut pages = 0usize;
        let mut collected_ids = HashSet::new();
        loop {
            let req: HostRequest = serde_json::from_value(json!({
                "id": format!("list-p-{pages}"),
                "method": "listItems",
                "kind": "all",
                "offset": offset,
            }))
            .expect("parse listItems");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["totalMatched"].as_u64(), Some(total_items as u64));

            let wire = serde_json::to_vec(&resp).expect("serialize page");
            assert!(
                wire.len() < MAX_OUTBOUND_FRAME_BYTES,
                "listItems page {pages} exceeded 1 MiB: {} bytes",
                wire.len()
            );
            assert!(
                wire.len() <= LIST_PAGE_BUDGET_BYTES,
                "listItems page {pages} exceeded 768 KiB budget: {} bytes",
                wire.len()
            );

            let items = resp["items"].as_array().expect("items array");
            assert!(!items.is_empty(), "non-terminal page must contain items");
            for item in items {
                collected_ids.insert(item["id"].as_str().unwrap().to_string());
            }
            pages += 1;

            let has_more = resp["hasMore"].as_bool().expect("hasMore bool");
            let next_offset = resp["nextOffset"].as_u64().expect("nextOffset u64") as usize;
            assert_eq!(next_offset, offset + items.len());
            if !has_more {
                assert_eq!(next_offset, total_items);
                break;
            }
            offset = next_offset;
        }
        assert!(
            pages >= 2,
            "2,600 CJK items must span multiple pages, got {pages}"
        );
        assert_eq!(collected_ids.len(), total_items);

        // 2. Paginate searchItems with explicit limit and verify frames stay under 1 MiB
        let mut search_offset = 0usize;
        let mut search_pages = 0usize;
        let mut search_ids = HashSet::new();
        loop {
            let req: HostRequest = serde_json::from_value(json!({
                "id": format!("search-p-{search_pages}"),
                "method": "searchItems",
                "query": "中文标题",
                "kind": "all",
                "offset": search_offset,
                "limit": 500,
            }))
            .expect("parse searchItems");
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["totalMatched"].as_u64(), Some(total_items as u64));

            let wire = serde_json::to_vec(&resp).expect("serialize search page");
            assert!(
                wire.len() < MAX_OUTBOUND_FRAME_BYTES,
                "searchItems page {search_pages} exceeded 1 MiB: {} bytes",
                wire.len()
            );

            let items = resp["items"].as_array().expect("items array");
            assert!(items.len() <= 500);
            for item in items {
                search_ids.insert(item["id"].as_str().unwrap().to_string());
            }
            search_pages += 1;
            let has_more = resp["hasMore"].as_bool().expect("hasMore bool");
            let next_offset = resp["nextOffset"].as_u64().expect("nextOffset u64") as usize;
            if !has_more {
                break;
            }
            search_offset = next_offset;
        }
        assert!(search_pages >= 6, "2,600 items with limit 500 must span >= 6 pages");
        assert_eq!(search_ids.len(), total_items);

        // 3. Offset beyond totalMatched returns empty items with hasMore: false
        let req: HostRequest = serde_json::from_value(json!({
            "id": "list-oob",
            "method": "listItems",
            "offset": total_items + 100,
            "limit": 500,
        }))
        .expect("parse oob listItems");
        let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["items"].as_array().unwrap().len(), 0);
        assert_eq!(resp["totalMatched"].as_u64(), Some(total_items as u64));
        assert_eq!(resp["hasMore"], false);
        assert_eq!(resp["nextOffset"].as_u64(), Some(total_items as u64));
    }

    #[test]
    fn single_oversized_summary_row_still_fits_under_1mib_guard() {
        let stats = StorageStats::default();
        let huge_item = RelayItemSummary {
            id: "huge-summary-1".to_string(),
            kind: ItemKind::Text,
            title: "长标题".repeat(100_000),
            mime: "text/plain".to_string(),
            raw_size: 2_000_000,
            file_count: 1,
            media_count: 0,
            estimated_tokens: 1000,
            pinned: false,
            created_at: 1,
            updated_at: 2,
            preview_text: "超长预览内容".repeat(200_000),
            blob_sha256: "a".repeat(64),
        };
        let resp = build_paginated_items_response(
            Some("req-single-huge".to_string()),
            Path::new("/tmp/relay.db"),
            vec![huge_item],
            &stats,
            Some(0),
            Some(500),
            LIST_PAGE_BUDGET_BYTES,
        );
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["items"].as_array().unwrap().len(), 1);
        assert_eq!(resp["items"][0]["id"], "huge-summary-1");
        assert_eq!(resp["hasMore"], false);
        assert_eq!(resp["nextOffset"], 1);

        let wire = serde_json::to_vec(&resp).expect("serialize response");
        assert!(
            wire.len() < MAX_OUTBOUND_FRAME_BYTES,
            "single oversized summary must still fit under 1 MiB, got {} bytes",
            wire.len()
        );
        let mut out = Vec::new();
        write_native_payload(&mut out, &wire).expect("write_native_payload must accept trimmed row");
    }

    #[test]
    fn get_item_detail_drops_thumb_first_and_errors_if_manifest_alone_exceeds_limit() {
        use relay_core::protocol::ArchiveEntryMeta;
        use relay_core::storage::NewItemInput;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("detail-guard.db");
        let (big_thumb_id, big_manifest_id) = {
            let mut db = RelayDb::open_path(&db_path).expect("open db");

            // Case 1: 750 KiB raw PNG -> ~1,000 KiB Base64 -> exceeds 900 KiB with thumb, fits without thumb
            let thumb_item = db
                .insert_item(NewItemInput {
                    kind: ItemKind::Image,
                    title: "huge-thumb.png".to_string(),
                    mime: "image/png".to_string(),
                    raw_bytes: b"png-bytes".to_vec(),
                    file_count: 1,
                    media_count: 1,
                    estimated_tokens: 0,
                    preview_text: "image".to_string(),
                    thumb_png: Some(vec![0x55u8; 750 * 1024]),
                    manifest: Vec::new(),
                    unchecked_paths: Vec::new(),
                })
                .expect("insert big thumb item");

            // Case 2: Huge manifest (> 950 KiB serialized) with no thumbnail -> must return structured error
            let huge_manifest: Vec<ArchiveEntryMeta> = (0..6_000)
                .map(|i| ArchiveEntryMeta {
                    path: format!("packages/service-{i:04}/src/components/very-long-module-name-{i:04}.ts"),
                    size: 1024,
                    is_binary: false,
                    is_media: false,
                    is_sensitive: false,
                    mime: "text/typescript".to_string(),
                    language: "typescript".to_string(),
                    estimated_tokens: 256,
                })
                .collect();
            let manifest_item = db
                .insert_item(NewItemInput {
                    kind: ItemKind::Archive,
                    title: "huge-manifest.zip".to_string(),
                    mime: "application/zip".to_string(),
                    raw_bytes: b"zip-bytes".to_vec(),
                    file_count: huge_manifest.len(),
                    media_count: 0,
                    estimated_tokens: 1_000_000,
                    preview_text: "archive".to_string(),
                    thumb_png: None,
                    manifest: huge_manifest,
                    unchecked_paths: Vec::new(),
                })
                .expect("insert huge manifest item");

            db.prepare_clean_close();
            (thumb_item.id, manifest_item.id)
        };

        let mut cfg = ReaderConfig::default();
        cfg.db_path = Some(db_path.to_string_lossy().into_owned());
        let sink = Mutex::new(Vec::<u8>::new());

        // Case 1: omits thumbBase64 and succeeds strictly under 900 KiB / 1 MiB
        let req1: HostRequest = serde_json::from_value(json!({
            "id": "detail-thumb",
            "method": "getItemDetail",
            "itemId": big_thumb_id,
        }))
        .expect("parse detail-thumb");
        let resp1 = handle_request_with_config(req1, &cfg, &sink, |_| {});
        assert_eq!(resp1["ok"], true);
        assert_eq!(resp1["item"]["id"], big_thumb_id);
        assert!(resp1["item"]["thumbBase64"].is_null());
        let wire1 = serde_json::to_vec(&resp1).expect("serialize resp1");
        assert!(wire1.len() <= GET_ITEM_DETAIL_BUDGET_BYTES);
        assert!(wire1.len() < MAX_OUTBOUND_FRAME_BYTES);

        // Case 2: manifest alone exceeds 900 KiB -> returns structured error frame
        let req2: HostRequest = serde_json::from_value(json!({
            "id": "detail-manifest",
            "method": "getItemDetail",
            "itemId": big_manifest_id,
        }))
        .expect("parse detail-manifest");
        let resp2 = handle_request_with_config(req2, &cfg, &sink, |_| {});
        assert_eq!(resp2["ok"], false);
        assert_eq!(resp2["id"], "detail-manifest");
        assert!(resp2["error"].as_str().unwrap_or("").contains("上限"));
        let wire2 = serde_json::to_vec(&resp2).expect("serialize resp2");
        assert!(wire2.len() < MAX_OUTBOUND_FRAME_BYTES);
    }

    #[test]
    #[ignore]
    fn benchmark_200_item_stats_search_and_native_host() {
        use relay_core::protocol::ArchiveEntryMeta;
        use relay_core::storage::NewItemInput;
        use std::time::Instant;

        fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let idx = ((samples.len().saturating_sub(1)) as f64 * p).round() as usize;
            samples[idx.min(samples.len().saturating_sub(1))]
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("bench_200.db");
        let mut db = RelayDb::open_path(&db_path).expect("open bench db");

        // Deterministic PRNG for incompressible multi-MB blobs
        let mut rng: u64 = 0x517c_c1b7_2722_0a95;
        let mut next_bytes = |len: usize| -> Vec<u8> {
            let mut buf = vec![0u8; len];
            for chunk in buf.chunks_mut(8) {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let b = rng.to_le_bytes();
                let n = chunk.len();
                chunk.copy_from_slice(&b[..n]);
            }
            buf
        };

        // 1. 20 items with multi-MB (2 MiB) incompressible image/file blobs (~40 MiB stored)
        for i in 0..20 {
            let raw = next_bytes(2 * 1024 * 1024);
            let item = db
                .insert_item(NewItemInput {
                    kind: if i % 2 == 0 {
                        ItemKind::Image
                    } else {
                        ItemKind::File
                    },
                    title: format!("media_blob_{i:02}.png"),
                    mime: "image/png".to_string(),
                    raw_bytes: raw,
                    file_count: 1,
                    media_count: 1,
                    estimated_tokens: 0,
                    preview_text: format!("Binary media payload #{i}"),
                    thumb_png: None,
                    manifest: vec![],
                    unchecked_paths: vec![],
                })
                .expect("insert multi-mb blob");
            if i == 0 {
                db.set_pinned(&item.id, true).expect("pin");
            }
        }

        // 2. 30 items with 1 MiB text bodies
        for i in 0..30 {
            let mut body = String::with_capacity(1024 * 1024 + 128);
            body.push_str(&format!("Text item #{i} header line\n"));
            let chunk = format!("log_entry_{i:02} normal diagnostic payload line 0123456789abcdef\n");
            while body.len() < 1024 * 1024 - 128 {
                body.push_str(&chunk);
            }
            if i == 17 {
                body.push_str("needle_text_marker_17 Q9\n");
            }
            db.insert_item(NewItemInput {
                kind: ItemKind::Text,
                title: format!("large_text_{i:02}.log"),
                mime: "text/plain".to_string(),
                raw_bytes: body.into_bytes(),
                file_count: 1,
                media_count: 0,
                estimated_tokens: 262_144,
                preview_text: format!("Text item #{i} header line"),
                thumb_png: None,
                manifest: vec![],
                unchecked_paths: vec![],
            })
            .expect("insert 1mib text");
        }

        // 3. 150 archive items with large manifests (250 entries each)
        for i in 0..150 {
            let mut manifest = Vec::with_capacity(250);
            for j in 0..250 {
                let path = if i == 111 && j == 199 {
                    "services/billing/src/needle_manifest_path.rs".to_string()
                } else {
                    format!("packages/module_{i:03}/src/components/subdir_{}/handler_{j:03}.ts", j % 10)
                };
                manifest.push(ArchiveEntryMeta {
                    path,
                    size: 1024 + (j as usize * 17),
                    is_binary: false,
                    is_media: false,
                    is_sensitive: false,
                    mime: "text/typescript".to_string(),
                    language: "typescript".to_string(),
                    estimated_tokens: 256,
                });
            }
            let payload = format!("archive-zip-placeholder-{i:03}").into_bytes();
            db.insert_item(NewItemInput {
                kind: ItemKind::Archive,
                title: format!("workspace_snapshot_{i:03}.zip"),
                mime: "application/zip".to_string(),
                raw_bytes: payload,
                file_count: manifest.len(),
                media_count: 0,
                estimated_tokens: 12_000,
                preview_text: format!("Archive snapshot #{i} with 250 files"),
                thumb_png: None,
                manifest,
                unchecked_paths: vec![],
            })
            .expect("insert archive");
        }
        db.prepare_clean_close();
        drop(db);

        let ro = RelayDb::open_read_only(&db_path).expect("open ro");
        let stats_check = ro.stats().expect("stats");
        assert_eq!(stats_check.total_items, 200);
        let m3 = ro.search_item_ids("needle_manifest_path.rs").expect("search 3+");
        assert_eq!(m3.len(), 1);
        let m2 = ro.search_item_ids("Q9").expect("search 2");
        assert_eq!(m2.len(), 1);

        // Warmup + measure stats()
        for _ in 0..3 {
            let _ = ro.stats().expect("warmup stats");
        }
        let mut stats_ms = Vec::with_capacity(25);
        for _ in 0..25 {
            let t = Instant::now();
            let _ = ro.stats().expect("stats");
            stats_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }

        // Warmup + measure search_item_ids (3+ char)
        for _ in 0..3 {
            let _ = ro.search_item_ids("needle_manifest_path.rs").expect("warmup 3+");
        }
        let mut search3_ms = Vec::with_capacity(25);
        for _ in 0..25 {
            let t = Instant::now();
            let ids = ro.search_item_ids("needle_manifest_path.rs").expect("search 3+");
            assert_eq!(ids.len(), 1);
            search3_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }

        // Warmup + measure search_item_ids (1-2 char)
        for _ in 0..2 {
            let _ = ro.search_item_ids("Q9").expect("warmup 2");
        }
        let mut search2_ms = Vec::with_capacity(15);
        for _ in 0..15 {
            let t = Instant::now();
            let ids = ro.search_item_ids("Q9").expect("search 2");
            assert_eq!(ids.len(), 1);
            search2_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }

        // Warmup + measure native_host searchItems
        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..ReaderConfig::default()
        };
        let sink = Mutex::new(Vec::<u8>::new());
        for _ in 0..3 {
            let req = HostRequest {
                id: Some("w".to_string()),
                method: "searchItems".to_string(),
                query: Some("needle_manifest_path.rs".to_string()),
                kind: Some("archive".to_string()),
                offset: None,
                limit: None,
                item_id: None,
                item_ids: None,
                unchecked_overrides: None,
                restore_mode: None,
                transfer_id: None,
                ok: None,
                summary: None,
            };
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["items"].as_array().unwrap().len(), 1);
        }
        let mut host_ms = Vec::with_capacity(25);
        for _ in 0..25 {
            let req = HostRequest {
                id: Some("b".to_string()),
                method: "searchItems".to_string(),
                query: Some("needle_manifest_path.rs".to_string()),
                kind: Some("archive".to_string()),
                offset: None,
                limit: None,
                item_id: None,
                item_ids: None,
                unchecked_overrides: None,
                restore_mode: None,
                transfer_id: None,
                ok: None,
                summary: None,
            };
            let t = Instant::now();
            let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
            host_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(resp["ok"], true);
            assert_eq!(resp["items"].as_array().unwrap().len(), 1);
        }

        println!(
            "[BENCH 200-item] stats(): median={:.3}ms p95={:.3}ms (total_stored_bytes={})",
            percentile_ms(&mut stats_ms, 0.50),
            percentile_ms(&mut stats_ms, 0.95),
            stats_check.total_stored_bytes
        );
        println!(
            "[BENCH 200-item] search_item_ids(3+): median={:.3}ms p95={:.3}ms",
            percentile_ms(&mut search3_ms, 0.50),
            percentile_ms(&mut search3_ms, 0.95)
        );
        println!(
            "[BENCH 200-item] search_item_ids(1-2): median={:.3}ms p95={:.3}ms",
            percentile_ms(&mut search2_ms, 0.50),
            percentile_ms(&mut search2_ms, 0.95)
        );
        println!(
            "[BENCH 200-item] native_host searchItems: median={:.3}ms p95={:.3}ms",
            percentile_ms(&mut host_ms, 0.50),
            percentile_ms(&mut host_ms, 0.95)
        );
    }

    #[test]
    fn search_items_filters_by_query_and_kind_in_sql_preserving_response_schema() {
        use relay_core::ingest::{ingest_text, TextIngestOutcome};
        use relay_core::protocol::ArchiveReassembler;
        use relay_core::storage::RelaySettings;

        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("native_host_sql_search.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();

        let code_item = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/bridge/query_router.rs\n```rust\npub fn route() {}\n```\n".to_string(),
            &settings,
        )
        .unwrap()
        {
            TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        let text_item = match ingest_text(
            &mut db,
            &mut ra,
            "Documentation for query_router behavior".to_string(),
            &settings,
        )
        .unwrap()
        {
            TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        db.set_pinned(&code_item.id, true).unwrap();
        db.prepare_clean_close();
        drop(db);

        let cfg = ReaderConfig {
            db_path: Some(db_path.to_string_lossy().into_owned()),
            ..ReaderConfig::default()
        };
        let sink = Mutex::new(Vec::<u8>::new());

        let make_req = |method: &str, query: Option<&str>, kind: Option<&str>| HostRequest {
            id: Some("req-sql".to_string()),
            method: method.to_string(),
            query: query.map(str::to_string),
            kind: kind.map(str::to_string),
            offset: None,
            limit: None,
            item_id: None,
            item_ids: None,
            unchecked_overrides: None,
            restore_mode: None,
            transfer_id: None,
            ok: None,
            summary: None,
        };

        let all_resp = handle_request_with_config(
            make_req("searchItems", Some("query_router"), Some("all")),
            &cfg,
            &sink,
            |_| {},
        );
        assert_eq!(all_resp["ok"], true);
        assert_eq!(all_resp["id"], "req-sql");
        assert_eq!(all_resp["type"], "response");
        assert!(all_resp["dbPath"].is_string());
        assert_eq!(all_resp["stats"]["total_items"], 2);
        assert_eq!(all_resp["totalMatched"], 2);
        assert_eq!(all_resp["hasMore"], false);
        assert_eq!(all_resp["nextOffset"], 2);
        let all_ids: Vec<&str> = all_resp["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(all_ids, vec![code_item.id.as_str(), text_item.id.as_str()]);

        let arch_resp = handle_request_with_config(
            make_req("searchItems", Some("query_router"), Some("archive")),
            &cfg,
            &sink,
            |_| {},
        );
        assert_eq!(arch_resp["totalMatched"], 1);
        assert_eq!(arch_resp["hasMore"], false);
        let arch_ids: Vec<&str> = arch_resp["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(arch_ids, vec![code_item.id.as_str()]);

        let text_resp = handle_request_with_config(
            make_req("searchItems", Some("query_router"), Some("text")),
            &cfg,
            &sink,
            |_| {},
        );
        assert_eq!(text_resp["totalMatched"], 1);
        let text_ids: Vec<&str> = text_resp["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(text_ids, vec![text_item.id.as_str()]);

        let pinned_list = handle_request_with_config(
            make_req("listItems", None, Some("pinned")),
            &cfg,
            &sink,
            |_| {},
        );
        assert_eq!(pinned_list["totalMatched"], 1);
        let pinned_ids: Vec<&str> = pinned_list["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(pinned_ids, vec![code_item.id.as_str()]);
    }
}
