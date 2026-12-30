use crate::config::ReaderConfig;
use crate::pipe::{GuiToHostMessage, HostToGuiMessage, PipeClientHandle};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use relay_core::ingest::{build_outbound_payload_from_loaded, LoadedRelayItem};
use relay_core::protocol::sha256_hex;
use relay_core::storage::{ItemKind, RelayDb};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 512 KiB 原始二进制分片 -> Base64 编码后约 699 KB，加上 JSON 帧头严格低于 Chrome 1 MiB 单消息硬上限
pub const NATIVE_CHUNK_RAW_BYTES: usize = 512 * 1024;
/// 防御异常超大入站帧（Chrome 入站消息上限远高于 1 MiB，此处限制 16 MiB 防内存滥用）
const MAX_INBOUND_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostRequest {
    #[serde(default)]
    id: Option<String>,
    method: String,
    #[serde(default)]
    db_path: Option<String>,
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
struct ExportHeaderInfo {
    transfer_id: String,
    archive_name: String,
    is_plain_text: bool,
    total_bytes: usize,
    total_chunks: usize,
    sha256: String,
    file_count: usize,
    media_count: usize,
    restore_mode: Option<String>,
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

pub fn write_native_message<W: Write>(writer: &mut W, msg: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 序列化失败: {e}")))?;
    let len = u32::try_from(bytes.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Native Messaging 响应长度超出 u32",
        )
    })?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn send_locked(stdout: &Arc<Mutex<io::Stdout>>, msg: &Value) -> io::Result<()> {
    let mut out = stdout
        .lock()
        .map_err(|_| io::Error::other("stdout lock poisoned"))?;
    write_native_message(&mut *out, msg)
}

fn resolve_db_path(req_path: Option<&str>) -> PathBuf {
    if let Some(p) = req_path {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    ReaderConfig::load().resolved_db_path()
}

fn prepare_export_bytes(
    db_path: &Path,
    item_ids: &[String],
    unchecked_overrides: &HashMap<String, Vec<String>>,
    max_archive_mb: usize,
) -> Result<(Vec<u8>, String, bool, usize, usize), String> {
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

    // chunk_size_bytes = 0 (unsplit) because we extract the raw ZIP/text bytes and chunk them at 512 KiB for Native Messaging
    let payload = build_outbound_payload_from_loaded(loaded, 0, max_archive_mb)?;
    let bytes = if payload.is_plain_text {
        payload
            .parts
            .into_iter()
            .next()
            .unwrap_or_default()
            .into_bytes()
    } else {
        payload
            .raw_zip_bytes
            .ok_or_else(|| "导出归档字节为空".to_string())?
    };

    Ok((
        bytes,
        payload.archive_name,
        payload.is_plain_text,
        payload.file_count,
        payload.media_count,
    ))
}

struct ChunkFrameParams<'a> {
    kind_prefix: &'a str,
    req_id: Option<&'a str>,
    transfer_id: &'a str,
    bytes: &'a [u8],
    archive_name: String,
    is_plain_text: bool,
    file_count: usize,
    media_count: usize,
    restore_mode: Option<String>,
}

fn build_chunk_frames(params: ChunkFrameParams<'_>) -> Vec<Value> {
    let ChunkFrameParams {
        kind_prefix,
        req_id,
        transfer_id,
        bytes,
        archive_name,
        is_plain_text,
        file_count,
        media_count,
        restore_mode,
    } = params;
    let sha = sha256_hex(bytes);
    let total_chunks = if bytes.is_empty() {
        1
    } else {
        bytes.len().div_ceil(NATIVE_CHUNK_RAW_BYTES)
    };
    let header = ExportHeaderInfo {
        transfer_id: transfer_id.to_string(),
        archive_name,
        is_plain_text,
        total_bytes: bytes.len(),
        total_chunks,
        sha256: sha,
        file_count,
        media_count,
        restore_mode,
    };

    let mut frames = Vec::with_capacity(total_chunks + 2);
    let mut start_msg = json!({
        "type": "event",
        "event": format!("{kind_prefix}Start"),
        "header": header,
    });
    if let Some(id) = req_id {
        start_msg["id"] = json!(id);
    }
    frames.push(start_msg);

    for chunk_idx in 0..total_chunks {
        let start = chunk_idx * NATIVE_CHUNK_RAW_BYTES;
        let end = (start + NATIVE_CHUNK_RAW_BYTES).min(bytes.len());
        let slice = if start < bytes.len() {
            &bytes[start..end]
        } else {
            &[]
        };
        let mut chunk_msg = json!({
            "type": "event",
            "event": format!("{kind_prefix}Chunk"),
            "transferId": transfer_id,
            "chunkIndex": chunk_idx,
            "totalChunks": total_chunks,
            "dataBase64": BASE64.encode(slice),
        });
        if let Some(id) = req_id {
            chunk_msg["id"] = json!(id);
        }
        frames.push(chunk_msg);
    }

    let mut end_msg = json!({
        "type": "event",
        "event": format!("{kind_prefix}End"),
        "transferId": transfer_id,
        "ok": true,
    });
    if let Some(id) = req_id {
        end_msg["id"] = json!(id);
    }
    frames.push(end_msg);
    frames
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
                let path = PathBuf::from(&db_path);
                match prepare_export_bytes(
                    &path,
                    &item_ids,
                    &unchecked_overrides,
                    cfg.max_archive_mb.max(500),
                ) {
                    Ok((bytes, archive_name, is_plain_text, file_count, media_count)) => {
                        let frames = build_chunk_frames(ChunkFrameParams {
                            kind_prefix: "push",
                            req_id: None,
                            transfer_id: &transfer_id,
                            bytes: &bytes,
                            archive_name,
                            is_plain_text,
                            file_count,
                            media_count,
                            restore_mode,
                        });
                        for frame in frames {
                            if send_locked(&stdout_bg, &frame).is_err() {
                                break;
                            }
                        }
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

        let resp = handle_request(req, &stdout, &pipe_client);
        if send_locked(&stdout, &resp).is_err() {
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
            let db_path = resolve_db_path(req.db_path.as_deref());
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
            let db_path = resolve_db_path(req.db_path.as_deref());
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
            let db_path = resolve_db_path(req.db_path.as_deref());
            let query = req.query.as_deref().unwrap_or("");
            let kind_filter = req.kind.as_deref().unwrap_or("all");
            match RelayDb::with_read_only_retry(&db_path, |db| {
                let matched_ids: HashSet<String> = db.search_item_ids(query)?.into_iter().collect();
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
            let db_path = resolve_db_path(req.db_path.as_deref());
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
        "exportItems" => {
            let db_path = resolve_db_path(req.db_path.as_deref());
            let item_ids = req
                .item_ids
                .or_else(|| req.item_id.map(|id| vec![id]))
                .unwrap_or_default();
            let overrides = req.unchecked_overrides.unwrap_or_default();
            let cfg = ReaderConfig::load();
            match prepare_export_bytes(&db_path, &item_ids, &overrides, cfg.max_archive_mb.max(500))
            {
                Ok((bytes, archive_name, is_plain_text, file_count, media_count)) => {
                    let transfer_id = req_id.clone().unwrap_or_else(|| {
                        format!(
                            "exp-{}",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()
                        )
                    });
                    let frames = build_chunk_frames(ChunkFrameParams {
                        kind_prefix: "export",
                        req_id: req_id.as_deref(),
                        transfer_id: &transfer_id,
                        bytes: &bytes,
                        archive_name: archive_name.clone(),
                        is_plain_text,
                        file_count,
                        media_count,
                        restore_mode: req.restore_mode,
                    });
                    let total_chunks = frames.len().saturating_sub(2);
                    for frame in frames {
                        if let Err(err) = send_locked(stdout, &frame) {
                            return wrap_err(format!("发送分片失败: {err}"));
                        }
                    }
                    json!({
                        "id": req_id,
                        "type": "response",
                        "ok": true,
                        "transferId": transfer_id,
                        "archiveName": archive_name,
                        "isPlainText": is_plain_text,
                        "totalBytes": bytes.len(),
                        "totalChunks": total_chunks,
                    })
                }
                Err(err) => wrap_err(err),
            }
        }
        "pushAck" => {
            pipe_client.send(&HostToGuiMessage::PushAck {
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

    #[test]
    fn chunks_large_payload_strictly_under_chrome_1mib_limit_with_sha256_integrity() {
        // 1.35 MiB deterministic payload -> must split into 3 chunks (512 KiB + 512 KiB + remainder)
        let raw: Vec<u8> = (0..(1_350 * 1024))
            .map(|i| ((i * 31 + 17) % 251) as u8)
            .collect();
        let expected_sha = sha256_hex(&raw);

        let frames = build_chunk_frames(ChunkFrameParams {
            kind_prefix: "export",
            req_id: Some("req-42"),
            transfer_id: "tx-42",
            bytes: &raw,
            archive_name: "large.zip".to_string(),
            is_plain_text: false,
            file_count: 12,
            media_count: 2,
            restore_mode: Some("zip".to_string()),
        });
        // 1 start + 3 chunks + 1 end
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[0]["header"]["totalChunks"], 3);
        assert_eq!(frames[0]["header"]["sha256"], expected_sha);

        let mut reassembled = Vec::new();
        for frame in &frames {
            let wire_len = serde_json::to_vec(frame).unwrap().len();
            assert!(
                wire_len < 1024 * 1024,
                "every Native Messaging frame must stay strictly below Chrome 1 MiB limit, got {wire_len}"
            );
            if frame["event"] == "exportChunk" {
                let b64 = frame["dataBase64"].as_str().unwrap();
                reassembled.extend_from_slice(&BASE64.decode(b64).unwrap());
            }
        }
        assert_eq!(reassembled, raw);
        assert_eq!(sha256_hex(&reassembled), expected_sha);
    }
}
