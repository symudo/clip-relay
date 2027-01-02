use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::sync::Mutex;

/// 512 KiB 原始二进制分片 -> Base64 编码后约 699 KB，加上 JSON 帧头严格低于 Chrome 1 MiB 单消息硬上限
pub const NATIVE_CHUNK_RAW_BYTES: usize = 512 * 1024;
/// 浏览器 Native Messaging 宿主到扩展单帧硬上限（1 MiB），所有出站帧必须严格小于该值
pub const MAX_OUTBOUND_FRAME_BYTES: usize = 1024 * 1024;
/// 防御异常超大入站帧（Chrome 入站消息上限远高于 1 MiB，此处限制 16 MiB 防内存滥用）
const MAX_INBOUND_FRAME_BYTES: usize = 16 * 1024 * 1024;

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

pub(super) fn write_native_payload<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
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

pub(super) fn serialize_frame_into<T: Serialize + ?Sized>(
    msg: &T,
    wire_buf: &mut Vec<u8>,
) -> io::Result<()> {
    wire_buf.clear();
    serde_json::to_writer(wire_buf, msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 序列化失败: {e}")))
}

pub(super) fn send_payload_locked<W: Write>(writer: &Mutex<W>, payload: &[u8]) -> io::Result<()> {
    let mut out = writer
        .lock()
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "stdout lock poisoned"))?;
    write_native_payload(&mut *out, payload)
}

pub(super) fn send_locked<W: Write, T: Serialize + ?Sized>(
    writer: &Mutex<W>,
    msg: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("JSON 序列化失败: {e}")))?;
    send_payload_locked(writer, &bytes)
}

pub(super) enum HostResponse {
    Json(Value),
    RawBytes(Vec<u8>),
}

pub(super) fn send_response_with_fallback<W: Write>(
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

pub(super) fn send_host_response_with_fallback<W: Write>(
    writer: &Mutex<W>,
    req_id: Option<&str>,
    resp: &HostResponse,
) -> io::Result<()> {
    match resp {
        HostResponse::Json(val) => send_response_with_fallback(writer, req_id, val),
        HostResponse::RawBytes(bytes) => match send_payload_locked(writer, bytes) {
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
        },
    }
}

pub(super) fn send_push_error_with_fallback<W: Write>(
    writer: &Mutex<W>,
    transfer_id: &str,
    error: &str,
) -> io::Result<()> {
    let event = json!({
        "type": "event",
        "event": "pushError",
        "transferId": transfer_id,
        "error": error,
    });
    match send_locked(writer, &event) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let fallback = json!({
                "type": "event",
                "event": "pushError",
                "transferId": transfer_id,
                "error": err.to_string(),
            });
            send_locked(writer, &fallback)
        }
        Err(err) => Err(err),
    }
}
