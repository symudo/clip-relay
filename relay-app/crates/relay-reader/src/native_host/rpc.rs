use super::framing::{HostResponse, MAX_OUTBOUND_FRAME_BYTES};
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
    pub(super) include_stats: Option<bool>,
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

fn error_response(req_id: Option<String>, err: impl Into<String>) -> HostResponse {
    HostResponse::Json(json!({
        "id": req_id,
        "type": "response",
        "ok": false,
        "error": err.into(),
    }))
}

fn handle_ping(req_id: Option<String>, cfg: &ReaderConfig) -> HostResponse {
    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return error_response(req_id, err),
    };
    HostResponse::Json(json!({
        "id": req_id,
        "type": "response",
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "dbPath": db_path.to_string_lossy(),
        "dbExists": db_path.exists(),
    }))
}

fn query_paginated_items(
    req_id: Option<String>,
    cfg: &ReaderConfig,
    query: &str,
    kind_filter: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    include_stats: bool,
) -> HostResponse {
    let db_path = match cfg.validated_db_path() {
        Ok(p) => p,
        Err(err) => return error_response(req_id, err),
    };
    let offset = offset.unwrap_or(0);
    let limit = limit.map(|n| n.max(1));
    match RelayDb::with_read_only_retry(&db_path, |db| {
        let page = db.search_item_summaries_paginated(query, Some(kind_filter), offset, limit)?;
        let stats = if include_stats {
            Some(db.stats()?)
        } else {
            None
        };
        Ok((page, stats))
    }) {
        Ok((page, stats)) => HostResponse::RawBytes(build_paginated_items_response_bytes(
            PaginatedResponseParams {
                req_id: req_id.as_deref(),
                db_path: &db_path,
                items: page.items,
                total_matched: page.total_matched,
                stats: stats.as_ref(),
                offset,
                limit,
                byte_budget: LIST_PAGE_BUDGET_BYTES,
            },
        )),
        Err(err) => error_response(req_id, err),
    }
}

fn handle_list_items(req: HostRequest, cfg: &ReaderConfig) -> HostResponse {
    let kind_filter = req.kind.as_deref().unwrap_or("all");
    let include_stats = req.include_stats.unwrap_or(true);
    query_paginated_items(
        req.id,
        cfg,
        "",
        kind_filter,
        req.offset,
        req.limit,
        include_stats,
    )
}

fn handle_search_items(req: HostRequest, cfg: &ReaderConfig) -> HostResponse {
    let query = req.query.as_deref().unwrap_or("");
    let kind_filter = req.kind.as_deref().unwrap_or("all");
    let include_stats = req.include_stats.unwrap_or(true);
    query_paginated_items(
        req.id,
        cfg,
        query,
        kind_filter,
        req.offset,
        req.limit,
        include_stats,
    )
}

fn handle_get_item_detail(req: HostRequest, cfg: &ReaderConfig) -> HostResponse {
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
                Ok(bytes) if bytes.len() <= GET_ITEM_DETAIL_BUDGET_BYTES => {
                    HostResponse::RawBytes(bytes)
                }
                Ok(_) => {
                    if let Some(item_obj) = resp.get_mut("item").and_then(Value::as_object_mut) {
                        item_obj.insert("thumbBase64".to_string(), Value::Null);
                    }
                    match serde_json::to_vec(&resp) {
                        Ok(trimmed_bytes)
                            if trimmed_bytes.len() <= GET_ITEM_DETAIL_BUDGET_BYTES =>
                        {
                            HostResponse::RawBytes(trimmed_bytes)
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

fn handle_push_ack<FPushAck>(req: HostRequest, send_push_ack: &mut FPushAck) -> HostResponse
where
    FPushAck: FnMut(HostToGuiMessage),
{
    send_push_ack(HostToGuiMessage::PushAck {
        transfer_id: req.transfer_id.unwrap_or_default(),
        ok: req.ok.unwrap_or(false),
        summary: req.summary.unwrap_or_default(),
    });
    HostResponse::Json(json!({
        "id": req.id,
        "type": "response",
        "ok": true,
    }))
}

#[cfg(test)]
pub(super) fn handle_request_with_config<W, FPushAck>(
    req: HostRequest,
    cfg: &ReaderConfig,
    writer: &Mutex<W>,
    send_push_ack: FPushAck,
) -> Value
where
    W: Write,
    FPushAck: FnMut(HostToGuiMessage),
{
    match handle_request_encoded(req, cfg, writer, send_push_ack) {
        HostResponse::Json(val) => val,
        HostResponse::RawBytes(bytes) => serde_json::from_slice(&bytes)
            .expect("single-pass paginated response must be valid JSON"),
    }
}

pub(super) fn handle_request_encoded<W, FPushAck>(
    req: HostRequest,
    cfg: &ReaderConfig,
    writer: &Mutex<W>,
    mut send_push_ack: FPushAck,
) -> HostResponse
where
    W: Write,
    FPushAck: FnMut(HostToGuiMessage),
{
    match req.method.as_str() {
        "ping" => handle_ping(req.id, cfg),
        "listItems" => handle_list_items(req, cfg),
        "searchItems" => handle_search_items(req, cfg),
        "getItemDetail" => handle_get_item_detail(req, cfg),
        "exportItems" => HostResponse::Json(execute_export_request(req, cfg, writer, None)),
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

struct PaginatedResponseParams<'a> {
    req_id: Option<&'a str>,
    db_path: &'a Path,
    items: Vec<RelayItemSummary>,
    total_matched: usize,
    stats: Option<&'a StorageStats>,
    offset: usize,
    limit: Option<usize>,
    byte_budget: usize,
}

fn build_paginated_items_response_bytes(params: PaginatedResponseParams<'_>) -> Vec<u8> {
    let PaginatedResponseParams {
        req_id,
        db_path,
        items,
        total_matched,
        stats,
        offset,
        limit,
        byte_budget,
    } = params;
    let start = offset.min(total_matched);
    let max_count = limit.map(|n| n.max(1)).unwrap_or(usize::MAX);
    let db_path_str = db_path.to_string_lossy();

    let mut prefix = Vec::with_capacity(160 + db_path_str.len());
    prefix.extend_from_slice(b"{\"id\":");
    let _ = serde_json::to_writer(&mut prefix, &req_id);
    prefix.extend_from_slice(b",\"type\":\"response\",\"ok\":true,\"dbPath\":");
    let _ = serde_json::to_writer(&mut prefix, &db_path_str);
    prefix.extend_from_slice(b",\"items\":[");

    let stats_bytes = stats.and_then(|s| serde_json::to_vec(s).ok());
    let mut max_suffix = Vec::with_capacity(128 + stats_bytes.as_ref().map_or(0, Vec::len));
    max_suffix.push(b']');
    if let Some(ref sb) = stats_bytes {
        max_suffix.extend_from_slice(b",\"stats\":");
        max_suffix.extend_from_slice(sb);
    }
    let _ = write!(
        max_suffix,
        ",\"totalMatched\":{total_matched},\"hasMore\":false,\"nextOffset\":{total_matched}}}"
    );

    let max_frame = byte_budget.min(MAX_OUTBOUND_FRAME_BYTES - 1);
    let effective_budget = max_frame.saturating_sub(prefix.len().saturating_add(max_suffix.len()));

    let mut frame = Vec::with_capacity(
        prefix.len() + max_suffix.len() + items.len().min(max_count).min(64).saturating_mul(256),
    );
    frame.extend_from_slice(&prefix);

    let mut item_buf = Vec::with_capacity(512);
    let mut count = 0usize;
    let mut used_bytes = 0usize;

    for item in items {
        if count >= max_count {
            break;
        }
        item_buf.clear();
        if serde_json::to_writer(&mut item_buf, &item).is_err() {
            continue;
        }
        let comma = usize::from(count > 0);
        let added = item_buf.len().saturating_add(comma);
        if used_bytes.saturating_add(added) > effective_budget {
            if count == 0 {
                let fitted = fit_oversized_summary(item, effective_budget);
                item_buf.clear();
                if serde_json::to_writer(&mut item_buf, &fitted).is_ok() {
                    frame.extend_from_slice(&item_buf);
                    count = 1;
                }
            }
            break;
        }
        if count > 0 {
            frame.push(b',');
        }
        frame.extend_from_slice(&item_buf);
        used_bytes = used_bytes.saturating_add(added);
        count += 1;
    }

    let next_offset = start.saturating_add(count).min(total_matched);
    let has_more = next_offset < total_matched;

    frame.push(b']');
    if let Some(ref sb) = stats_bytes {
        frame.extend_from_slice(b",\"stats\":");
        frame.extend_from_slice(sb);
    }
    let _ = write!(
        frame,
        ",\"totalMatched\":{total_matched},\"hasMore\":{has_more},\"nextOffset\":{next_offset}}}"
    );
    frame
}

#[cfg(test)]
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
    let sliced: Vec<RelayItemSummary> = items.into_iter().skip(start).collect();
    let bytes = build_paginated_items_response_bytes(PaginatedResponseParams {
        req_id: req_id.as_deref(),
        db_path,
        items: sliced,
        total_matched,
        stats: Some(stats),
        offset: start,
        limit,
        byte_budget,
    });
    serde_json::from_slice(&bytes).expect("paginated response must be valid JSON")
}
