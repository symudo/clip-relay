use super::framing::MAX_OUTBOUND_FRAME_BYTES;
use super::worker_pool::execute_export_request;
use crate::config::ReaderConfig;
use crate::pipe::HostToGuiMessage;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use relay_core::storage::{RelayDb, RelayItemSummary, StorageStats};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

/// listItems / searchItems 单页序列化字节预算（768 KiB，预留充足余量确保严格低于 1 MiB）
pub(super) const LIST_PAGE_BUDGET_BYTES: usize = 768 * 1024;
/// getItemDetail 单帧上限（900 KiB，超出时先移除 thumbBase64，仍超出则返回结构化错误）
pub(super) const GET_ITEM_DETAIL_BUDGET_BYTES: usize = 900 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HostRequest {
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) method: String,
    #[serde(default)]
    pub(super) query: Option<String>,
    #[serde(default)]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) offset: Option<usize>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
    #[serde(default)]
    pub(super) item_id: Option<String>,
    #[serde(default)]
    pub(super) item_ids: Option<Vec<String>>,
    #[serde(default)]
    pub(super) unchecked_overrides: Option<HashMap<String, Vec<String>>>,
    #[serde(default)]
    pub(super) restore_mode: Option<String>,
    #[serde(default)]
    pub(super) redact_secrets: bool,
    #[serde(default)]
    pub(super) allow_excluded_plain_text: bool,
    #[serde(default)]
    pub(super) transfer_id: Option<String>,
    #[serde(default)]
    pub(super) ok: Option<bool>,
    #[serde(default)]
    pub(super) summary: Option<String>,
}

fn error_response(req_id: Option<String>, err: impl Into<String>) -> Value {
    json!({
        "id": req_id,
        "type": "response",
        "ok": false,
        "error": err.into(),
    })
}

fn handle_ping(req_id: Option<String>, cfg: &ReaderConfig) -> Value {
    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return error_response(req_id, err),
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

fn query_paginated_items(
    req_id: Option<String>,
    cfg: &ReaderConfig,
    query: &str,
    kind_filter: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Value {
    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return error_response(req_id, err),
    };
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
            offset,
            limit,
            LIST_PAGE_BUDGET_BYTES,
        ),
        Err(err) => error_response(req_id, err),
    }
}

fn handle_list_items(req: HostRequest, cfg: &ReaderConfig) -> Value {
    let kind_filter = req.kind.as_deref().unwrap_or("all");
    query_paginated_items(req.id, cfg, "", kind_filter, req.offset, req.limit)
}

fn handle_search_items(req: HostRequest, cfg: &ReaderConfig) -> Value {
    let query = req.query.as_deref().unwrap_or("");
    let kind_filter = req.kind.as_deref().unwrap_or("all");
    query_paginated_items(req.id, cfg, query, kind_filter, req.offset, req.limit)
}

fn handle_get_item_detail(req: HostRequest, cfg: &ReaderConfig) -> Value {
    let req_id = req.id;
    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return error_response(req_id, err),
    };
    let Some(item_id) = req.item_id.as_deref() else {
        return error_response(req_id, "缺少 itemId 参数");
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
                    if let Some(item_obj) = resp.get_mut("item").and_then(Value::as_object_mut) {
                        item_obj.insert("thumbBase64".to_string(), Value::Null);
                    }
                    match serde_json::to_vec(&resp) {
                        Ok(trimmed_bytes)
                            if trimmed_bytes.len() <= GET_ITEM_DETAIL_BUDGET_BYTES =>
                        {
                            resp
                        }
                        Ok(trimmed_bytes) => error_response(
                            req_id,
                            format!(
                                "记录详情响应超过单帧大小上限: {} bytes (上限 {} bytes)",
                                trimmed_bytes.len(),
                                GET_ITEM_DETAIL_BUDGET_BYTES
                            ),
                        ),
                        Err(err) => error_response(req_id, format!("序列化记录详情失败: {err}")),
                    }
                }
                Err(err) => error_response(req_id, format!("序列化记录详情失败: {err}")),
            }
        }
        Ok(None) => error_response(req_id, "记录不存在或已被清理"),
        Err(err) => error_response(req_id, err),
    }
}

fn handle_push_ack<FPushAck>(req: HostRequest, send_push_ack: &mut FPushAck) -> Value
where
    FPushAck: FnMut(HostToGuiMessage),
{
    send_push_ack(HostToGuiMessage::PushAck {
        transfer_id: req.transfer_id.unwrap_or_default(),
        ok: req.ok.unwrap_or(false),
        summary: req.summary.unwrap_or_default(),
    });
    json!({
        "id": req.id,
        "type": "response",
        "ok": true,
    })
}

pub(super) fn handle_request_with_config<W, FPushAck>(
    req: HostRequest,
    cfg: &ReaderConfig,
    writer: &Mutex<W>,
    mut send_push_ack: FPushAck,
) -> Value
where
    W: Write,
    FPushAck: FnMut(HostToGuiMessage),
{
    match req.method.as_str() {
        "ping" => handle_ping(req.id, cfg),
        "listItems" => handle_list_items(req, cfg),
        "searchItems" => handle_search_items(req, cfg),
        "getItemDetail" => handle_get_item_detail(req, cfg),
        "exportItems" => execute_export_request(req, cfg, writer, None),
        "pushAck" => handle_push_ack(req, &mut send_push_ack),
        other => error_response(req.id, format!("未知 Native Messaging 方法: {other}")),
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

pub(super) fn build_paginated_items_response(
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
