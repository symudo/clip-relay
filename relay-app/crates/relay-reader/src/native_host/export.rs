use super::framing::{send_payload_locked, serialize_frame_into, NATIVE_CHUNK_RAW_BYTES};
use crate::config::{validate_local_db_path, ReaderConfig};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use relay_core::ingest::{
    build_raw_export_from_loaded_with_cancel, redact_loaded_item_with_options, LoadedRelayItem,
    RawExportPayload,
};
use relay_core::protocol::sha256_hex;
use relay_core::storage::{ItemKind, RelayDb};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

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

pub(super) struct ChunkStreamParams<'a> {
    pub(super) kind_prefix: &'a str,
    pub(super) req_id: Option<&'a str>,
    pub(super) transfer_id: &'a str,
    pub(super) bytes: &'a [u8],
    pub(super) archive_name: &'a str,
    pub(super) is_plain_text: bool,
    pub(super) file_count: usize,
    pub(super) media_count: usize,
    pub(super) restore_mode: Option<&'a str>,
}

pub(super) fn resolve_push_db_path(
    pipe_db_path: &str,
    cfg: &ReaderConfig,
) -> Result<PathBuf, String> {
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

#[cfg(test)]
pub(super) fn prepare_export_bytes(
    db_path: &Path,
    item_ids: &[String],
    unchecked_overrides: &HashMap<String, Vec<String>>,
    redact_item_ids: &HashSet<String>,
    redact_all: bool,
    max_archive_mb: usize,
) -> Result<RawExportPayload, String> {
    prepare_export_bytes_with_shutdown(
        db_path,
        item_ids,
        unchecked_overrides,
        redact_item_ids,
        redact_all,
        false,
        max_archive_mb,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_export_bytes_with_shutdown(
    db_path: &Path,
    item_ids: &[String],
    unchecked_overrides: &HashMap<String, Vec<String>>,
    redact_item_ids: &HashSet<String>,
    redact_all: bool,
    allow_excluded_plain_text: bool,
    max_archive_mb: usize,
    shutdown: Option<&AtomicBool>,
) -> Result<RawExportPayload, String> {
    if is_shutdown(shutdown) {
        return Err("native host shutting down".to_string());
    }
    if item_ids.is_empty() {
        return Err("请至少选择 1 条记录".to_string());
    }
    let mut loaded: Vec<LoadedRelayItem> = RelayDb::with_read_only_retry(db_path, |db| {
        if is_shutdown(shutdown) {
            return Err("native host shutting down".to_string());
        }
        let mut out = Vec::with_capacity(item_ids.len());
        for id in item_ids {
            if is_shutdown(shutdown) {
                return Err("native host shutting down".to_string());
            }
            let mut meta = db
                .get_item_meta(id)?
                .ok_or_else(|| format!("记录不存在或已被清理: {id}"))?;
            if let Some(override_unchecked) = unchecked_overrides.get(id) {
                meta.unchecked_paths = override_unchecked.clone();
            } else if allow_excluded_plain_text && meta.kind == ItemKind::Text {
                // Workbench load intent: allow loading raw plain text into the sidepanel workbench
                // where the extension's scanner immediately flags secrets and offers one-click redaction.
                meta.unchecked_paths.clear();
            }
            if is_shutdown(shutdown) {
                return Err("native host shutting down".to_string());
            }
            let raw_bytes = db.get_item_bytes(id)?;
            if is_shutdown(shutdown) {
                return Err("native host shutting down".to_string());
            }
            out.push(LoadedRelayItem { meta, raw_bytes });
        }
        Ok(out)
    })?;

    if redact_all || !redact_item_ids.is_empty() {
        for item in &mut loaded {
            if is_shutdown(shutdown) {
                return Err("native host shutting down".to_string());
            }
            if redact_all || redact_item_ids.contains(&item.meta.id) {
                let recheck = !unchecked_overrides.contains_key(&item.meta.id);
                let (redacted, _) = redact_loaded_item_with_options(item, recheck, shutdown)?;
                *item = redacted;
            }
        }
    }

    if is_shutdown(shutdown) {
        return Err("native host shutting down".to_string());
    }
    build_raw_export_from_loaded_with_cancel(loaded, max_archive_mb, shutdown)
}

pub(super) fn is_shutdown(shutdown: Option<&AtomicBool>) -> bool {
    shutdown.is_some_and(|flag| flag.load(Ordering::Acquire))
}

#[cfg(test)]
pub(super) fn stream_chunk_frames<W: Write>(
    writer: &Mutex<W>,
    params: &ChunkStreamParams<'_>,
) -> io::Result<usize> {
    stream_chunk_frames_with_shutdown(writer, params, None)
}

pub(super) fn stream_chunk_frames_with_shutdown<W: Write>(
    writer: &Mutex<W>,
    params: &ChunkStreamParams<'_>,
    shutdown: Option<&AtomicBool>,
) -> io::Result<usize> {
    if is_shutdown(shutdown) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "native host shutting down",
        ));
    }

    let bytes = params.bytes;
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
        id: params.req_id,
        frame_type: "event",
        event: format!("{}Start", params.kind_prefix),
        header: ExportHeaderInfo {
            transfer_id: params.transfer_id,
            archive_name: params.archive_name,
            is_plain_text: params.is_plain_text,
            total_bytes: bytes.len(),
            total_chunks,
            sha256: &sha,
            file_count: params.file_count,
            media_count: params.media_count,
            restore_mode: params.restore_mode,
        },
    };
    serialize_frame_into(&start_frame, &mut wire_buf)?;
    send_payload_locked(writer, &wire_buf)?;

    let chunk_event = format!("{}Chunk", params.kind_prefix);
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
            id: params.req_id,
            frame_type: "event",
            event: &chunk_event,
            transfer_id: params.transfer_id,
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
        id: params.req_id,
        frame_type: "event",
        event: format!("{}End", params.kind_prefix),
        transfer_id: params.transfer_id,
        ok: true,
    };
    serialize_frame_into(&end_frame, &mut wire_buf)?;
    send_payload_locked(writer, &wire_buf)?;

    Ok(total_chunks)
}
