use relay_core::ingest::{
    build_outbound_payload, encode_rgba_to_png, ingest_clipboard_image, ingest_paths, ingest_text,
    TextIngestOutcome,
};
use relay_core::protocol::{
    build_zip_from_entries, decode_single_part_archive, encode_archive_parts,
    extract_all_zip_entries, infer_mime, inspect_zip_bytes, is_sensitive_path,
    parse_blockclip_text, sha256_hex, ArchiveReassembler, ZipBuildEntry,
};
use relay_core::storage::{ItemKind, RelayDb, RelaySettings};
use std::time::Instant;

fn sample_png_bytes() -> Vec<u8> {
    // 4x4 RGBA solid-blue test PNG
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for _ in 0..16 {
        rgba.extend_from_slice(&[37, 99, 235, 255]);
    }
    encode_rgba_to_png(4, 4, rgba).expect("encode test PNG")
}

#[test]
fn archive_envelope_single_and_multipart_roundtrip_with_integrity_checks() {
    let png = sample_png_bytes();
    let fake_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n".to_vec();
    let entries = vec![
        ZipBuildEntry {
            relative_path: "src/app/main.ts".to_string(),
            bytes: b"export const greeting = 'hello world'\n".to_vec(),
        },
        ZipBuildEntry {
            relative_path: "assets/ui/screen.png".to_string(),
            bytes: png.clone(),
        },
        ZipBuildEntry {
            relative_path: "docs/spec.pdf".to_string(),
            bytes: fake_pdf.clone(),
        },
    ];

    let (zip_bytes, metas) = build_zip_from_entries(&entries).expect("build zip");
    assert_eq!(metas.len(), 3);
    assert_eq!(metas.iter().filter(|m| m.is_media).count(), 2);

    // Single-part roundtrip
    let parts = encode_archive_parts(&zip_bytes, "demo_project.zip", Some(3), Some(2), 1024 * 1024);
    assert_eq!(parts.len(), 1);
    let (hdr, decoded) = decode_single_part_archive(&parts[0]).expect("decode single");
    assert_eq!(hdr.name, "demo_project.zip");
    assert_eq!(decoded, zip_bytes);

    // Multi-part roundtrip using minimum chunk size (64 KB) on a >180 KB incompressible binary
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let big_bin: Vec<u8> = (0..(190 * 1024))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect();
    let big_entries = vec![ZipBuildEntry {
        relative_path: "data/weights.bin".to_string(),
        bytes: big_bin.clone(),
    }];
    let (big_zip, _) = build_zip_from_entries(&big_entries).expect("build big zip");
    let multi_parts = encode_archive_parts(&big_zip, "weights.zip", Some(1), Some(1), 64 * 1024);
    assert!(multi_parts.len() >= 3, "expected >= 3 parts, got {}", multi_parts.len());

    let mut reassembler = ArchiveReassembler::default();
    // Feed out-of-order: part 2, part 3, then part 1!
    let p2 = reassembler.push_text(&multi_parts[1]).expect("push part 2");
    assert!(!p2.complete);
    let p3 = reassembler.push_text(&multi_parts[2]).expect("push part 3");
    assert!(!p3.complete);
    let p1 = reassembler.push_text(&multi_parts[0]).expect("push part 1");
    assert!(p1.complete);
    let restored_zip = p1.zip_bytes.expect("restored zip");
    assert_eq!(sha256_hex(&restored_zip), sha256_hex(&big_zip));

    let extracted = extract_all_zip_entries(&restored_zip).expect("extract");
    assert_eq!(extracted.len(), 1);
    assert_eq!(extracted[0].relative_path, "data/weights.bin");
    assert_eq!(extracted[0].bytes, big_bin);
}

#[test]
fn folder_ingest_preserves_hierarchy_respects_gitignore_and_flags_sensitive() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let proj = tmp.path().join("my-app");
    std::fs::create_dir_all(proj.join("src/utils")).unwrap();
    std::fs::create_dir_all(proj.join("assets")).unwrap();
    std::fs::create_dir_all(proj.join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(proj.join(".git")).unwrap();

    std::fs::write(proj.join(".gitignore"), "ignored.log\n").unwrap();
    std::fs::write(proj.join("ignored.log"), "should be ignored").unwrap();
    std::fs::write(proj.join("node_modules/pkg/index.js"), "ignored dep").unwrap();
    std::fs::write(proj.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
    std::fs::write(proj.join("src/utils/math.ts"), "export const add = (a: number, b: number) => a + b;\n").unwrap();
    std::fs::write(proj.join(".env.local"), "API_SECRET=super-secret\n").unwrap();
    std::fs::write(proj.join("assets/logo.png"), sample_png_bytes()).unwrap();
    std::fs::write(proj.join("spec.pdf"), b"%PDF-1.4\nhello pdf\n%%EOF\n").unwrap();

    let db_file = tmp.path().join("relay.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let settings = RelaySettings::default();

    let (item, _skipped) =
        ingest_paths(&mut db, std::slice::from_ref(&proj), &settings).expect("ingest folder");
    assert_eq!(item.kind, ItemKind::Archive);
    assert_eq!(item.title, "my-app.zip");

    let paths: Vec<&str> = item.manifest.iter().map(|m| m.path.as_str()).collect();
    assert!(paths.contains(&"my-app/src/utils/math.ts"));
    assert!(paths.contains(&"my-app/assets/logo.png"));
    assert!(paths.contains(&"my-app/spec.pdf"));
    assert!(paths.contains(&"my-app/.env.local"));
    assert!(!paths.iter().any(|p| p.contains("node_modules")));
    assert!(!paths.iter().any(|p| p.contains(".git/")));
    assert!(!paths.iter().any(|p| p.ends_with("ignored.log")));

    // Sensitive file auto-unchecked by default
    assert!(item.unchecked_paths.contains(&"my-app/.env.local".to_string()));
    // Thumbnail auto-generated from first image in archive!
    assert!(item.thumb_png.is_some());

    // Outbound export should exclude unchecked `.env.local` while preserving hierarchy + PNG + PDF!
    let outbound =
        build_outbound_payload(&db, std::slice::from_ref(&item), 6 * 1024 * 1024).expect("export");
    assert!(!outbound.is_plain_text);
    let (_hdr, zip_bytes) = decode_single_part_archive(&outbound.parts[0]).expect("decode");
    let out_entries = inspect_zip_bytes(&zip_bytes).expect("inspect out");
    let out_paths: Vec<&str> = out_entries.iter().map(|m| m.path.as_str()).collect();
    assert!(out_paths.contains(&"my-app/src/utils/math.ts"));
    assert!(out_paths.contains(&"my-app/assets/logo.png"));
    assert!(out_paths.contains(&"my-app/spec.pdf"));
    assert!(!out_paths.contains(&"my-app/.env.local"));
}

#[test]
fn multi_item_combo_merges_folder_screenshot_and_text_with_persistence_and_retention() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("relay.db");
    let settings = RelaySettings::default();

    let (code_id, img_id, text_id) = {
        let mut db = RelayDb::open_path(&db_file).expect("open db");
        let mut reassembler = ArchiveReassembler::default();

        // 1. Ingest BlockClip code
        let bc = "File: src/index.ts\n```ts\nexport const ok = 1\n```\n";
        let code_item = match ingest_text(&mut db, &mut reassembler, bc.to_string(), &settings).unwrap() {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        assert_eq!(code_item.kind, ItemKind::Code);

        // 2. Ingest clipboard screenshot
        let img_item = ingest_clipboard_image(&mut db, 2, 2, vec![255; 16], &settings).unwrap();
        assert_eq!(img_item.kind, ItemKind::Image);

        // 3. Ingest plain text note
        let text_item = match ingest_text(&mut db, &mut reassembler, "Bug reproduction note".to_string(), &settings).unwrap() {
            TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };
        assert_eq!(text_item.kind, ItemKind::Text);

        // Pin code item and save custom settings
        db.set_pinned(&code_item.id, true).unwrap();
        let mut custom = settings.clone();
        custom.chunk_size_mb = 4;
        db.save_settings(&custom).unwrap();

        (code_item.id, img_item.id, text_item.id)
    };

    // Reopen DB (simulating close & reopen app!) -> everything must persist identically!
    let mut db = RelayDb::open_path(&db_file).expect("reopen db");
    assert_eq!(db.load_settings().chunk_size_mb, 4);
    let listed = db.list_items().unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed[0].pinned && listed[0].id == code_id);

    // Combine all 3 items into 1 outbound CR-ARCHIVE-V1
    let combo = build_outbound_payload(&db, &listed, 6 * 1024 * 1024).unwrap();
    assert_eq!(combo.file_count, 3);
    let (_hdr, zip_bytes) = decode_single_part_archive(&combo.parts[0]).unwrap();
    let entries = inspect_zip_bytes(&zip_bytes).unwrap();
    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"src/index.ts"));
    assert!(paths.iter().any(|p| p.starts_with("attachments/") && p.ends_with(".png")));
    assert!(paths.iter().any(|p| p.starts_with("notes/") && p.ends_with(".txt")));

    // Retention test: keep max 2 items -> oldest unpinned evicted, pinned item preserved!
    let evicted = db.enforce_retention(2, 500).unwrap();
    assert_eq!(evicted, 1);
    let remaining = db.list_items().unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().any(|i| i.id == code_id));
    assert!(remaining.iter().any(|i| i.id == text_id) || remaining.iter().any(|i| i.id == img_id));
}

#[test]
fn performance_and_dedup_stress_test() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("perf.db");
    let mut db = RelayDb::open_path(&db_file).expect("open perf db");
    let mut reassembler = ArchiveReassembler::default();
    let settings = RelaySettings {
        max_items: 200,
        max_total_mb: 500,
        ..RelaySettings::default()
    };

    let t0 = Instant::now();
    for i in 0..220 {
        let content = format!("Log entry #{i}\n{}", "x".repeat(2048));
        let _ = ingest_text(&mut db, &mut reassembler, content, &settings).unwrap();
    }
    let ingest_elapsed = t0.elapsed();

    let t1 = Instant::now();
    let items = db.list_items().unwrap();
    let list_elapsed = t1.elapsed();

    assert_eq!(items.len(), 200, "retention cap should keep exactly 200 items");
    assert!(
        list_elapsed.as_millis() < 150,
        "list_items(200) took too long: {list_elapsed:?}"
    );
    println!("Perf: 220 ingests in {ingest_elapsed:?}, list_items(200) in {list_elapsed:?}");

    // Verify BlockClip parser handles nested fences cleanly
    let nested = "File: README.md\n````md\n```ts\nconst x = 1\n```\n````\n";
    let parsed = parse_blockclip_text(nested);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].relative_path, "README.md");
    assert!(String::from_utf8_lossy(&parsed[0].bytes).contains("const x = 1"));
}

#[test]
fn verifies_cross_language_golden_archive_vector() {
    let vector_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../protocol/vectors/golden-archive.txt");

    // Generate vector if missing, then verify roundtrip strictly
    if !vector_path.exists() {
        if let Some(parent) = vector_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let entries = vec![
            ZipBuildEntry {
                relative_path: "src/hello.ts".to_string(),
                bytes: "export const msg = \"你好 ClipRelay\"\n".as_bytes().to_vec(),
            },
            ZipBuildEntry {
                relative_path: "中文目录/说明.md".to_string(),
                bytes: "# 全媒体中转测试\n".as_bytes().to_vec(),
            },
            ZipBuildEntry {
                relative_path: "assets/dot.png".to_string(),
                bytes: sample_png_bytes(),
            },
            ZipBuildEntry {
                relative_path: "docs/guide.pdf".to_string(),
                bytes: b"%PDF-1.7\nClipRelay Golden\n%%EOF\n".to_vec(),
            },
        ];
        let (zip_bytes, metas) = build_zip_from_entries(&entries).unwrap();
        let media = metas.iter().filter(|m| m.is_media).count();
        let parts = encode_archive_parts(&zip_bytes, "golden_project.zip", Some(metas.len()), Some(media), 6 * 1024 * 1024);
        std::fs::write(&vector_path, &parts[0]).unwrap();
    }

    let raw = std::fs::read_to_string(&vector_path).expect("read golden vector");
    let (hdr, zip_bytes) = decode_single_part_archive(&raw).expect("decode golden vector");
    assert_eq!(hdr.name, "golden_project.zip");
    assert_eq!(hdr.files, Some(4));
    assert_eq!(hdr.media_count, Some(2));
    let entries = extract_all_zip_entries(&zip_bytes).expect("extract golden zip");
    assert_eq!(entries.len(), 4);
    assert!(entries.iter().any(|e| e.relative_path == "中文目录/说明.md"));
    assert!(entries.iter().any(|e| e.relative_path == "assets/dot.png" && e.bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47])));
}

#[test]
fn guards_against_spoofed_raw_size_extensionless_mime_and_prose_markdown() {
    // 1. Spoofed huge rawSize in envelope header must fail fast without OOM allocation
    let mut reassembler = ArchiveReassembler::default();
    let bogus = "<<<CLIP-RELAY-ARCHIVE-V1>>>\n{\"v\":1,\"id\":\"spoof01\",\"name\":\"bad.zip\",\"part\":1,\"total\":1,\"rawSize\":999999999999,\"sha256\":\"0000000000000000000000000000000000000000000000000000000000000000\"}\nSGVsbG8=\n<<<END-CLIP-RELAY-ARCHIVE-V1>>>";
    let err = reassembler.push_text(bogus).unwrap_err();
    assert!(
        err.contains("size mismatch") || err.contains("超限"),
        "expected size mismatch or limit error, got: {err}"
    );

    // 2. Extensionless files must not be misclassified by their bare filename
    assert_eq!(infer_mime("zip"), "application/octet-stream");
    assert_eq!(infer_mime("png"), "application/octet-stream");
    assert_eq!(infer_mime("docs/json"), "application/octet-stream");
    assert_eq!(infer_mime("assets/pic.PNG"), "image/png");
    assert!(!is_sensitive_path("key"));
    assert!(!is_sensitive_path("docs/pem"));
    assert!(is_sensitive_path("certs/server.key"));
    assert!(is_sensitive_path(".env.production"));
    assert!(!is_sensitive_path(".env.example"));

    // 3. Normal Markdown / AI reply mentioning `File:` followed by prose & code must stay plain text
    let prose_note = "排查记录如下：\nFile: src/app.ts\n这里我先解释一下上面的排查步骤，并且贴一段演示代码：\n\n```ts\nconsole.log('demo')\n```\n\n以上就是结论。";
    assert!(
        parse_blockclip_text(prose_note).is_empty(),
        "prose between File: and fence should not be captured as BlockClip archive"
    );

    let article_with_one_block = format!(
        "{}\n\nFile: src/demo.ts\n```ts\nexport const a = 1\n```\n",
        "这是一段很长的中文排查笔记与背景说明，用来测试单文件块混杂在普通文档中时不会被误判为代码包。".repeat(6)
    );
    assert!(
        parse_blockclip_text(&article_with_one_block).is_empty(),
        "prose-dominated note with one File block should remain plain text"
    );

    // 4. Archive exceeding max_archive_mb must be rejected on ingest_text
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut db = RelayDb::open_path(tmp.path().join("limit.db")).expect("open db");
    let mut ra = ArchiveReassembler::default();
    // Ensure zip > 1 MB by using incompressible pseudo-random bytes
    let mut state: u64 = 0x1234_5678_9abc_def0;
    let rand_bytes: Vec<u8> = (0..(1_300 * 1024))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect();
    let (incompressible_zip, _) = build_zip_from_entries(&[ZipBuildEntry {
        relative_path: "data.bin".to_string(),
        bytes: rand_bytes,
    }])
    .unwrap();
    assert!(incompressible_zip.len() > 1024 * 1024);
    let parts = encode_archive_parts(
        &incompressible_zip,
        "huge.zip",
        Some(1),
        Some(1),
        6 * 1024 * 1024,
    );
    let tight_settings = RelaySettings {
        max_archive_mb: 1,
        ..RelaySettings::default()
    };
    let limit_err = ingest_text(&mut db, &mut ra, parts[0].clone(), &tight_settings).unwrap_err();
    assert!(
        limit_err.contains("超过上限"),
        "expected size limit error, got: {limit_err}"
    );
}

#[test]
fn compacts_wal_on_clear_and_leaves_single_compact_db_file_on_clean_close() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("relay.db");
    let wal_file = tmp.path().join("relay.db-wal");
    let shm_file = tmp.path().join("relay.db-shm");

    let mut state: u64 = 0x55aa_1234_9876_fedc;
    let rand_blob: Vec<u8> = (0..(512 * 1024))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect();
    let (zip_bytes, _) = build_zip_from_entries(&[ZipBuildEntry {
        relative_path: "big.bin".to_string(),
        bytes: rand_blob,
    }])
    .unwrap();
    let parts = encode_archive_parts(&zip_bytes, "big.zip", Some(1), Some(1), 6 * 1024 * 1024);

    {
        let mut db = RelayDb::open_path(&db_file).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let _ = ingest_text(&mut db, &mut ra, parts[0].clone(), &settings).expect("ingest big");

        // Clear all unpinned items -> WAL should be truncated and DB shrunk
        let cleared = db.clear_unpinned().expect("clear");
        assert_eq!(cleared, 1);

        let wal_len = std::fs::metadata(&wal_file).map(|m| m.len()).unwrap_or(0);
        assert_eq!(wal_len, 0, "WAL should be truncated to 0 bytes after clear");

        db.prepare_clean_close();
    }

    // After clean drop/close, sidecar `-wal` and `-shm` files must be gone and main db compact
    assert!(!wal_file.exists(), "relay.db-wal should be removed on clean close");
    assert!(!shm_file.exists(), "relay.db-shm should be removed on clean close");
    let final_size = std::fs::metadata(&db_file).expect("db exists").len();
    assert!(
        final_size < 128 * 1024,
        "empty compacted relay.db should be < 128 KB, got {final_size} bytes"
    );
}

#[test]
fn retention_protects_newly_ingested_item_and_preview_utils_handle_boundaries() {
    use relay_core::protocol::{
        extract_zip_entry_limited, sanitize_suggested_filename, truncate_utf8_preview,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("retention_protect.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings {
        max_items: 1, // Tight cap: 1 pinned item already fills max_items
        ..Default::default()
    };

    let pinned_item = match ingest_text(&mut db, &mut ra, "pinned-content".to_string(), &settings)
        .expect("ingest pinned")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    db.set_pinned(&pinned_item.id, true).expect("pin");

    // Ingesting a fresh item when pinned items already reach max_items must NOT immediately evict it
    let fresh = match ingest_text(&mut db, &mut ra, "brand-new-content".to_string(), &settings)
        .expect("ingest fresh")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    assert!(
        db.get_item_meta(&fresh.id).expect("query").is_some(),
        "newly ingested item must survive immediate enforce_retention"
    );

    // UTF-8 safe truncation must never split a 3-byte CJK character into U+FFFD
    let chinese = "中文测试内容".repeat(20);
    let (cut, truncated) = truncate_utf8_preview(chinese.as_bytes(), 10);
    assert!(truncated);
    assert!(!cut.contains('\u{FFFD}'));
    assert!(cut.len() <= 10);

    // Filename sanitization for Windows Save dialogs
    assert_eq!(
        sanitize_suggested_filename("https://example.com/?a=1&b=2", true),
        "https___example.com__a=1&b=2.txt"
    );
    assert_eq!(
        sanitize_suggested_filename("archive.zip", false),
        "archive.zip"
    );

    // Limited ZIP entry extraction must stop at max_bytes without full allocation
    let big_text = "A".repeat(10_000);
    let (zip_bytes, _) = build_zip_from_entries(&[ZipBuildEntry {
        relative_path: "big.log".to_string(),
        bytes: big_text.into_bytes(),
    }])
    .unwrap();
    let (head, was_cut) = extract_zip_entry_limited(&zip_bytes, "big.log", 256).unwrap();
    assert!(was_cut);
    assert_eq!(head.len(), 256);

    // Folder without `.git` must still strictly obey `.gitignore` before enforcing size limits
    let proj_dir = tmp.path().join("no_git_project");
    std::fs::create_dir_all(proj_dir.join("ignored_cache")).unwrap();
    std::fs::write(proj_dir.join(".gitignore"), "ignored_cache/\n*.giant\n").unwrap();
    std::fs::write(proj_dir.join("main.rs"), "fn main() { println!(\"ok\"); }\n").unwrap();
    // Write a 2 MB ignored artifact while max_archive_mb is capped at 1 MB
    std::fs::write(proj_dir.join("ignored_cache/huge.bin"), vec![0x5au8; 2 * 1024 * 1024]).unwrap();
    std::fs::write(proj_dir.join("dump.giant"), vec![0x7fu8; 2 * 1024 * 1024]).unwrap();

    let tight = RelaySettings {
        max_archive_mb: 1,
        ..RelaySettings::default()
    };
    let (ingested, _) = ingest_paths(&mut db, &[proj_dir], &tight)
        .expect("ignored huge files must be excluded before size limit check");
    assert!(ingested.manifest.iter().any(|m| m.path.ends_with("main.rs")));
    assert!(!ingested.manifest.iter().any(|m| m.path.contains("huge.bin")));
    assert!(!ingested.manifest.iter().any(|m| m.path.contains("dump.giant")));
}

#[test]
fn filtered_export_and_save_respect_unchecked_and_blockclip_guards_work() {
    use relay_core::ingest::save_item_to_disk;
    use relay_core::protocol::parse_blockclip_text;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("filter_save.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    // 1. Archive with .env unchecked by default -> both outbound export and Save-to-Disk must exclude .env via raw stream copy
    let (zip_bytes, _) = build_zip_from_entries(&[
        ZipBuildEntry {
            relative_path: "src/app.rs".to_string(),
            bytes: b"fn main() {}\n".to_vec(),
        },
        ZipBuildEntry {
            relative_path: ".env".to_string(),
            bytes: b"API_KEY=secret\n".to_vec(),
        },
    ])
    .unwrap();
    let parts = encode_archive_parts(&zip_bytes, "DEMO.ZIP", Some(2), Some(0), 6 * 1024 * 1024);
    let stored = match ingest_text(&mut db, &mut ra, parts[0].clone(), &settings).expect("ingest") {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    assert!(stored.unchecked_paths.contains(&".env".to_string()));

    let outbound =
        build_outbound_payload(&db, std::slice::from_ref(&stored), 6 * 1024 * 1024)
            .expect("export");
    assert_eq!(outbound.archive_name, "DEMO.zip");
    let exported_entries = extract_all_zip_entries(outbound.raw_zip_bytes.as_ref().unwrap()).unwrap();
    assert_eq!(exported_entries.len(), 1);
    assert_eq!(exported_entries[0].relative_path, "src/app.rs");

    let saved_path = tmp.path().join("saved_filtered.zip");
    save_item_to_disk(&db, &stored, &saved_path).expect("save filtered zip");
    let saved_bytes = std::fs::read(&saved_path).unwrap();
    let saved_entries = extract_all_zip_entries(&saved_bytes).unwrap();
    assert_eq!(saved_entries.len(), 1);
    assert_eq!(saved_entries[0].relative_path, "src/app.rs");

    // 2. Stray markdown code fence containing `File:` examples must not be misparsed as BlockClip
    let md_with_examples = "说明如下：\n\n````markdown\nFile: a.rs\n```rs\nfn a() {}\n```\nFile: b.rs\n```rs\nfn b() {}\n```\n````\n";
    assert!(parse_blockclip_text(md_with_examples).is_empty());

    // 3. Parenthesized filename must not be truncated; `(Lines 1-10)` must be stripped case-insensitively
    let bc_paren = "File: docs/chart (linear).md (Lines 1-10)\n```md\n# Chart\n```\n";
    let parsed_paren = parse_blockclip_text(bc_paren);
    assert_eq!(parsed_paren.len(), 1);
    assert_eq!(parsed_paren[0].relative_path, "docs/chart (linear).md");

    // 4. Sensitive path rules match TS side: examples excluded, xml/properties credentials included
    assert!(!is_sensitive_path("config/credentials.example.json"));
    assert!(is_sensitive_path("config/secrets.xml"));
    assert!(is_sensitive_path("config/credentials.properties"));
    assert!(!is_sensitive_path("src/secret_helper.ts"));

    // 5. chunk_size == 0 must emit a single unsplit part regardless of payload size
    let big_bytes: Vec<u8> = (0..180_000).map(|i| ((i * 73 + 19) % 251) as u8).collect();
    let unsplit_parts = encode_archive_parts(&big_bytes, "unsplit.zip", Some(1), Some(0), 0);
    assert_eq!(unsplit_parts.len(), 1);
    let mut ra2 = ArchiveReassembler::default();
    let progress = ra2.push_text(&unsplit_parts[0]).expect("reassemble unsplit");
    assert!(progress.complete);
    assert_eq!(progress.zip_bytes.as_deref(), Some(big_bytes.as_slice()));
}

#[test]
fn two_phase_prepare_commit_and_read_process_helpers_preserve_behavior() {
    use relay_core::ingest::{
        build_outbound_payload_from_loaded, commit_prepared_item, load_entry_preview_from_bytes,
        prepare_clipboard_image_ingest, prepare_paths_ingest, prepare_text_ingest,
        save_item_bytes_to_disk, LoadedRelayItem, PreparedTextIngest,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let proj = tmp.path().join("split-demo");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    std::fs::write(proj.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(proj.join("icon.png"), sample_png_bytes()).unwrap();

    let db_file = tmp.path().join("split.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let settings = RelaySettings::default();

    // 1. Two-phase paths ingest
    let (prepared_dir, skipped) = prepare_paths_ingest(&[proj], &settings).expect("prepare paths");
    assert_eq!(skipped, 0);
    let dir_item = commit_prepared_item(&mut db, prepared_dir, &settings).expect("commit paths");
    assert_eq!(dir_item.kind, ItemKind::Archive);
    assert!(dir_item.unchecked_paths.contains(&"split-demo/.env".to_string()));

    // 2. Two-phase clipboard image ingest
    let prepared_img =
        prepare_clipboard_image_ingest(4, 4, vec![200; 64], &settings).expect("prepare img");
    let img_item = commit_prepared_item(&mut db, prepared_img, &settings).expect("commit img");
    assert_eq!(img_item.kind, ItemKind::Image);

    // 3. Read-then-process outbound payload
    let dir_bytes = db.get_item_bytes(&dir_item.id).expect("read dir bytes");
    let outbound = build_outbound_payload_from_loaded(
        vec![LoadedRelayItem {
            meta: dir_item.clone(),
            raw_bytes: dir_bytes.clone(),
        }],
        64 * 1024,
        settings.max_archive_mb,
    )
    .expect("build outbound from loaded");
    assert!(!outbound.is_plain_text);
    assert_eq!(outbound.file_count, 2); // .env excluded

    // 4. Two-phase multi-part text reassembly
    let mut prng: u64 = 0x9e37_79b9_7f4a_7c15;
    let big_payload: Vec<u8> = (0..(150 * 1024))
        .map(|_| {
            prng ^= prng << 13;
            prng ^= prng >> 7;
            prng ^= prng << 17;
            (prng & 0xff) as u8
        })
        .collect();
    let (big_zip, _) = build_zip_from_entries(&[ZipBuildEntry {
        relative_path: "blob.bin".to_string(),
        bytes: big_payload,
    }])
    .unwrap();
    let parts = encode_archive_parts(&big_zip, "parts.zip", Some(1), Some(1), 64 * 1024);
    assert!(parts.len() >= 2);
    let mut ra = ArchiveReassembler::default();
    let first = prepare_text_ingest(&mut ra, parts[0].clone(), &settings).expect("part 1");
    assert!(matches!(first, PreparedTextIngest::PartialPart { .. }));
    let mut final_input = None;
    for part in &parts[1..] {
        match prepare_text_ingest(&mut ra, part.clone(), &settings).expect("next part") {
            PreparedTextIngest::PartialPart { .. } => {}
            PreparedTextIngest::Ready(input) => final_input = Some(input),
        }
    }
    let reassembled_item =
        commit_prepared_item(&mut db, final_input.expect("completed reassembly"), &settings)
            .expect("commit reassembled");
    assert_eq!(reassembled_item.title, "parts.zip");

    // 5. Read-then-process save to disk & preview
    let save_path = tmp.path().join("out.zip");
    let written = save_item_bytes_to_disk(&dir_item, dir_bytes.clone(), &save_path)
        .expect("save bytes to disk");
    assert!(written > 0);
    let saved_entries = extract_all_zip_entries(&std::fs::read(&save_path).unwrap()).unwrap();
    assert!(!saved_entries.iter().any(|e| e.relative_path.ends_with(".env")));

    let text_preview =
        load_entry_preview_from_bytes(&dir_item, dir_bytes.clone(), "split-demo/src/lib.rs")
            .expect("preview text");
    assert!(!text_preview.is_image && !text_preview.is_binary);
    assert!(String::from_utf8_lossy(&text_preview.bytes).contains("answer"));

    let img_preview =
        load_entry_preview_from_bytes(&dir_item, dir_bytes, "split-demo/icon.png")
            .expect("preview image");
    assert!(img_preview.is_image);
}

#[test]
fn concurrency_and_mutex_hold_time_benchmark_for_split_ingest_and_export() {
    use relay_core::ingest::{
        build_outbound_payload_from_loaded, commit_prepared_item, prepare_paths_ingest,
        LoadedRelayItem,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let tmp = tempfile::tempdir().expect("tempdir");
    let big_dir = tmp.path().join("large-workspace");
    std::fs::create_dir_all(big_dir.join("src")).unwrap();

    // Generate ~6 MB of varied source files so ZIP compression + Base64 export does real CPU work
    let mut state: u64 = 0x1234_5678_9abc_def0;
    for f in 0..24 {
        let mut content = String::with_capacity(260 * 1024);
        for line in 0..3200 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            content.push_str(&format!(
                "export const v_{f}_{line} = \"{:016x}_{:016x}\";\n",
                state,
                state.rotate_left(19)
            ));
        }
        std::fs::write(big_dir.join(format!("src/module_{f:02}.ts")), content).unwrap();
    }

    let settings = RelaySettings::default();

    // --- BEFORE (single-phase: full ingest & export inside DB mutex) ---
    let db_before_path = tmp.path().join("before.db");
    let db_before = Arc::new(Mutex::new(Some(
        RelayDb::open_path(&db_before_path).expect("open before db"),
    )));

    let t_before_ingest = Instant::now();
    let before_item = {
        let mut guard = db_before.lock().unwrap();
        let db = guard.as_mut().unwrap();
        let s = db.load_settings();
        let (item, _) =
            ingest_paths(db, std::slice::from_ref(&big_dir), &s).expect("before ingest");
        item
    };
    let before_ingest_hold = t_before_ingest.elapsed();

    let t_before_export = Instant::now();
    let _before_outbound = {
        let mut guard = db_before.lock().unwrap();
        let db = guard.as_mut().unwrap();
        let meta = db.get_item_meta(&before_item.id).unwrap().unwrap();
        build_outbound_payload(db, &[meta], 6 * 1024 * 1024).expect("before export")
    };
    let before_export_hold = t_before_export.elapsed();

    // --- AFTER (two-phase: prepare/encode off-lock, SQLite only under DB mutex) ---
    let db_after_path = tmp.path().join("after.db");
    let db_after = Arc::new(Mutex::new(Some(
        RelayDb::open_path(&db_after_path).expect("open after db"),
    )));

    // Seed an existing item that a concurrent UI thread will repeatedly pin/unpin
    let existing_id = {
        let mut guard = db_after.lock().unwrap();
        let db = guard.as_mut().unwrap();
        let mut ra = ArchiveReassembler::default();
        match ingest_text(db, &mut ra, "existing item".to_string(), &settings).unwrap() {
            TextIngestOutcome::Stored(it) => it.id,
            _ => panic!("expected stored"),
        }
    };

    let done = Arc::new(AtomicBool::new(false));
    let fast_ops_completed = Arc::new(AtomicUsize::new(0));
    let max_fast_op_wait = Arc::new(Mutex::new(Duration::ZERO));

    let db_ui = Arc::clone(&db_after);
    let done_ui = Arc::clone(&done);
    let fast_ops_ui = Arc::clone(&fast_ops_completed);
    let max_wait_ui = Arc::clone(&max_fast_op_wait);
    let pin_id = existing_id.clone();

    let ui_thread = std::thread::spawn(move || {
        let mut pinned = false;
        while !done_ui.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            {
                let mut guard = db_ui.lock().unwrap();
                let db = guard.as_mut().unwrap();
                pinned = !pinned;
                db.set_pinned(&pin_id, pinned).unwrap();
            }
            let elapsed = t0.elapsed();
            let mut max_w = max_wait_ui.lock().unwrap();
            if elapsed > *max_w {
                *max_w = elapsed;
            }
            fast_ops_ui.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
        }
    });

    // Two-phase ingest: verify UI thread keeps running unblocked while prepare_paths_ingest runs off-lock
    let t_load_s = Instant::now();
    let loaded_settings = {
        let mut guard = db_after.lock().unwrap();
        guard.as_mut().unwrap().load_settings()
    };
    let mut after_ingest_hold = t_load_s.elapsed();

    let ops_before_prepare = fast_ops_completed.load(Ordering::Relaxed);
    let (prepared_input, _) =
        prepare_paths_ingest(std::slice::from_ref(&big_dir), &loaded_settings)
            .expect("after prepare");
    let ops_during_prepare = fast_ops_completed
        .load(Ordering::Relaxed)
        .saturating_sub(ops_before_prepare);

    let after_item = {
        let mut guard = db_after.lock().unwrap();
        let t_commit = Instant::now();
        let db = guard.as_mut().unwrap();
        let latest = db.load_settings();
        let item = commit_prepared_item(db, prepared_input, &latest).expect("after commit");
        after_ingest_hold += t_commit.elapsed();
        item
    };

    // Two-phase export: measure pure in-lock read time vs off-lock encoding
    let (loaded_item, max_archive_mb, after_export_hold) = {
        let mut guard = db_after.lock().unwrap();
        let t_read_export = Instant::now();
        let db = guard.as_mut().unwrap();
        let s = db.load_settings();
        let meta = db.get_item_meta(&after_item.id).unwrap().unwrap();
        let raw_bytes = db.get_item_bytes(&meta.id).unwrap();
        (LoadedRelayItem { meta, raw_bytes }, s.max_archive_mb, t_read_export.elapsed())
    };

    let after_outbound =
        build_outbound_payload_from_loaded(vec![loaded_item], 6 * 1024 * 1024, max_archive_mb)
            .expect("after export");
    assert_eq!(after_outbound.file_count, 24);

    done.store(true, Ordering::Relaxed);
    ui_thread.join().unwrap();

    let ops = fast_ops_completed.load(Ordering::Relaxed);
    let max_wait = *max_fast_op_wait.lock().unwrap();
    println!(
        "BENCHMARK mutex hold (ingest): before={before_ingest_hold:?}, after={after_ingest_hold:?}, ops_during_prepare={ops_during_prepare}"
    );
    println!(
        "BENCHMARK mutex hold (export): before={before_export_hold:?}, after={after_export_hold:?}"
    );
    println!(
        "CONCURRENCY: {ops} fast UI pin ops completed during heavy ingest+export (max wait={max_wait:?})"
    );

    assert!(
        ops_during_prepare >= 3 && ops >= 5,
        "expected fast DB operations to proceed concurrently during off-lock prepare_paths_ingest, got ops_during_prepare={ops_during_prepare}, total={ops}"
    );
    assert!(
        after_export_hold < before_export_hold,
        "expected split export DB hold ({after_export_hold:?}) to be smaller than single-phase ({before_export_hold:?})"
    );
}

#[test]
fn list_item_summaries_and_search_item_ids_exclude_heavy_blobs_and_match_manifest_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("summary_search.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    // 1. Code archive with nested path, CJK path, accented path, and underscore path
    let bc = concat!(
        "File: packages/alpha_core/src/deep_secret_handler.rs\n```rust\npub fn run() {}\n```\n\n",
        "File: 中文目录/说明文档.md\n```md\n# 文档\n```\n\n",
        "File: docs/Éclair_Guide.txt\n```txt\nhello\n```\n"
    );
    let archive_item = match ingest_text(&mut db, &mut ra, bc.to_string(), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    // 2. Image item with thumbnail (sleep briefly so Windows ms clock strictly orders updated_at)
    std::thread::sleep(std::time::Duration::from_millis(5));
    let img_item = ingest_clipboard_image(&mut db, 4, 4, vec![120; 64], &settings).unwrap();
    assert!(img_item.thumb_png.is_some());

    // 3. Plain text item matching by preview_text (and pinned so it sorts first)
    std::thread::sleep(std::time::Duration::from_millis(5));
    let text_item = match ingest_text(
        &mut db,
        &mut ra,
        "Release checklist 100% ready for Q4".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    db.set_pinned(&text_item.id, true).unwrap();

    // list_item_summaries preserves exact order and scalar fields while excluding heavy columns
    let full = db.list_items().unwrap();
    let summaries = db.list_item_summaries().unwrap();
    assert_eq!(summaries.len(), full.len());
    for (s, f) in summaries.iter().zip(full.iter()) {
        assert_eq!(s.id, f.id);
        assert_eq!(s.kind, f.kind);
        assert_eq!(s.title, f.title);
        assert_eq!(s.mime, f.mime);
        assert_eq!(s.raw_size, f.raw_size);
        assert_eq!(s.file_count, f.file_count);
        assert_eq!(s.media_count, f.media_count);
        assert_eq!(s.pinned, f.pinned);
        assert_eq!(s.created_at, f.created_at);
        assert_eq!(s.updated_at, f.updated_at);
        assert_eq!(s.preview_text, f.preview_text);
        assert_eq!(s.blob_sha256, f.blob_sha256);
    }
    let summaries_json = serde_json::to_string(&summaries).unwrap();
    assert!(!summaries_json.contains("thumb_png"));
    assert!(!summaries_json.contains("manifest"));
    assert!(!summaries_json.contains("unchecked_paths"));

    // Empty/whitespace search returns all IDs in queue order (pinned first)
    let all_ids = db.search_item_ids("   ").unwrap();
    assert_eq!(all_ids, vec![text_item.id.clone(), img_item.id.clone(), archive_item.id.clone()]);

    // Case-insensitive match on archive manifest path only
    let by_manifest = db.search_item_ids("DEEP_SECRET_HANDLER.RS").unwrap();
    assert_eq!(by_manifest, vec![archive_item.id.clone()]);

    // CJK manifest path match
    let by_cjk = db.search_item_ids("说明文档").unwrap();
    assert_eq!(by_cjk, vec![archive_item.id.clone()]);

    // Non-ASCII cased Unicode manifest path match
    let by_unicode = db.search_item_ids("éclair_guide").unwrap();
    assert_eq!(by_unicode, vec![archive_item.id.clone()]);

    // Literal `%` and `_` are NOT treated as SQL LIKE wildcards
    let by_percent = db.search_item_ids("100%").unwrap();
    assert_eq!(by_percent, vec![text_item.id.clone()]);
    let by_underscore = db.search_item_ids("alpha_core").unwrap();
    assert_eq!(by_underscore, vec![archive_item.id.clone()]);
    assert!(db.search_item_ids("alphaXcore").unwrap().is_empty());

    // JSON metadata keys/booleans in manifest_json must NOT cause false positive matches
    assert!(db.search_item_ids("is_sensitive").unwrap().is_empty());
    assert!(db.search_item_ids("is_binary").unwrap().is_empty());
}

#[test]
fn delete_item_blocks_pinned_and_preserves_blob_until_unpinned() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("pinned_delete_guard.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let payload = "important pinned payload for blob preservation check".to_string();
    let item = match ingest_text(&mut db, &mut ra, payload.clone(), &settings).expect("ingest") {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    // Pin item and verify delete_item rejects it while keeping both row and blob intact
    db.set_pinned(&item.id, true).expect("pin item");
    let err = db
        .delete_item(&item.id)
        .expect_err("deleting pinned item must fail");
    assert!(
        err.contains("置顶"),
        "error message should explain pinned protection, got: {err}"
    );
    assert!(
        db.get_item_meta(&item.id).expect("meta query").is_some(),
        "pinned item row must remain after blocked delete"
    );
    let preserved_bytes = db
        .get_item_bytes(&item.id)
        .expect("pinned item blob must remain intact");
    assert_eq!(preserved_bytes, payload.as_bytes());

    // Unpin item and verify delete_item now succeeds
    db.set_pinned(&item.id, false).expect("unpin item");
    db.delete_item(&item.id)
        .expect("deleting unpinned item should succeed");
    assert!(
        db.get_item_meta(&item.id).expect("meta query").is_none(),
        "unpinned item row should be removed"
    );

    // Missing IDs must stay a no-op
    db.delete_item("missing-item-id-does-not-exist")
        .expect("deleting missing item ID should be a no-op");
}

#[test]
fn read_only_short_connection_reads_live_wal_rejects_writes_and_unblocks_clean_close() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("readonly_wal.db");

    // Non-existent DB fails cleanly without creating any file on disk
    assert!(RelayDb::open_read_only(&db_file).is_err());
    assert!(!db_file.exists());

    // Primary writer opens DB in WAL mode and inserts an item
    let mut writer = RelayDb::open_path(&db_file).expect("open writer");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let stored = match ingest_text(
        &mut writer,
        &mut ra,
        "Read-only reader visibility check".to_string(),
        &settings,
    )
    .expect("ingest")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    // Short-lived read-only connection sees uncommitted-checkpoint WAL data immediately
    let (summaries, stats, bytes) = RelayDb::with_read_only_retry(&db_file, |ro| {
        // Any write attempt must be strictly rejected by SQLITE_OPEN_READ_ONLY + PRAGMA query_only
        assert!(ro.set_pinned(&stored.id, true).is_err());
        let list = ro.list_item_summaries()?;
        let st = ro.stats()?;
        let raw = ro.get_item_bytes(&stored.id)?;
        Ok((list, st, raw))
    })
    .expect("read-only retry read");

    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, stored.id);
    assert_eq!(stats.total_items, 1);
    assert_eq!(bytes, b"Read-only reader visibility check");

    // Because read-only handle was dropped immediately, primary writer can clean-close and remove WAL/SHM
    writer.prepare_clean_close();
    drop(writer);
    let wal_path = tmp.path().join("readonly_wal.db-wal");
    let shm_path = tmp.path().join("readonly_wal.db-shm");
    assert!(!wal_path.exists() || std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0) == 0);
    assert!(!shm_path.exists());

    // Still readable after primary exits cleanly
    let after_close = RelayDb::with_read_only_retry(&db_file, |ro| ro.list_item_summaries())
        .expect("read after writer close");
    assert_eq!(after_close.len(), 1);
}

#[test]
fn fts5_full_text_search_matches_beyond_preview_and_handles_special_queries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("fts5_full_text.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let long_log = concat!(
        "Line 1: Application startup diagnostics header with extra padding to exceed preview length\n",
        "Line 2: Loading configuration modules and initializing worker pool threads for runtime\n",
        "Line 3: Connecting to primary storage engine and warming local caches before serving\n",
        "Line 4: Late keyword FatalConnectionTimeoutError observed in shard-07\n",
        "Line 5: 中文长日志关键字：数据库连接超时追踪，短词链路，短码q9\n",
        "Line 6: Non-ASCII cased token: ÉclairException during request parsing\n",
        "Line 7: Punctuation & operators: 100%_quoted \"AND OR NOT\" foo*bar (baz:qux)\n",
    );
    let long_item = match ingest_text(&mut db, &mut ra, long_log.to_string(), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    assert!(!long_item.preview_text.contains("FatalConnectionTimeoutError"));
    assert!(!long_item.preview_text.contains("数据库连接超时追踪"));
    assert!(!long_item.preview_text.contains("ÉclairException"));

    // Second matching item (newer) and third pinned matching item to verify ordering & deduplication
    std::thread::sleep(std::time::Duration::from_millis(5));
    let newer_item = match ingest_text(
        &mut db,
        &mut ra,
        "Short note mentioning FatalConnectionTimeoutError in title".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    std::thread::sleep(std::time::Duration::from_millis(5));
    let pinned_item = match ingest_text(
        &mut db,
        &mut ra,
        "Line 1\nLine 2\nLine 3\nLine 4: pinned FatalConnectionTimeoutError body".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    db.set_pinned(&pinned_item.id, true).unwrap();

    // Matches beyond line 3 / char 140, preserving pinned DESC, updated_at DESC, deduplicated
    assert_eq!(
        db.search_item_ids("fatalconnectiontimeouterror").unwrap(),
        vec![
            pinned_item.id.clone(),
            newer_item.id.clone(),
            long_item.id.clone()
        ]
    );
    assert_eq!(
        db.search_item_ids("SHARD-07").unwrap(),
        vec![long_item.id.clone()]
    );

    // 3+ char CJK, 2-char CJK, and 2-char ASCII queries
    assert_eq!(
        db.search_item_ids("数据库连接超时追踪").unwrap(),
        vec![long_item.id.clone()]
    );
    assert_eq!(
        db.search_item_ids("链路").unwrap(),
        vec![long_item.id.clone()]
    );
    assert_eq!(
        db.search_item_ids("Q9").unwrap(),
        vec![long_item.id.clone()]
    );

    // Non-ASCII cased Unicode beyond preview_text
    assert_eq!(
        db.search_item_ids("éclairException").unwrap(),
        vec![long_item.id.clone()]
    );
    assert_eq!(
        db.search_item_ids("ÉCLAIR").unwrap(),
        vec![long_item.id.clone()]
    );

    // Punctuation, quotes, wildcards, and FTS5 boolean operators must be treated as literals
    assert_eq!(
        db.search_item_ids("100%_quoted").unwrap(),
        vec![long_item.id.clone()]
    );
    assert!(db.search_item_ids("100%Xquoted").unwrap().is_empty());
    assert_eq!(
        db.search_item_ids("\"AND OR NOT\"").unwrap(),
        vec![long_item.id.clone()]
    );
    assert_eq!(
        db.search_item_ids("foo*bar").unwrap(),
        vec![long_item.id.clone()]
    );
    assert!(db.search_item_ids("fooXbar").unwrap().is_empty());
    assert_eq!(
        db.search_item_ids("(baz:qux)").unwrap(),
        vec![long_item.id.clone()]
    );

    // Read-only connection on migrated DB returns identical full-text matches
    let ro_ids = RelayDb::with_read_only_retry(&db_file, |ro| {
        ro.search_item_ids("fatalconnectiontimeouterror")
    })
    .expect("read-only search");
    assert_eq!(
        ro_ids,
        vec![pinned_item.id, newer_item.id, long_item.id]
    );
}

#[test]
fn fts5_deletions_cleanup_index_on_delete_clear_and_retention() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("fts5_cleanup.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let mk_long = |tag: &str| {
        format!(
            "Header line 1\nHeader line 2\nHeader line 3\nBody beyond preview with unique token {tag}"
        )
    };

    let item_delete = match ingest_text(&mut db, &mut ra, mk_long("TOK_DELETE_ONE"), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    let item_pinned = match ingest_text(&mut db, &mut ra, mk_long("TOK_PINNED_KEEP"), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    db.set_pinned(&item_pinned.id, true).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let _item_clear = match ingest_text(&mut db, &mut ra, mk_long("TOK_CLEAR_UNPIN"), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    // 1. delete_item cleans up item_text_fts
    assert_eq!(
        db.search_item_ids("TOK_DELETE_ONE").unwrap(),
        vec![item_delete.id.clone()]
    );
    db.delete_item(&item_delete.id).unwrap();
    assert!(db.search_item_ids("TOK_DELETE_ONE").unwrap().is_empty());

    // 2. clear_unpinned cleans up unpinned item_text_fts rows while preserving pinned rows
    assert_eq!(db.clear_unpinned().unwrap(), 1);
    assert!(db.search_item_ids("TOK_CLEAR_UNPIN").unwrap().is_empty());
    assert_eq!(
        db.search_item_ids("TOK_PINNED_KEEP").unwrap(),
        vec![item_pinned.id.clone()]
    );

    // 3. enforce_retention_protecting cleans up evicted item_text_fts rows
    std::thread::sleep(std::time::Duration::from_millis(5));
    let _evict_me = match ingest_text(&mut db, &mut ra, mk_long("TOK_RETENTION_EVICT"), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    let keep_me = match ingest_text(&mut db, &mut ra, mk_long("TOK_RETENTION_KEEP"), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    // max_items = 2 keeps pinned + keep_me, evicting _evict_me
    let evicted = db
        .enforce_retention_protecting(2, 500, Some(&keep_me.id))
        .unwrap();
    assert_eq!(evicted, 1);
    assert!(db.search_item_ids("TOK_RETENTION_EVICT").unwrap().is_empty());
    assert_eq!(
        db.search_item_ids("TOK_RETENTION_KEEP").unwrap(),
        vec![keep_me.id.clone()]
    );

    // Inspect item_text_fts directly to confirm no orphan rows remain
    let raw_conn = rusqlite::Connection::open(&db_file).expect("open raw sqlite");
    let fts_count: i64 = raw_conn
        .query_row("SELECT COUNT(*) FROM item_text_fts", [], |r| r.get(0))
        .expect("count fts rows");
    assert_eq!(fts_count, 2);
}

#[test]
fn fts5_backfills_legacy_db_on_open_and_supports_unmigrated_read_only_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("legacy_no_fts.db");

    // Create a pre-existing database without item_text_fts
    let legacy_body = concat!(
        "Legacy clip line 1 with enough characters to fill the first line of preview\n",
        "Legacy clip line 2 with additional context text to push the keyword further down\n",
        "Legacy clip line 3 filling up the remaining preview characters safely\n",
        "Legacy clip line 4: DeepLegacyNeedle 深度历史关键字 短词 ÉclairLegacy\n",
    );
    let legacy_bytes = legacy_body.as_bytes();
    let legacy_sha = sha256_hex(legacy_bytes);
    let compressed = zstd::bulk::compress(legacy_bytes, 3).expect("zstd compress");

    {
        let conn = rusqlite::Connection::open(&db_file).expect("create legacy db");
        conn.execute_batch(
            "
            CREATE TABLE blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]',
                unchecked_json TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )
        .expect("init legacy schema");

        conn.execute(
            "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, 'zstd', ?2, ?3)",
            rusqlite::params![&legacy_sha, legacy_bytes.len() as i64, &compressed],
        )
        .expect("insert legacy blob");
        conn.execute(
            "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json, unchecked_json)
             VALUES ('legacy-text-1', 'text', 'Legacy clip line 1', 'text/plain', ?1, 1, 0, 0, 1000, 1000, 'Legacy clip line 1 Legacy clip line 2', NULL, ?2, '[]', '[]')",
            rusqlite::params![legacy_bytes.len() as i64, &legacy_sha],
        )
        .expect("insert legacy text item");

        // Also insert a non-text item to ensure backfill skips it
        let dummy_sha = sha256_hex(b"zip-bytes");
        conn.execute(
            "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, 'none', 9, ?2)",
            rusqlite::params![&dummy_sha, b"zip-bytes".as_slice()],
        )
        .expect("insert archive blob");
        conn.execute(
            "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json, unchecked_json)
             VALUES ('legacy-arch-1', 'archive', 'Legacy archive', 'application/zip', 9, 1, 0, 0, 900, 900, 'archive preview', NULL, ?1, '[{\"path\":\"src/legacy_mod.rs\",\"size\":9,\"is_binary\":false,\"is_sensitive\":false}]', '[]')",
            rusqlite::params![&dummy_sha],
        )
        .expect("insert legacy archive item");
    }

    // 1. Open unmigrated DB strictly read-only: must succeed, return full-text matches, and NOT create item_text_fts
    let ro = RelayDb::open_read_only(&db_file).expect("open unmigrated db read-only");
    assert_eq!(
        ro.search_item_ids("deeplegacyneedle").unwrap(),
        vec!["legacy-text-1".to_string()]
    );
    assert_eq!(
        ro.search_item_ids("深度历史关键字").unwrap(),
        vec!["legacy-text-1".to_string()]
    );
    assert_eq!(
        ro.search_item_ids("短词").unwrap(),
        vec!["legacy-text-1".to_string()]
    );
    assert_eq!(
        ro.search_item_ids("éclairlegacy").unwrap(),
        vec!["legacy-text-1".to_string()]
    );
    assert_eq!(
        ro.search_item_ids("legacy_mod.rs").unwrap(),
        vec!["legacy-arch-1".to_string()]
    );
    assert!(ro.search_item_ids("is_sensitive").unwrap().is_empty());
    drop(ro);

    // Confirm item_text_fts was NOT created by open_read_only
    {
        let raw_conn = rusqlite::Connection::open(&db_file).expect("open raw sqlite");
        let fts_tables: i64 = raw_conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'item_text_fts'",
                [],
                |r| r.get(0),
            )
            .expect("check fts table");
        assert_eq!(fts_tables, 0);
    }

    // 2. Open with RelayDb::open_path: creates item_text_fts and backfills only kind = 'text'
    let db = RelayDb::open_path(&db_file).expect("open_path migrates & backfills");
    assert_eq!(
        db.search_item_ids("deeplegacyneedle").unwrap(),
        vec!["legacy-text-1".to_string()]
    );
    assert_eq!(
        db.search_item_ids("深度历史关键字").unwrap(),
        vec!["legacy-text-1".to_string()]
    );
    drop(db);

    // Re-opening must be idempotent (still exactly 1 backfilled row in item_text_fts)
    let _db2 = RelayDb::open_path(&db_file).expect("reopen migrated db");
    let raw_conn = rusqlite::Connection::open(&db_file).expect("open raw sqlite");
    let fts_count: i64 = raw_conn
        .query_row("SELECT COUNT(*) FROM item_text_fts", [], |r| r.get(0))
        .expect("count fts rows");
    assert_eq!(fts_count, 1);
}

#[test]
fn fts5_caps_indexed_text_at_one_mib_utf8_boundary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("fts5_cap.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    // Build a > 1 MiB text clip with multi-byte UTF-8 characters straddling the 1 MiB boundary
    let mut huge = String::with_capacity(1024 * 1024 + 4096);
    huge.push_str("Line 1\nLine 2\nLine 3\nIndexedKeywordWithinLimit\n");
    while huge.len() < 1024 * 1024 - 2 {
        huge.push('a');
    }
    // 3-byte UTF-8 char right across the 1 MiB boundary
    huge.push('中');
    huge.push_str("\nBeyondOneMibSentinelToken");

    let item = match ingest_text(&mut db, &mut ra, huge, &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    assert_eq!(
        db.search_item_ids("IndexedKeywordWithinLimit").unwrap(),
        vec![item.id.clone()]
    );
    assert!(
        db.search_item_ids("BeyondOneMibSentinelToken")
            .unwrap()
            .is_empty(),
        "text beyond the 1 MiB FTS5 cap should not be indexed"
    );

    let raw_conn = rusqlite::Connection::open(&db_file).expect("open raw sqlite");
    let indexed_bytes: i64 = raw_conn
        .query_row(
            "SELECT LENGTH(CAST(body AS BLOB)) FROM item_text_fts WHERE item_id = ?1",
            rusqlite::params![&item.id],
            |r| r.get(0),
        )
        .expect("query indexed byte length");
    assert!(
        indexed_bytes <= 1024 * 1024,
        "indexed FTS body should be capped at 1 MiB, got {indexed_bytes}"
    );
}

#[test]
fn build_raw_export_from_loaded_matches_outbound_across_all_paths() {
    use relay_core::ingest::{
        build_outbound_payload_from_loaded, build_raw_export_from_loaded, LoadedRelayItem,
    };
    use relay_core::protocol::encode_archive_parts_call_count;

    // 1. Empty selection error matches identically
    let raw_empty_err = build_raw_export_from_loaded(vec![], 500).unwrap_err();
    let out_empty_err = build_outbound_payload_from_loaded(vec![], 0, 500)
        .err()
        .expect("empty selection should error");
    assert_eq!(raw_empty_err, out_empty_err);

    let tmp = tempfile::tempdir().expect("tempdir");
    let proj = tmp.path().join("sample-proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/main.rs"), b"fn main() {}\n").unwrap();
    std::fs::write(proj.join("logo.png"), sample_png_bytes()).unwrap();
    std::fs::write(proj.join(".env.local"), b"SECRET=1\n").unwrap();

    let db_file = tmp.path().join("relay.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let settings = RelaySettings::default();
    let mut reassembler = ArchiveReassembler::default();

    let (arch_meta, _) = ingest_paths(&mut db, &[proj], &settings).expect("ingest folder");
    let arch_bytes = db.get_item_bytes(&arch_meta.id).expect("arch bytes");

    let img_meta =
        ingest_clipboard_image(&mut db, 2, 2, vec![128; 16], &settings).expect("ingest image");
    let img_bytes = db.get_item_bytes(&img_meta.id).expect("img bytes");

    let text_meta = match ingest_text(&mut db, &mut reassembler, "hello note".to_string(), &settings)
        .expect("ingest text")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored text"),
    };

    // 2. Single plain text (with invalid UTF-8 bytes to verify lossy conversion parity)
    let invalid_utf8 = vec![b'h', b'i', 0xFF, 0xFE, b'!'];
    let calls_before = encode_archive_parts_call_count();
    let raw_text = build_raw_export_from_loaded(
        vec![LoadedRelayItem {
            meta: text_meta.clone(),
            raw_bytes: invalid_utf8.clone(),
        }],
        500,
    )
    .expect("raw text");
    assert_eq!(encode_archive_parts_call_count(), calls_before);
    let out_text = build_outbound_payload_from_loaded(
        vec![LoadedRelayItem {
            meta: text_meta.clone(),
            raw_bytes: invalid_utf8,
        }],
        0,
        500,
    )
    .expect("out text");
    assert_eq!(raw_text.is_plain_text, out_text.is_plain_text);
    assert!(raw_text.is_plain_text);
    assert_eq!(raw_text.archive_name, out_text.archive_name);
    assert_eq!(raw_text.file_count, out_text.file_count);
    assert_eq!(raw_text.media_count, out_text.media_count);
    assert_eq!(raw_text.raw_bytes, out_text.parts[0].as_bytes());

    // 3. Single archive fast path (no unchecked files)
    let mut full_arch_meta = arch_meta.clone();
    full_arch_meta.unchecked_paths.clear();
    let calls_before = encode_archive_parts_call_count();
    let raw_full = build_raw_export_from_loaded(
        vec![LoadedRelayItem {
            meta: full_arch_meta.clone(),
            raw_bytes: arch_bytes.clone(),
        }],
        500,
    )
    .expect("raw full arch");
    assert_eq!(
        encode_archive_parts_call_count(),
        calls_before,
        "build_raw_export_from_loaded must not call encode_archive_parts on single archive"
    );
    let out_full = build_outbound_payload_from_loaded(
        vec![LoadedRelayItem {
            meta: full_arch_meta.clone(),
            raw_bytes: arch_bytes.clone(),
        }],
        0,
        500,
    )
    .expect("out full arch");
    assert_eq!(encode_archive_parts_call_count(), calls_before + 1);
    assert_eq!(raw_full.archive_name, out_full.archive_name);
    assert_eq!(raw_full.is_plain_text, out_full.is_plain_text);
    assert_eq!(raw_full.file_count, out_full.file_count);
    assert_eq!(raw_full.media_count, out_full.media_count);
    assert_eq!(raw_full.raw_bytes, out_full.raw_zip_bytes.unwrap());

    // 4. Single filtered archive path (with unchecked .env.local)
    let calls_before = encode_archive_parts_call_count();
    let raw_filtered = build_raw_export_from_loaded(
        vec![LoadedRelayItem {
            meta: arch_meta.clone(),
            raw_bytes: arch_bytes.clone(),
        }],
        500,
    )
    .expect("raw filtered arch");
    assert_eq!(encode_archive_parts_call_count(), calls_before);
    let out_filtered = build_outbound_payload_from_loaded(
        vec![LoadedRelayItem {
            meta: arch_meta.clone(),
            raw_bytes: arch_bytes.clone(),
        }],
        0,
        500,
    )
    .expect("out filtered arch");
    assert_eq!(raw_filtered.archive_name, out_filtered.archive_name);
    assert_eq!(raw_filtered.is_plain_text, out_filtered.is_plain_text);
    assert_eq!(raw_filtered.file_count, out_filtered.file_count);
    assert_eq!(raw_filtered.media_count, out_filtered.media_count);
    assert_eq!(raw_filtered.raw_bytes, out_filtered.raw_zip_bytes.unwrap());

    // 4b. Single archive with all paths unchecked -> identical error
    let mut all_unchecked = arch_meta.clone();
    all_unchecked.unchecked_paths = all_unchecked.manifest.iter().map(|m| m.path.clone()).collect();
    let raw_all_unchecked_err = build_raw_export_from_loaded(
        vec![LoadedRelayItem {
            meta: all_unchecked.clone(),
            raw_bytes: arch_bytes.clone(),
        }],
        500,
    )
    .unwrap_err();
    let out_all_unchecked_err = build_outbound_payload_from_loaded(
        vec![LoadedRelayItem {
            meta: all_unchecked,
            raw_bytes: arch_bytes.clone(),
        }],
        0,
        500,
    )
    .err()
    .expect("all unchecked should error");
    assert_eq!(raw_all_unchecked_err, out_all_unchecked_err);

    // 5. Combined multi-item archive
    let combo_items = || {
        vec![
            LoadedRelayItem {
                meta: arch_meta.clone(),
                raw_bytes: arch_bytes.clone(),
            },
            LoadedRelayItem {
                meta: img_meta.clone(),
                raw_bytes: img_bytes.clone(),
            },
            LoadedRelayItem {
                meta: text_meta.clone(),
                raw_bytes: b"hello note".to_vec(),
            },
        ]
    };
    let calls_before = encode_archive_parts_call_count();
    let raw_combo = build_raw_export_from_loaded(combo_items(), 500).expect("raw combo");
    assert_eq!(encode_archive_parts_call_count(), calls_before);
    let out_combo = build_outbound_payload_from_loaded(combo_items(), 0, 500).expect("out combo");
    assert!(raw_combo.archive_name.starts_with("combo_") && raw_combo.archive_name.ends_with(".zip"));
    assert_eq!(raw_combo.is_plain_text, out_combo.is_plain_text);
    assert_eq!(raw_combo.file_count, out_combo.file_count);
    assert_eq!(raw_combo.media_count, out_combo.media_count);
    assert_eq!(raw_combo.raw_bytes, out_combo.raw_zip_bytes.unwrap());

    // 6. Multi-item max_archive_mb size cap enforcement matches identically
    let mut state: u64 = 0x1234_5678_9abc_def0;
    let incompressible: Vec<u8> = (0..(1_300 * 1024))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect();
    let oversize_items = || {
        vec![
            LoadedRelayItem {
                meta: img_meta.clone(),
                raw_bytes: incompressible.clone(),
            },
            LoadedRelayItem {
                meta: text_meta.clone(),
                raw_bytes: b"note".to_vec(),
            },
        ]
    };
    let raw_cap_err = build_raw_export_from_loaded(oversize_items(), 1).unwrap_err();
    let out_cap_err = build_outbound_payload_from_loaded(oversize_items(), 0, 1)
        .err()
        .expect("oversize combo should error");
    assert_eq!(raw_cap_err, out_cap_err);
    assert!(raw_cap_err.contains("超过上限"));
}



#[test]
fn verifies_cross_language_token_vectors_and_ingest_persistence() {
    use relay_core::protocol::{estimate_tokens, format_tokens};

    // 1. Verify shared cross-language token vectors match Rust implementation bit-for-bit
    let vector_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../protocol/vectors/token-vectors.json");
    let raw = std::fs::read_to_string(&vector_path)
        .unwrap_or_else(|e| panic!("failed reading {}: {e}", vector_path.display()));
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid token-vectors.json");

    for tc in parsed["estimate"].as_array().expect("estimate array") {
        let name = tc["name"].as_str().unwrap();
        let text = tc["text"].as_str().unwrap();
        let is_binary = tc["isBinary"].as_bool().unwrap();
        let is_media = tc["isMedia"].as_bool().unwrap();
        let expected = tc["expected"].as_u64().unwrap() as usize;
        let actual = if is_binary || is_media {
            0
        } else {
            estimate_tokens(text)
        };
        assert_eq!(actual, expected, "token estimate mismatch for vector {name}");
    }

    for fc in parsed["format"].as_array().expect("format array") {
        let tokens = fc["tokens"].as_u64().unwrap() as usize;
        let expected = fc["expected"].as_str().unwrap();
        assert_eq!(
            format_tokens(tokens),
            expected,
            "format_tokens mismatch for {tokens}"
        );
    }

    // 2. Verify ingest paths populate estimated_tokens on ArchiveEntryMeta, RelayItemMeta, and RelayItemSummary
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("tokens_ingest.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    // Folder with ASCII code, CJK markdown, and PNG binary
    let proj_dir = tmp.path().join("sample_proj");
    std::fs::create_dir_all(proj_dir.join("src")).unwrap();
    let code_text = "export function boot() {\n  console.log(\"ClipRelay ready\")\n}\n";
    let cjk_text = "# 说明文档\n你好，ClipRelay！";
    let png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
    std::fs::write(proj_dir.join("src/index.ts"), code_text).unwrap();
    std::fs::write(proj_dir.join("README.md"), cjk_text).unwrap();
    std::fs::write(proj_dir.join("logo.png"), &png_bytes).unwrap();

    let (folder_item, _) = ingest_paths(&mut db, &[proj_dir], &settings).expect("folder ingest");
    let code_entry = folder_item
        .manifest
        .iter()
        .find(|m| m.path.ends_with("index.ts"))
        .unwrap();
    let cjk_entry = folder_item
        .manifest
        .iter()
        .find(|m| m.path.ends_with("README.md"))
        .unwrap();
    let png_entry = folder_item
        .manifest
        .iter()
        .find(|m| m.path.ends_with("logo.png"))
        .unwrap();

    assert_eq!(code_entry.estimated_tokens, estimate_tokens(code_text));
    assert_eq!(cjk_entry.estimated_tokens, estimate_tokens(cjk_text));
    assert_eq!(png_entry.estimated_tokens, 0);
    assert_eq!(
        folder_item.estimated_tokens,
        code_entry.estimated_tokens + cjk_entry.estimated_tokens
    );

    // Re-ingest the generated ZIP bytes as a standalone .zip file (tests inspect_zip_bytes path)
    let zip_bytes = db.get_item_bytes(&folder_item.id).unwrap();
    let zip_file = tmp.path().join("reingested.zip");
    std::fs::write(&zip_file, &zip_bytes).unwrap();
    let (zip_item, _) = ingest_paths(&mut db, &[zip_file], &settings).expect("zip ingest");
    assert_eq!(zip_item.estimated_tokens, folder_item.estimated_tokens);

    // BlockClip code bundle ingest
    let bc = format!("File: src/app.ts\n```ts\n{code_text}```\n");
    let bc_item = match ingest_text(&mut db, &mut ra, bc, &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    assert!(bc_item.estimated_tokens > 0);
    assert_eq!(bc_item.manifest[0].estimated_tokens, bc_item.estimated_tokens);

    // Plain text ingest
    let plain_item = match ingest_text(&mut db, &mut ra, cjk_text.to_string(), &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    assert_eq!(plain_item.estimated_tokens, estimate_tokens(cjk_text));

    // Image ingest -> 0 text tokens
    let img_item = ingest_clipboard_image(&mut db, 2, 2, vec![255; 16], &settings).unwrap();
    assert_eq!(img_item.estimated_tokens, 0);

    // RelayItemSummary reflects persisted estimated_tokens
    let summaries = db.list_item_summaries().unwrap();
    let folder_sum = summaries.iter().find(|s| s.id == folder_item.id).unwrap();
    assert_eq!(folder_sum.estimated_tokens, folder_item.estimated_tokens);
    let plain_sum = summaries.iter().find(|s| s.id == plain_item.id).unwrap();
    assert_eq!(plain_sum.estimated_tokens, plain_item.estimated_tokens);
}

#[test]
fn legacy_sqlite_db_without_estimated_tokens_column_opens_in_read_only_and_read_write_modes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("legacy_v1.db");

    // Create a pre-existing legacy SQLite schema WITHOUT `estimated_tokens` column
    // and with legacy manifest_json omitting `estimated_tokens`.
    {
        let conn = rusqlite::Connection::open(&db_file).expect("create legacy db");
        conn.execute_batch(
            "
            CREATE TABLE blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]',
                unchecked_json TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            INSERT INTO blobs(sha256, compression, raw_size, data)
                VALUES ('deadbeef', 'none', 5, X'68656C6C6F');
            INSERT INTO items(
                id, kind, title, mime, raw_size, file_count, media_count,
                pinned, created_at, updated_at, preview_text, thumb_png,
                blob_sha256, manifest_json, unchecked_json
            ) VALUES (
                'legacy-1', 'archive', 'legacy.zip', 'application/zip', 5, 1, 0,
                0, 1000, 1000, 'legacy preview', NULL, 'deadbeef',
                '[{\"path\":\"a.txt\",\"size\":5,\"is_binary\":false,\"is_media\":false,\"is_sensitive\":false,\"mime\":\"text/plain\",\"language\":\"plaintext\"}]',
                '[]'
            );
            ",
        )
        .expect("seed legacy db");
    }

    // 1. Opening read-only BEFORE any migration must succeed cleanly
    let ro = RelayDb::open_read_only(&db_file).expect("open legacy db read-only");
    let ro_summaries = ro.list_item_summaries().expect("read-only summaries");
    assert_eq!(ro_summaries.len(), 1);
    assert_eq!(ro_summaries[0].id, "legacy-1");
    assert_eq!(ro_summaries[0].estimated_tokens, 0);
    let ro_meta = ro.get_item_meta("legacy-1").expect("read-only meta").unwrap();
    assert_eq!(ro_meta.estimated_tokens, 0);
    assert_eq!(ro_meta.manifest.len(), 1);
    assert_eq!(ro_meta.manifest[0].estimated_tokens, 0);
    drop(ro);

    // 2. Opening read-write migrates the column additively without losing legacy rows
    let mut rw = RelayDb::open_path(&db_file).expect("open legacy db read-write");
    let rw_summaries = rw.list_item_summaries().expect("read-write summaries");
    assert_eq!(rw_summaries.len(), 1);
    assert_eq!(rw_summaries[0].id, "legacy-1");
    assert_eq!(rw_summaries[0].estimated_tokens, 0);

    // 3. New inserts after migration persist non-zero estimated_tokens
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let new_item = match ingest_text(&mut rw, &mut ra, "你好 ClipRelay!".to_string(), &settings)
        .expect("insert after migration")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    assert!(new_item.estimated_tokens > 0);
    drop(rw);

    // 4. Subsequent read-only open sees both migrated legacy row (0) and new row (>0)
    let ro2 = RelayDb::open_read_only(&db_file).expect("re-open read-only after migration");
    let all = ro2.list_item_summaries().expect("list after migration");
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.iter().find(|s| s.id == "legacy-1").unwrap().estimated_tokens,
        0
    );
    assert_eq!(
        all.iter().find(|s| s.id == new_item.id).unwrap().estimated_tokens,
        new_item.estimated_tokens
    );
}

#[test]
fn verifies_cross_language_secret_vectors_and_redaction() {
    #[derive(serde::Deserialize)]
    struct SecretVectorCase {
        name: String,
        #[serde(rename = "inputParts")]
        input_parts: Vec<String>,
        #[serde(rename = "expectedMatchCount")]
        expected_match_count: usize,
        #[serde(rename = "expectedRules")]
        expected_rules: Vec<String>,
        #[serde(rename = "expectedRedacted")]
        expected_redacted: String,
    }
    #[derive(serde::Deserialize)]
    struct SecretVectorFile {
        cases: Vec<SecretVectorCase>,
    }

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vec_path = manifest_dir.join("../../../protocol/vectors/secret-vectors.json");
    let raw = std::fs::read_to_string(&vec_path).expect("read secret-vectors.json");
    let parsed: SecretVectorFile = serde_json::from_str(&raw).expect("parse secret-vectors.json");
    assert!(parsed.cases.len() >= 15);

    for tc in parsed.cases {
        let input = tc.input_parts.concat();
        let scan = relay_core::secret_scanner::scan_text_for_secrets(&input);
        assert_eq!(
            scan.match_count, tc.expected_match_count,
            "match_count mismatch for {}",
            tc.name
        );
        assert_eq!(
            scan.rules, tc.expected_rules,
            "rules mismatch for {}",
            tc.name
        );

        let redacted = relay_core::secret_scanner::redact_secrets_in_text(&input);
        assert_eq!(
            redacted.redacted_text, tc.expected_redacted,
            "redacted_text mismatch for {}",
            tc.name
        );
        assert_eq!(redacted.match_count, tc.expected_match_count);

        let rescan = relay_core::secret_scanner::scan_text_for_secrets(&redacted.redacted_text);
        assert_eq!(
            rescan.match_count, 0,
            "rescan after redaction should be clean for {}",
            tc.name
        );
    }
}

#[test]
fn detects_and_redacts_secrets_in_source_files_archives_and_plain_text_without_touching_disk() {
    let dir = tempfile::TempDir::new().unwrap();
    let project_dir = dir.path().join("myproj");
    std::fs::create_dir_all(project_dir.join("src")).unwrap();

    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let gh_tok = ["ghp_", "9kLmN2pQ5rS8tV1wX4yZ0aB3cD6eF9gH2jK4"].concat();
    let config_src = format!(
        "export const cfg = {{\n  aws: \"{aws_key}\",\n  gh: \"{gh_tok}\"\n}};\n"
    );
    let config_path = project_dir.join("src/config.ts");
    std::fs::write(&config_path, &config_src).unwrap();
    std::fs::write(project_dir.join("src/app.ts"), "export const ok = true;\n").unwrap();

    let db_path = dir.path().join("relay.db");
    let mut db = RelayDb::open_path(&db_path).unwrap();
    let settings = RelaySettings::default(); // exclude_sensitive_by_default = true

    // 1. Folder ingest flags src/config.ts as sensitive and unchecks it by default
    let (item, _) =
        ingest_paths(&mut db, std::slice::from_ref(&project_dir), &settings).unwrap();
    let cfg_meta = item
        .manifest
        .iter()
        .find(|m| m.path.ends_with("src/config.ts"))
        .expect("config.ts in manifest");
    assert!(cfg_meta.is_sensitive);
    assert_eq!(cfg_meta.secret_match_count, 2);
    assert_eq!(
        cfg_meta.secret_rules,
        vec!["AWS_ACCESS_KEY".to_string(), "GITHUB_TOKEN".to_string()]
    );
    assert!(item.unchecked_paths.iter().any(|p| p.ends_with("src/config.ts")));

    // inspect_zip_bytes produces identical content-based sensitivity metadata
    let raw_zip = db.get_item_bytes(&item.id).unwrap();
    let inspected = inspect_zip_bytes(&raw_zip).unwrap();
    let inspected_cfg = inspected
        .iter()
        .find(|m| m.path.ends_with("src/config.ts"))
        .unwrap();
    assert!(inspected_cfg.is_sensitive);
    assert_eq!(inspected_cfg.secret_match_count, 2);

    // 2. One-click redaction replaces matched spans in outbound copy, clears warning, re-checks file,
    //    and leaves original file on disk untouched.
    let loaded = relay_core::ingest::LoadedRelayItem {
        meta: item.clone(),
        raw_bytes: raw_zip,
    };
    let (redacted, count) =
        relay_core::ingest::redact_loaded_item_with_options(&loaded, true, None).unwrap();
    assert_eq!(count, 2);
    let redacted_cfg_meta = redacted
        .meta
        .manifest
        .iter()
        .find(|m| m.path.ends_with("src/config.ts"))
        .unwrap();
    assert!(!redacted_cfg_meta.is_sensitive);
    assert_eq!(redacted_cfg_meta.secret_match_count, 0);
    assert!(redacted_cfg_meta.secret_rules.is_empty());
    assert!(redacted.meta.unchecked_paths.is_empty());

    let redacted_cfg_bytes =
        relay_core::protocol::extract_zip_entry(&redacted.raw_bytes, &redacted_cfg_meta.path)
            .unwrap();
    let redacted_cfg_text = String::from_utf8(redacted_cfg_bytes).unwrap();
    assert!(redacted_cfg_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(redacted_cfg_text.contains("[REDACTED:GITHUB_TOKEN]"));
    assert!(!redacted_cfg_text.contains(&aws_key));
    assert!(!redacted_cfg_text.contains(&gh_tok));
    // Original file on disk must be untouched
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), config_src);

    // 3. Plain-text log with Bearer token triggers sensitive metadata and never stores raw token in SQLite metadata
    let bearer_tok = [
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
        "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.",
        "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
    ]
    .concat();
    let log_line = format!("Authorization: Bearer {bearer_tok}\nstatus=401\n");
    let mut ra = ArchiveReassembler::default();
    let text_item = match ingest_text(&mut db, &mut ra, log_line, &settings).unwrap() {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored text item"),
    };
    assert_eq!(text_item.manifest.len(), 1);
    assert!(text_item.manifest[0].is_sensitive);
    assert_eq!(text_item.manifest[0].secret_match_count, 1);
    assert_eq!(
        text_item.manifest[0].secret_rules,
        vec!["BEARER_TOKEN".to_string()]
    );
    assert!(!text_item.title.contains(&bearer_tok));
    assert!(!text_item.preview_text.contains(&bearer_tok));
    let manifest_json = serde_json::to_string(&text_item.manifest).unwrap();
    assert!(!manifest_json.contains(&bearer_tok));

    let text_raw = db.get_item_bytes(&text_item.id).unwrap();
    let (redacted_text_item, text_redacted_count) =
        relay_core::ingest::redact_loaded_item(&relay_core::ingest::LoadedRelayItem {
            meta: text_item,
            raw_bytes: text_raw,
        })
        .unwrap();
    assert_eq!(text_redacted_count, 1);
    let redacted_str = String::from_utf8(redacted_text_item.raw_bytes).unwrap();
    assert!(redacted_str.contains("Authorization: Bearer [REDACTED:BEARER_TOKEN]"));
    assert!(!redacted_str.contains(&bearer_tok));
    assert!(!redacted_text_item.meta.manifest[0].is_sensitive);
}

#[test]
fn secret_scanner_meets_50_file_performance_budget_and_skips_oversized() {
    let oversized = format!(
        "{}{}",
        "a".repeat(relay_core::secret_scanner::MAX_SECRET_SCAN_BYTES + 16),
        ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat()
    );
    assert_eq!(
        relay_core::secret_scanner::scan_text_for_secrets(&oversized).match_count,
        0
    );

    let sample_file: String = (0..80)
        .map(|i| {
            format!(
                "export function helper{i}(input: string): string {{ return input.trim() + \"_{i}\"; }}\n"
            )
        })
        .collect();
    let bundle: Vec<&str> = (0..50).map(|_| sample_file.as_str()).collect();

    let start = std::time::Instant::now();
    let mut total = 0usize;
    for content in &bundle {
        total += relay_core::secret_scanner::scan_text_for_secrets(content).match_count;
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(total, 0);
    assert!(
        elapsed_ms < 50.0,
        "Expected 50-file scan < 50ms, took {elapsed_ms:.2}ms"
    );
}

#[test]
fn plain_text_unchecked_paths_blocks_raw_export_and_save_until_redacted() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = RelayDb::open_path(tmp.path().join("relay.db")).unwrap();
    let settings = db.load_settings();
    let mut ra = ArchiveReassembler::default();

    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_item = match ingest_text(
        &mut db,
        &mut ra,
        format!("AWS_ACCESS_KEY_ID={aws_key}\n"),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored secret text item"),
    };
    let clean_item = match ingest_text(
        &mut db,
        &mut ra,
        "hello safe world\n".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored clean text item"),
    };

    assert!(relay_core::ingest::is_plain_text_excluded(&secret_item));
    assert!(!relay_core::ingest::is_plain_text_excluded(&clean_item));

    let secret_bytes = db.get_item_bytes(&secret_item.id).unwrap();
    let clean_bytes = db.get_item_bytes(&clean_item.id).unwrap();

    // Single excluded plain-text item must fail raw export and save_item_bytes_to_disk
    let loaded_secret_single = relay_core::ingest::LoadedRelayItem {
        meta: secret_item.clone(),
        raw_bytes: secret_bytes.clone(),
    };
    assert!(
        relay_core::ingest::build_raw_export_from_loaded(vec![loaded_secret_single], 16).is_err()
    );
    let blocked_path = tmp.path().join("blocked.txt");
    assert!(
        relay_core::ingest::save_item_bytes_to_disk(
            &secret_item,
            secret_bytes.clone(),
            &blocked_path,
        )
        .is_err()
    );
    assert!(!blocked_path.exists());

    // Multi-item combo export must return an error instead of silently dropping excluded plain text
    let combo_err = relay_core::ingest::build_raw_export_from_loaded(
        vec![
            relay_core::ingest::LoadedRelayItem {
                meta: secret_item.clone(),
                raw_bytes: secret_bytes.clone(),
            },
            relay_core::ingest::LoadedRelayItem {
                meta: clean_item,
                raw_bytes: clean_bytes,
            },
        ],
        16,
    )
    .unwrap_err();
    assert!(
        combo_err.contains("默认排除") || combo_err.contains("脱敏"),
        "expected excluded plain-text error, got: {combo_err}"
    );

    // After on-demand redaction (re-checking content-secret entry), both raw export and save_item_bytes_to_disk succeed without raw key
    let loaded_for_redact = relay_core::ingest::LoadedRelayItem {
        meta: secret_item,
        raw_bytes: secret_bytes,
    };
    let (redacted_loaded, count) =
        relay_core::ingest::redact_loaded_item_with_options(&loaded_for_redact, true, None)
            .unwrap();
    assert_eq!(count, 1);
    assert!(!relay_core::ingest::is_plain_text_excluded(
        &redacted_loaded.meta
    ));
    let exported = relay_core::ingest::build_raw_export_from_loaded(
        vec![relay_core::ingest::LoadedRelayItem {
            meta: redacted_loaded.meta.clone(),
            raw_bytes: redacted_loaded.raw_bytes.clone(),
        }],
        16,
    )
    .unwrap();
    let exported_text = String::from_utf8(exported.raw_bytes).unwrap();
    assert!(exported_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!exported_text.contains(&aws_key));

    let saved_path = tmp.path().join("redacted.txt");
    relay_core::ingest::save_item_bytes_to_disk(
        &redacted_loaded.meta,
        redacted_loaded.raw_bytes,
        &saved_path,
    )
    .unwrap();
    let saved_text = std::fs::read_to_string(&saved_path).unwrap();
    assert!(saved_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!saved_text.contains(&aws_key));
}

#[test]
fn streaming_zip_redaction_handles_large_non_secret_entry_above_extract_cap_and_preserves_manual_unchecks()
{
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;

    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_body = format!("export const AWS_KEY = '{aws_key}';\n");
    let clean_body = "export const ok = true;\n";
    // 135 MiB of zeros (exceeds DEFAULT_MAX_EXTRACT_BYTES = 128 MiB) compresses to ~135 KiB.
    let large_size: usize = 135 * 1024 * 1024;
    let zero_chunk = vec![0u8; 1024 * 1024];

    let mut cursor = std::io::Cursor::new(Vec::<u8>::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file("assets/big_zeros.bin", opts).unwrap();
        for _ in 0..(large_size / zero_chunk.len()) {
            writer.write_all(&zero_chunk).unwrap();
        }
        writer.start_file("src/secret.ts", opts).unwrap();
        writer.write_all(secret_body.as_bytes()).unwrap();
        writer.start_file("src/manual_skip.ts", opts).unwrap();
        writer.write_all(clean_body.as_bytes()).unwrap();
        writer.finish().unwrap();
    }
    let zip_bytes = cursor.into_inner();
    assert!(
        zip_bytes.len() < 2 * 1024 * 1024,
        "compressed fixture should be compact, got {} bytes",
        zip_bytes.len()
    );

    let meta = relay_core::storage::RelayItemMeta {
        id: "large-stream-redact".to_string(),
        kind: ItemKind::Archive,
        title: "large.zip".to_string(),
        mime: "application/zip".to_string(),
        raw_size: zip_bytes.len(),
        file_count: 3,
        media_count: 0,
        estimated_tokens: 100,
        preview_text: String::new(),
        thumb_png: None,
        blob_sha256: String::new(),
        pinned: false,
        created_at: 1,
        updated_at: 1,
        manifest: vec![
            relay_core::protocol::ArchiveEntryMeta {
                path: "assets/big_zeros.bin".to_string(),
                size: large_size,
                is_binary: true,
                is_media: false,
                is_sensitive: false,
                secret_match_count: 0,
                secret_rules: Vec::new(),
                mime: "application/octet-stream".to_string(),
                language: "binary".to_string(),
                estimated_tokens: 0,
            },
            relay_core::protocol::ArchiveEntryMeta {
                path: "src/secret.ts".to_string(),
                size: secret_body.len(),
                is_binary: false,
                is_media: false,
                is_sensitive: true,
                secret_match_count: 1,
                secret_rules: vec!["AWS_ACCESS_KEY".to_string()],
                mime: "text/typescript".to_string(),
                language: "typescript".to_string(),
                estimated_tokens: 10,
            },
            relay_core::protocol::ArchiveEntryMeta {
                path: "src/manual_skip.ts".to_string(),
                size: clean_body.len(),
                is_binary: false,
                is_media: false,
                is_sensitive: false,
                secret_match_count: 0,
                secret_rules: Vec::new(),
                mime: "text/typescript".to_string(),
                language: "typescript".to_string(),
                estimated_tokens: 6,
            },
        ],
        unchecked_paths: vec![
            "src/secret.ts".to_string(),
            "src/manual_skip.ts".to_string(),
        ],
        tags: Vec::new(),
    };

    let loaded = relay_core::ingest::LoadedRelayItem {
        meta,
        raw_bytes: zip_bytes,
    };

    // 1. Default redact_loaded_item (recheck=false) must respect ALL unchecked_paths (including
    //    manually unchecked src/secret.ts and src/manual_skip.ts), strip them in one streaming pass,
    //    and raw-copy the >128 MiB non-secret entry without tripping DEFAULT_MAX_EXTRACT_BYTES.
    let (redacted_default, count_default) = relay_core::ingest::redact_loaded_item(&loaded)
        .expect("streaming ZIP redaction must bypass 128 MiB extract cap for non-secret entries");
    assert_eq!(count_default, 0);
    assert_eq!(redacted_default.meta.manifest.len(), 1);
    assert_eq!(redacted_default.meta.manifest[0].path, "assets/big_zeros.bin");
    {
        let mut out_zip =
            zip::ZipArchive::new(std::io::Cursor::new(&redacted_default.raw_bytes)).unwrap();
        assert_eq!(out_zip.len(), 1);
        assert_eq!(
            out_zip.by_name("assets/big_zeros.bin").unwrap().size() as usize,
            large_size
        );
    }

    // 2. One-shot recheck mode (recheck=true) re-checks only the content-secret file (src/secret.ts),
    //    redacts it in-memory, raw-copies the >128 MiB entry, and STILL omits manually unchecked src/manual_skip.ts.
    let (redacted_recheck, count_recheck) =
        relay_core::ingest::redact_loaded_item_with_options(&loaded, true, None).unwrap();
    assert_eq!(count_recheck, 1);
    let paths: Vec<&str> = redacted_recheck
        .meta
        .manifest
        .iter()
        .map(|m| m.path.as_str())
        .collect();
    assert!(paths.contains(&"assets/big_zeros.bin"));
    assert!(paths.contains(&"src/secret.ts"));
    assert!(!paths.contains(&"src/manual_skip.ts"));

    let redacted_secret =
        relay_core::protocol::extract_zip_entry(&redacted_recheck.raw_bytes, "src/secret.ts")
            .unwrap();
    let redacted_secret_str = String::from_utf8(redacted_secret).unwrap();
    assert!(redacted_secret_str.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!redacted_secret_str.contains(&aws_key));

    let mut out_zip =
        zip::ZipArchive::new(std::io::Cursor::new(&redacted_recheck.raw_bytes)).unwrap();
    assert_eq!(out_zip.len(), 2);
    assert_eq!(
        out_zip.by_name("assets/big_zeros.bin").unwrap().size() as usize,
        large_size
    );
    assert!(out_zip.by_name("src/manual_skip.ts").is_err());
}

#[test]
fn pem_scanner_is_linear_on_repeated_unclosed_begin_markers() {
    let pathological = "-----BEGIN RSA PRIVATE KEY-----\n".repeat(2_000);
    let start = std::time::Instant::now();
    let res = relay_core::secret_scanner::scan_text_for_secrets(&pathological);
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(res.match_count, 0);
    assert!(
        elapsed_ms < 50.0,
        "Expected linear PEM scan < 50ms on 2000 unclosed markers, took {elapsed_ms:.2}ms"
    );
}

#[test]
fn indexed_zip_archive_matches_load_entry_preview_and_handles_duplicates_dirs_and_truncation() {
    use relay_core::ingest::{load_entry_preview_from_bytes, MAX_TEXT_PREVIEW_BYTES};
    use relay_core::protocol::IndexedZipArchive;
    use relay_core::storage::RelayItemMeta;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let png = sample_png_bytes();
    let long_text = "0123456789abcdef".repeat((MAX_TEXT_PREVIEW_BYTES / 16) + 20);
    assert!(long_text.len() > MAX_TEXT_PREVIEW_BYTES + 64);
    let binary_bytes = vec![0x7f, b'E', b'L', b'F', 0x00, 0x01, 0x02, 0x03];

    let mut buf = Cursor::new(Vec::new());
    {
        let mut w = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        // Directory entry that must be ignored
        w.add_directory("src/", opts).expect("add dir");
        // Duplicate normalized paths: first non-directory match must win
        w.start_file("./src/dup.txt", opts).expect("dup 1");
        w.write_all(b"first-match-content").expect("write dup 1");
        w.start_file("src/dup.txt", opts).expect("dup 2");
        w.write_all(b"second-duplicate-should-lose")
            .expect("write dup 2");
        // Backslash separator path
        w.start_file(r"nested\code.rs", opts).expect("backslash");
        w.write_all(b"pub fn answer() -> u32 { 42 }\n")
            .expect("write rs");
        // Oversized text entry to verify MAX_TEXT_PREVIEW_BYTES + 64 truncation
        w.start_file("logs/big.log", opts).expect("big log");
        w.write_all(long_text.as_bytes()).expect("write big log");
        // Binary entry
        w.start_file("bin/tool.dat", opts).expect("bin");
        w.write_all(&binary_bytes).expect("write bin");
        // Image entry
        w.start_file("assets/icon.png", opts).expect("png");
        w.write_all(&png).expect("write png");
        w.finish().expect("finish zip");
    }
    let zip_bytes = buf.into_inner();

    let dummy_meta = RelayItemMeta {
        id: "item-1".to_string(),
        kind: ItemKind::Archive,
        title: "test.zip".to_string(),
        mime: "application/zip".to_string(),
        raw_size: zip_bytes.len(),
        file_count: 6,
        media_count: 1,
        estimated_tokens: 0,
        pinned: false,
        created_at: 0,
        updated_at: 0,
        preview_text: String::new(),
        thumb_png: None,
        blob_sha256: sha256_hex(&zip_bytes),
        manifest: Vec::new(),
        unchecked_paths: Vec::new(),
        tags: Vec::new(),
    };

    let mut indexed = IndexedZipArchive::new(zip_bytes.clone()).expect("build index");
    assert_eq!(indexed.indexed_entry_count(), 5);
    assert!(indexed.entry_index_for("src/").is_none());

    let probe_paths = [
        "src/dup.txt",
        "./src/dup.txt",
        "nested/code.rs",
        r"nested\code.rs",
        "logs/big.log",
        "bin/tool.dat",
        "assets/icon.png",
    ];
    for path in probe_paths {
        let baseline =
            load_entry_preview_from_bytes(&dummy_meta, zip_bytes.clone(), path).expect("baseline");
        let fast = indexed
            .extract_preview(ItemKind::Archive, path)
            .expect("indexed preview");
        assert_eq!(fast.bytes, baseline.bytes, "bytes mismatch for {path}");
        assert_eq!(fast.is_image, baseline.is_image, "is_image mismatch for {path}");
        assert_eq!(fast.is_binary, baseline.is_binary, "is_binary mismatch for {path}");
        assert_eq!(fast.truncated, baseline.truncated, "truncated mismatch for {path}");
        assert_eq!(fast.lang, baseline.lang, "lang mismatch for {path}");
        assert_eq!(fast.mime, baseline.mime, "mime mismatch for {path}");
    }

    // Verify specific semantics
    let dup = indexed
        .extract_preview(ItemKind::Archive, "src/dup.txt")
        .unwrap();
    assert_eq!(dup.bytes, b"first-match-content");

    let big = indexed
        .extract_preview(ItemKind::Archive, "logs/big.log")
        .unwrap();
    assert!(big.truncated);
    assert_eq!(big.bytes.len(), MAX_TEXT_PREVIEW_BYTES + 64);

    let bin = indexed
        .extract_preview(ItemKind::Archive, "bin/tool.dat")
        .unwrap();
    assert!(bin.is_binary);
    assert!(!bin.is_image);

    let img = indexed
        .extract_preview(ItemKind::Archive, "assets/icon.png")
        .unwrap();
    assert!(img.is_image);
    assert_eq!(img.bytes, png);

    // Missing entry error message matches exactly
    let base_err =
        load_entry_preview_from_bytes(&dummy_meta, zip_bytes, "missing/file.txt").err().unwrap();
    let fast_err = indexed
        .extract_preview(ItemKind::Archive, "missing/file.txt")
        .err()
        .unwrap();
    assert_eq!(fast_err, base_err);
}

#[test]
fn get_item_blob_ref_and_active_archive_cache_eviction_and_generation_guard() {
    use relay_core::protocol::{ActiveArchiveCache, ActiveArchiveCacheStats, IndexedZipArchive};
    use relay_core::storage::ItemBlobRef;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("blob_ref.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let settings = RelaySettings::default();

    let dir_a = tmp.path().join("proj_a");
    let dir_b = tmp.path().join("proj_b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("a.txt"), "hello archive A\n").unwrap();
    std::fs::write(dir_b.join("b.txt"), "hello archive B with more bytes\n").unwrap();

    let (item_a, _) = ingest_paths(&mut db, &[dir_a], &settings).expect("ingest a");
    let (item_b, _) = ingest_paths(&mut db, &[dir_b], &settings).expect("ingest b");

    assert_eq!(
        db.get_item_blob_ref(&item_a.id).expect("ref a"),
        Some(ItemBlobRef {
            kind: item_a.kind,
            blob_sha256: item_a.blob_sha256.clone(),
        })
    );
    assert_eq!(db.get_item_blob_ref("nonexistent").expect("ref none"), None);

    let bytes_a = db.get_blob_by_sha256(&item_a.blob_sha256).expect("blob a");
    let bytes_b = db.get_blob_by_sha256(&item_b.blob_sha256).expect("blob b");
    let len_a = bytes_a.len();
    let len_b = bytes_b.len();

    let cache = ActiveArchiveCache::new();
    assert!(cache.get(&item_a.blob_sha256).is_none());
    let gen0 = cache.generation();
    let idx_a = IndexedZipArchive::new(bytes_a.clone()).expect("index a");
    let _ = cache.insert_if_generation(gen0, item_a.blob_sha256.clone(), idx_a);
    assert_eq!(cache.cached_sha256().as_deref(), Some(item_a.blob_sha256.as_str()));
    assert_eq!(cache.cached_bytes(), len_a);
    assert!(cache.get(&item_a.blob_sha256).is_some());
    assert_eq!(
        cache.stats(),
        ActiveArchiveCacheStats { hits: 1, misses: 1 }
    );

    // Switching to archive B replaces A immediately (capacity = 1)
    let idx_b = IndexedZipArchive::new(bytes_b).expect("index b");
    let _ = cache.insert(item_b.blob_sha256.clone(), idx_b);
    assert_eq!(cache.cached_sha256().as_deref(), Some(item_b.blob_sha256.as_str()));
    assert_eq!(cache.cached_bytes(), len_b);

    // Evicting unrelated sha keeps B; evicting B drops it
    cache.evict_sha256(&item_a.blob_sha256);
    assert_eq!(cache.cached_sha256().as_deref(), Some(item_b.blob_sha256.as_str()));
    cache.evict_sha256(&item_b.blob_sha256);
    assert!(cache.cached_sha256().is_none());
    assert_eq!(cache.cached_bytes(), 0);

    // Stale generation guard: an in-flight load started before clear/evict must not repopulate cache
    let stale_gen = cache.generation();
    cache.clear();
    let stale_idx = IndexedZipArchive::new(bytes_a).expect("index a again");
    let _ = cache.insert_if_generation(stale_gen, item_a.blob_sha256.clone(), stale_idx);
    assert!(cache.cached_sha256().is_none());
    assert_eq!(cache.cached_bytes(), 0);
}

#[test]
fn active_archive_cache_enforces_byte_limit_idle_ttl_and_singleflight() {
    use relay_core::protocol::{
        ActiveArchiveCache, ActiveArchiveCacheStats, IndexedZipArchive,
        DEFAULT_ARCHIVE_CACHE_IDLE_TTL, DEFAULT_ARCHIVE_CACHE_MAX_BYTES,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("cache_limits.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let settings = RelaySettings::default();

    let dir = tmp.path().join("pkg");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..8 {
        std::fs::write(
            dir.join(format!("f_{i}.txt")),
            format!("content for file {i}\n{}", "x".repeat(512)),
        )
        .unwrap();
    }
    let (item, _) = ingest_paths(&mut db, &[dir], &settings).expect("ingest pkg");
    let zip_bytes = db.get_blob_by_sha256(&item.blob_sha256).expect("blob");
    let zip_len = zip_bytes.len();
    assert!(zip_len > 128);

    // 0. Verify defaults match documented desktop low-memory guardrails
    let default_cache = ActiveArchiveCache::new();
    assert_eq!(default_cache.max_cached_bytes(), DEFAULT_ARCHIVE_CACHE_MAX_BYTES);
    assert_eq!(default_cache.idle_ttl(), DEFAULT_ARCHIVE_CACHE_IDLE_TTL);

    // 1. Hard max byte ceiling: oversized archives are served on demand but never retained in cache
    let tiny_limit_cache = ActiveArchiveCache::with_limits(zip_len - 1, Duration::from_secs(60));
    let oversized_handle = tiny_limit_cache
        .get_or_load(&item.blob_sha256, || IndexedZipArchive::new(zip_bytes.clone()))
        .expect("oversized load succeeds on demand");
    {
        let mut archive = oversized_handle.lock().unwrap();
        let (raw, truncated) = archive
            .extract_entry_limited("pkg/f_0.txt", 1024)
            .expect("extract from oversized handle");
        assert!(!truncated);
        assert!(String::from_utf8_lossy(&raw).starts_with("content for file 0"));
    }
    assert!(tiny_limit_cache.cached_sha256().is_none());
    assert_eq!(tiny_limit_cache.cached_bytes(), 0);

    // 2. Idle TTL eviction: cache evicts after idle_ttl elapses
    let ttl_cache = ActiveArchiveCache::with_limits(zip_len + 1024, Duration::from_millis(60));
    let _ = ttl_cache
        .get_or_load(&item.blob_sha256, || IndexedZipArchive::new(zip_bytes.clone()))
        .expect("populate ttl cache");
    assert_eq!(ttl_cache.cached_bytes(), zip_len);
    assert!(!ttl_cache.evict_if_idle());
    std::thread::sleep(Duration::from_millis(80));
    assert!(ttl_cache.evict_if_idle());
    assert!(ttl_cache.cached_sha256().is_none());
    assert_eq!(ttl_cache.cached_bytes(), 0);

    // Also verify get() lazily evicts expired entries without needing background tick
    let _ = ttl_cache
        .get_or_load(&item.blob_sha256, || IndexedZipArchive::new(zip_bytes.clone()))
        .expect("repopulate ttl cache");
    std::thread::sleep(Duration::from_millis(80));
    assert!(ttl_cache.get(&item.blob_sha256).is_none());
    assert_eq!(ttl_cache.cached_bytes(), 0);

    // 3. Singleflight thundering-herd protection on cache miss (normal size)
    let sf_cache = Arc::new(ActiveArchiveCache::with_limits(
        zip_len + 1024,
        Duration::from_secs(60),
    ));
    let loader_calls = Arc::new(AtomicUsize::new(0));
    let threads = 8usize;
    let start_barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);
    for i in 0..threads {
        let cache_c = Arc::clone(&sf_cache);
        let calls_c = Arc::clone(&loader_calls);
        let barrier_c = Arc::clone(&start_barrier);
        let sha_c = item.blob_sha256.clone();
        let bytes_c = zip_bytes.clone();
        handles.push(std::thread::spawn(move || {
            barrier_c.wait();
            let handle = cache_c
                .get_or_load(&sha_c, || {
                    calls_c.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(40));
                    IndexedZipArchive::new(bytes_c)
                })
                .expect("singleflight load");
            {
                let mut archive = handle.lock().unwrap();
                let (raw, _) = archive
                    .extract_entry_limited(&format!("pkg/f_{i}.txt"), 1024)
                    .expect("extract");
                assert!(String::from_utf8_lossy(&raw).starts_with(&format!("content for file {i}")));
            }
            handle
        }));
    }
    let returned: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        loader_calls.load(Ordering::SeqCst),
        1,
        "concurrent misses for the same sha256 must execute loader exactly once"
    );
    for h in &returned[1..] {
        assert!(Arc::ptr_eq(&returned[0], h));
    }
    assert_eq!(
        sf_cache.stats(),
        ActiveArchiveCacheStats { hits: 7, misses: 1 }
    );
    assert_eq!(sf_cache.cached_bytes(), zip_len);

    // 4. Singleflight on oversized archive: still deduplicates concurrent loads, but drops after use
    let oversized_sf = Arc::new(ActiveArchiveCache::with_limits(
        zip_len - 1,
        Duration::from_secs(60),
    ));
    let oversized_calls = Arc::new(AtomicUsize::new(0));
    let oversized_barrier = Arc::new(Barrier::new(threads));
    let mut oversized_threads = Vec::with_capacity(threads);
    for _ in 0..threads {
        let cache_c = Arc::clone(&oversized_sf);
        let calls_c = Arc::clone(&oversized_calls);
        let barrier_c = Arc::clone(&oversized_barrier);
        let sha_c = item.blob_sha256.clone();
        let bytes_c = zip_bytes.clone();
        oversized_threads.push(std::thread::spawn(move || {
            barrier_c.wait();
            cache_c
                .get_or_load(&sha_c, || {
                    calls_c.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(40));
                    IndexedZipArchive::new(bytes_c)
                })
                .expect("oversized singleflight")
        }));
    }
    for h in oversized_threads {
        let _ = h.join().unwrap();
    }
    assert_eq!(oversized_calls.load(Ordering::SeqCst), 1);
    assert!(oversized_sf.cached_sha256().is_none());
    assert_eq!(oversized_sf.cached_bytes(), 0);

    // 5. Leader error propagates to followers, cleans up in-flight, and allows subsequent retry
    let err_cache = Arc::new(ActiveArchiveCache::new());
    let err_barrier = Arc::new(Barrier::new(4));
    let mut err_threads = Vec::new();
    for _ in 0..4 {
        let cache_c = Arc::clone(&err_cache);
        let barrier_c = Arc::clone(&err_barrier);
        let sha_c = item.blob_sha256.clone();
        err_threads.push(std::thread::spawn(move || {
            barrier_c.wait();
            cache_c.get_or_load(&sha_c, || {
                std::thread::sleep(Duration::from_millis(30));
                Err("simulated sqlite read error".to_string())
            })
        }));
    }
    for h in err_threads {
        let err = h.join().unwrap().err().expect("expected error");
        assert_eq!(err, "simulated sqlite read error");
    }
    // Retry after failed flight succeeds cleanly
    assert!(err_cache
        .get_or_load(&item.blob_sha256, || IndexedZipArchive::new(zip_bytes.clone()))
        .is_ok());
    assert_eq!(err_cache.cached_bytes(), zip_len);

    // 6. Evicting an in-flight sha256 prevents stale population when leader finishes
    let race_cache = Arc::new(ActiveArchiveCache::new());
    let entered = Arc::new(Barrier::new(2));
    let proceed = Arc::new(Barrier::new(2));
    let cache_bg = Arc::clone(&race_cache);
    let entered_bg = Arc::clone(&entered);
    let proceed_bg = Arc::clone(&proceed);
    let sha_bg = item.blob_sha256.clone();
    let bytes_bg = zip_bytes;
    let loader_thread = std::thread::spawn(move || {
        cache_bg
            .get_or_load(&sha_bg, || {
                entered_bg.wait();
                proceed_bg.wait();
                IndexedZipArchive::new(bytes_bg)
            })
            .expect("in-flight load still returns handle to caller")
    });
    entered.wait();
    race_cache.evict_sha256(&item.blob_sha256);
    proceed.wait();
    let _ = loader_thread.join().unwrap();
    assert!(
        race_cache.cached_sha256().is_none(),
        "evict_sha256 during in-flight load must invalidate generation and prevent caching"
    );
}

#[test]
fn blobs_stored_size_backfill_insert_gc_and_read_only_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("legacy_blobs_no_stored_size.db");

    let legacy_raw = b"Legacy compressible payload ".repeat(64);
    let legacy_sha = sha256_hex(&legacy_raw);
    let legacy_compressed = zstd::bulk::compress(&legacy_raw, 3).expect("zstd compress");

    {
        let conn = rusqlite::Connection::open(&db_file).expect("create legacy db");
        conn.execute_batch(
            "
            CREATE TABLE blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]',
                unchecked_json TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )
        .expect("init legacy schema");

        conn.execute(
            "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, 'zstd', ?2, ?3)",
            rusqlite::params![&legacy_sha, legacy_raw.len() as i64, &legacy_compressed],
        )
        .expect("insert legacy blob");
        conn.execute(
            "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json, unchecked_json)
             VALUES ('legacy-blob-item', 'text', 'Legacy blob', 'text/plain', ?1, 1, 0, 0, 1000, 1000, 'preview', NULL, ?2, '[]', '[]')",
            rusqlite::params![legacy_raw.len() as i64, &legacy_sha],
        )
        .expect("insert legacy item");
    }

    // 1. Read-only open on unmigrated DB must succeed, use SUM(LENGTH(data)) fallback, and NOT write
    let ro = RelayDb::open_read_only(&db_file).expect("open unmigrated read-only");
    let ro_stats = ro.stats().expect("ro stats");
    assert_eq!(ro_stats.total_items, 1);
    assert_eq!(ro_stats.total_stored_bytes, legacy_compressed.len());
    drop(ro);

    {
        let raw_conn = rusqlite::Connection::open(&db_file).expect("raw sqlite");
        let has_col: bool = raw_conn
            .prepare("PRAGMA table_info(blobs)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .any(|c| c.unwrap() == "stored_size");
        assert!(!has_col, "open_read_only must not migrate blobs.stored_size");
    }

    // 2. Read-write open adds blobs.stored_size, backfills existing rows, and creates covering index
    let mut db = RelayDb::open_path(&db_file).expect("open_path migrates blobs.stored_size");
    assert_eq!(
        db.stats().expect("migrated stats").total_stored_bytes,
        legacy_compressed.len()
    );

    // 3. Insert new item -> stored_size matches LENGTH(data)
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let new_item = match ingest_text(
        &mut db,
        &mut ra,
        "Fresh text payload for stored_size accuracy check ".repeat(20),
        &settings,
    )
    .expect("ingest new text")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    {
        let raw_conn = rusqlite::Connection::open(&db_file).expect("raw sqlite");
        let mismatched: i64 = raw_conn
            .query_row(
                "SELECT COUNT(*) FROM blobs WHERE stored_size != LENGTH(data)",
                [],
                |r| r.get(0),
            )
            .expect("check stored_size accuracy");
        assert_eq!(mismatched, 0);
        let sum_len: i64 = raw_conn
            .query_row("SELECT COALESCE(SUM(LENGTH(data)), 0) FROM blobs", [], |r| r.get(0))
            .expect("sum length");
        assert_eq!(db.stats().unwrap().total_stored_bytes as i64, sum_len);
    }

    // 4. Delete unpinned item -> orphan blob GC removes blob and stats() reflects reduction
    db.delete_item(&new_item.id).expect("delete new item");
    assert_eq!(
        db.stats().expect("stats after gc").total_stored_bytes,
        legacy_compressed.len()
    );
}

#[test]
fn benchmark_cached_indexed_archive_preview_50mb_1000_entries() {
    use relay_core::ingest::load_entry_preview_from_bytes;
    use relay_core::protocol::{ActiveArchiveCache, ActiveArchiveCacheStats, IndexedZipArchive};
    use relay_core::storage::NewItemInput;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    // Build a genuine ~50 MB ZIP archive with 1,000 entries (999 source files + 1 PNG image).
    // Stored compression keeps construction fast while producing a real ~50 MB SQLite blob.
    let entry_count = 1_000usize;
    let payload_per_file = 52 * 1024; // ~52 KB * 999 ~= 51.9 MB
    let png = sample_png_bytes();
    let line = b"export const sampleLine = 'clip-relay-benchmark-payload-0123456789abcdef';\n";
    let mut base_text = Vec::with_capacity(payload_per_file);
    while base_text.len() < payload_per_file {
        base_text.extend_from_slice(line);
    }
    base_text.truncate(payload_per_file);

    let mut zip_buf = Cursor::new(Vec::with_capacity(54 * 1024 * 1024));
    {
        let mut w = ZipWriter::new(&mut zip_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for i in 0..(entry_count - 1) {
            let path = format!("src/mod_{:02}/file_{:04}.ts", i / 100, i);
            w.start_file(&path, opts).expect("start file");
            let header = format!("// entry #{i}\n");
            w.write_all(header.as_bytes()).expect("write header");
            w.write_all(&base_text[header.len()..]).expect("write body");
        }
        w.start_file("assets/logo.png", opts).expect("start png");
        w.write_all(&png).expect("write png");
        w.finish().expect("finish 50mb zip");
    }
    let zip_bytes = zip_buf.into_inner();
    assert!(
        zip_bytes.len() >= 50 * 1024 * 1024,
        "expected >= 50 MB archive, got {} bytes",
        zip_bytes.len()
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("bench_50mb.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let item = db
        .insert_item(NewItemInput {
            kind: ItemKind::Archive,
            title: "big_repo.zip".to_string(),
            mime: "application/zip".to_string(),
            preview_text: "50 MB benchmark archive".to_string(),
            thumb_png: None,
            raw_bytes: zip_bytes.clone(),
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
            file_count: entry_count,
            media_count: 1,
            estimated_tokens: 0,
        })
        .expect("insert 50mb archive");

    // 10 preview targets distributed across the 1,000 entries (including near the tail + image)
    let targets = [
        "src/mod_00/file_0000.ts",
        "src/mod_01/file_0123.ts",
        "src/mod_02/file_0250.ts",
        "src/mod_04/file_0499.ts",
        "src/mod_06/file_0640.ts",
        "src/mod_07/file_0777.ts",
        "src/mod_08/file_0888.ts",
        "src/mod_09/file_0950.ts",
        "src/mod_09/file_0998.ts",
        "assets/logo.png",
    ];

    // Baseline: full get_item_meta + get_item_bytes + ZipArchive::new linear scan per click
    let mut baseline_blob_reads = 0usize;
    let mut baseline_bytes_read = 0usize;
    let mut baseline_outputs = Vec::with_capacity(targets.len());
    let t_base = Instant::now();
    for path in &targets {
        let meta = db.get_item_meta(&item.id).expect("meta").expect("exists");
        let raw = db.get_item_bytes(&meta.id).expect("bytes");
        baseline_blob_reads += 1;
        baseline_bytes_read += raw.len();
        let preview = load_entry_preview_from_bytes(&meta, raw, path).expect("baseline preview");
        baseline_outputs.push(preview);
    }
    let baseline_elapsed = t_base.elapsed();

    // Optimized: ActiveArchiveCache + get_item_blob_ref + IndexedZipArchive O(1) lookup
    let cache = ActiveArchiveCache::new();
    let mut cached_blob_reads = 0usize;
    let mut cached_bytes_read = 0usize;
    let mut cached_index_builds = 0usize;
    let mut cached_outputs = Vec::with_capacity(targets.len());
    let t_opt = Instant::now();
    for path in &targets {
        let blob_ref = db
            .get_item_blob_ref(&item.id)
            .expect("blob ref")
            .expect("exists");
        let handle = match cache.get(&blob_ref.blob_sha256) {
            Some(hit) => hit,
            None => {
                let raw = db.get_blob_by_sha256(&blob_ref.blob_sha256).expect("blob");
                cached_blob_reads += 1;
                cached_bytes_read += raw.len();
                let indexed = IndexedZipArchive::new(raw).expect("index zip");
                cached_index_builds += 1;
                cache.insert(blob_ref.blob_sha256, indexed)
            }
        };
        let mut archive = handle.lock().unwrap();
        let preview = archive
            .extract_preview(blob_ref.kind, path)
            .expect("cached preview");
        cached_outputs.push(preview);
    }
    let cached_elapsed = t_opt.elapsed();

    println!(
        "BENCHMARK 50MB/1000-entry (10 previews): baseline={:?} ({} blob reads, {} MB read) vs cached={:?} ({} blob read, {} MB read, {} index build)",
        baseline_elapsed,
        baseline_blob_reads,
        baseline_bytes_read / (1024 * 1024),
        cached_elapsed,
        cached_blob_reads,
        cached_bytes_read / (1024 * 1024),
        cached_index_builds
    );

    assert_eq!(baseline_blob_reads, 10);
    assert_eq!(cached_blob_reads, 1, "expected exactly 1 SQLite blob read");
    assert_eq!(cached_index_builds, 1, "expected exactly 1 ZIP index build");
    assert_eq!(
        cache.stats(),
        ActiveArchiveCacheStats { hits: 9, misses: 1 }
    );
    assert!(
        cached_elapsed < baseline_elapsed,
        "expected cached previews ({cached_elapsed:?}) to be faster than baseline ({baseline_elapsed:?})"
    );

    for (i, (b, c)) in baseline_outputs.iter().zip(cached_outputs.iter()).enumerate() {
        assert_eq!(c.bytes, b.bytes, "preview bytes mismatch at index {i}");
        assert_eq!(c.is_image, b.is_image);
        assert_eq!(c.is_binary, b.is_binary);
        assert_eq!(c.truncated, b.truncated);
        assert_eq!(c.lang, b.lang);
        assert_eq!(c.mime, b.mime);
    }
}

#[test]
fn manifest_fts5_lifecycle_backfill_delete_clear_retention_and_read_only_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("manifest_fts_lifecycle.db");

    // 1. Create legacy DB without item_manifest_fts
    {
        let conn = rusqlite::Connection::open(&db_file).expect("create legacy db");
        conn.execute_batch(
            "
            CREATE TABLE blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]',
                unchecked_json TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )
        .expect("init legacy schema");

        let sha = sha256_hex(b"arch-bytes");
        conn.execute(
            "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, 'none', 10, ?2)",
            rusqlite::params![&sha, b"arch-bytes".as_slice()],
        )
        .expect("insert blob");
        conn.execute(
            "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json, unchecked_json)
             VALUES ('legacy-arch', 'archive', 'LegacyArchive.zip', 'application/zip', 10, 2, 0, 1, 1000, 1000, 'legacy', NULL, ?1,
             '[{\"path\":\"services/auth/TokenVerifier.rs\",\"size\":5,\"is_binary\":false,\"is_sensitive\":false},{\"path\":\"docs/说明文档.md\",\"size\":5,\"is_binary\":false,\"is_sensitive\":false}]', '[]')",
            rusqlite::params![&sha],
        )
        .expect("insert legacy archive");
    }

    // Read-only fallback works without creating item_manifest_fts
    let ro = RelayDb::open_read_only(&db_file).expect("open ro");
    assert_eq!(
        ro.search_item_ids("tokenverifier.rs").unwrap(),
        vec!["legacy-arch".to_string()]
    );
    assert_eq!(
        ro.search_item_ids("说明文档").unwrap(),
        vec!["legacy-arch".to_string()]
    );
    assert!(ro.search_item_ids("is_sensitive").unwrap().is_empty());
    drop(ro);

    {
        let raw_conn = rusqlite::Connection::open(&db_file).expect("raw sqlite");
        let tbl_count: i64 = raw_conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'item_manifest_fts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tbl_count, 0);
    }

    // 2. Open with open_path -> creates & backfills item_manifest_fts
    let mut db = RelayDb::open_path(&db_file).expect("open_path migrates manifest fts");
    assert_eq!(
        db.search_item_ids("TOKENVERIFIER.RS").unwrap(),
        vec!["legacy-arch".to_string()]
    );
    assert_eq!(
        db.search_item_ids("说明文档").unwrap(),
        vec!["legacy-arch".to_string()]
    );
    assert!(db.search_item_ids("is_sensitive").unwrap().is_empty());

    // 3. Insert additional code archives and verify insert / delete / clear_unpinned / retention cleanup
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let a1 = match ingest_text(
        &mut db,
        &mut ra,
        "File: crates/delete_me/src/alpha_target.rs\n```rust\nfn a() {}\n```\n".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let a2 = match ingest_text(
        &mut db,
        &mut ra,
        "File: crates/clear_me/src/beta_target.rs\n```rust\nfn b() {}\n```\n".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let _plain = match ingest_text(
        &mut db,
        &mut ra,
        "Plain text item without manifest".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    assert_eq!(db.search_item_ids("alpha_target.rs").unwrap(), vec![a1.id.clone()]);
    assert_eq!(db.search_item_ids("beta_target.rs").unwrap(), vec![a2.id.clone()]);

    // Delete single item
    db.delete_item(&a1.id).expect("delete a1");
    assert!(db.search_item_ids("alpha_target.rs").unwrap().is_empty());

    // Clear unpinned (legacy-arch is pinned, a2 is unpinned)
    db.clear_unpinned().expect("clear unpinned");
    assert!(db.search_item_ids("beta_target.rs").unwrap().is_empty());
    assert_eq!(
        db.search_item_ids("tokenverifier.rs").unwrap(),
        vec!["legacy-arch".to_string()]
    );

    // Retention eviction cleanup
    let r1 = match ingest_text(
        &mut db,
        &mut ra,
        "File: crates/retain/old_evict.rs\n```rust\nfn old() {}\n```\n".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    let r2 = match ingest_text(
        &mut db,
        &mut ra,
        "File: crates/retain/new_keep.rs\n```rust\nfn keep() {}\n```\n".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let evicted = db.enforce_retention(2, 500).expect("retention");
    assert_eq!(evicted, 1);
    assert!(db.search_item_ids("old_evict.rs").unwrap().is_empty());
    assert_eq!(db.search_item_ids("new_keep.rs").unwrap(), vec![r2.id.clone()]);
    let _ = r1;

    // Confirm item_manifest_fts has exactly 2 rows (legacy-arch + r2) with no orphans
    let raw_conn = rusqlite::Connection::open(&db_file).expect("raw sqlite");
    let manifest_fts_count: i64 = raw_conn
        .query_row("SELECT COUNT(*) FROM item_manifest_fts", [], |r| r.get(0))
        .expect("count manifest fts");
    assert_eq!(manifest_fts_count, 2);
}

#[test]
fn explain_query_plan_verifies_blob_stored_size_index_and_manifest_fts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("eqp_verify.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let _ = ingest_text(
        &mut db,
        &mut ra,
        "File: src/payments/reconcile_job.rs\n```rust\npub fn run() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest code");
    let _ = ingest_text(
        &mut db,
        &mut ra,
        "Sample diagnostic text body".to_string(),
        &settings,
    )
    .expect("ingest text");
    drop(db);

    let conn = rusqlite::Connection::open(&db_file).expect("open raw sqlite");

    // 1. stats() blob query must use covering index on blobs(stored_size)
    let mut stmt = conn
        .prepare("EXPLAIN QUERY PLAN SELECT COALESCE(SUM(stored_size), 0) FROM blobs")
        .expect("prepare eqp stats");
    let stats_plan: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(
        stats_plan
            .iter()
            .any(|detail| detail.contains("idx_blobs_stored_size")),
        "expected blobs(stored_size) covering index in EXPLAIN QUERY PLAN, got: {stats_plan:?}"
    );

    // 2. 3+ char search_item_ids query must use item_manifest_fts virtual table index (no manifest_json scan)
    let search_sql = "EXPLAIN QUERY PLAN
        WITH fts_hits(item_id) AS MATERIALIZED (
            SELECT item_id FROM item_text_fts WHERE body MATCH ?2
        ),
        manifest_hits(item_id) AS MATERIALIZED (
            SELECT item_id FROM item_manifest_fts WHERE paths MATCH ?2
        )
        SELECT i.id,
               CASE
                   WHEN INSTR(LOWER(i.title), ?1) > 0
                     OR INSTR(LOWER(i.preview_text), ?1) > 0
                     OR i.id IN (SELECT item_id FROM fts_hits)
                   THEN NULL
                   ELSE i.manifest_json
               END AS manifest_json
        FROM items i
        WHERE INSTR(LOWER(i.title), ?1) > 0
           OR INSTR(LOWER(i.preview_text), ?1) > 0
           OR i.id IN (SELECT item_id FROM fts_hits)
           OR i.id IN (SELECT item_id FROM manifest_hits)
        ORDER BY i.pinned DESC, i.updated_at DESC";
    let mut stmt = conn.prepare(search_sql).expect("prepare eqp search");
    let search_plan: Vec<String> = stmt
        .query_map(rusqlite::params!["reconcile_job", "\"reconcile_job\""], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(
        search_plan
            .iter()
            .any(|detail| detail.contains("item_manifest_fts") && detail.contains("VIRTUAL TABLE INDEX")),
        "expected item_manifest_fts virtual table index in EXPLAIN QUERY PLAN, got: {search_plan:?}"
    );
    assert!(
        !search_plan
            .iter()
            .any(|detail| detail.contains("manifest_json")),
        "unexpected manifest_json scan in EXPLAIN QUERY PLAN: {search_plan:?}"
    );
}

#[test]
fn search_item_summaries_filters_by_query_and_kind_in_sql_with_ordering() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_file = tmp.path().join("sql_filter_summaries.db");
    let mut db = RelayDb::open_path(&db_file).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let code_item = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/shared_token_handler.rs\n```rust\npub const SHARED_TOKEN: &str = \"x\";\n```\n"
            .to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    let text_item = match ingest_text(
        &mut db,
        &mut ra,
        "Notes about shared_token_handler usage".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    let img_item = ingest_clipboard_image(&mut db, 2, 2, vec![128; 16], &settings).unwrap();
    db.set_pinned(&code_item.id, true).unwrap();

    // Empty query + kind filters
    let all = db.search_item_summaries("", Some("all")).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].id, code_item.id, "pinned item must come first");

    let archives = db.search_item_summaries("", Some("archive")).unwrap();
    assert_eq!(archives.len(), 1);
    assert_eq!(archives[0].id, code_item.id);

    let images = db.search_item_summaries("", Some("image")).unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].id, img_item.id);

    let pinned = db.search_item_summaries("", Some("pinned")).unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].id, code_item.id);

    // Non-empty query + kind filters
    let both = db
        .search_item_summaries("shared_token_handler", Some("all"))
        .unwrap();
    assert_eq!(
        both.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec![code_item.id.as_str(), text_item.id.as_str()]
    );

    let only_text = db
        .search_item_summaries("shared_token_handler", Some("text"))
        .unwrap();
    assert_eq!(only_text.len(), 1);
    assert_eq!(only_text[0].id, text_item.id);

    let only_archive = db
        .search_item_summaries("shared_token_handler", Some("archive"))
        .unwrap();
    assert_eq!(only_archive.len(), 1);
    assert_eq!(only_archive[0].id, code_item.id);

    let no_match = db
        .search_item_summaries("shared_token_handler", Some("image"))
        .unwrap();
    assert!(no_match.is_empty());
}

#[test]
fn blobs_stored_size_repairs_interrupted_zero_values_idempotently() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("interrupted_migration.db");

    let expected_stored_bytes = {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let settings = RelaySettings::default();
        let mut ra = ArchiveReassembler::default();
        let _ = ingest_text(
            &mut db,
            &mut ra,
            "Sample payload to verify interrupted stored_size repair".to_string(),
            &settings,
        )
        .expect("ingest text");
        let _ = ingest_clipboard_image(&mut db, 4, 4, vec![0xAB; 64], &settings)
            .expect("ingest image");
        let bytes = db.stats().expect("stats").total_stored_bytes;
        assert!(bytes > 0);
        db.prepare_clean_close();
        bytes
    };

    // Simulate an interrupted migration where the stored_size column already exists
    // but historical non-empty blobs still have stored_size = 0.
    {
        let raw_conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        raw_conn
            .execute("UPDATE blobs SET stored_size = 0", [])
            .expect("zero stored_size");
    }

    let db = RelayDb::open_path(&db_path).expect("reopen with idempotent repair");
    let repaired_stats = db.stats().expect("repaired stats");
    assert_eq!(repaired_stats.total_stored_bytes, expected_stored_bytes);
}

#[test]
fn manifest_fts_batched_backfill_handles_multiple_batches_and_malformed_json() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("batched_manifest_backfill.db");

    let mut target_id = String::new();
    let total_archives = 140usize;
    {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        for i in 0..total_archives {
            let path = if i == 135 {
                "services/batch_tail/src/unique_tail_marker.rs".to_string()
            } else {
                format!("packages/batch_{i:03}/src/mod_{i:03}.rs")
            };
            let item = db
                .insert_item(relay_core::storage::NewItemInput {
                    kind: ItemKind::Archive,
                    title: format!("batch_archive_{i:03}.zip"),
                    mime: "application/zip".to_string(),
                    raw_bytes: format!("zip-placeholder-{i:03}").into_bytes(),
                    file_count: 1,
                    media_count: 0,
                    estimated_tokens: 10,
                    preview_text: format!("Archive {i}"),
                    thumb_png: None,
                    manifest: vec![relay_core::protocol::ArchiveEntryMeta {
                        path,
                        size: 128,
                        is_binary: false,
                        is_media: false,
                        is_sensitive: false,
                        mime: "text/x-rust".to_string(),
                        language: "rust".to_string(),
                        estimated_tokens: 32,
                        secret_match_count: 0,
                        secret_rules: Vec::new(),
                    }],
                    unchecked_paths: vec![],
                })
                .expect("insert archive");
            if i == 135 {
                target_id = item.id;
            }
        }
        db.prepare_clean_close();
    }

    // Clear item_manifest_fts and inject a malformed manifest_json row to confirm
    // cursor-based batching advances cleanly across multiple 64-row batches without looping.
    {
        let raw_conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        raw_conn
            .execute("DELETE FROM item_manifest_fts", [])
            .expect("clear manifest fts");
        raw_conn
            .execute(
                "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json, unchecked_json, estimated_tokens)
                 VALUES ('bad-manifest-row', 'archive', 'broken.zip', 'application/zip', 4, 0, 0, 0, 1, 1, 'broken', NULL, 'deadbeef', 'not-valid-json', '[]', 0)",
                [],
            )
            .expect("insert malformed manifest row");
    }

    let db = RelayDb::open_path(&db_path).expect("reopen with batched backfill");
    let hits = db
        .search_item_ids("unique_tail_marker.rs")
        .expect("search tail batch item");
    assert_eq!(hits, vec![target_id]);

    let raw_conn = rusqlite::Connection::open(&db_path).expect("verify fts count");
    let fts_count: i64 = raw_conn
        .query_row("SELECT COUNT(*) FROM item_manifest_fts", [], |r| r.get(0))
        .expect("count fts rows");
    assert_eq!(fts_count as usize, total_archives);
}

#[test]
fn list_item_summaries_exposes_plain_text_secret_excluded_without_loading_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("summary_secret_flag.db");
    let mut db = RelayDb::open_path(&db_path).unwrap();
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();

    let secret_text = match ingest_text(
        &mut db,
        &mut ra,
        format!("API_KEY={aws_key}\n"),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored secret text"),
    };
    let clean_text = match ingest_text(
        &mut db,
        &mut ra,
        "ordinary safe note\n".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored clean text"),
    };
    let archive_with_secret = match ingest_text(
        &mut db,
        &mut ra,
        format!("File: .env\n```dotenv\nAWS_KEY={aws_key}\n```\n\nFile: src/app.rs\n```rust\nfn ok() {{}}\n```\n"),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored archive"),
    };
    let allow_settings = RelaySettings {
        exclude_sensitive_by_default: false,
        ..Default::default()
    };
    let unexcluded_secret_text = match ingest_text(
        &mut db,
        &mut ra,
        format!("ALLOW_KEY={aws_key}\n"),
        &allow_settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored unexcluded secret text"),
    };

    // From<RelayItemMeta> / From<&RelayItemMeta> must agree with SQL summary query
    assert!(relay_core::storage::RelayItemSummary::from(&secret_text).plain_text_secret_excluded);
    assert!(!relay_core::storage::RelayItemSummary::from(&clean_text).plain_text_secret_excluded);
    assert!(
        !relay_core::storage::RelayItemSummary::from(&archive_with_secret)
            .plain_text_secret_excluded
    );
    assert!(
        !relay_core::storage::RelayItemSummary::from(&unexcluded_secret_text)
            .plain_text_secret_excluded
    );

    let summaries = db.list_item_summaries().unwrap();
    let by_id = |id: &str| {
        summaries
            .iter()
            .find(|s| s.id == id)
            .expect("summary present")
    };
    assert!(by_id(&secret_text.id).plain_text_secret_excluded);
    assert!(!by_id(&clean_text.id).plain_text_secret_excluded);
    assert!(!by_id(&archive_with_secret.id).plain_text_secret_excluded);
    assert!(!by_id(&unexcluded_secret_text.id).plain_text_secret_excluded);

    // Also verify read-only reader path
    db.prepare_clean_close();
    drop(db);
    let ro_summaries =
        RelayDb::with_read_only_retry(&db_path, |ro| ro.list_item_summaries()).unwrap();
    assert!(
        ro_summaries
            .iter()
            .find(|s| s.id == secret_text.id)
            .unwrap()
            .plain_text_secret_excluded
    );
}

#[test]
fn list_item_summaries_handles_malformed_unchecked_json_and_legacy_missing_column() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Edge-case / malformed unchecked_json values must match map_meta_row + is_plain_text_excluded
    let edge_db_path = tmp.path().join("edge_unchecked_json.db");
    {
        let conn = rusqlite::Connection::open(&edge_db_path).expect("create edge db");
        conn.execute_batch(
            "
            CREATE TABLE blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]',
                unchecked_json TEXT
            );
            ",
        )
        .expect("init edge schema");

        let sha = sha256_hex(b"hello");
        conn.execute(
            "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, 'none', 5, ?2)",
            rusqlite::params![&sha, b"hello".as_slice()],
        )
        .unwrap();

        let cases: &[(&str, Option<&str>, bool)] = &[
            ("txt-null", None, false),
            ("txt-empty", Some(""), false),
            ("txt-spaces-arr", Some(" [ ] \n"), false),
            ("txt-json-null", Some("null"), false),
            ("txt-json-obj", Some("{}"), false),
            ("txt-json-nums", Some("[123]"), false),
            ("txt-invalid-json", Some("{broken"), false),
            ("txt-valid-secret", Some("[\"clipboard.txt\"]"), true),
        ];
        for (i, (id, unchecked, _)) in cases.iter().enumerate() {
            conn.execute(
                "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json, unchecked_json)
                 VALUES (?1, 'text', ?1, 'text/plain', 5, 1, 0, 0, ?2, ?2, 'hello', NULL, ?3, '[]', ?4)",
                rusqlite::params![id, 1000 + i as i64, &sha, unchecked],
            )
            .unwrap();
        }
    }

    let ro = RelayDb::open_read_only(&edge_db_path).expect("open edge db read-only");
    let summaries = ro.list_item_summaries().expect("list summaries");
    for (id, expected) in [
        ("txt-null", false),
        ("txt-empty", false),
        ("txt-spaces-arr", false),
        ("txt-json-null", false),
        ("txt-json-obj", false),
        ("txt-json-nums", false),
        ("txt-invalid-json", false),
        ("txt-valid-secret", true),
    ] {
        let s = summaries.iter().find(|x| x.id == id).expect("summary found");
        assert_eq!(
            s.plain_text_secret_excluded, expected,
            "summary plain_text_secret_excluded mismatch for {id}"
        );
        let meta = ro.get_item_meta(id).expect("get_item_meta").expect("meta exists");
        assert_eq!(
            relay_core::storage::RelayItemSummary::from(&meta).plain_text_secret_excluded,
            expected,
            "From<&RelayItemMeta> mismatch for {id}"
        );
    }

    // 2. Ultra-legacy DB missing both unchecked_json and estimated_tokens columns must open read-only cleanly
    let legacy_db_path = tmp.path().join("legacy_no_unchecked_col.db");
    {
        let conn = rusqlite::Connection::open(&legacy_db_path).expect("create legacy db");
        conn.execute_batch(
            "
            CREATE TABLE blobs (
                sha256 TEXT PRIMARY KEY,
                compression TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                data BLOB NOT NULL
            );
            CREATE TABLE items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                mime TEXT NOT NULL,
                raw_size INTEGER NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                media_count INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                preview_text TEXT NOT NULL DEFAULT '',
                thumb_png BLOB,
                blob_sha256 TEXT NOT NULL,
                manifest_json TEXT NOT NULL DEFAULT '[]'
            );
            ",
        )
        .expect("init ultra-legacy schema");

        let sha = sha256_hex(b"legacy");
        conn.execute(
            "INSERT INTO blobs(sha256, compression, raw_size, data) VALUES (?1, 'none', 6, ?2)",
            rusqlite::params![&sha, b"legacy".as_slice()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO items(id, kind, title, mime, raw_size, file_count, media_count, pinned, created_at, updated_at, preview_text, thumb_png, blob_sha256, manifest_json)
             VALUES ('legacy-1', 'text', 'legacy note', 'text/plain', 6, 1, 0, 0, 1000, 1000, 'legacy', NULL, ?1, '[]')",
            rusqlite::params![&sha],
        )
        .unwrap();
    }

    let legacy_ro = RelayDb::open_read_only(&legacy_db_path).expect("open ultra-legacy read-only");
    let legacy_summaries = legacy_ro
        .list_item_summaries()
        .expect("list_item_summaries on ultra-legacy db");
    assert_eq!(legacy_summaries.len(), 1);
    assert!(!legacy_summaries[0].plain_text_secret_excluded);
    let legacy_meta = legacy_ro
        .get_item_meta("legacy-1")
        .expect("get_item_meta on ultra-legacy db")
        .expect("legacy item exists");
    assert!(legacy_meta.unchecked_paths.is_empty());
    let legacy_list = legacy_ro
        .list_items()
        .expect("list_items on ultra-legacy db");
    assert_eq!(legacy_list.len(), 1);
}

#[test]
fn search_item_summaries_paginated_applies_sql_limit_offset_and_kind_filters() {
    use relay_core::storage::NewItemInput;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("paginated.db");
    let mut db = RelayDb::open_path(&db_path).unwrap();

    // Insert 15 items across different kinds; pin item 3 and item 10
    let mut expected_all_ids = Vec::new();
    for i in 0..15usize {
        let kind = match i % 3 {
            0 => ItemKind::Text,
            1 => ItemKind::Archive,
            _ => ItemKind::Image,
        };
        let title = format!("alpha_record_{i:02}");
        let body = format!("body for alpha_record_{i:02}").into_bytes();
        let inserted = db
            .insert_item(NewItemInput {
                kind,
                title,
                mime: "text/plain".to_string(),
                raw_bytes: body,
                file_count: 1,
                media_count: usize::from(kind == ItemKind::Image),
                preview_text: format!("preview alpha_record_{i:02}"),
                thumb_png: None,
                manifest: vec![],
                unchecked_paths: vec![],
                estimated_tokens: 10,
            })
            .unwrap();
        if i == 3 || i == 10 {
            db.set_pinned(&inserted.id, true).unwrap();
        }
        expected_all_ids.push(inserted.id);
    }

    let full_all = db.search_item_summaries("", Some("all")).unwrap();
    assert_eq!(full_all.len(), 15);
    let full_all_ids: Vec<&str> = full_all.iter().map(|i| i.id.as_str()).collect();

    // Empty query paginated in 4-item pages matches exact full-scan order
    let mut paged_ids = Vec::new();
    for offset in (0..15).step_by(4) {
        let page = db
            .search_item_summaries_paginated("", Some("all"), offset, Some(4))
            .unwrap();
        assert_eq!(page.total_matched, 15);
        assert!(page.items.len() <= 4);
        for it in page.items {
            paged_ids.push(it.id);
        }
    }
    let paged_refs: Vec<&str> = paged_ids.iter().map(String::as_str).collect();
    assert_eq!(paged_refs, full_all_ids);

    // Out-of-bounds offset returns empty items with exact total_matched
    let oob = db
        .search_item_summaries_paginated("", Some("all"), 50, Some(10))
        .unwrap();
    assert_eq!(oob.total_matched, 15);
    assert!(oob.items.is_empty());

    // Empty query with kind filter ("pinned")
    let pinned_page = db
        .search_item_summaries_paginated("", Some("pinned"), 0, Some(1))
        .unwrap();
    assert_eq!(pinned_page.total_matched, 2);
    assert_eq!(pinned_page.items.len(), 1);
    assert!(pinned_page.items[0].pinned);

    // Non-empty query combined with kind filter ("archive")
    let full_archive_search = db
        .search_item_summaries("alpha_record", Some("archive"))
        .unwrap();
    assert_eq!(full_archive_search.len(), 5);
    let page1 = db
        .search_item_summaries_paginated("alpha_record", Some("archive"), 0, Some(2))
        .unwrap();
    let page2 = db
        .search_item_summaries_paginated("alpha_record", Some("archive"), 2, Some(2))
        .unwrap();
    let page3 = db
        .search_item_summaries_paginated("alpha_record", Some("archive"), 4, Some(2))
        .unwrap();
    assert_eq!(page1.total_matched, 5);
    assert_eq!(page2.total_matched, 5);
    assert_eq!(page3.total_matched, 5);
    let combined: Vec<&str> = page1
        .items
        .iter()
        .chain(page2.items.iter())
        .chain(page3.items.iter())
        .map(|i| i.id.as_str())
        .collect();
    let expected: Vec<&str> = full_archive_search.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(combined, expected);
}

#[test]
fn search_item_summaries_paginated_is_deterministic_across_pages_for_same_millisecond_items() {
    use relay_core::storage::NewItemInput;
    use std::collections::HashSet;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("same_ms_paginated.db");
    let mut db = RelayDb::open_path(&db_path).unwrap();

    // Insert 520 items (> SQLITE_IN_CHUNK=500) so we also cover multi-chunk IN reassembly.
    let mut inserted_ids = Vec::with_capacity(520);
    for i in 0..520usize {
        let kind = if i % 2 == 0 {
            ItemKind::Text
        } else {
            ItemKind::Code
        };
        let inserted = db
            .insert_item(NewItemInput {
                kind,
                title: format!("tie_needle_{i:04}"),
                mime: "text/plain".to_string(),
                raw_bytes: format!("same-ms payload tie_needle_{i:04}").into_bytes(),
                file_count: 1,
                media_count: 0,
                preview_text: format!("preview tie_needle_{i:04}"),
                thumb_png: None,
                manifest: vec![],
                unchecked_paths: vec![],
                estimated_tokens: 8,
            })
            .unwrap();
        if i == 10 || i == 250 || i == 510 {
            db.set_pinned(&inserted.id, true).unwrap();
        }
        inserted_ids.push(inserted.id);
    }

    // Force every row to share the exact same millisecond updated_at timestamp.
    {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        raw_conn
            .execute("UPDATE items SET updated_at = 1700000000000", [])
            .unwrap();
    }

    // Expected deterministic order: pinned items (rowid DESC: 510, 250, 10), then unpinned (rowid DESC).
    let expected_order: Vec<String> = [510usize, 250, 10]
        .into_iter()
        .map(|idx| inserted_ids[idx].clone())
        .chain(
            (0..520usize)
                .rev()
                .filter(|&idx| idx != 10 && idx != 250 && idx != 510)
                .map(|idx| inserted_ids[idx].clone()),
        )
        .collect();

    // 1. Empty query paginated in 37-item pages: zero duplicates, zero missing, exact order.
    let mut empty_paged_ids = Vec::with_capacity(520);
    for offset in (0..520).step_by(37) {
        let page = db
            .search_item_summaries_paginated("", Some("all"), offset, Some(37))
            .unwrap();
        assert_eq!(page.total_matched, 520);
        for item in page.items {
            empty_paged_ids.push(item.id);
        }
    }
    assert_eq!(empty_paged_ids.len(), 520);
    assert_eq!(
        empty_paged_ids.iter().collect::<HashSet<_>>().len(),
        520,
        "empty-query pagination must not duplicate or drop same-ms items"
    );
    assert_eq!(empty_paged_ids, expected_order);

    // 2. Non-empty FTS search paginated in 53-item pages: exact order, zero duplicates/drops.
    let mut search_paged_ids = Vec::with_capacity(520);
    for offset in (0..520).step_by(53) {
        let page = db
            .search_item_summaries_paginated("tie_needle", Some("all"), offset, Some(53))
            .unwrap();
        assert_eq!(page.total_matched, 520);
        for item in page.items {
            search_paged_ids.push(item.id);
        }
    }
    assert_eq!(search_paged_ids, expected_order);

    // 3. Single multi-chunk (>500) page lookup preserves exact page_ids / rowid DESC order.
    let all_in_one_page = db
        .search_item_summaries_paginated("tie_needle", Some("all"), 0, Some(600))
        .unwrap();
    assert_eq!(all_in_one_page.total_matched, 520);
    let multi_chunk_ids: Vec<String> = all_in_one_page.items.into_iter().map(|i| i.id).collect();
    assert_eq!(multi_chunk_ids, expected_order);

    // 4. Full search_item_summaries matches paginated order identically.
    let full_search_ids: Vec<String> = db
        .search_item_summaries("tie_needle", Some("all"))
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(full_search_ids, expected_order);
}

#[test]
fn verifies_cross_repo_blockclip_golden_vectors() {
    #[derive(serde::Deserialize)]
    struct ProducerInput {
        #[serde(rename = "relativePath")]
        relative_path: String,
        #[serde(rename = "isBinary")]
        is_binary: bool,
        language: Option<String>,
        #[serde(rename = "lineRange")]
        line_range: Option<String>,
        content: Option<String>,
    }

    #[derive(serde::Deserialize)]
    struct ExpectedFile {
        #[serde(rename = "relativePath")]
        relative_path: String,
        language: String,
        #[serde(rename = "isBinary")]
        is_binary: bool,
        #[serde(rename = "snippetCount")]
        snippet_count: usize,
        #[serde(rename = "isSensitive")]
        is_sensitive: bool,
        content: String,
    }

    #[derive(serde::Deserialize)]
    struct BlockClipVectorCase {
        name: String,
        #[serde(rename = "producerInputs")]
        producer_inputs: Option<Vec<ProducerInput>>,
        #[serde(rename = "blockClipText")]
        block_clip_text: String,
        #[serde(rename = "expectedRustEmpty", default)]
        expected_rust_empty: bool,
        #[serde(rename = "expectedFiles")]
        expected_files: Vec<ExpectedFile>,
    }

    #[derive(serde::Deserialize)]
    struct SensitivePathCase {
        path: String,
        #[serde(rename = "blockClipExpected")]
        block_clip_expected: bool,
        #[serde(rename = "clipRelayExpected")]
        clip_relay_expected: bool,
        #[serde(rename = "policyNote")]
        policy_note: String,
    }

    #[derive(serde::Deserialize)]
    struct BlockClipVectorFile {
        #[serde(rename = "schemaVersion")]
        schema_version: u32,
        #[serde(rename = "checksumAlgorithm")]
        checksum_algorithm: String,
        checksum: String,
        cases: Vec<BlockClipVectorCase>,
        #[serde(rename = "sensitivePathCases")]
        sensitive_path_cases: Vec<SensitivePathCase>,
    }

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vec_path = manifest_dir.join("../../../protocol/vectors/blockclip-vectors.json");
    let raw = std::fs::read_to_string(&vec_path).expect("read blockclip-vectors.json");
    let doc: BlockClipVectorFile =
        serde_json::from_str(&raw).expect("parse blockclip-vectors.json");

    assert_eq!(doc.schema_version, 1);
    assert_eq!(doc.checksum_algorithm, "sha256-canonical-v1");
    assert!(doc.cases.len() >= 7);
    assert!(doc.sensitive_path_cases.len() >= 10);

    // Verify canonical SHA-256 checksum
    let mut canonical = format!("schemaVersion={}\n", doc.schema_version);
    for c in &doc.cases {
        canonical.push_str("CASE\n");
        canonical.push_str(&format!("name={}\n", c.name));
        match &c.producer_inputs {
            None => canonical.push_str("producerInputs=none\n"),
            Some(inputs) => {
                canonical.push_str(&format!("producerInputs={}\n", inputs.len()));
                for inp in inputs {
                    canonical.push_str(&format!(
                        "INPUT\0{}\0{}\0{}\0{}\0{}\n",
                        inp.relative_path,
                        inp.is_binary,
                        inp.language.as_deref().unwrap_or(""),
                        inp.line_range.as_deref().unwrap_or(""),
                        inp.content.as_deref().unwrap_or(""),
                    ));
                }
            }
        }
        canonical.push_str(&format!("blockClipText={}\n", c.block_clip_text));
        canonical.push_str(&format!("expectedRustEmpty={}\n", c.expected_rust_empty));
        canonical.push_str(&format!("expectedFiles={}\n", c.expected_files.len()));
        for ef in &c.expected_files {
            canonical.push_str(&format!(
                "FILE\0{}\0{}\0{}\0{}\0{}\0{}\n",
                ef.relative_path,
                ef.is_binary,
                ef.language,
                ef.snippet_count,
                ef.is_sensitive,
                ef.content,
            ));
        }
    }
    for sp in &doc.sensitive_path_cases {
        canonical.push_str(&format!(
            "SENSITIVE\0{}\0{}\0{}\n",
            sp.path, sp.block_clip_expected, sp.clip_relay_expected
        ));
    }
    assert_eq!(
        sha256_hex(canonical.as_bytes()),
        doc.checksum,
        "blockclip-vectors.json canonical checksum mismatch"
    );

    // Verify parse_blockclip_text parity for every golden case
    for tc in &doc.cases {
        let parsed = parse_blockclip_text(&tc.block_clip_text);
        if tc.expected_rust_empty {
            assert!(
                parsed.is_empty(),
                "expected Rust prose guard to reject {}",
                tc.name
            );
            continue;
        }
        assert_eq!(
            parsed.len(),
            tc.expected_files.len(),
            "parsed file count mismatch for {}",
            tc.name
        );
        for (idx, (actual, expected)) in parsed.iter().zip(tc.expected_files.iter()).enumerate() {
            assert_eq!(
                actual.relative_path, expected.relative_path,
                "relative_path mismatch in {}[{}]",
                tc.name, idx
            );
            let actual_text = String::from_utf8(actual.bytes.clone())
                .unwrap_or_else(|e| panic!("non-UTF8 output in {}[{}]: {e}", tc.name, idx));
            assert_eq!(
                actual_text, expected.content,
                "content mismatch in {}[{}]",
                tc.name, idx
            );
            assert_eq!(
                is_sensitive_path(&actual.relative_path),
                expected.is_sensitive,
                "is_sensitive mismatch in {}[{}]",
                tc.name, idx
            );
        }
    }

    // Verify sensitive-path policy cases
    for sp in &doc.sensitive_path_cases {
        assert_eq!(
            is_sensitive_path(&sp.path),
            sp.clip_relay_expected,
            "is_sensitive_path({}) mismatch ({})",
            sp.path,
            sp.policy_note
        );
    }
}

#[test]
fn guards_against_unfenced_bare_file_lines_empty_file_headers_and_colon_line_ranges() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut db = RelayDb::open_path(&tmp.path().join("bare_file_guard.db")).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    // 1. Single-line bare `File:` without any code fence must NOT be swallowed as a BlockClip ZIP
    let single_line = "File: report.pdf";
    assert!(
        parse_blockclip_text(single_line).is_empty(),
        "single-line bare File: must not parse as BlockClip"
    );
    let stored_single = match ingest_text(&mut db, &mut ra, single_line.to_string(), &settings)
        .expect("ingest single line")
    {
        TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored plain text item"),
    };
    assert_eq!(stored_single.kind, relay_core::storage::ItemKind::Text);
    assert_eq!(
        db.get_item_bytes(&stored_single.id).expect("read single bytes"),
        single_line.as_bytes()
    );

    // 2. Multi-line troubleshooting log (~300 chars) + multiple bare `File:` lines must stay plain text
    let prose_prefix = "排查记录：今天在排查构建失败问题时，发现本地缓存和增量编译结果不一致，怀疑是路径大小写或符号链接导致文件指纹漂移。以下两个文件在日志中被频繁提及，先记录下来方便后续比对与复现。".repeat(3);
    assert!(prose_prefix.chars().count() >= 250 && prose_prefix.chars().count() <= 1200);
    let plain_log = format!("{prose_prefix}\nFile: src/a.ts\nFile: src/b.ts\n");
    assert!(
        parse_blockclip_text(&plain_log).is_empty(),
        "plain troubleshooting log with multiple bare File: lines must not parse as BlockClip"
    );
    let stored_log = match ingest_text(&mut db, &mut ra, plain_log.clone(), &settings)
        .expect("ingest plain log")
    {
        TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored plain text item"),
    };
    assert_eq!(stored_log.kind, relay_core::storage::ItemKind::Text);
    assert_eq!(
        db.get_item_bytes(&stored_log.id).expect("read log bytes"),
        plain_log.as_bytes()
    );

    // 3. Explicit binary placeholders or unclosed fence without any real closed code fence must return empty
    let only_binary_placeholders =
        "File: assets/logo.png\n[binary file omitted]\n---\nFile: docs/manual.pdf\n";
    assert!(parse_blockclip_text(only_binary_placeholders).is_empty());

    let unclosed_fence = "File: src/unclosed.ts\n```ts\nexport const x = 1\n";
    assert!(parse_blockclip_text(unclosed_fence).is_empty());

    // 4. Empty-path `File:   ` must NOT flush the previous pending file as a binary placeholder
    let empty_header_between =
        "File: src/pending.ts\nFile:   \nFile: src/real.ts\n```ts\nexport const ok = true\n```\n";
    let parsed_after_empty = parse_blockclip_text(empty_header_between);
    assert_eq!(parsed_after_empty.len(), 1);
    assert_eq!(parsed_after_empty[0].relative_path, "src/real.ts");
    assert_eq!(
        String::from_utf8(parsed_after_empty[0].bytes.clone()).unwrap(),
        "export const ok = true"
    );

    // 5. `split_path_and_line_range` charset parity: reject `:` and non-digit ranges, keep valid `[\d\s,-]+`
    let colon_range = "File: src/sample.ts (lines 10:20)\n```ts\nexport const a = 1\n```\n";
    let parsed_colon = parse_blockclip_text(colon_range);
    assert_eq!(parsed_colon.len(), 1);
    assert_eq!(parsed_colon[0].relative_path, "src/sample.ts (lines 10_20)");
    assert_eq!(
        String::from_utf8(parsed_colon[0].bytes.clone()).unwrap(),
        "export const a = 1"
    );

    let non_digit_range = "File: src/sample.ts (lines ---)\n```ts\nexport const b = 2\n```\n";
    let parsed_non_digit = parse_blockclip_text(non_digit_range);
    assert_eq!(parsed_non_digit.len(), 1);
    assert_eq!(parsed_non_digit[0].relative_path, "src/sample.ts (lines ---)");
    assert_eq!(
        String::from_utf8(parsed_non_digit[0].bytes.clone()).unwrap(),
        "export const b = 2"
    );

    let valid_range = "File: src/sample.ts (lines 1, 3-5)\n```ts\nexport const c = 3\n```\n";
    let parsed_valid = parse_blockclip_text(valid_range);
    assert_eq!(parsed_valid.len(), 1);
    assert_eq!(parsed_valid[0].relative_path, "src/sample.ts");
    assert_eq!(
        String::from_utf8(parsed_valid[0].bytes.clone()).unwrap(),
        "// ==================== Snippet (lines 1, 3-5) ====================\nexport const c = 3"
    );
}

#[test]
fn combo_export_streams_raw_zip_with_unchecked_collisions_redaction_and_cancel() {
    use relay_core::ingest::{
        build_raw_export_from_loaded, build_raw_export_from_loaded_with_cancel,
        redact_loaded_item_with_options, LoadedRelayItem,
    };
    use relay_core::protocol::ArchiveEntryMeta;
    use relay_core::storage::RelayItemMeta;
    use std::collections::HashMap;
    use std::io::{Cursor, Read, Write};
    use std::sync::atomic::AtomicBool;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipArchive, ZipWriter};

    let png = sample_png_bytes();

    // Archive 1: contains src/main.rs (duplicated inside the same zip), src/skip_me.rs (unchecked),
    // and assets/logo.png (media).
    let mut cur1 = Cursor::new(Vec::<u8>::new());
    {
        let mut w = ZipWriter::new(&mut cur1);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        w.start_file("src/main.rs", opts).unwrap();
        w.write_all(b"fn main() { println!(\"from archive 1\"); }\n")
            .unwrap();
        // Duplicate normalized path within Archive 1 must be skipped by per-archive `seen` set
        w.start_file("./src/main.rs", opts).unwrap();
        w.write_all(b"fn main() { println!(\"duplicate inside archive 1\"); }\n")
            .unwrap();
        w.start_file("src/skip_me.rs", opts).unwrap();
        w.write_all(b"const EXCLUDED_FROM_A1: &str = \"skip\";\n")
            .unwrap();
        w.start_file("assets/logo.png", SimpleFileOptions::default().compression_method(CompressionMethod::Stored))
            .unwrap();
        w.write_all(&png).unwrap();
        w.finish().unwrap();
    }
    let zip1 = cur1.into_inner();
    let arch1 = LoadedRelayItem {
        meta: RelayItemMeta {
            id: "combo-a1".to_string(),
            kind: ItemKind::Code,
            title: "arch1.zip".to_string(),
            mime: "application/zip".to_string(),
            raw_size: zip1.len(),
            file_count: 3,
            media_count: 1,
            estimated_tokens: 20,
            preview_text: String::new(),
            thumb_png: None,
            blob_sha256: String::new(),
            pinned: false,
            created_at: 1,
            updated_at: 1,
            manifest: vec![
                ArchiveEntryMeta {
                    path: "src/main.rs".to_string(),
                    size: 41,
                    is_binary: false,
                    is_media: false,
                    is_sensitive: false,
                    mime: "text/plain".to_string(),
                    language: "rust".to_string(),
                    estimated_tokens: 10,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                },
                ArchiveEntryMeta {
                    path: "src/skip_me.rs".to_string(),
                    size: 39,
                    is_binary: false,
                    is_media: false,
                    is_sensitive: false,
                    mime: "text/plain".to_string(),
                    language: "rust".to_string(),
                    estimated_tokens: 10,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                },
                ArchiveEntryMeta {
                    path: "assets/logo.png".to_string(),
                    size: png.len(),
                    is_binary: true,
                    is_media: true,
                    is_sensitive: false,
                    mime: "image/png".to_string(),
                    language: "binary".to_string(),
                    estimated_tokens: 0,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                },
            ],
            unchecked_paths: vec!["src/skip_me.rs".to_string()],
            tags: Vec::new(),
        },
        raw_bytes: zip1,
    };

    // Archive 2: collides on src/main.rs and assets/logo.png, keeps src/skip_me.rs (must NOT get _2
    // since Archive 1 skipped it), and contains a secret that will be pre-redacted before combo export.
    let aws_key = ["AKIA", "7W6V5U4T3S2R1Q0P"].concat();
    let secret_src = format!("pub const KEY: &str = \"{aws_key}\";\n");
    let mut cur2 = Cursor::new(Vec::<u8>::new());
    {
        let mut w = ZipWriter::new(&mut cur2);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        w.start_file("src/main.rs", opts).unwrap();
        w.write_all(b"fn main() { println!(\"from archive 2\"); }\n")
            .unwrap();
        w.start_file("src/skip_me.rs", opts).unwrap();
        w.write_all(b"const KEPT_FROM_A2: &str = \"kept\";\n")
            .unwrap();
        w.start_file("src/creds.rs", opts).unwrap();
        w.write_all(secret_src.as_bytes()).unwrap();
        w.start_file("assets/logo.png", SimpleFileOptions::default().compression_method(CompressionMethod::Stored))
            .unwrap();
        w.write_all(&png).unwrap();
        w.finish().unwrap();
    }
    let zip2 = cur2.into_inner();
    let arch2_raw = LoadedRelayItem {
        meta: RelayItemMeta {
            id: "combo-a2".to_string(),
            kind: ItemKind::Archive,
            title: "arch2.zip".to_string(),
            mime: "application/zip".to_string(),
            raw_size: zip2.len(),
            file_count: 4,
            media_count: 1,
            estimated_tokens: 40,
            preview_text: String::new(),
            thumb_png: None,
            blob_sha256: String::new(),
            pinned: false,
            created_at: 2,
            updated_at: 2,
            manifest: vec![
                ArchiveEntryMeta {
                    path: "src/main.rs".to_string(),
                    size: 41,
                    is_binary: false,
                    is_media: false,
                    is_sensitive: false,
                    mime: "text/plain".to_string(),
                    language: "rust".to_string(),
                    estimated_tokens: 10,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                },
                ArchiveEntryMeta {
                    path: "src/skip_me.rs".to_string(),
                    size: 35,
                    is_binary: false,
                    is_media: false,
                    is_sensitive: false,
                    mime: "text/plain".to_string(),
                    language: "rust".to_string(),
                    estimated_tokens: 10,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                },
                ArchiveEntryMeta {
                    path: "src/creds.rs".to_string(),
                    size: secret_src.len(),
                    is_binary: false,
                    is_media: false,
                    is_sensitive: true,
                    mime: "text/plain".to_string(),
                    language: "rust".to_string(),
                    estimated_tokens: 10,
                    secret_match_count: 1,
                    secret_rules: vec!["AWS_ACCESS_KEY".to_string()],
                },
                ArchiveEntryMeta {
                    path: "assets/logo.png".to_string(),
                    size: png.len(),
                    is_binary: true,
                    is_media: true,
                    is_sensitive: false,
                    mime: "image/png".to_string(),
                    language: "binary".to_string(),
                    estimated_tokens: 0,
                    secret_match_count: 0,
                    secret_rules: Vec::new(),
                },
            ],
            unchecked_paths: vec!["src/creds.rs".to_string()],
            tags: Vec::new(),
        },
        raw_bytes: zip2,
    };

    let (arch2_redacted, redacted_count) =
        redact_loaded_item_with_options(&arch2_raw, true, None).expect("pre-redact arch2");
    assert_eq!(redacted_count, 1);

    let img_item = LoadedRelayItem {
        meta: RelayItemMeta {
            id: "combo-img".to_string(),
            kind: ItemKind::Image,
            title: "shot.png".to_string(),
            mime: "image/png".to_string(),
            raw_size: png.len(),
            file_count: 1,
            media_count: 1,
            estimated_tokens: 0,
            preview_text: String::new(),
            thumb_png: None,
            blob_sha256: String::new(),
            pinned: false,
            created_at: 3,
            updated_at: 3,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
            tags: Vec::new(),
        },
        raw_bytes: png.clone(),
    };

    let text_item = LoadedRelayItem {
        meta: RelayItemMeta {
            id: "combo-txt".to_string(),
            kind: ItemKind::Text,
            title: "release note".to_string(),
            mime: "text/plain".to_string(),
            raw_size: 11,
            file_count: 1,
            media_count: 0,
            estimated_tokens: 3,
            preview_text: String::new(),
            thumb_png: None,
            blob_sha256: String::new(),
            pinned: false,
            created_at: 4,
            updated_at: 4,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
            tags: Vec::new(),
        },
        raw_bytes: b"combo notes".to_vec(),
    };

    // 1. Cancellation flag must short-circuit immediately
    let cancel_flag = AtomicBool::new(true);
    let cancel_err = build_raw_export_from_loaded_with_cancel(
        vec![
            LoadedRelayItem {
                meta: arch1.meta.clone(),
                raw_bytes: arch1.raw_bytes.clone(),
            },
            LoadedRelayItem {
                meta: arch2_redacted.meta.clone(),
                raw_bytes: arch2_redacted.raw_bytes.clone(),
            },
        ],
        64,
        Some(&cancel_flag),
    )
    .unwrap_err();
    assert_eq!(cancel_err, "export cancelled");

    // 2. All-unchecked multi-archive combo returns the exact empty-selection error
    let mut all_unchecked_a1 = arch1.meta.clone();
    all_unchecked_a1.unchecked_paths = all_unchecked_a1
        .manifest
        .iter()
        .map(|m| m.path.clone())
        .collect();
    let mut all_unchecked_a2 = arch2_redacted.meta.clone();
    all_unchecked_a2.unchecked_paths = all_unchecked_a2
        .manifest
        .iter()
        .map(|m| m.path.clone())
        .collect();
    let empty_err = build_raw_export_from_loaded(
        vec![
            LoadedRelayItem {
                meta: all_unchecked_a1,
                raw_bytes: arch1.raw_bytes.clone(),
            },
            LoadedRelayItem {
                meta: all_unchecked_a2,
                raw_bytes: arch2_redacted.raw_bytes.clone(),
            },
        ],
        64,
    )
    .unwrap_err();
    assert_eq!(empty_err, "当前没有勾选任何可导出的文件");

    // 3. Full combo export: Arch1 (2 kept: main.rs, logo.png) + Arch2 (4 kept: main_2.rs, skip_me.rs,
    // creds.rs redacted, logo_2.png) + Image (attachments/shot.png) + Text (notes/release_note.txt)
    let payload = build_raw_export_from_loaded(
        vec![arch1, arch2_redacted, img_item, text_item],
        64,
    )
    .expect("combo export should succeed");
    assert!(!payload.is_plain_text);
    assert_eq!(payload.file_count, 8);
    assert_eq!(payload.media_count, 3);

    let mut out_zip = ZipArchive::new(Cursor::new(&payload.raw_bytes)).expect("valid combo zip");
    assert_eq!(out_zip.len(), 8);
    let mut entries: HashMap<String, Vec<u8>> = HashMap::new();
    for i in 0..out_zip.len() {
        let mut f = out_zip.by_index(i).unwrap();
        let mut data = Vec::new();
        f.read_to_end(&mut data).unwrap();
        entries.insert(f.name().to_string(), data);
    }

    assert_eq!(
        std::str::from_utf8(entries.get("src/main.rs").unwrap()).unwrap(),
        "fn main() { println!(\"from archive 1\"); }\n"
    );
    assert_eq!(
        std::str::from_utf8(entries.get("src/main_2.rs").unwrap()).unwrap(),
        "fn main() { println!(\"from archive 2\"); }\n"
    );
    assert_eq!(
        std::str::from_utf8(entries.get("src/skip_me.rs").unwrap()).unwrap(),
        "const KEPT_FROM_A2: &str = \"kept\";\n"
    );
    let creds = std::str::from_utf8(entries.get("src/creds.rs").unwrap()).unwrap();
    assert!(creds.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!creds.contains(&aws_key));
    assert_eq!(entries.get("assets/logo.png").unwrap(), &png);
    assert_eq!(entries.get("assets/logo_2.png").unwrap(), &png);
    assert_eq!(entries.get("attachments/shot.png").unwrap(), &png);
    assert_eq!(
        entries.get("notes/release_note.txt").unwrap().as_slice(),
        b"combo notes"
    );
}

#[test]
fn combo_export_handles_compressible_archive_above_128mb_extract_cap() {
    use relay_core::ingest::{build_raw_export_from_loaded, LoadedRelayItem};
    use relay_core::protocol::ArchiveEntryMeta;
    use relay_core::storage::RelayItemMeta;
    use std::io::{Cursor, Read, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipArchive, ZipWriter};

    // 135 MiB of zeros exceeds DEFAULT_MAX_EXTRACT_BYTES (128 MiB) but compresses to ~135 KiB.
    let large_size: usize = 135 * 1024 * 1024;
    let zero_chunk = vec![0u8; 1024 * 1024];
    let mut cursor = Cursor::new(Vec::<u8>::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file("assets/big_zeros.bin", opts).unwrap();
        for _ in 0..(large_size / zero_chunk.len()) {
            writer.write_all(&zero_chunk).unwrap();
        }
        writer.finish().unwrap();
    }
    let large_zip = cursor.into_inner();
    assert!(
        large_zip.len() < 2 * 1024 * 1024,
        "compressed fixture should stay compact, got {} bytes",
        large_zip.len()
    );

    let large_arch = LoadedRelayItem {
        meta: RelayItemMeta {
            id: "combo-large-135mb".to_string(),
            kind: ItemKind::Archive,
            title: "large.zip".to_string(),
            mime: "application/zip".to_string(),
            raw_size: large_zip.len(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 0,
            preview_text: String::new(),
            thumb_png: None,
            blob_sha256: String::new(),
            pinned: false,
            created_at: 1,
            updated_at: 1,
            manifest: vec![ArchiveEntryMeta {
                path: "assets/big_zeros.bin".to_string(),
                size: large_size,
                is_binary: true,
                is_media: false,
                is_sensitive: false,
                mime: "application/octet-stream".to_string(),
                language: "binary".to_string(),
                estimated_tokens: 0,
                secret_match_count: 0,
                secret_rules: Vec::new(),
            }],
            unchecked_paths: Vec::new(),
            tags: Vec::new(),
        },
        raw_bytes: large_zip,
    };

    let png = sample_png_bytes();
    let img_item = LoadedRelayItem {
        meta: RelayItemMeta {
            id: "combo-large-img".to_string(),
            kind: ItemKind::Image,
            title: "shot.png".to_string(),
            mime: "image/png".to_string(),
            raw_size: png.len(),
            file_count: 1,
            media_count: 1,
            estimated_tokens: 0,
            preview_text: String::new(),
            thumb_png: None,
            blob_sha256: String::new(),
            pinned: false,
            created_at: 2,
            updated_at: 2,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
            tags: Vec::new(),
        },
        raw_bytes: png.clone(),
    };

    let payload = build_raw_export_from_loaded(vec![large_arch, img_item], 16)
        .expect("raw-copy combo export must not trip 128 MiB extraction cap");
    assert_eq!(payload.file_count, 2);
    assert_eq!(payload.media_count, 1);

    let mut archive = ZipArchive::new(Cursor::new(&payload.raw_bytes)).expect("valid combo zip");
    assert_eq!(archive.len(), 2);
    {
        let big = archive
            .by_name("assets/big_zeros.bin")
            .expect("big_zeros.bin present");
        assert_eq!(big.size(), large_size as u64);
    }
    {
        let mut img_entry = archive
            .by_name("attachments/shot.png")
            .expect("shot.png present");
        let mut got = Vec::new();
        img_entry.read_to_end(&mut got).unwrap();
        assert_eq!(got, png);
    }
}
