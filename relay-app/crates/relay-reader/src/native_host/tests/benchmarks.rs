use super::*;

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
    for chunk in raw_bytes.as_chunks_mut::<8>().0 {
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
        tags: Vec::new(),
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
        &ChunkStreamParams {
            kind_prefix: "export",
            req_id: Some("bench-1"),
            transfer_id: "bench-1",
            bytes: &payload.raw_bytes,
            archive_name: &payload.archive_name,
            is_plain_text: payload.is_plain_text,
            file_count: payload.file_count,
            media_count: payload.media_count,
            restore_mode: Some("zip"),
        },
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
                    let resp = handle_request_with_config(req, &cfg_clone, writer.as_ref(), |_| {});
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
                format!(
                    "packages/module_{i:03}/src/components/subdir_{}/handler_{j:03}.ts",
                    j % 10
                )
            };
            manifest.push(ArchiveEntryMeta {
                path,
                size: 1024 + (j as usize * 17),
                is_binary: false,
                is_media: false,
                is_sensitive: false,
                secret_match_count: 0,
                secret_rules: Vec::new(),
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
    let m3 = ro
        .search_item_ids("needle_manifest_path.rs")
        .expect("search 3+");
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
        let _ = ro
            .search_item_ids("needle_manifest_path.rs")
            .expect("warmup 3+");
    }
    let mut search3_ms = Vec::with_capacity(25);
    for _ in 0..25 {
        let t = Instant::now();
        let ids = ro
            .search_item_ids("needle_manifest_path.rs")
            .expect("search 3+");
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
#[ignore = "heavy 3,500-transaction SQLite benchmark; run explicitly with -- --ignored --nocapture"]
fn benchmark_sql_pagination_vs_full_scan_at_500_1000_2000_items() {
    use relay_core::storage::NewItemInput;
    use std::time::Instant;

    for total_items in [500usize, 1000, 2000] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join(format!("bench_{total_items}.db"));
        {
            let mut db = RelayDb::open_path(&db_path).expect("open db");
            for i in 0..total_items {
                db.insert_item(NewItemInput {
                    kind: ItemKind::Text,
                    title: format!("Bench Clip #{i:04} — SQLite pagination benchmark"),
                    mime: "text/plain".to_string(),
                    raw_bytes: format!("payload-{i:04}").into_bytes(),
                    file_count: 1,
                    media_count: 0,
                    preview_text: format!("Preview text for clip #{i:04} with realistic metadata."),
                    thumb_png: None,
                    manifest: vec![],
                    unchecked_paths: vec![],
                    estimated_tokens: 42,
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

        // Warmup
        let warm_req: HostRequest = serde_json::from_value(json!({
            "id": "warm",
            "method": "listItems",
            "kind": "all",
            "offset": 0,
            "limit": 50,
            "includeStats": true,
        }))
        .unwrap();
        let _ = handle_request_encoded(warm_req, &cfg, &sink, |_| {});

        // Baseline: full-scan search_item_summaries + stats + Value double serialization
        let t_full = Instant::now();
        let full_res = RelayDb::with_read_only_retry(&db_path, |db| {
            let items = db.search_item_summaries("", Some("all"))?;
            let stats = db.stats()?;
            Ok((items, stats))
        })
        .expect("full scan");
        let full_ms = t_full.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(full_res.0.len(), total_items);

        // Paginated page 0 (offset 0, limit 50, includeStats: true)
        let t_p0 = Instant::now();
        let p0_req: HostRequest = serde_json::from_value(json!({
            "id": "p0",
            "method": "listItems",
            "kind": "all",
            "offset": 0,
            "limit": 50,
            "includeStats": true,
        }))
        .unwrap();
        let p0_resp = handle_request_with_config(p0_req, &cfg, &sink, |_| {});
        let p0_ms = t_p0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(p0_resp["items"].as_array().unwrap().len(), 50);
        assert_eq!(p0_resp["totalMatched"], total_items);

        // Paginated page 1 (offset 50, limit 50, includeStats: false)
        let t_p1 = Instant::now();
        let p1_req: HostRequest = serde_json::from_value(json!({
            "id": "p1",
            "method": "listItems",
            "kind": "all",
            "offset": 50,
            "limit": 50,
            "includeStats": false,
        }))
        .unwrap();
        let p1_resp = handle_request_with_config(p1_req, &cfg, &sink, |_| {});
        let p1_ms = t_p1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(p1_resp["items"].as_array().unwrap().len(), 50);
        assert!(p1_resp.get("stats").is_none());

        eprintln!(
            "[BENCH pagination n={total_items}] full_scan={full_ms:.2}ms page0(50+stats)={p0_ms:.2}ms page1(50,no_stats)={p1_ms:.2}ms"
        );
    }
}
