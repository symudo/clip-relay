mod benchmarks;

use super::export::{
    prepare_export_bytes, prepare_export_bytes_with_shutdown, resolve_push_db_path,
    stream_chunk_frames, stream_chunk_frames_with_shutdown, ChunkStreamParams,
};
use super::framing::{
    send_locked, send_push_error_with_fallback, send_response_with_fallback, write_native_payload,
    HostResponse,
};
use super::rpc::{
    build_paginated_items_response, handle_request_encoded, handle_request_with_config,
    HostRequest, GET_ITEM_DETAIL_BUDGET_BYTES, LIST_PAGE_BUDGET_BYTES,
};
use super::worker_pool::{ExportWorkerPool, EXPORT_QUEUE_CAPACITY, EXPORT_WORKER_COUNT};
use super::*;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use relay_core::ingest::{
    build_raw_export_from_loaded, build_raw_export_from_loaded_with_cancel, LoadedRelayItem,
};
use relay_core::protocol::sha256_hex;
use relay_core::storage::{ItemKind, RelayDb, RelayItemSummary, StorageStats};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::thread;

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
        let wire_len =
            u32::from_le_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as usize;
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
        &ChunkStreamParams {
            kind_prefix: "export",
            req_id: Some("req-42"),
            transfer_id: "tx-42",
            bytes: &raw,
            archive_name: "large.zip",
            is_plain_text: false,
            file_count: 12,
            media_count: 2,
            restore_mode: Some("zip"),
        },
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
        if (1..=3).contains(&idx) {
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

    let cfg = ReaderConfig {
        db_path: Some(configured_db.to_string_lossy().into_owned()),
        ..Default::default()
    };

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
    let mut cfg = ReaderConfig {
        db_path: Some(missing_local.to_string_lossy().into_owned()),
        ..Default::default()
    };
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

    let cfg = ReaderConfig {
        db_path: Some(configured_db.to_string_lossy().into_owned()),
        ..Default::default()
    };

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
        &ChunkStreamParams {
            kind_prefix: "push",
            req_id: None,
            transfer_id: "push-empty-1",
            bytes: &[],
            archive_name: "empty.txt",
            is_plain_text: true,
            file_count: 1,
            media_count: 0,
            restore_mode: None,
        },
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
    let payload = prepare_export_bytes(
        &db_path,
        &[item_id],
        &HashMap::new(),
        &HashSet::new(),
        false,
        500,
    )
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
        &ChunkStreamParams {
            kind_prefix: "push",
            req_id: None,
            transfer_id: "tx-abort",
            bytes: &raw,
            archive_name: "big.zip",
            is_plain_text: false,
            file_count: 1,
            media_count: 0,
            restore_mode: None,
        },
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
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "mock pipe closed",
            ));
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
    for chunk in raw_bytes.as_chunks_mut::<8>().0 {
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
        match (
            msg["type"].as_str(),
            msg["event"].as_str(),
            msg["id"].as_str(),
        ) {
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
    write_native_message(
        &mut stdin_tx,
        &json!({ "id": "ping-tid", "method": "ping" }),
    )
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
    write_native_message(
        &mut stdin_tx,
        &json!({ "id": "ping-sat", "method": "ping" }),
    )
    .unwrap();

    let mut exp3_rejected_before_exp1_done = false;
    let mut ping_ok_before_exp1_done = false;
    let mut exp1_done = false;
    let mut exp2_done = false;

    while !exp1_done || !exp2_done || !exp3_rejected_before_exp1_done || !ping_ok_before_exp1_done {
        let msg = read_native_message(&mut stdout_rx).unwrap().unwrap();
        if msg["type"] == "response" {
            match msg["id"].as_str() {
                Some("exp-3") => {
                    assert_eq!(msg["ok"], false);
                    assert!(msg["error"].as_str().is_some_and(|s| !s.is_empty()));
                    assert!(
                        !exp1_done,
                        "queue-full error should arrive before exp-1 ends"
                    );
                    exp3_rejected_before_exp1_done = true;
                }
                Some("ping-sat") => {
                    assert_eq!(msg["ok"], true);
                    assert!(
                        !exp1_done,
                        "ping must not block behind saturated export queue"
                    );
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
    assert!(
        !saw_export_end,
        "exportEnd should not be sent after cancellation"
    );
    assert!(
        !saw_ok_response,
        "ok response should not be sent after cancellation"
    );
}

#[test]
fn write_native_payload_enforces_1mib_guard_and_fallback_keeps_port_open() {
    // Exact 1 MiB payload must be rejected so every frame stays strictly below 1,048,576 bytes
    let oversized = vec![b'a'; MAX_OUTBOUND_FRAME_BYTES];
    let mut buf = Vec::new();
    let err =
        write_native_payload(&mut buf, &oversized).expect_err("1 MiB payload must be rejected");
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
    assert!(frames[0].1["error"].as_str().unwrap_or("").contains("过大"));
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

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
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
    assert!(
        search_pages >= 6,
        "2,600 items with limit 500 must span >= 6 pages"
    );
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
        plain_text_secret_excluded: false,
        pinned: false,
        created_at: 1,
        updated_at: 2,
        preview_text: "超长预览内容".repeat(200_000),
        blob_sha256: "a".repeat(64),
        tags: Vec::new(),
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
fn build_paginated_items_response_clamps_zero_limit_to_one() {
    let stats = StorageStats::default();
    let make_summary = |id: &str| RelayItemSummary {
        id: id.to_string(),
        kind: ItemKind::Text,
        title: format!("Title {id}"),
        mime: "text/plain".to_string(),
        raw_size: 16,
        file_count: 1,
        media_count: 0,
        estimated_tokens: 4,
        plain_text_secret_excluded: false,
        pinned: false,
        created_at: 1,
        updated_at: 2,
        preview_text: format!("Preview {id}"),
        blob_sha256: "a".repeat(64),
        tags: Vec::new(),
    };
    let resp = build_paginated_items_response(
        Some("req-limit-zero".to_string()),
        Path::new("/tmp/relay.db"),
        vec![make_summary("item-1"), make_summary("item-2")],
        &stats,
        Some(0),
        Some(0),
        LIST_PAGE_BUDGET_BYTES,
    );
    assert_eq!(resp["ok"], true);
    let items = resp["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "item-1");
    assert_eq!(resp["totalMatched"], 2);
    assert_eq!(resp["nextOffset"], 1);
    assert_eq!(resp["hasMore"], true);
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
                path: format!(
                    "packages/service-{i:04}/src/components/very-long-module-name-{i:04}.ts"
                ),
                size: 1024,
                is_binary: false,
                is_media: false,
                is_sensitive: false,
                mime: "text/typescript".to_string(),
                language: "typescript".to_string(),
                estimated_tokens: 256,
                secret_match_count: 0,
                secret_rules: Vec::new(),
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

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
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
fn prepare_export_bytes_and_native_host_redact_secrets_on_demand() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("relay.db");
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let original_text = format!("AWS_ACCESS_KEY_ID={aws_key}\n");

    let item_id = {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = relay_core::protocol::ArchiveReassembler::default();
        let settings = db.load_settings();
        let item = match relay_core::ingest::ingest_text(
            &mut db,
            &mut ra,
            original_text.clone(),
            &settings,
        )
        .expect("ingest secret text")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored text item"),
        };
        db.prepare_clean_close();
        item.id
    };

    // 1) Direct prepare_export_bytes with redact_item_ids produces redacted bytes
    {
        let mut redact_ids = std::collections::HashSet::new();
        redact_ids.insert(item_id.clone());
        let payload = prepare_export_bytes(
            &db_path,
            std::slice::from_ref(&item_id),
            &HashMap::new(),
            &redact_ids,
            false,
            16,
        )
        .expect("prepare_export_bytes redacted");
        assert!(payload.is_plain_text);
        let exported = String::from_utf8(payload.raw_bytes).expect("utf8");
        assert!(exported.contains("[REDACTED:AWS_ACCESS_KEY]"));
        assert!(!exported.contains(&aws_key));
    }

    // 2) Native host exportItems with redactSecrets=true streams redacted chunks while DB stays lossless
    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let sink = Mutex::new(Vec::<u8>::new());
    let req: HostRequest = serde_json::from_value(json!({
        "id": "export-redacted",
        "method": "exportItems",
        "itemIds": [item_id.clone()],
        "redactSecrets": true,
    }))
    .expect("parse exportItems request");
    let resp = handle_request_with_config(req, &cfg, &sink, |_| {});
    assert_eq!(resp["ok"], true, "resp={resp}");

    let framed = sink.lock().unwrap().clone();
    let mut offset = 0usize;
    let mut reassembled = Vec::<u8>::new();
    while offset + 4 <= framed.len() {
        let len = u32::from_le_bytes([
            framed[offset],
            framed[offset + 1],
            framed[offset + 2],
            framed[offset + 3],
        ]) as usize;
        offset += 4;
        let msg: serde_json::Value =
            serde_json::from_slice(&framed[offset..offset + len]).expect("chunk json");
        offset += len;
        if msg["event"] == "exportChunk" {
            let b64 = msg["dataBase64"].as_str().expect("dataBase64");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .expect("decode b64");
            reassembled.extend_from_slice(&bytes);
        }
    }
    let streamed_text = String::from_utf8(reassembled).expect("streamed utf8");
    assert!(streamed_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!streamed_text.contains(&aws_key));

    // Verify relay.db still holds the unmodified original plaintext
    let db = RelayDb::open_read_only(&db_path).expect("open ro verify");
    let stored_raw = db.get_item_bytes(&item_id).expect("stored bytes");
    assert_eq!(String::from_utf8(stored_raw).unwrap(), original_text);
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
        include_stats: None,
        item_id: None,
        item_ids: None,
        unchecked_overrides: None,
        redact_secrets: false,
        allow_excluded_plain_text: false,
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

#[test]
fn push_to_browser_uses_bounded_worker_pool_and_respects_shutdown() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("push-pool.db");
    let (item_id, _) = create_test_db_with_archive(&db_path, 8 * 1024 * 1024);

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let db_path_str = db_path.to_string_lossy().into_owned();

    let (stdout_tx, mut stdout_rx) = mock_pipe();
    let writer = Arc::new(Mutex::new(SlowChunkPipeWriter::new(
        stdout_tx,
        std::time::Duration::from_millis(25),
    )));
    let shutdown = Arc::new(AtomicBool::new(false));
    let pool = ExportWorkerPool::new(1, 1, Arc::clone(&writer), Arc::clone(&shutdown));
    let submitter = pool.submitter();

    // 1st push occupies the single worker
    handle_gui_message(
        GuiToHostMessage::PushToBrowser {
            transfer_id: "push-1".to_string(),
            db_path: db_path_str.clone(),
            item_ids: vec![item_id.clone()],
            unchecked_overrides: HashMap::new(),
            restore_mode: Some("zip".to_string()),
            redacted_item_ids: Vec::new(),
        },
        writer.as_ref(),
        &submitter,
        shutdown.as_ref(),
        || cfg.clone(),
    );

    // Wait until worker emits pushStart for push-1 (confirming it holds the 1 worker slot)
    let first_frame = read_native_message(&mut stdout_rx)
        .expect("read pushStart")
        .expect("some pushStart");
    assert_eq!(first_frame["event"], "pushStart");
    assert_eq!(first_frame["header"]["transferId"], "push-1");

    // 2nd push fills the bounded queue (capacity = 1)
    handle_gui_message(
        GuiToHostMessage::PushToBrowser {
            transfer_id: "push-2".to_string(),
            db_path: db_path_str.clone(),
            item_ids: vec![item_id.clone()],
            unchecked_overrides: HashMap::new(),
            restore_mode: Some("zip".to_string()),
            redacted_item_ids: Vec::new(),
        },
        writer.as_ref(),
        &submitter,
        shutdown.as_ref(),
        || cfg.clone(),
    );

    // 3rd push must be rejected immediately with pushError (never spawning unbounded threads)
    handle_gui_message(
        GuiToHostMessage::PushToBrowser {
            transfer_id: "push-3".to_string(),
            db_path: db_path_str.clone(),
            item_ids: vec![item_id],
            unchecked_overrides: HashMap::new(),
            restore_mode: Some("zip".to_string()),
            redacted_item_ids: Vec::new(),
        },
        writer.as_ref(),
        &submitter,
        shutdown.as_ref(),
        || cfg.clone(),
    );

    // Trigger cooperative shutdown mid-stream and join pool cleanly
    shutdown.store(true, Ordering::Release);
    pool.shutdown_and_join();
    drop(writer);

    let mut saw_push1_end = false;
    let mut saw_push2_start = false;
    let mut saw_push3_error = false;
    while let Some(msg) = read_native_message(&mut stdout_rx).expect("read frame") {
        match msg["event"].as_str() {
            Some("pushStart") if msg["header"]["transferId"] == "push-2" => {
                saw_push2_start = true;
            }
            Some("pushEnd") if msg["transferId"] == "push-1" => {
                saw_push1_end = true;
            }
            Some("pushError") if msg["transferId"] == "push-3" => {
                saw_push3_error = true;
                assert!(msg["error"].as_str().unwrap_or("").contains("队列已满"));
            }
            _ => {}
        }
    }

    assert!(
        !saw_push1_end,
        "push-1 must be cancelled cooperatively on shutdown"
    );
    assert!(
        !saw_push2_start,
        "queued push-2 must not start after shutdown"
    );
    assert!(
        saw_push3_error,
        "excess push-3 must emit pushError when bounded pool queue is saturated"
    );
}

#[test]
fn worker_stdout_error_sets_shutdown_and_stops_main_loop() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("worker-err.db");
    let (item_id, _) = create_test_db_with_archive(&db_path, 1024 * 1024);

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..Default::default()
    };

    let (mut stdin_tx, stdin_rx) = mock_pipe();
    let write_failed = Arc::new((Mutex::new(false), std::sync::Condvar::new()));

    struct FailingExportWriter {
        failed_signal: Arc<(Mutex<bool>, std::sync::Condvar)>,
        ping_writes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Write for FailingExportWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > 4 {
                if let Ok(val) = serde_json::from_slice::<Value>(data) {
                    if val["id"] == "ping-after-fail" {
                        self.ping_writes.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
            let (lock, cvar) = &*self.failed_signal;
            let mut signalled = lock.lock().unwrap();
            *signalled = true;
            cvar.notify_all();
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated stdout disconnect",
            ))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let ping_writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let writer = Arc::new(Mutex::new(FailingExportWriter {
        failed_signal: Arc::clone(&write_failed),
        ping_writes: Arc::clone(&ping_writes),
    }));
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_host = Arc::clone(&shutdown);
    let cfg_host = cfg.clone();

    let host_handle = thread::spawn(move || {
        run_native_host_loop(
            stdin_rx,
            writer,
            shutdown_host,
            1,
            2,
            move || cfg_host.clone(),
            |_| {},
        )
    });

    write_native_message(
        &mut stdin_tx,
        &json!({
            "id": "exp-fail",
            "method": "exportItems",
            "itemIds": [item_id],
        }),
    )
    .expect("write exportItems");

    // Wait until worker fails writing to stdout and sets shutdown
    {
        let (lock, cvar) = &*write_failed;
        let mut signalled = lock.lock().unwrap();
        while !*signalled {
            signalled = cvar.wait(signalled).unwrap();
        }
    }
    // Wait briefly for worker to store shutdown=true after receiving the write error
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !shutdown.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        shutdown.load(Ordering::Acquire),
        "worker stdout failure must set shared shutdown flag"
    );

    // Send a subsequent ping: main loop must observe shutdown and exit without answering it
    write_native_message(
        &mut stdin_tx,
        &json!({ "id": "ping-after-fail", "method": "ping" }),
    )
    .expect("write ping");

    assert_eq!(host_handle.join().expect("join host"), 0);
    assert_eq!(
        ping_writes.load(Ordering::SeqCst),
        0,
        "main loop must break on shutdown before handling subsequent requests"
    );
}

#[test]
fn prepare_export_bytes_aborts_when_shutdown_set_during_load_or_repack() {
    use relay_core::protocol::{build_zip_from_entries, ZipBuildEntry};
    use relay_core::storage::NewItemInput;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cancel-prepare.db");

    let (zip_bytes, manifest) = build_zip_from_entries(&[
        ZipBuildEntry {
            relative_path: "src/a.rs".to_string(),
            bytes: vec![b'a'; 4096],
        },
        ZipBuildEntry {
            relative_path: "src/b.rs".to_string(),
            bytes: vec![b'b'; 4096],
        },
    ])
    .expect("build zip");

    let (id1, id2) = {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let item1 = db
            .insert_item(NewItemInput {
                kind: ItemKind::Archive,
                title: "arch1.zip".to_string(),
                mime: "application/zip".to_string(),
                raw_bytes: zip_bytes.clone(),
                file_count: manifest.len(),
                media_count: 0,
                estimated_tokens: 100,
                preview_text: "arch1".to_string(),
                thumb_png: None,
                manifest: manifest.clone(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert item1");
        let item2 = db
            .insert_item(NewItemInput {
                kind: ItemKind::Archive,
                title: "arch2.zip".to_string(),
                mime: "application/zip".to_string(),
                raw_bytes: zip_bytes.clone(),
                file_count: manifest.len(),
                media_count: 0,
                estimated_tokens: 100,
                preview_text: "arch2".to_string(),
                thumb_png: None,
                manifest: manifest.clone(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert item2");
        db.prepare_clean_close();
        (item1.id, item2.id)
    };

    // 1. Pre-set shutdown aborts prepare_export_bytes_with_shutdown immediately
    let cancelled = AtomicBool::new(true);
    let err = prepare_export_bytes_with_shutdown(
        &db_path,
        &[id1.clone(), id2.clone()],
        &HashMap::new(),
        &HashSet::new(),
        false,
        false,
        500,
        Some(&cancelled),
    )
    .expect_err("must abort when shutdown is set");
    assert!(err.contains("shutting down"), "unexpected err: {err}");

    // 2. Direct cancellation during single-archive raw copy and multi-item ZIP repacking
    let db = RelayDb::open_read_only(&db_path).expect("open ro");
    let mut meta1 = db.get_item_meta(&id1).expect("meta1").unwrap();
    let raw1 = db.get_item_bytes(&id1).expect("raw1");
    let meta2 = db.get_item_meta(&id2).expect("meta2").unwrap();
    let raw2 = db.get_item_bytes(&id2).expect("raw2");

    meta1.unchecked_paths = vec!["src/b.rs".to_string()];
    let err_filter = build_raw_export_from_loaded_with_cancel(
        vec![LoadedRelayItem {
            meta: meta1.clone(),
            raw_bytes: raw1.clone(),
        }],
        500,
        Some(&cancelled),
    )
    .expect_err("filtered raw copy must abort when cancelled");
    assert!(err_filter.contains("cancelled"));

    let err_combo = build_raw_export_from_loaded_with_cancel(
        vec![
            LoadedRelayItem {
                meta: meta1,
                raw_bytes: raw1,
            },
            LoadedRelayItem {
                meta: meta2,
                raw_bytes: raw2,
            },
        ],
        500,
        Some(&cancelled),
    )
    .expect_err("combo repack must abort when cancelled");
    assert!(err_combo.contains("cancelled"));
}

#[test]
fn worker_pool_responses_use_1mib_fallback_guard() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("worker-fallback.db");
    let _ = create_test_db_with_text(&db_path, "small-text");

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..Default::default()
    };

    let (mut stdin_tx, stdin_rx) = mock_pipe();
    let (stdout_tx, mut stdout_rx) = mock_pipe();
    let writer = Arc::new(Mutex::new(stdout_tx));
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_host = Arc::clone(&shutdown);
    let cfg_host = cfg.clone();

    let host_handle = thread::spawn(move || {
        run_native_host_loop(
            stdin_rx,
            writer,
            shutdown_host,
            1,
            2,
            move || cfg_host.clone(),
            |_| {},
        )
    });

    // Request export of a nonexistent 1.1 MiB itemId -> worker builds an error response > 1 MiB,
    // which must be caught by send_response_with_fallback and degraded to a compact < 1 MiB frame
    // without setting shutdown or closing the Native Messaging port.
    let huge_missing_id = "m".repeat(MAX_OUTBOUND_FRAME_BYTES + 1024);
    let inbound_bytes = serde_json::to_vec(&json!({
        "id": "exp-huge-err",
        "method": "exportItems",
        "itemIds": [huge_missing_id],
    }))
    .expect("serialize inbound request");
    stdin_tx
        .write_all(&(inbound_bytes.len() as u32).to_le_bytes())
        .expect("write inbound len");
    stdin_tx
        .write_all(&inbound_bytes)
        .expect("write inbound body");
    stdin_tx.flush().expect("flush inbound");

    let exp_resp = read_native_message(&mut stdout_rx)
        .expect("read fallback response")
        .expect("some fallback response");
    assert_eq!(exp_resp["id"], "exp-huge-err");
    assert_eq!(exp_resp["type"], "response");
    assert_eq!(exp_resp["ok"], false);
    assert!(exp_resp["error"].as_str().unwrap_or("").contains("过大"));
    let exp_wire = serde_json::to_vec(&exp_resp).expect("serialize fallback");
    assert!(exp_wire.len() < MAX_OUTBOUND_FRAME_BYTES);
    assert!(
        !shutdown.load(Ordering::Acquire),
        "InvalidData fallback must not trigger host shutdown"
    );

    // Subsequent ping on the same port must still succeed
    write_native_message(
        &mut stdin_tx,
        &json!({ "id": "ping-still-alive", "method": "ping" }),
    )
    .expect("write ping");
    let ping_resp = read_native_message(&mut stdout_rx)
        .expect("read ping response")
        .expect("some ping response");
    assert_eq!(ping_resp["id"], "ping-still-alive");
    assert_eq!(ping_resp["ok"], true);

    drop(stdin_tx);
    assert_eq!(host_handle.join().expect("join host"), 0);

    // Also verify send_push_error_with_fallback stays under 1 MiB
    let sink = Mutex::new(Vec::<u8>::new());
    let huge_err = "e".repeat(MAX_OUTBOUND_FRAME_BYTES + 512);
    send_push_error_with_fallback(&sink, "push-huge", &huge_err)
        .expect("push error fallback must succeed");
    let frames = decode_all_frames(&sink.into_inner().unwrap());
    assert_eq!(frames.len(), 1);
    assert!(frames[0].0 < MAX_OUTBOUND_FRAME_BYTES);
    assert_eq!(frames[0].1["event"], "pushError");
    assert_eq!(frames[0].1["transferId"], "push-huge");
    assert!(frames[0].1["error"].as_str().unwrap_or("").contains("过大"));
}

#[test]
fn export_item_honors_redact_secrets_and_allow_excluded_plain_text_contract() {
    use relay_core::ingest::{ingest_text, TextIngestOutcome};
    use relay_core::protocol::ArchiveReassembler;
    use relay_core::storage::RelaySettings;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("native_host_plain_text_redaction.db");
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let item_id = {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let item = match ingest_text(
            &mut db,
            &mut ra,
            format!("AWS_ACCESS_KEY_ID={aws_key}\n"),
            &settings,
        )
        .unwrap()
        {
            TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored text item"),
        };
        db.prepare_clean_close();
        item.id
    };

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..ReaderConfig::default()
    };

    let make_export = |id: &str, redact: bool, allow_excluded: bool| HostRequest {
        id: Some(id.to_string()),
        method: "exportItems".to_string(),
        query: None,
        kind: None,
        offset: None,
        limit: None,
        include_stats: None,
        item_id: None,
        item_ids: Some(vec![item_id.clone()]),
        unchecked_overrides: None,
        redact_secrets: redact,
        allow_excluded_plain_text: allow_excluded,
        restore_mode: None,
        transfer_id: None,
        ok: None,
        summary: None,
    };

    let decode_chunks = |sink: Mutex<Vec<u8>>| -> String {
        let frames = decode_all_frames(&sink.into_inner().unwrap());
        let mut out = Vec::new();
        for (_, v) in frames {
            if v["event"] == "exportChunk" {
                let b64 = v["dataBase64"].as_str().expect("dataBase64");
                out.extend_from_slice(
                    &base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .expect("decode chunk"),
                );
            }
        }
        String::from_utf8(out).expect("utf8")
    };

    // 1. Default direct export blocks excluded secret plain text
    let sink1 = Mutex::new(Vec::<u8>::new());
    let blocked = handle_request_with_config(make_export("e1", false, false), &cfg, &sink1, |_| {});
    assert_eq!(blocked["ok"], false);

    // 2. Workbench load (allowExcludedPlainText = true) succeeds with raw text so user can inspect/redact
    let sink2 = Mutex::new(Vec::<u8>::new());
    let workbench =
        handle_request_with_config(make_export("e2", false, true), &cfg, &sink2, |_| {});
    assert_eq!(workbench["ok"], true);
    let raw_decoded = decode_chunks(sink2);
    assert!(raw_decoded.contains(&aws_key));

    // 3. Redacted export (redactSecrets = true) succeeds and replaces secret with placeholder
    let sink3 = Mutex::new(Vec::<u8>::new());
    let redacted = handle_request_with_config(make_export("e3", true, false), &cfg, &sink3, |_| {});
    assert_eq!(redacted["ok"], true);
    let red_decoded = decode_chunks(sink3);
    assert!(red_decoded.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!red_decoded.contains(&aws_key));
}

#[test]
fn handle_gui_message_shutdown_sets_flag_and_emits_host_shutdown_event() {
    let writer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let shutdown = Arc::new(AtomicBool::new(false));
    let pool = ExportWorkerPool::new(1, 2, Arc::clone(&writer), Arc::clone(&shutdown));
    let submitter = pool.submitter();

    handle_gui_message(
        GuiToHostMessage::Shutdown,
        writer.as_ref(),
        &submitter,
        shutdown.as_ref(),
        ReaderConfig::default,
    );

    assert!(
        shutdown.load(Ordering::Acquire),
        "GuiToHostMessage::Shutdown must mark NativeHost shutdown flag"
    );
    let frames = decode_all_frames(&writer.lock().unwrap());
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].1["type"], "event");
    assert_eq!(frames[0].1["event"], "hostShutdown");
}

fn sorted_json_keys(val: &Value) -> Vec<String> {
    let mut keys: Vec<String> = val
        .as_object()
        .expect("expected JSON object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn sorted_str_array(val: &Value) -> Vec<String> {
    let mut keys: Vec<String> = val
        .as_array()
        .expect("expected JSON string array")
        .iter()
        .map(|v| v.as_str().expect("string element").to_string())
        .collect();
    keys.sort();
    keys
}

#[test]
fn validates_shared_native_messaging_golden_vectors() {
    use relay_core::ingest::{ingest_text, TextIngestOutcome};
    use relay_core::protocol::ArchiveReassembler;
    use relay_core::storage::RelaySettings;

    let vec_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../protocol/vectors/native-messaging-vectors.json");
    let raw_json = std::fs::read_to_string(&vec_path)
        .expect("read protocol/vectors/native-messaging-vectors.json");
    let vectors: Value =
        serde_json::from_str(&raw_json).expect("parse native-messaging-vectors.json");

    // 1. Framing constants and 4-byte little-endian sample frames
    assert_eq!(
        vectors["framing"]["maxOutboundFrameBytes"]
            .as_u64()
            .unwrap() as usize,
        MAX_OUTBOUND_FRAME_BYTES
    );
    assert_eq!(
        vectors["framing"]["nativeChunkRawBytes"].as_u64().unwrap() as usize,
        NATIVE_CHUNK_RAW_BYTES
    );

    for sample in vectors["framing"]["sampleFrames"].as_array().unwrap() {
        let name = sample["name"].as_str().unwrap();
        let payload = &sample["payload"];
        let mut framed = Vec::new();
        write_native_message(&mut framed, payload).expect("write sample frame");
        let expected_len = sample["expectedByteLength"].as_u64().unwrap() as usize;
        let expected_hex = sample["expectedLengthPrefixHex"].as_str().unwrap();
        let actual_hex = format!(
            "{:02x}{:02x}{:02x}{:02x}",
            framed[0], framed[1], framed[2], framed[3]
        );
        assert_eq!(
            actual_hex, expected_hex,
            "4-byte LE prefix mismatch for {name}"
        );
        assert_eq!(
            framed.len() - 4,
            expected_len,
            "byteLength mismatch for {name}"
        );
        assert!(expected_len < MAX_OUTBOUND_FRAME_BYTES);
        let mut cursor = Cursor::new(framed);
        let decoded = read_native_message(&mut cursor)
            .expect("read sample frame")
            .expect("some sample frame");
        assert_eq!(&decoded, payload, "round-trip mismatch for {name}");
    }

    // Seed temporary SQLite DB with normal and secret-excluded plain text items
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("native_messaging_golden.db");
    let export_utf8 = vectors["rpcs"]["exportItems"]["expectedPayloadUtf8"]
        .as_str()
        .unwrap()
        .to_string();
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let (plain_id, secret_id) = {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let plain_item = match ingest_text(&mut db, &mut ra, export_utf8.clone(), &settings)
            .expect("ingest plain item")
        {
            TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored plain text item"),
        };
        let secret_item = match ingest_text(
            &mut db,
            &mut ra,
            format!("secret-note AWS_ACCESS_KEY_ID={aws_key}\n"),
            &settings,
        )
        .expect("ingest secret item")
        {
            TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored secret text item"),
        };
        db.prepare_clean_close();
        (plain_item.id, secret_item.id)
    };

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..ReaderConfig::default()
    };

    let summary_keys = sorted_str_array(&vectors["keyCasingContract"]["relayItemSummaryKeys"]);
    let stats_keys = sorted_str_array(&vectors["keyCasingContract"]["storageStatsKeys"]);
    let header_keys = sorted_str_array(&vectors["keyCasingContract"]["exportHeaderKeys"]);

    let frame_and_decode = |resp: &Value| -> (usize, Value) {
        let mut buf = Vec::new();
        write_native_message(&mut buf, resp).expect("frame response");
        let frames = decode_all_frames(&buf);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].0 < MAX_OUTBOUND_FRAME_BYTES);
        frames.into_iter().next().unwrap()
    };

    // 2. ping RPC
    let ping_req: HostRequest = serde_json::from_value(vectors["rpcs"]["ping"]["request"].clone())
        .expect("deserialize ping request");
    let sink = Mutex::new(Vec::<u8>::new());
    let ping_resp = handle_request_with_config(ping_req, &cfg, &sink, |_| {});
    let (_, ping_val) = frame_and_decode(&ping_resp);
    assert_eq!(
        sorted_json_keys(&ping_val),
        sorted_str_array(&vectors["rpcs"]["ping"]["expectedResponseKeys"])
    );
    assert_eq!(ping_val["ok"], true);
    assert_eq!(ping_val["dbExists"], true);

    // 3. listItems RPC (mixed camelCase envelope + snake_case RelayItemSummary & StorageStats)
    let list_req: HostRequest =
        serde_json::from_value(vectors["rpcs"]["listItems"]["request"].clone())
            .expect("deserialize listItems request");
    let list_resp = handle_request_with_config(list_req, &cfg, &sink, |_| {});
    let (_, list_val) = frame_and_decode(&list_resp);
    assert_eq!(
        sorted_json_keys(&list_val),
        sorted_str_array(&vectors["rpcs"]["listItems"]["expectedResponseKeys"])
    );
    assert_eq!(sorted_json_keys(&list_val["stats"]), stats_keys);
    let listed_items = list_val["items"].as_array().expect("items array");
    assert_eq!(listed_items.len(), 2);
    let mut saw_plain_false = false;
    let mut saw_secret_true = false;
    for item in listed_items {
        assert_eq!(sorted_json_keys(item), summary_keys);
        if item["id"] == plain_id {
            assert_eq!(item["plain_text_secret_excluded"], false);
            saw_plain_false = true;
        }
        if item["id"] == secret_id {
            assert_eq!(item["plain_text_secret_excluded"], true);
            saw_secret_true = true;
        }
    }
    assert!(saw_plain_false && saw_secret_true);

    // 4. searchItems RPC
    let search_req: HostRequest =
        serde_json::from_value(vectors["rpcs"]["searchItems"]["request"].clone())
            .expect("deserialize searchItems request");
    let search_resp = handle_request_with_config(search_req, &cfg, &sink, |_| {});
    let (_, search_val) = frame_and_decode(&search_resp);
    assert_eq!(
        sorted_json_keys(&search_val),
        sorted_str_array(&vectors["rpcs"]["searchItems"]["expectedResponseKeys"])
    );
    assert_eq!(sorted_json_keys(&search_val["stats"]), stats_keys);
    let searched_items = search_val["items"].as_array().expect("search items array");
    assert_eq!(searched_items.len(), 1);
    assert_eq!(sorted_json_keys(&searched_items[0]), summary_keys);
    assert_eq!(searched_items[0]["id"], secret_id);
    assert_eq!(searched_items[0]["plain_text_secret_excluded"], true);

    // 5. exportItems RPC (exportStart -> exportChunk -> exportEnd + response)
    let mut export_req_val = vectors["rpcs"]["exportItems"]["request"].clone();
    export_req_val["itemIds"] = json!([plain_id]);
    let export_req: HostRequest =
        serde_json::from_value(export_req_val).expect("deserialize exportItems request");
    let export_sink = Mutex::new(Vec::<u8>::new());
    let export_resp = handle_request_with_config(export_req, &cfg, &export_sink, |_| {});
    let (_, export_resp_val) = frame_and_decode(&export_resp);
    assert_eq!(
        sorted_json_keys(&export_resp_val),
        sorted_str_array(&vectors["rpcs"]["exportItems"]["expectedResponseKeys"])
    );
    assert_eq!(export_resp_val["ok"], true);
    let export_frames = decode_all_frames(&export_sink.into_inner().unwrap());
    assert_eq!(export_frames.len(), 3);
    for (len, _) in &export_frames {
        assert!(*len < MAX_OUTBOUND_FRAME_BYTES);
    }
    assert_eq!(export_frames[0].1["event"], "exportStart");
    assert_eq!(
        sorted_json_keys(&export_frames[0].1),
        sorted_str_array(&vectors["rpcs"]["exportItems"]["expectedStartKeys"])
    );
    assert_eq!(sorted_json_keys(&export_frames[0].1["header"]), header_keys);
    assert_eq!(export_frames[1].1["event"], "exportChunk");
    assert_eq!(
        sorted_json_keys(&export_frames[1].1),
        sorted_str_array(&vectors["rpcs"]["exportItems"]["expectedChunkKeys"])
    );
    assert_eq!(export_frames[2].1["event"], "exportEnd");
    assert_eq!(
        sorted_json_keys(&export_frames[2].1),
        sorted_str_array(&vectors["rpcs"]["exportItems"]["expectedEndKeys"])
    );
    let decoded_export = BASE64
        .decode(export_frames[1].1["dataBase64"].as_str().unwrap())
        .expect("decode export chunk");
    assert_eq!(String::from_utf8(decoded_export).unwrap(), export_utf8);

    // 6. pushAck RPC
    let ack_req: HostRequest =
        serde_json::from_value(vectors["rpcs"]["pushAck"]["request"].clone())
            .expect("deserialize pushAck request");
    let mut captured_acks = Vec::new();
    let ack_resp = handle_request_with_config(ack_req, &cfg, &sink, |msg| {
        captured_acks.push(msg);
    });
    let (_, ack_val) = frame_and_decode(&ack_resp);
    assert_eq!(
        sorted_json_keys(&ack_val),
        sorted_str_array(&vectors["rpcs"]["pushAck"]["expectedResponseKeys"])
    );
    assert_eq!(ack_val["ok"], true);
    assert_eq!(captured_acks.len(), 1);
    match &captured_acks[0] {
        HostToGuiMessage::PushAck {
            transfer_id,
            ok,
            summary,
        } => {
            assert_eq!(
                transfer_id,
                vectors["rpcs"]["pushAck"]["request"]["transferId"]
                    .as_str()
                    .unwrap()
            );
            assert!(*ok);
            assert_eq!(
                summary,
                vectors["rpcs"]["pushAck"]["request"]["summary"]
                    .as_str()
                    .unwrap()
            );
        }
        other => panic!("expected PushAck, got {other:?}"),
    }

    // 7. unknownMethod RPC
    let unknown_req: HostRequest =
        serde_json::from_value(vectors["rpcs"]["unknownMethod"]["request"].clone())
            .expect("deserialize unknownMethod request");
    let unknown_resp = handle_request_with_config(unknown_req, &cfg, &sink, |_| {});
    let (_, unknown_val) = frame_and_decode(&unknown_resp);
    assert_eq!(
        sorted_json_keys(&unknown_val),
        sorted_str_array(&vectors["rpcs"]["unknownMethod"]["expectedResponseKeys"])
    );
    assert_eq!(unknown_val["ok"], false);
    assert_eq!(
        unknown_val["error"],
        vectors["rpcs"]["unknownMethod"]["response"]["error"]
    );

    // 8. hostOnlyRpcs.getItemDetail (explicit host-side contract verification)
    assert_eq!(
        vectors["hostOnlyRpcs"]["getItemDetail"]["status"],
        "host-only"
    );
    assert_eq!(vectors["hostOnlyRpcs"]["getItemDetail"]["deprecated"], true);
    let mut detail_req_val = vectors["hostOnlyRpcs"]["getItemDetail"]["request"].clone();
    detail_req_val["itemId"] = json!(plain_id);
    let detail_req: HostRequest =
        serde_json::from_value(detail_req_val).expect("deserialize getItemDetail request");
    let detail_resp = handle_request_with_config(detail_req, &cfg, &sink, |_| {});
    let (_, detail_val) = frame_and_decode(&detail_resp);
    assert_eq!(
        sorted_json_keys(&detail_val),
        sorted_str_array(&vectors["hostOnlyRpcs"]["getItemDetail"]["expectedResponseKeys"])
    );
    assert_eq!(
        sorted_json_keys(&detail_val["item"]),
        sorted_str_array(&vectors["hostOnlyRpcs"]["getItemDetail"]["expectedItemKeys"])
    );

    // 9. Host-emitted events: dbChanged, pushStart/pushChunk/pushEnd, pushError, hostShutdown
    let event_writer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let event_shutdown = Arc::new(AtomicBool::new(false));
    let event_pool =
        ExportWorkerPool::new(1, 2, Arc::clone(&event_writer), Arc::clone(&event_shutdown));
    let event_submitter = event_pool.submitter();

    handle_gui_message(
        GuiToHostMessage::DbChanged {
            db_path: vectors["events"]["dbChanged"]["frame"]["dbPath"]
                .as_str()
                .unwrap()
                .to_string(),
            revision: vectors["events"]["dbChanged"]["frame"]["revision"]
                .as_u64()
                .unwrap(),
        },
        event_writer.as_ref(),
        &event_submitter,
        event_shutdown.as_ref(),
        ReaderConfig::default,
    );

    let push_payload = vectors["events"]["pushTransfer"]["expectedPayloadUtf8"]
        .as_str()
        .unwrap()
        .as_bytes();
    stream_chunk_frames_with_shutdown(
        event_writer.as_ref(),
        &ChunkStreamParams {
            kind_prefix: "push",
            req_id: None,
            transfer_id: "vec-push-1",
            bytes: push_payload,
            archive_name: "pushed-note.txt",
            is_plain_text: true,
            file_count: 1,
            media_count: 0,
            restore_mode: None,
        },
        None,
    )
    .expect("stream push frames");

    send_push_error_with_fallback(
        event_writer.as_ref(),
        vectors["events"]["pushError"]["frame"]["transferId"]
            .as_str()
            .unwrap(),
        vectors["events"]["pushError"]["frame"]["error"]
            .as_str()
            .unwrap(),
    )
    .expect("send pushError");

    handle_gui_message(
        GuiToHostMessage::Shutdown,
        event_writer.as_ref(),
        &event_submitter,
        event_shutdown.as_ref(),
        ReaderConfig::default,
    );

    let event_frames = decode_all_frames(&event_writer.lock().unwrap());
    assert_eq!(event_frames.len(), 6);
    for (len, _) in &event_frames {
        assert!(*len < MAX_OUTBOUND_FRAME_BYTES);
    }
    assert_eq!(
        sorted_json_keys(&event_frames[0].1),
        sorted_str_array(&vectors["events"]["dbChanged"]["expectedKeys"])
    );
    assert_eq!(
        sorted_json_keys(&event_frames[1].1),
        sorted_str_array(&vectors["events"]["pushTransfer"]["expectedStartKeys"])
    );
    assert_eq!(sorted_json_keys(&event_frames[1].1["header"]), header_keys);
    assert_eq!(
        sorted_json_keys(&event_frames[2].1),
        sorted_str_array(&vectors["events"]["pushTransfer"]["expectedChunkKeys"])
    );
    assert_eq!(
        sorted_json_keys(&event_frames[3].1),
        sorted_str_array(&vectors["events"]["pushTransfer"]["expectedEndKeys"])
    );
    assert_eq!(
        sorted_json_keys(&event_frames[4].1),
        sorted_str_array(&vectors["events"]["pushError"]["expectedKeys"])
    );
    assert_eq!(
        event_frames[4].1["error"],
        vectors["events"]["pushError"]["frame"]["error"]
    );
    assert_eq!(
        sorted_json_keys(&event_frames[5].1),
        sorted_str_array(&vectors["events"]["hostShutdown"]["expectedKeys"])
    );

    // 10. Multi-chunk 1 MiB boundary verification
    let boundary = &vectors["chunkedBoundary"];
    let raw_len = boundary["rawBytesLength"].as_u64().unwrap() as usize;
    let boundary_raw: Vec<u8> = (0..raw_len)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xff) as u8)
        .collect();
    assert_eq!(
        sha256_hex(&boundary_raw),
        boundary["expectedSha256"].as_str().unwrap()
    );

    let boundary_writer = Mutex::new(Vec::<u8>::new());
    let total_chunks = stream_chunk_frames_with_shutdown(
        &boundary_writer,
        &ChunkStreamParams {
            kind_prefix: "export",
            req_id: Some("vec-boundary-1"),
            transfer_id: "vec-boundary-1",
            bytes: &boundary_raw,
            archive_name: "boundary.zip",
            is_plain_text: false,
            file_count: 3,
            media_count: 1,
            restore_mode: Some("zip"),
        },
        None,
    )
    .expect("stream boundary chunks");
    assert_eq!(
        total_chunks,
        boundary["expectedChunkCount"].as_u64().unwrap() as usize
    );

    let boundary_frames = decode_all_frames(&boundary_writer.into_inner().unwrap());
    assert_eq!(boundary_frames.len(), total_chunks + 2);
    let mut decoded_sizes = Vec::new();
    let mut reassembled = Vec::with_capacity(raw_len);
    for (wire_len, frame) in &boundary_frames {
        assert!(
            *wire_len < MAX_OUTBOUND_FRAME_BYTES,
            "boundary frame {wire_len} bytes must stay strictly under 1 MiB"
        );
        if frame["event"] == "exportChunk" {
            let bytes = BASE64
                .decode(frame["dataBase64"].as_str().unwrap())
                .expect("decode boundary chunk");
            decoded_sizes.push(bytes.len());
            reassembled.extend_from_slice(&bytes);
        }
    }
    let expected_sizes: Vec<usize> = boundary["expectedChunkRawSizes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as usize)
        .collect();
    assert_eq!(decoded_sizes, expected_sizes);
    assert_eq!(reassembled, boundary_raw);
}

#[test]
fn list_and_search_items_respect_offset_limit_include_stats_and_single_pass_frame_budget() {
    use relay_core::storage::NewItemInput;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("native_host_sql_pagination.db");
    let total_items = 120usize;
    {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        for i in 0..total_items {
            db.insert_item(NewItemInput {
                kind: if i % 2 == 0 {
                    ItemKind::Text
                } else {
                    ItemKind::Archive
                },
                title: format!("paged_clip_{i:04}"),
                mime: "text/plain".to_string(),
                raw_bytes: format!("body-{i:04}").into_bytes(),
                file_count: 1,
                media_count: 0,
                preview_text: format!("preview-{i:04}"),
                thumb_png: None,
                manifest: vec![],
                unchecked_paths: vec![],
                estimated_tokens: 8,
            })
            .expect("insert");
        }
        db.prepare_clean_close();
    }

    let cfg = ReaderConfig {
        db_path: Some(db_path.to_string_lossy().into_owned()),
        ..ReaderConfig::default()
    };
    let sink = Mutex::new(Vec::<u8>::new());

    // 1. Page 0 with includeStats: true
    let req0: HostRequest = serde_json::from_value(json!({
        "id": "p0",
        "method": "listItems",
        "kind": "all",
        "offset": 0,
        "limit": 50,
        "includeStats": true,
    }))
    .expect("parse p0");
    let raw0 = match handle_request_encoded(req0, &cfg, &sink, |_| {}) {
        HostResponse::RawBytes(bytes) => bytes,
        HostResponse::Json(_) => panic!("listItems must use single-pass RawBytes"),
    };
    assert!(raw0.len() <= LIST_PAGE_BUDGET_BYTES);
    assert!(raw0.len() < MAX_OUTBOUND_FRAME_BYTES);
    let resp0: Value = serde_json::from_slice(&raw0).expect("valid json p0");
    assert_eq!(resp0["ok"], true);
    assert_eq!(resp0["items"].as_array().unwrap().len(), 50);
    assert_eq!(resp0["totalMatched"], total_items);
    assert_eq!(resp0["hasMore"], true);
    assert_eq!(resp0["nextOffset"], 50);
    assert!(
        resp0.get("stats").is_some(),
        "includeStats: true must return stats"
    );
    assert_eq!(resp0["stats"]["total_items"], total_items);

    // 2. Page 1 with includeStats: false -> omits stats completely
    let req1: HostRequest = serde_json::from_value(json!({
        "id": "p1",
        "method": "listItems",
        "kind": "all",
        "offset": 50,
        "limit": 50,
        "includeStats": false,
    }))
    .expect("parse p1");
    let raw1 = match handle_request_encoded(req1, &cfg, &sink, |_| {}) {
        HostResponse::RawBytes(bytes) => bytes,
        HostResponse::Json(_) => panic!("listItems must use single-pass RawBytes"),
    };
    assert!(raw1.len() <= LIST_PAGE_BUDGET_BYTES);
    let resp1: Value = serde_json::from_slice(&raw1).expect("valid json p1");
    assert_eq!(resp1["ok"], true);
    assert_eq!(resp1["items"].as_array().unwrap().len(), 50);
    assert_eq!(resp1["totalMatched"], total_items);
    assert_eq!(resp1["hasMore"], true);
    assert_eq!(resp1["nextOffset"], 100);
    assert!(
        resp1.get("stats").is_none(),
        "includeStats: false must omit stats from response"
    );

    // 3. Final page (offset 100)
    let req2: HostRequest = serde_json::from_value(json!({
        "id": "p2",
        "method": "listItems",
        "kind": "all",
        "offset": 100,
        "limit": 50,
        "includeStats": false,
    }))
    .expect("parse p2");
    let resp2 = handle_request_with_config(req2, &cfg, &sink, |_| {});
    assert_eq!(resp2["ok"], true);
    assert_eq!(resp2["items"].as_array().unwrap().len(), 20);
    assert_eq!(resp2["totalMatched"], total_items);
    assert_eq!(resp2["hasMore"], false);
    assert_eq!(resp2["nextOffset"], total_items);
    assert!(resp2.get("stats").is_none());

    // Verify all 120 IDs are unique across pages 0..2
    let mut seen = HashSet::new();
    for resp in [&resp0, &resp1, &resp2] {
        for item in resp["items"].as_array().unwrap() {
            seen.insert(item["id"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(seen.len(), total_items);

    // 4. searchItems with kind filter and includeStats: false
    let search_req: HostRequest = serde_json::from_value(json!({
        "id": "s1",
        "method": "searchItems",
        "query": "paged_clip_",
        "kind": "archive",
        "offset": 10,
        "limit": 20,
        "includeStats": false,
    }))
    .expect("parse s1");
    let search_resp = handle_request_with_config(search_req, &cfg, &sink, |_| {});
    assert_eq!(search_resp["ok"], true);
    assert_eq!(search_resp["items"].as_array().unwrap().len(), 20);
    assert_eq!(search_resp["totalMatched"], 60);
    assert_eq!(search_resp["hasMore"], true);
    assert_eq!(search_resp["nextOffset"], 30);
    assert!(search_resp.get("stats").is_none());

    // 5. Wire loop writes single-pass RawBytes directly via write_native_payload
    let mut input = Vec::new();
    write_native_message(
        &mut input,
        &json!({
            "id": "wire-1",
            "method": "listItems",
            "kind": "all",
            "offset": 0,
            "limit": 50,
            "includeStats": false
        }),
    )
    .expect("write input");
    let writer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let shutdown = Arc::new(AtomicBool::new(false));
    let cfg_clone = cfg.clone();
    let exit_code = run_native_host_loop_with_pool(
        Cursor::new(input),
        Arc::clone(&writer),
        Arc::clone(&shutdown),
        ExportWorkerPool::new(1, 2, Arc::clone(&writer), Arc::clone(&shutdown)),
        move || cfg_clone.clone(),
        |_| {},
    );
    assert_eq!(exit_code, 0);
    let wire_frames = decode_all_frames(&writer.lock().unwrap());
    assert_eq!(wire_frames.len(), 1);
    assert!(wire_frames[0].0 <= LIST_PAGE_BUDGET_BYTES);
    assert_eq!(wire_frames[0].1["id"], "wire-1");
    assert_eq!(wire_frames[0].1["items"].as_array().unwrap().len(), 50);
    assert!(wire_frames[0].1.get("stats").is_none());
}
